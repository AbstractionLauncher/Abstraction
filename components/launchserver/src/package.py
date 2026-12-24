import hashlib
import http.client
import json
import os
import shutil
import socket
import ssl
import stat
import struct
import subprocess
import sys
import tempfile
import zipfile
import zlib
from pathlib import Path


MIRROR = "mirror.abstractionlauncher.ru"
TEMPLATE_VERSION = "0.1.0-alpha.6"
TEMPLATES = {
    "windows-x64-6.bin": (3601920, "77bbc3e1e9b1815db8ba8230c0cc716e6d449576dbbaa49d9b5d766ecd52e3d3"),
    "game-core-linux-x64-6.bin": (4473968, "287068a438ebd6f970a12b031a1201d4901ad9847432d8d29454af613ff5bd4d"),
    "runtime-x86_64": (944632, "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46"),
    "electron-v45.8.2-linux-x64.zip": (124257934, "fac4e412c83c71d4fe78c098aba46486db84e76e7511bce28dfe914ee2c737a3"),
}
ICON_CAPACITY = 300 * 1024
PNG = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def download(name, size, target):
    print(f"Downloading verified build dependency {name}", flush=True)
    ip = socket.getaddrinfo(MIRROR, 443, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
    source = os.environ.get("ABSTRACTION_SOURCE_IP")
    if source:
        route = subprocess.check_output(
            ["ip", "-4", "route", "get", ip, "from", source, "oif", "eth0"],
            text=True, timeout=5,
        )
        same_host = ip == source and route.startswith(f"local {ip} ") and " dev lo " in route
        if same_host:
            addresses = subprocess.check_output(
                ["ip", "-o", "-4", "addr", "show", "eth0", "scope", "global"], text=True, timeout=5,
            )
            require(f" inet {source}/" in addresses, "invalid local mirror address")
        else:
            require(" dev eth0 " in route, "no direct route through eth0")
    with socket.create_connection((ip, 443), 45, (source, 0) if source else None) as raw:
        with ssl.create_default_context().wrap_socket(raw, server_hostname=MIRROR) as conn:
            path = f"/{TEMPLATE_VERSION}/templates/{name}"
            conn.sendall(f"GET {path} HTTP/1.1\r\nHost: {MIRROR}\r\nConnection: close\r\n\r\n".encode())
            with http.client.HTTPResponse(conn) as response:
                response.begin()
                require(response.status == 200, f"HTTP {response.status} for {name}")
                while data := response.read(1024 * 1024):
                    require(target.tell() + len(data) <= size, f"oversized template {name}")
                    target.write(data)


def verify(file, size, digest):
    if os.fstat(file.fileno()).st_size != size:
        return False
    file.seek(0)
    h = hashlib.sha256()
    while data := file.read(1024 * 1024):
        h.update(data)
    file.seek(0)
    return h.hexdigest() == digest


def template(cache, name):
    size, digest = TEMPLATES[name]
    path = cache / name
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        pass
    else:
        file = os.fdopen(fd, "rb")
        meta = os.fstat(fd)
        if stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and verify(file, size, digest):
            return file
        file.close()
        raise ValueError(f"invalid build dependency {path}, remove it to download again")
    file = tempfile.NamedTemporaryFile(dir=cache, delete=False)
    try:
        download(name, size, file)
        file.flush()
        require(verify(file, size, digest), f"checksum mismatch for {name}")
        os.replace(file.name, path)
        return file
    except BaseException:
        file.close()
        Path(file.name).unlink(missing_ok=True)
        raise


def padded_icon(data):
    require(data.startswith(PNG) and len(data) <= ICON_CAPACITY - 12
            and data[16:24] == struct.pack(">II", 256, 256),
            "runtime/icon.png must be a 256x256 PNG smaller than 300 KiB")
    pos = 8
    while pos + 12 <= len(data):
        size = int.from_bytes(data[pos:pos + 4], "big")
        end = pos + 12 + size
        require(end <= len(data) and zlib.crc32(data[pos + 4:end - 4]) ==
                int.from_bytes(data[end - 4:end], "big"), "invalid icon.png checksum")
        if data[pos + 4:pos + 8] == b"IEND" and size == 0 and end == len(data):
            fill = ICON_CAPACITY - len(data) - 12
            chunk = b"abSt" + bytes(fill)
            return data[:pos] + struct.pack(">I", fill) + chunk + struct.pack(">I", zlib.crc32(chunk)) + data[pos:]
        pos = end
    raise ValueError("invalid icon.png")


def windows(cache, settings, icon):
    with template(cache, "windows-x64-6.bin") as base:
        exe = bytearray(base.read())
    offset = exe.index(PNG)
    require(exe.count(PNG) == 1 and offset + ICON_CAPACITY <= len(exe), "invalid icon slot")
    exe[offset:offset + ICON_CAPACITY] = padded_icon(icon)
    with open("Abstraction.exe", "xb") as file:
        file.write(exe)
        file.write(settings)
        file.write(struct.pack("<I", len(settings)))
        file.write(b"ABSTRACTION-CFG1")


def linux(cache, appdir, title, icon):
    core = appdir / "resources/app/game-core"
    with template(cache, "game-core-linux-x64-6.bin") as base, core.open("xb") as out:
        shutil.copyfileobj(base, out)
    core.chmod(0o755)
    with template(cache, "electron-v45.8.2-linux-x64.zip") as base, zipfile.ZipFile(base) as archive:
        for entry in archive.infolist():
            if entry.filename == "resources/default_app.asar":
                continue
            path = Path(archive.extract(entry, appdir))
            path.chmod(0o755 if entry.is_dir() or (entry.external_attr >> 16) & 0o111 else 0o644)
    (appdir / "electron").chmod(0o755)
    (appdir / "abstraction.png").write_bytes(icon)
    (appdir / ".DirIcon").symlink_to("abstraction.png")
    (appdir / "abstraction.desktop").write_text(
        f"[Desktop Entry]\nType=Application\nName={title}\nExec=AppRun\n"
        "Icon=abstraction\nCategories=Game;\nTerminal=false\n", encoding="utf-8")
    runner = appdir / "AppRun"
    runner.write_text('#!/bin/sh\nset -eu\nexec "$APPDIR/electron"\n', encoding="utf-8")
    runner.chmod(0o755)
    subprocess.run([
        "mksquashfs", str(appdir), "Abstraction.AppImage", "-offset", str(TEMPLATES["runtime-x86_64"][0]),
        "-noappend", "-root-owned", "-comp", "gzip", "-Xcompression-level", "3", "-b", "256K",
        "-mkfs-time", "0", "-all-time", "0", "-processors", "2", "-no-progress", "-quiet"
    ], check=True, timeout=300)
    image = Path("Abstraction.AppImage")
    with template(cache, "runtime-x86_64") as runtime, image.open("r+b") as out:
        shutil.copyfileobj(runtime, out)
    with image.open("rb") as file:
        require(file.read(4) == b"\x7fELF", "invalid AppImage header")
        file.seek(TEMPLATES["runtime-x86_64"][0])
        require(file.read(4) == b"hsqs", "invalid AppImage filesystem")
    image.chmod(0o755)


def build(cache):
    require(shutil.which("mksquashfs"), "install squashfs-tools to use build")
    appdir = Path("AppDir")
    app = appdir / "resources/app"
    settings = (app / "settings.json").read_bytes()
    icon = (app / "icon.png").read_bytes()
    windows(cache, settings, icon)
    print("Windows x64 ready. Packaging Linux x64...", flush=True)
    linux(cache, appdir, json.loads(settings)["title"], icon)
    shutil.rmtree(appdir)


if __name__ == "__main__":
    try:
        build(Path(sys.argv[1]))
    except Exception as error:
        sys.exit(f"Packaging failed: {error}")
