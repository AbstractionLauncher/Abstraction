import base64
import hashlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().parents[1] / "src/release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

BINARY = b"test LaunchServer"
RELEASE = {
    "version": "0.1.0-alpha.8",
    "target": "x86_64-unknown-linux-musl",
    "size": len(BINARY),
    "sha256": hashlib.sha256(BINARY).hexdigest(),
}
PAYLOAD = json.dumps(RELEASE).encode()
IP = "192.0.2.1"


def envelope(payload, signature):
    return json.dumps({
        "payload": base64.b64encode(payload).decode(),
        "signature": base64.b64encode(signature).decode(),
    }, indent=2).encode() + b"\n"


@contextmanager
def mirror(data, status=200, source=None, route=""):
    with patch.dict(os.environ, {"HTTPS_PROXY": "http://proxy.invalid"}), \
            patch.object(release.socket, "getaddrinfo", return_value=[(0, 0, 0, "", (IP, 443))]), \
            patch.object(release.socket, "create_connection") as connect, \
            patch.object(release.ssl, "create_default_context") as tls, \
            patch.object(subprocess, "check_output", side_effect=[f" inet {source}/24 ", route]):
        if source is None:
            os.environ.pop("ABSTRACTION_SOURCE_IP", None)
        else:
            os.environ["ABSTRACTION_SOURCE_IP"] = source
        stream = tls.return_value.wrap_socket.return_value.__enter__.return_value
        stream.makefile.return_value = io.BytesIO(
            f"HTTP/1.1 {status} Test\r\nLocation: https://other.invalid\r\n\r\n".encode() + data
        )
        yield connect, tls.return_value.wrap_socket, stream


class ReleaseTests(unittest.TestCase):
    def test_numeric_version_order_and_downgrade(self):
        versions = ["0.1.0-alpha.9", "0.1.0-alpha.10", "0.1.0", "0.1.1-alpha.1", "0.1.9", "0.1.10"]
        for i, candidate in enumerate(versions):
            for j, current in enumerate(versions):
                self.assertEqual(release.newer(candidate, current), i > j, (candidate, current))

    def test_invalid_versions_cannot_reach_network(self):
        with patch.object(release.socket, "getaddrinfo") as lookup:
            for version in [None, 1, "0.2.0", "1.1.0", "0.1.00", "0.1.0-alpha.01", "0.1.0-beta.1",
                            "0.1.0\n", "0.1.١", "0.1.0/../file", "0.1.0\r\nHost: other.invalid"]:
                with self.subTest(version=version), self.assertRaises(ValueError):
                    release.download_release(dict(RELEASE, version=version))
            lookup.assert_not_called()

    def test_invalid_envelope(self):
        good = envelope(PAYLOAD, bytes(64))
        with patch.object(release, "_verify_signature") as verify:
            for bad in [b"{}", b"[]", b"\xff", b" " * 4097, envelope(PAYLOAD, bytes(63)),
                        good.replace(b"{", b'{"payload":"extra",'), good.replace(b"{", b'{"other":1,'),
                        good.replace(b'"payload": "', b'"payload": "!')]:
                with self.assertRaises(ValueError):
                    release.verify_release(bad)
            verify.assert_not_called()

    def test_invalid_payload(self):
        invalid = [b"[]", b"{}", PAYLOAD.replace(b"{", b'{"version":"0.1.0",')]
        for extra in [{"size": True}, {"size": 1.0}, {"size": -1}, {"size": 0}, {"size": 2**26 + 1},
                      {"sha256": "a" * 63}, {"sha256": "A" * 64}, {"target": "windows"},
                      {"version": "0.2.0"}, {"url": "https://other.invalid"}]:
            invalid.append(json.dumps(dict(RELEASE, **extra)).encode())
        with patch.object(release, "_verify_signature"):
            for payload in invalid:
                with self.subTest(payload=payload), self.assertRaises(ValueError):
                    release.verify_release(envelope(payload, bytes(64)))

    @unittest.skipUnless(shutil.which("openssl"), "requires OpenSSL 3")
    def test_signed_release_and_tampering(self):
        with tempfile.TemporaryDirectory() as directory:
            subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", "private.pem"],
                           cwd=directory, check=True)
            key = subprocess.check_output(["openssl", "pkey", "-in", "private.pem", "-pubout"], cwd=directory)
            Path(directory, "payload").write_bytes(PAYLOAD)
            signature = subprocess.check_output(
                ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "private.pem", "-in", "payload"],
                cwd=directory,
            )
        signed = envelope(PAYLOAD, signature)
        with self.assertRaisesRegex(ValueError, "signature"):
            release.verify_release(signed)
        with patch.object(release, "PUBLIC_KEY", key):
            self.assertEqual(release.verify_release(signed), RELEASE)
            with mirror(signed) as (_, _, stream):
                self.assertEqual(release.latest(), (signed, RELEASE))
                self.assertTrue(stream.sendall.call_args.args[0].startswith(b"GET /0.1.x/launchserver.json "))
            with self.assertRaisesRegex(ValueError, "signature"):
                release.verify_release(envelope(PAYLOAD + b" ", signature))
            damaged = bytes([signature[0] ^ 1]) + signature[1:]
            with mirror(envelope(PAYLOAD, damaged)), self.assertRaisesRegex(ValueError, "signature"):
                release.latest()

    def test_direct_download_and_sni(self):
        with mirror(BINARY) as (connect, wrap, stream):
            self.assertEqual(release.download_release(RELEASE), BINARY)
            connect.assert_called_once_with((IP, 443), 45, None)
            wrap.assert_called_once_with(connect.return_value.__enter__.return_value,
                                         server_hostname="mirror.abstractionlauncher.ru")
            stream.sendall.assert_called_once_with(
                b"GET /0.1.0-alpha.8/launchserver HTTP/1.1\r\n"
                b"Host: mirror.abstractionlauncher.ru\r\nConnection: close\r\n\r\n"
            )

    def test_source_binding_and_route(self):
        for source, route in [(IP, f"local {IP} dev lo "), ("192.0.2.2", f"{IP} dev eth0 ")]:
            with mirror(BINARY, source=source, route=route) as (connect, _, _):
                self.assertEqual(release.download_release(RELEASE), BINARY)
                connect.assert_called_once_with((IP, 443), 45, (source, 0))
        for route in [f"{IP} dev tun0 ", f"local {IP} dev lo "]:
            with mirror(BINARY, source="192.0.2.2", route=route) as (connect, _, _):
                with self.assertRaises(ValueError):
                    release.download_release(RELEASE)
                connect.assert_not_called()

    def test_redirect_and_oversized_manifest(self):
        with mirror(BINARY, status=302) as (connect, _, _):
            with self.assertRaisesRegex(ValueError, "HTTP 302"):
                release.download_release(RELEASE)
            connect.assert_called_once()
        with mirror(bytes(4097)), self.assertRaisesRegex(ValueError, "oversized"):
            release.latest()

    def test_size_and_digest_checked_on_download_and_recheck(self):
        for data in [BINARY[:-1], BINARY + b" ", BINARY.upper()]:
            with mirror(data), self.assertRaises(ValueError):
                release.download_release(RELEASE)
            with self.assertRaises(ValueError):
                release.verify_binary(RELEASE, data)


if __name__ == "__main__":
    unittest.main()
