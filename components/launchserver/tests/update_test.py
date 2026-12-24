import base64
import contextlib
import hashlib
import io
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import patch


SRC = Path(__file__).resolve().parents[1] / "src"
CURRENT = "0.1.0-alpha.8"
NEXT = "0.1.0-alpha.9"
SCRIPT = '''#!/usr/bin/env python3
import http.server, json, os, sys, time
from pathlib import Path
version = "{version}"
if "--version" in sys.argv:
    print("launchserver", version)
    sys.exit(0)
if Path("request").exists():
    Path("request").unlink()
    sys.exit(75)
Path("started").write_text(version)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(dict(status="ok", version=version)).encode())
    def log_message(self, *args):
        pass
with http.server.HTTPServer(("127.0.0.1", int(os.environ["TEST_PORT"])), Handler) as server:
    server.timeout = 0.1
    end = time.monotonic() + 1
    while time.monotonic() < end:
        server.handle_request()
'''


@unittest.skipUnless(sys.platform == "linux" and shutil.which("openssl"), "requires Linux and OpenSSL")
class UpdateTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(temp.name)
        updater = types.ModuleType("updater")
        for file in ("release.py", "update.py"):
            path = SRC / file
            exec(compile(path.read_bytes(), str(path), "exec"), updater.__dict__)
        self.u = updater
        updater.STABLE_SECONDS = 0.1
        updater.START_TIMEOUT = 2
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            self.port = listener.getsockname()[1]
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", "test.pem"], check=True)
        updater.PUBLIC_KEY = subprocess.check_output(["openssl", "pkey", "-in", "test.pem", "-pubout"])
        self.original = SCRIPT.format(version=CURRENT).encode()
        updater.atomic(updater.LIVE, self.original, 0o700)
        Path("LaunchServer.toml").write_text("unchanged")
        self.candidate = SCRIPT.format(version=NEXT).encode()

    def stage(self, binary, action="update", current=CURRENT):
        payload = json.dumps(dict(version=NEXT, target="x86_64-unknown-linux-musl",
                                  size=len(binary), sha256=hashlib.sha256(binary).hexdigest())).encode()
        Path("payload").write_bytes(payload)
        sig = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "test.pem",
                                       "-in", "payload"])
        envelope = json.dumps(dict(payload=base64.b64encode(payload).decode(),
                                   signature=base64.b64encode(sig).decode())).encode()
        with patch.object(self.u, "_fetch_release", side_effect=[envelope, binary]) as fetch:
            result = self.u.prepare(action, current, self.u.LIVE.resolve())
            self.assertEqual(fetch.call_count, 2 if result == 75 else 1)
        return result

    def supervise(self, request=True):
        if request:
            Path("request").touch()
        out = io.StringIO()
        with patch.dict(os.environ, {"TEST_PORT": str(self.port)}), \
                patch.object(self.u.signal, "signal"), contextlib.redirect_stdout(out):
            self.assertEqual(self.u.supervise("127.0.0.1", self.port), 0)
        self.assertEqual(Path("LaunchServer.toml").read_text(), "unchanged")
        self.assertFalse(self.u.PENDING.exists())
        return out.getvalue()

    def test_check_and_current_version_do_not_stage(self):
        self.assertEqual(self.stage(self.candidate, "check"), 0)
        self.assertEqual(self.stage(self.candidate, current=NEXT), 0)
        self.assertEqual(self.stage(self.candidate, current="0.1.0-alpha.10"), 0)
        self.assertFalse(self.u.STATE.exists())

    def test_success_and_backup(self):
        self.assertEqual(self.stage(self.candidate), 75)
        self.assertIn("Update complete", self.supervise())
        self.assertEqual(self.u.PREVIOUS.read_bytes(), self.original)
        self.assertEqual(self.u.LIVE.read_bytes(), self.candidate)
        self.assertEqual(Path("started").read_text(), NEXT)

    def test_failed_start_rolls_back(self):
        self.assertEqual(self.stage(b"#!/bin/sh\nexit 1\n"), 75)
        self.assertIn("Update rolled back", self.supervise())
        self.assertEqual(self.u.LIVE.read_bytes(), self.original)
        self.assertEqual(Path("started").read_text(), CURRENT)

    def test_wrong_version_on_health_rolls_back(self):
        self.assertEqual(self.stage(SCRIPT.format(version="0.1.0-alpha.1").encode()), 75)
        self.assertIn("Update rolled back", self.supervise())
        self.assertEqual(self.u.LIVE.read_bytes(), self.original)

    def test_slow_restored_server_keeps_running(self):
        self.assertEqual(self.stage(b"#!/bin/sh\nexit 1\n"), 75)
        with patch.object(self.u, "START_TIMEOUT", 0.12):
            self.assertIn("still starting", self.supervise())
        self.assertEqual(Path("started").read_text(), CURRENT)

    def test_interruption_restores_previous_before_start(self):
        self.assertEqual(self.stage(self.candidate), 75)
        self.u.replace_server(CURRENT)
        self.assertIn("interrupted activation", self.supervise(False))
        self.assertEqual(self.u.LIVE.read_bytes(), self.original)

    def test_changed_staged_binary_cannot_replace_live(self):
        self.assertEqual(self.stage(self.candidate), 75)
        self.u.CANDIDATE.write_bytes(b"changed")
        self.assertIn("release rejected", self.supervise())
        self.assertEqual(self.u.LIVE.read_bytes(), self.original)
        self.assertFalse(self.u.PREVIOUS.exists())


if __name__ == "__main__":
    unittest.main()
