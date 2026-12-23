import hashlib
import http.client
import io
import ipaddress
import json
import os
import re
import secrets
import shutil
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, suppress
from pathlib import Path
from urllib.parse import urlsplit


META = "https://piston-meta.mojang.com"
TLS = ssl.create_default_context()
LOCAL = threading.local()
JSON_LIMIT = 32 * 1024 * 1024
FILE_LIMIT = 512 * 1024 * 1024


def require(valid, message):
    if not valid:
        raise ValueError(message)


def segment(value):
    require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.+-]{0,199}", value)
            and not value.endswith("."), "invalid Minecraft path component")
    return value


def digest(value):
    require(re.fullmatch("[a-f0-9]{40}", value), "invalid SHA-1")
    return value


class Connection(http.client.HTTPConnection):
    default_port = 443

    def connect(self):
        ips = socket.getaddrinfo(self.host, 443, socket.AF_INET, socket.SOCK_STREAM)
        ip = secrets.choice(ips)[4][0]
        if self.source_address:
            route = subprocess.check_output(
                ["ip", "-4", "route", "get", ip, "from", self.source_address[0], "oif", "eth0"],
                text=True, timeout=5,
            )
            require(" dev eth0 " in route, "no direct route through eth0")
        with socket.create_connection((ip, 443), self.timeout, self.source_address) as sock:
            self.sock = TLS.wrap_socket(sock, server_hostname=self.host)


def fetch(url, consume):
    target = urlsplit(url)
    if not hasattr(LOCAL, "connections"):
        LOCAL.connections = {}
    pool = LOCAL.connections
    if target.hostname not in pool:
        pool[target.hostname] = Connection(target.hostname, timeout=25, source_address=SOURCE)
    conn = pool[target.hostname]
    for attempt in range(4):
        try:
            conn.request("GET", target.path, headers={"User-Agent": "Abstraction-LaunchServer"})
            with conn.getresponse() as response:
                if response.status in (408, 429) or response.status >= 500:
                    raise OSError(f"HTTP {response.status}")
                require(response.status == 200, f"HTTP {response.status} for {url}")
                return consume(response)
        except (OSError, http.client.HTTPException) as exc:
            conn.close()
            if attempt == 3:
                raise RuntimeError(f"download failed for {url}: {exc}") from exc
            time.sleep(2**attempt)


def small(url, limit=JSON_LIMIT):
    data = fetch(url, lambda response: response.read(limit + 1))
    require(len(data) <= limit, "oversized metadata")
    return data


@contextmanager
def directory(path):
    flags = os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open("/", flags)
    try:
        for component in path.absolute().parts[1:]:
            require(component != "..", "invalid directory")
            with suppress(FileExistsError):
                os.mkdir(component, 0o700, dir_fd=fd)
            child = os.open(component, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


@contextmanager
def atomic(fd, name):
    tmp = ".download-" + secrets.token_hex(12)
    handle = os.open(tmp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600, dir_fd=fd)
    try:
        with os.fdopen(handle, "wb") as file:
            yield file
        os.replace(tmp, name, src_dir_fd=fd, dst_dir_fd=fd)
    finally:
        with suppress(FileNotFoundError):
            os.unlink(tmp, dir_fd=fd)


def install(item, capture=False):
    relative, (url, sha1, size) = item
    path = OUTPUT / relative
    metadata = capture or relative.endswith(".json")
    maximum = JSON_LIMIT if metadata else FILE_LIMIT
    require(size is None or type(size) is int and 0 <= size <= maximum, "invalid download size")

    def verify(stream, output=None):
        legacy = hashlib.sha1()
        checksum = hashlib.sha256()
        total = 0
        content = bytearray() if metadata else None
        while chunk := stream.read(131072):
            total += len(chunk)
            if total > (size if size is not None else maximum):
                return None
            legacy.update(chunk)
            checksum.update(chunk)
            if output is not None:
                output.write(chunk)
            if metadata:
                content.extend(chunk)
        if legacy.hexdigest() != sha1 or size is not None and total != size:
            return None
        return (dict(path=relative, url=url, size=total, sha256=checksum.hexdigest()), content)

    with directory(path.parent) as fd:
        with suppress(FileNotFoundError):
            handle = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            with os.fdopen(handle, "rb") as cached:
                info = os.fstat(handle)
                require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "invalid cache file")
                result = verify(cached)
                if result:
                    return result

        def download(response):
            with atomic(fd, path.name) as file:
                result = verify(response, file)
                if result is None:
                    raise OSError("SHA-1 or size mismatch")
                return result

        return fetch(url, download)


def neoforge_profile(version, loader):
    name = f"net/neoforged/neoforge/{loader}/neoforge-{loader}-installer.jar"
    url = f"https://maven.neoforged.net/releases/{name}"
    sha1 = digest(small(url + ".sha1", 1024).decode("ascii").split()[0].lower())
    row, data = install((f"libraries/{name}", (url, sha1, None)), capture=True)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        def metadata(name):
            require(archive.namelist().count(name) == 1, "invalid NeoForge installer")
            require(archive.getinfo(name).file_size <= JSON_LIMIT, "oversized NeoForge metadata")
            return json.loads(archive.read(name))

        profile = metadata("version.json")
        installer = metadata("install_profile.json")
        require(archive.getinfo("data/client.lzma").file_size <= JSON_LIMIT, "oversized NeoForge patch")
        patch = archive.read("data/client.lzma")
    require(profile["id"] == f"neoforge-{loader}", "NeoForge version mismatch")
    require(profile["inheritsFrom"] == version, "NeoForge targets another Minecraft version")
    require(installer["minecraft"] == version, "NeoForge installer version mismatch")
    return row, profile, installer, patch


def build_neoforge(version, loader, profile, installer, patch, key, work):
    libraries = {}
    for lib in installer["libraries"]:
        artifact = lib["downloads"]["artifact"]
        if artifact["url"]:
            libraries[lib["name"]] = OUTPUT / "libraries" / artifact["path"]
    client = f"libraries/net/minecraft/client/{key}/client-{key}"
    neo = f"libraries/net/neoforged/neoforge/{loader}/neoforge-{loader}"
    (work / "client.lzma").write_bytes(patch)
    paths = {
        "{MINECRAFT_JAR}": OUTPUT / f"versions/{version}/{version}.jar",
        "{MOJMAPS}": OUTPUT / f"{client}-mappings.txt",
        "{MAPPINGS}": work / "mappings.txt",
        "{MERGED_MAPPINGS}": work / "merged.txt",
        "{MC_SLIM}": work / "slim.jar",
        "{MC_EXTRA}": work / "extra.jar",
        "{MC_SRG}": work / "srg.jar",
        "{BINPATCH}": work / "client.lzma",
        "{PATCHED}": work / "patched.jar",
    }
    entrypoints = {
        "net.neoforged.installertools:installertools": "net.neoforged.installertools.ConsoleTool",
        "net.neoforged.installertools:jarsplitter": "net.neoforged.jarsplitter.ConsoleTool",
        "net.neoforged:AutoRenamingTool": "net.neoforged.art.Main",
        "net.neoforged.installertools:binarypatcher": "net.neoforged.binarypatcher.ConsoleTool",
    }

    def argument(arg):
        if arg in paths:
            return str(paths[arg])
        if arg.startswith("[") and arg.endswith("]"):
            return str(libraries[arg[1:-1]])
        require(re.fullmatch(r"--[a-z-]+|MCP_DATA|MERGE_MAPPING|mappings", arg),
                f"unsupported NeoForge processor argument {arg!r}")
        return arg

    for processor in installer["processors"]:
        if "client" not in processor.get("sides", ["client"]):
            continue
        args = processor["args"]
        if args[:2] == ["--task", "DOWNLOAD_MOJMAPS"]:
            continue
        jar = processor["jar"]
        tool = ":".join(jar.split(":")[:2])
        main_class = entrypoints[tool]
        classpath = [libraries[name] for name in [jar, *processor["classpath"]]]
        require(all(os.pathsep not in str(file) for file in classpath), "invalid Java classpath")
        print(f"NeoForge: {args[1] if args[0] == '--task' else tool.split(':')[1]}", flush=True)
        with tempfile.TemporaryFile() as log:
            process = subprocess.run(
                ["java", "-Xmx1G", "-XX:ActiveProcessorCount=2", "-Djava.awt.headless=true",
                 "-cp", os.pathsep.join(map(str, classpath)), main_class, *map(argument, args)],
                cwd=work, stdout=log, stderr=subprocess.STDOUT, timeout=300, check=False,
            )
            if process.returncode:
                log.seek(max(0, log.tell() - 1500))
                raise RuntimeError(f"{tool} failed: {log.read().decode(errors='replace')}")
    outputs = [(paths["{PATCHED}"], f"{neo}-client.jar"),
               (paths["{MC_EXTRA}"], f"{client}-extra.jar"),
               (paths["{MC_SLIM}"], f"{client}-slim.jar"),
               (paths["{MC_SRG}"], f"{client}-srg.jar")]
    for source, name in outputs:
        require(zipfile.is_zipfile(source), f"missing NeoForge output {name}")
    for source, name in outputs:
        target = OUTPUT / name
        with directory(target.parent) as fd, atomic(fd, target.name) as out, source.open("rb") as file:
            shutil.copyfileobj(file, out)
    tag = profile["id"]
    with directory(OUTPUT / "versions" / tag) as fd, atomic(fd, f"{tag}.json") as out:
        out.write(json.dumps(profile).encode())
    print(f"Installed {tag}", flush=True)


def main(version, loader):
    if loader:
        require(shutil.which("java"), "install Java 21 before preparing NeoForge")
    manifest = json.loads(small(f"{META}/mc/game/version_manifest_v2.json"))
    entry = next((v for v in manifest["versions"] if v["id"] == version), None)
    require(entry, f"unknown Minecraft version {version}")
    files = []
    jobs = {}

    def metadata(entry, path, key):
        sha1 = digest(entry["sha1"])
        url = f"{META}/v1/packages/{sha1}/{key}.json"
        require(entry["url"] == url, "unexpected Minecraft metadata URL")
        row, data = install((path, (url, sha1, entry.get("size"))))
        files.append(row)
        return json.loads(data)

    def add(path, url, sha1, size):
        task = (url, digest(sha1), size)
        require(jobs.setdefault(path, task)[1:] == task[1:], f"conflicting downloads for {path}")

    def libraries(profile, neo=False):
        bases = ["https://libraries.minecraft.net/"]
        if neo:
            bases.extend(["https://maven.neoforged.net/releases/", "https://maven.neoforged.net/"])
        for lib in profile["libraries"]:
            downloads = lib["downloads"]
            artifacts = list(downloads.get("classifiers", {}).values())
            if "artifact" in downloads:
                artifacts.append(downloads["artifact"])
            for item in artifacts:
                name = "/".join(segment(part) for part in item["path"].split("/"))
                url = item["url"]
                if neo and not url:
                    continue
                require(name.endswith((".jar", ".zip")) and any(url == base + name for base in bases),
                        "unexpected library URL")
                add(f"libraries/{name}", url, item["sha1"], item["size"])

    base = f"versions/{version}/{version}"
    game = metadata(entry, f"{base}.json", version)
    require(game["id"] == version, "version ID mismatch")
    client = game["downloads"]["client"]
    sha1 = digest(client["sha1"])
    url = f"https://piston-data.mojang.com/v1/objects/{sha1}/client.jar"
    require(client["url"] == url, "unexpected client URL")
    add(f"{base}.jar", url, sha1, client["size"])
    index = game["assetIndex"]
    key = segment(index["id"])
    assets = metadata(index, f"assets/indexes/{key}.json", key)
    for obj in assets["objects"].values():
        sha1 = digest(obj["hash"])
        name = f"{sha1[:2]}/{sha1}"
        add(f"assets/objects/{name}", f"https://resources.download.minecraft.net/{name}", sha1, obj["size"])
    libraries(game)
    if loader:
        row, profile, installer, patch = neoforge_profile(version, loader)
        files.append(row)
        libraries(profile, neo=True)
        libraries(installer, neo=True)
        maps = game["downloads"]["client_mappings"]
        sha1 = digest(maps["sha1"])
        url = f"https://piston-data.mojang.com/v1/objects/{sha1}/client.txt"
        require(maps["url"] == url, "unexpected mappings URL")
        target = installer["data"]["MOJMAPS"]["client"]
        match = re.fullmatch(r"\[net\.minecraft:client:([0-9.\-]+):mappings@txt\]", target)
        require(match, "unexpected mappings target")
        key = segment(match[1])
        add(f"libraries/net/minecraft/client/{key}/client-{key}-mappings.txt", url, sha1, maps["size"])

    total = len(files) + len(jobs)
    print(f"Checking {total} Minecraft files", flush=True)
    pool = ThreadPoolExecutor(max_workers=10)
    try:
        for row, _ in pool.map(install, jobs.items()):
            files.append(row)
            if len(files) % 500 == 0:
                print(f"Checked {len(files)}/{total}", flush=True)
    finally:
        pool.shutdown(cancel_futures=True)
    if loader:
        with tempfile.TemporaryDirectory(dir=OUTPUT) as work:
            build_neoforge(version, loader, profile, installer, patch, key, Path(work))
    files.sort(key=lambda row: row["path"])
    result = dict(minecraft=version, neoforge=loader, files=files)
    with directory(OUTPUT) as fd, atomic(fd, "manifest.json") as out:
        out.write(json.dumps(result, separators=(",", ":")).encode())
    print(f"Verified {len(files)} Minecraft files", flush=True)


if __name__ == "__main__":
    try:
        output, minecraft, neoforge, source = sys.argv[1:]
        OUTPUT = Path(output)
        SOURCE = (str(ipaddress.IPv4Address(source)), 0) if source else None
        main(segment(minecraft), None if neoforge == "-" else segment(neoforge))
    except Exception as error:
        sys.exit(f"Minecraft download failed: {error}")
