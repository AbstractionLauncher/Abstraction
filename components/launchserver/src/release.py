import base64
import hashlib
import http.client
import ipaddress
import json
import os
import re
import socket
import ssl
import subprocess
import tempfile
from pathlib import Path


MIRROR = "mirror.abstractionlauncher.ru"
MAX_ENVELOPE = 4096
MAX_BINARY = 64 * 1024 * 1024
PUBLIC_KEY = b"""-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAmLbJ2TopoZnr4oEjkw2BviGX/RI3IkMWxwJSroBneO4=
-----END PUBLIC KEY-----
"""


def _version_key(version):
    match = isinstance(version, str) and re.fullmatch(
        r"0\.1\.(0|[1-9][0-9]*)(?:-alpha\.(0|[1-9][0-9]*))?", version
    )
    if not match:
        raise ValueError("invalid LaunchServer version for 0.1.x")
    patch, alpha = match.groups()
    return int(patch), alpha is None, int(alpha or 0)


def newer(candidate, current):
    return _version_key(candidate) > _version_key(current)


def _release_json(data):
    def unique_fields(pairs):
        fields = dict(pairs)
        if len(pairs) != len(fields):
            raise ValueError("duplicate field")
        return fields

    try:
        return json.loads(data.decode("utf-8"), object_pairs_hook=unique_fields)
    except (ValueError, RecursionError):
        raise ValueError("invalid release JSON") from None


def _release_bytes(value):
    if not isinstance(value, str) or not value:
        raise ValueError("invalid release encoding")
    data = base64.b64decode(value, validate=True)
    if base64.b64encode(data).decode("ascii") != value:
        raise ValueError("invalid release encoding")
    return data


def _verify_signature(payload, signature):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "key.pem").write_bytes(PUBLIC_KEY)
        (root / "payload").write_bytes(payload)
        (root / "signature").write_bytes(signature)
        try:
            result = subprocess.run(
                ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", "key.pem",
                 "-in", "payload", "-sigfile", "signature"],
                cwd=root, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=10,
            )
        except (OSError, subprocess.TimeoutExpired):
            raise ValueError("cannot verify release with OpenSSL 3") from None
        if result.returncode:
            raise ValueError("invalid release signature")


def _validate_release(release):
    if not isinstance(release, dict) or release.keys() != {"version", "target", "size", "sha256"}:
        raise ValueError("invalid release fields")
    _version_key(release["version"])
    if release["target"] != "x86_64-unknown-linux-musl":
        raise ValueError("unsupported LaunchServer target")
    if type(release["size"]) is not int or not 0 < release["size"] <= MAX_BINARY:
        raise ValueError("invalid LaunchServer size")
    if not isinstance(release["sha256"], str) or not re.fullmatch("[0-9a-f]{64}", release["sha256"]):
        raise ValueError("invalid LaunchServer SHA-256")


def verify_release(envelope):
    if not isinstance(envelope, bytes) or not 0 < len(envelope) <= MAX_ENVELOPE:
        raise ValueError("invalid release envelope size")
    fields = _release_json(envelope)
    if not isinstance(fields, dict) or fields.keys() != {"payload", "signature"}:
        raise ValueError("invalid release envelope")
    payload = _release_bytes(fields["payload"])
    signature = _release_bytes(fields["signature"])
    if len(signature) != 64:
        raise ValueError("invalid release signature length")
    _verify_signature(payload, signature)
    release = _release_json(payload)
    _validate_release(release)
    return release


def _mirror_source(ip):
    source = os.environ.get("ABSTRACTION_SOURCE_IP")
    if source is None:
        return None
    try:
        source = str(ipaddress.IPv4Address(source))
    except ValueError:
        raise ValueError("invalid mirror source IPv4 address") from None
    addresses = subprocess.check_output(
        ["ip", "-o", "-4", "addr", "show", "eth0", "scope", "global"],
        text=True, timeout=5, stderr=subprocess.DEVNULL,
    )
    if f" inet {source}/" not in addresses:
        raise ValueError("mirror source address is not assigned to eth0")
    route = subprocess.check_output(
        ["ip", "-4", "route", "get", ip, "from", source, "oif", "eth0"],
        text=True, timeout=5, stderr=subprocess.DEVNULL,
    )
    local = ip == source and route.startswith(f"local {ip} ") and " dev lo " in route
    if not local and " dev eth0 " not in route:
        raise ValueError("no direct route to mirror through eth0")
    return source, 0


def _fetch_release(path, limit):
    try:
        ip = socket.getaddrinfo(MIRROR, 443, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
        with socket.create_connection((ip, 443), 45, _mirror_source(ip)) as raw:
            with ssl.create_default_context().wrap_socket(raw, server_hostname=MIRROR) as conn:
                conn.sendall(f"GET {path} HTTP/1.1\r\nHost: {MIRROR}\r\nConnection: close\r\n\r\n".encode())
                with http.client.HTTPResponse(conn) as response:
                    response.begin()
                    if response.status != 200:
                        raise ValueError(f"release mirror returned HTTP {response.status}")
                    data = response.read(limit + 1)
                    if len(data) > limit:
                        raise ValueError("oversized release download")
                    return data
    except (OSError, subprocess.SubprocessError, http.client.HTTPException):
        raise ValueError("cannot download from release mirror") from None


def latest():
    envelope = _fetch_release("/0.1.x/launchserver.json", MAX_ENVELOPE)
    return envelope, verify_release(envelope)


def verify_binary(release, data):
    _validate_release(release)
    if len(data) != release["size"]:
        raise ValueError("LaunchServer size mismatch")
    if hashlib.sha256(data).hexdigest() != release["sha256"]:
        raise ValueError("LaunchServer SHA-256 mismatch")


def download_release(release):
    _validate_release(release)
    data = _fetch_release(f"/{release['version']}/launchserver", release["size"])
    verify_binary(release, data)
    return data
