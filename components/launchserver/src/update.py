import fcntl
import hashlib
import http.client
import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path


STATE = Path(".abstraction-update")
LIVE = Path("launchserver")
PREVIOUS = STATE / "previous"
PENDING = STATE / "pending"
CANDIDATE = STATE / "candidate"
ENVELOPE = STATE / "release.json"
RESTART = 75
START_TIMEOUT = 35
STABLE_SECONDS = 3


def state_directory():
    STATE.mkdir(mode=0o700, exist_ok=True)
    info = STATE.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
        raise PermissionError("unsafe update directory")


def sync_dir(directory):
    fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def atomic(path, content, mode=0o600):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
        tmp = Path(out.name)
        try:
            os.fchmod(out.fileno(), mode)
            out.write(content)
            out.flush()
            os.fsync(out.fileno())
            os.replace(tmp, path)
            sync_dir(path.parent)
        finally:
            tmp.unlink(missing_ok=True)


def read_file(path, limit=MAX_BINARY):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as file:
        info = os.fstat(file.fileno())
        if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= limit:
            raise ValueError("invalid update file")
        data = file.read(limit + 1)
        if len(data) != info.st_size:
            raise ValueError("update file changed")
        return data


def prepare(action, running, exe):
    envelope, release = latest()
    version = release["version"]
    if not newer(version, running):
        if newer(running, version):
            print(f"Update: mirror {version} is older than {running}. Downgrade refused.")
        else:
            print(f"Update: {running} is current.")
        return 0
    if action == "check":
        print(f"Update available: {running} -> {version}. Run update to install.")
        return 0
    state_directory()
    if PENDING.exists() or LIVE.is_symlink() or LIVE.resolve() != Path(exe):
        raise ValueError("unexpected deployment")
    data = download_release(release)
    atomic(CANDIDATE, data)
    atomic(ENVELOPE, envelope)
    print(f"Update staged: {running} -> {version}. Restarting LaunchServer.")
    return RESTART


def replace_server(running):
    release = verify_release(read_file(ENVELOPE, MAX_ENVELOPE))
    if not newer(release["version"], running):
        raise ValueError("version is not newer")
    candidate = read_file(CANDIDATE)
    verify_binary(release, candidate)
    previous = read_file(LIVE)
    atomic(PREVIOUS, previous, 0o700)
    atomic(PENDING, hashlib.sha256(previous).hexdigest().encode("ascii"))
    atomic(LIVE, candidate, 0o700)
    return release["version"]


def clear_pending():
    PENDING.unlink()
    sync_dir(STATE)


def restore():
    data = read_file(PREVIOUS)
    if read_file(PENDING, 64) != hashlib.sha256(data).hexdigest().encode("ascii"):
        raise ValueError("invalid rollback copy")
    try:
        unchanged = read_file(LIVE) == data and os.access(LIVE, os.X_OK)
    except (OSError, ValueError):
        unchanged = False
    if not unchanged:
        atomic(LIVE, data, 0o700)
    clear_pending()


def healthy(host, port, expected):
    connection = http.client.HTTPConnection(host, port, timeout=1)
    try:
        connection.request("GET", "/health")
        response = connection.getresponse()
        if response.status != 200:
            return False
        result = json.loads(response.read(8193))
        return isinstance(result, dict) and result.get("status") == "ok" and result.get("version") == expected
    except (OSError, ValueError, http.client.HTTPException):
        return False
    finally:
        connection.close()


def wait_ready(child, host, port, version):
    end = time.monotonic() + START_TIMEOUT
    since = None
    while child.poll() is None and time.monotonic() < end:
        if healthy(host, port, version):
            if since is None:
                since = time.monotonic()
            elif time.monotonic() - since >= STABLE_SECONDS:
                return child.poll() is None
        else:
            since = None
        time.sleep(0.35)
    return False


def terminate(child):
    if child is None or child.poll() is not None:
        return
    child.terminate()
    try:
        child.wait(timeout=6)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()


def spawn():
    return subprocess.Popen(["./launchserver"], env={**os.environ, "ABSTRACTION_SUPERVISED": "1"})


def supervise(host, port):
    state_directory()
    fd = os.open(STATE / "lock", os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if PENDING.exists():
        restore()
        print("Update rolled back: interrupted activation.", flush=True)
    child = None
    stopping = False

    def stop(signum, frame):
        nonlocal stopping
        stopping = True
        if child is not None and child.poll() is None:
            child.send_signal(signum)

    for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(signum, stop)
    try:
        while not stopping:
            if child is None:
                if LIVE.is_symlink() or not LIVE.is_file():
                    raise ValueError("missing launchserver")
                child = spawn()
            result = child.wait()
            child = None
            if stopping or result != RESTART:
                return result if result >= 0 else 128 - result
            try:
                current = subprocess.run(
                    ["./launchserver", "--version"], check=True, capture_output=True,
                    stdin=subprocess.DEVNULL, timeout=5, text=True,
                ).stdout.strip().split()[-1]
                target = replace_server(current)
                if stopping:
                    restore()
                    break
                child = spawn()
                if not wait_ready(child, host, port, target) or stopping:
                    raise RuntimeError("unhealthy server")
                clear_pending()
                print(f"Update complete: {target}.", flush=True)
            except Exception:
                terminate(child)
                child = None
                if PENDING.exists():
                    restore()
                    if not stopping:
                        child = spawn()
                        if not wait_ready(child, host, port, current):
                            if child.poll() is not None:
                                print("Update failed: restored binary exited during startup.", flush=True)
                                return 1
                            print("Update rolled back: previous binary is still starting. Check /health.", flush=True)
                            continue
                    print("Update rolled back: previous binary restored.", flush=True)
                else:
                    print("Update failed: release rejected, restarting current version.", flush=True)
            finally:
                for path in (CANDIDATE, ENVELOPE):
                    try:
                        path.unlink(missing_ok=True)
                    except OSError:
                        pass
        return 0
    finally:
        terminate(child)
        os.close(fd)


def run_command(action, running, exe, host, port):
    try:
        if action == "supervise":
            return supervise(host, int(port))
        if action not in ("check", "update"):
            return 1
        return prepare(action, running, exe)
    except BlockingIOError:
        print("Update failed: another supervisor is active.")
    except PermissionError:
        print("Update failed: check ownership and permissions of the installation directory.")
    except (OSError, subprocess.SubprocessError, http.client.HTTPException):
        print("Update failed: check the mirror, connection, OpenSSL and local files.")
    except Exception:
        print("Update failed: verification failed. Check the signed release and installation.")
    return 1


if __name__ == "__main__":
    sys.exit(run_command(*sys.argv[1:]))
