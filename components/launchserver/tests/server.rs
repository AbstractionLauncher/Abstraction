use serde_json::Value;
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    output: PathBuf,
}

fn launchserver() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_launchserver")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_launchserver")))
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(dir: &Path, args: &[&str]) -> Self {
        Self::spawn(dir, Command::new(launchserver()).args(args))
    }

    fn spawn(dir: &Path, command: &mut Command) -> Self {
        let output = dir.join("test-output.log");
        let file = File::create(&output).unwrap();
        let child = command
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .spawn()
            .unwrap();
        Self { child, output }
    }

    fn logs(&self) -> String {
        fs::read_to_string(&self.output).unwrap()
    }

    fn send(&mut self, commands: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{commands}").unwrap();
    }

    fn until(&mut self, what: &str, check: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check(self) {
            assert!(
                Instant::now() < deadline,
                "Timeout waiting for {what}\n{}",
                self.logs()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn expect_exit(mut self, success: bool) {
        self.until("exit", |s| s.child.try_wait().unwrap().is_some());
        let status = self.child.wait().unwrap();
        assert_eq!(status.success(), success, "{status}\n{}", self.logs());
    }
}

fn health(addr: SocketAddr) -> Option<Value> {
    health_with_headers(addr, &format!("Host: {addr}"))
}

fn health_with_headers(addr: SocketAddr, headers: &str) -> Option<Value> {
    let (_, body) = get(addr, "/health", headers, 200)?;
    Some(serde_json::from_slice(&body).unwrap())
}

fn get(addr: SocketAddr, path: &str, headers: &str, status: u16) -> Option<(String, Vec<u8>)> {
    let timeout = Duration::from_secs(1);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\n{headers}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let end = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body = response.split_off(end + 4);
    let headers = String::from_utf8(response).unwrap();
    assert!(
        headers.starts_with(&format!("HTTP/1.1 {status} ")),
        "{path}: {headers}"
    );
    Some((headers, body))
}

fn expected_startup(addr: SocketAddr, endpoints: &str) -> String {
    format!(
        "Status    LaunchServer started\nProject   Abstraction\nVersion   {}\nListen    {addr}\n{endpoints}\n\nType 'help' for available commands.",
        env!("CARGO_PKG_VERSION")
    )
}

fn init(dir: &Path, addr: SocketAddr) -> String {
    Server::start(dir, &["--init"]).expect_exit(true);
    let path = dir.join("LaunchServer.toml");
    let defaults = fs::read_to_string(&path).unwrap();
    assert!(defaults.contains("127.0.0.1") && defaults.contains("18472"));
    let config = defaults.replace("18472", &addr.port().to_string());
    fs::write(path, &config).unwrap();
    config
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn supervised_update_keeps_http_live_and_exits_after_shutdown() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my project");
    fs::create_dir(&root).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let config = init(temp.path(), addr);
    fs::write(root.join("LaunchServer.toml"), config).unwrap();
    let exe = root.join("launchserver");
    fs::copy(launchserver(), &exe).unwrap();
    let python = temp.path().join("python3");
    fs::write(
        &python,
        r#"#!/bin/sh
set -eu
test "$#" = 8
test "$1" = -I
test "$2" = -c
test -n "$3"
test "$5" = "$EXPECTED_VERSION"
test "$6" = "$PWD/launchserver"
test "$7" = 127.0.0.1
test "$8" = "$EXPECTED_PORT"
case "$4" in
    supervise)
        test ! -e logs
        export ABSTRACTION_SUPERVISED=1
        exec "$6" ;;
    check)
        echo private-diagnostic >&2
        : > checking
        while test ! -f resume; do /bin/sleep 0.05; done
        echo "Update: check complete." ;;
    update)
        echo "Update staged."
        exit 75 ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(python, fs::Permissions::from_mode(0o700)).unwrap();
    drop(listener);
    let mut server = Server::spawn(
        temp.path(),
        Command::new(exe)
            .args(["--supervise", "--root", "my project"])
            .env_remove("ABSTRACTION_SUPERVISED")
            .env("EXPECTED_VERSION", env!("CARGO_PKG_VERSION"))
            .env("EXPECTED_PORT", addr.port().to_string())
            .env("PATH", temp.path()),
    );
    server.until("HTTP startup", |_| health(addr).is_some());
    server.send("update check");
    server.until("check started", |_| root.join("checking").exists());
    server.send("reload\nupdate\nupdate check\nsyncProfiles\nsyncUpdates\napplyworkspace\nbuild\ninstallclient neoforge 1.21.1-21.1.268");
    server.until("conflicting commands rejected", |s| {
        let logs = s.logs();
        logs.contains("before reloading configuration")
            && logs.matches("Workspace busy").count() == 7
    });
    assert_eq!(health(addr).unwrap()["status"], "ok");
    fs::write(root.join("resume"), "").unwrap();
    server.until("check finished", |s| {
        s.logs().contains("Update: check complete.")
    });
    let mut slow = TcpStream::connect(addr).unwrap();
    slow.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n")
        .unwrap();
    assert!(health(addr).is_some());
    server.send("update");
    server.until("supervised exit", |s| s.child.try_wait().unwrap().is_some());
    assert_eq!(server.child.wait().unwrap().code(), Some(75));
    let logs = server.logs();
    assert!(logs.contains("Update staged.") && logs.contains("LaunchServer stopped"));
    assert!(!logs.contains("private-diagnostic"));
    assert!(health(addr).is_none());
}

#[test]
fn supervisor_rejects_an_unrelated_workspace_before_initialization() {
    let temp = tempfile::tempdir().unwrap();
    Server::start(temp.path(), &["--supervise"]).expect_exit(false);
    assert!(!temp.path().join("LaunchServer.toml").exists());
    assert!(!temp.path().join("logs").exists());
}

#[test]
fn direct_launch_rejects_update_without_stopping_the_server() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    init(dir, addr);
    drop(listener);
    let mut server = Server::spawn(
        dir,
        Command::new(launchserver())
            .env_remove("ABSTRACTION_SUPERVISED")
            .env("PATH", dir),
    );
    server.until("HTTP startup", |_| health(addr).is_some());
    server.send("update");
    let reason = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "start.sh"
    } else {
        "Linux x86_64"
    };
    server.until("update rejected", |s| s.logs().contains(reason));
    assert_eq!(health(addr).unwrap()["status"], "ok");
    server.send("stop");
    server.expect_exit(true);
}

#[test]
fn failed_build_keeps_unpublished_runtime_private() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    init(dir, addr);
    drop(listener);
    fs::write(dir.join("runtime/index.html"), "private draft").unwrap();
    let mut server = Server::start(dir, &[]);
    server.until("HTTP startup", |_| health(addr).is_some());
    let host = format!("Host: {addr}");
    let initial = get(addr, "/app/", &host, 200).unwrap().1;
    assert_ne!(initial, b"private draft");
    let html = std::str::from_utf8(&initial).unwrap();
    assert!(html.contains("/api/v1/runtime.js"));
    assert!(!html.contains("id=\"library\""));
    let (headers, sdk) = get(addr, "/api/v1/runtime.js", &host, 200).unwrap();
    assert!(headers.contains("text/javascript"));
    assert!(headers.contains("same-origin"));
    assert_eq!(sdk, include_bytes!("../../launcher/runtime.js"));
    for resource in ["library.html", "library.css", "library.js"] {
        let path = format!("/app/private/{resource}");
        let (headers, data) = get(addr, &path, &host, 401).unwrap();
        assert!(headers.contains("private, no-store"));
        assert!(data.is_empty());
    }
    server.send("build");
    server.until("build rejection", |s| {
        s.logs().contains("Build failed: set network.public_url")
    });
    assert_eq!(get(addr, "/app/", &host, 200).unwrap().1, initial);
    for path in [
        "/app/launcher.toml",
        "/downloads/Abstraction.exe",
        "/downloads/.revision",
        "/app/LaunchServer.toml",
    ] {
        get(addr, path, &host, 404).unwrap();
    }
    server.send("stop");
    server.expect_exit(true);
}

#[test]
fn console_and_http_share_live_config() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("my project");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("LaunchServer.toml");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let config = init(&dir, addr);
    drop(listener);

    let mut server = Server::start(temp.path(), &["--root", "my project"]);
    server.until("HTTP startup", |_| health(addr).is_some());
    let startup = server.logs();
    assert!(
        !startup.contains("___"),
        "banner leaked into redirected output"
    );
    assert!(
        !startup.contains('\x1b'),
        "ANSI leaked into redirected output"
    );
    assert!(!startup.contains("version=") && !startup.contains("address="));
    let expected = expected_startup(
        addr,
        &format!("HTTP      http://{addr}\nWS        ws://{addr}/ws"),
    );
    assert_eq!(startup.trim_end(), expected);
    assert!(!temp.path().join("LaunchServer.toml").exists());
    let initial = health(addr).unwrap();
    assert_eq!(initial["status"], "ok");
    assert_eq!(initial["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(initial["project"], "Abstraction");
    assert!(initial.get("public_url").is_none());
    assert!(initial.get("websocket_url").is_none());

    server.send("help\nversion\nstatus");
    server.until("console output", |s| {
        let logs = s.logs().to_lowercase();
        logs.contains("reload")
            && logs.contains("update check")
            && logs.contains("update launchserver")
            && logs.contains(env!("CARGO_PKG_VERSION"))
            && logs.contains("uptime")
    });

    fs::write(&path, config.replace("Abstraction", "Survival")).unwrap();
    server.send("reload");
    server.until("new project name", |_| {
        health(addr).is_some_and(|json| json["project"] == "Survival")
    });

    fs::write(&path, "[invalid").unwrap();
    server.send("reload");
    server.until("failed reload", |s| {
        s.logs().to_lowercase().contains("reload failed")
    });
    assert_eq!(health(addr).unwrap()["project"], "Survival");

    server.send("stop");
    server.expect_exit(true);

    let mut starts = Vec::new();
    for file in fs::read_dir(dir.join("logs")).unwrap() {
        let log = fs::read_to_string(file.unwrap().path()).unwrap();
        starts.extend(
            log.lines()
                .filter(|line| line.contains("LaunchServer started"))
                .map(str::to_owned),
        );
    }
    assert_eq!(starts.len(), 1);
    assert!(starts[0].contains(&format!("version=\"{}\"", env!("CARGO_PKG_VERSION"))));
    assert!(starts[0].contains(&format!("address={addr}")));
}

#[test]
fn public_endpoints_follow_config_only_and_reload_without_rebinding() {
    const FORGED: &str = "Host: spoofed.invalid\r\nX-Forwarded-Host: untrusted.invalid";
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join("LaunchServer.toml");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let defaults = init(dir, addr);
    let config = defaults.replace(
        "[network]",
        "[network]\npublic_url = 'https://play.example.org:8443'",
    );
    fs::write(&path, &config).unwrap();
    drop(listener);

    let mut server = Server::start(dir, &[]);
    server.until("HTTP startup", |_| health(addr).is_some());
    let expected = expected_startup(
        addr,
        "HTTPS     https://play.example.org:8443\nWSS       wss://play.example.org:8443/ws",
    );
    assert_eq!(server.logs().trim_end(), expected);
    let initial = health_with_headers(addr, FORGED).unwrap();
    assert_eq!(initial["public_url"], "https://play.example.org:8443");
    assert_eq!(initial["websocket_url"], "wss://play.example.org:8443/ws");

    let changed = config.replace("play.example.org:8443", "next.example.org:9443");
    fs::write(&path, &changed).unwrap();
    server.send("reload\nstatus");
    let endpoints = format!(
        "Listen    {addr}\nHTTPS     https://next.example.org:9443\nWSS       wss://next.example.org:9443/ws"
    );
    server.until("reloaded endpoints in status", |s| {
        s.logs().contains(&endpoints)
    });
    let current = health(addr).unwrap();
    assert_eq!(current["public_url"], "https://next.example.org:9443");
    assert_eq!(current["websocket_url"], "wss://next.example.org:9443/ws");

    fs::write(&path, changed.replace("127.0.0.1", "127.0.0.2")).unwrap();
    server.send("reload");
    server.until("bind change rejection", |s| {
        s.logs()
            .contains("network.host or network.port requires a restart")
    });
    assert_eq!(health(addr).unwrap()["public_url"], current["public_url"]);

    fs::write(&path, changed.replace("https://", "ftp://")).unwrap();
    server.send("reload");
    server.until("invalid public URL rejection", |s| {
        s.logs().contains("network.public_url must be")
    });
    let retained = health_with_headers(addr, FORGED).unwrap();
    assert_eq!(retained["public_url"], current["public_url"]);
    assert_eq!(retained["websocket_url"], current["websocket_url"]);

    fs::write(&path, defaults).unwrap();
    server.send("reload");
    server.until("cleared public URL", |_| {
        health_with_headers(addr, FORGED).is_some_and(|json| {
            json.get("public_url").is_none() && json.get("websocket_url").is_none()
        })
    });
    server.send("stop");
    server.expect_exit(true);
}

const SURVIVAL_PROFILE: &str = r#"[profile]
name = "Survival"
description = "Классическое выживание"
version = "1.21.1"
loader = "fabric"

[server]
address = "play.example.com"
port = 25565

[java]
version = 21
min_ram = 1024
max_ram = 4096
"#;
const ABC_HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn survival_files(dir: &Path) -> (PathBuf, PathBuf) {
    let profile = dir.join("profiles/Survival.toml");
    let file = dir.join("updates/Survival/mods/example.jar");
    fs::write(&profile, SURVIVAL_PROFILE).unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"abc").unwrap();
    (profile, file)
}

fn assert_private_catalog(addr: SocketAddr) {
    let host = format!("Host: {addr}");
    assert_eq!(health(addr).unwrap()["project"], "Abstraction");
    get(addr, "/app/", &host, 200).unwrap();
    for path in [
        "/api/v1/auth/me",
        "/api/v1/profiles",
        "/api/v1/profiles/Survival",
        "/api/v1/profiles/Survival/manifest",
        &format!("/api/v1/files/{ABC_HASH}"),
    ] {
        get(addr, path, &host, 401).unwrap();
    }

    let timeout = Duration::from_secs(2);
    let stream = TcpStream::connect_timeout(&addr, timeout).unwrap();
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    match tungstenite::client(format!("ws://{addr}/ws"), stream) {
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
            assert_eq!(response.status().as_u16(), 401);
        }
        Err(error) => panic!("WebSocket handshake failed: {error}"),
        Ok(_) => panic!("WebSocket accepted an anonymous connection"),
    }
}

#[test]
fn private_by_default_and_failed_auth_reload_keeps_catalog_protected() {
    for with_auth in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("LaunchServer.toml");
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let defaults = init(dir, addr);
        survival_files(dir);
        let database = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = database.local_addr().unwrap().port();
        let configured = format!(
            r#"{defaults}
[auth]
host = "127.0.0.1"
port = {port}
database = "accounts"
user = "reader"
password = "test_only_secret"
table = "players"
login_column = "username"
password_column = "pass_hash"
hash = "bcrypt"
"#
        );
        if with_auth {
            fs::write(&path, &configured).unwrap();
        }
        drop(listener);
        let mut server = Server::start(dir, &[]);
        server.until("HTTP startup", |_| health(addr).is_some());
        assert_private_catalog(addr);

        let mut rejected = vec![configured.replace("bcrypt", "invalid")];
        if with_auth {
            rejected.push(defaults.replace("[network]", "[network]\nallow_anonymous = true"));
            rejected.push(defaults);
        }
        for (i, config) in rejected.into_iter().enumerate() {
            fs::write(&path, config.replace("Abstraction", "Rejected")).unwrap();
            server.send("reload");
            server.until("reload result", |s| s.logs().matches("Reload ").count() > i);
            let logs = server.logs();
            assert_eq!(logs.matches("Reload failed").count(), i + 1, "{logs}");
            assert!(!logs.contains("test_only_secret"));
            assert_private_catalog(addr);
        }
        server.send("stop");
        server.expect_exit(true);
    }
}

#[test]
fn profile_sync_publishes_consistent_file_snapshots() {
    const PROFILE: &str = "/api/v1/profiles/Survival";
    const MANIFEST: &str = "/api/v1/profiles/Survival/manifest";

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let defaults = init(dir, addr);
    let config = defaults.replace("[network]", "[network]\nallow_anonymous = true");
    fs::write(dir.join("LaunchServer.toml"), config).unwrap();
    let (profile, file) = survival_files(dir);
    drop(listener);
    let mut server = Server::start(dir, &[]);
    server.until("HTTP startup", |_| health(addr).is_some());

    let request = |path: &str, status| get(addr, path, &format!("Host: {addr}"), status).unwrap();
    let json = |path: &str| serde_json::from_slice::<Value>(&request(path, 200).1).unwrap();
    let initial = json(PROFILE);
    assert_eq!(initial["id"], "Survival");
    assert_eq!(initial["profile"]["loader"], "fabric");
    assert_eq!(initial["server"]["port"], 25565);
    assert_eq!(initial["java"]["version"], 21);
    assert_eq!(
        json("/api/v1/profiles")["profiles"],
        serde_json::json!([initial])
    );
    request("/api/v1/profiles/Missing", 404);
    request("/api/v1/profiles/Missing/manifest", 404);

    let manifest = json(MANIFEST);
    let url = format!("/api/v1/files/{ABC_HASH}");
    assert_eq!(manifest["id"], "Survival");
    assert_eq!(manifest["files"].as_array().unwrap().len(), 1);
    let entry = &manifest["files"][0];
    assert_eq!(entry["path"], "mods/example.jar");
    assert_eq!(entry["size"], 3);
    assert_eq!(entry["sha256"], ABC_HASH);
    assert_eq!(entry["url"], url);
    let (headers, body) = request(&url, 200);
    assert!(
        headers
            .lines()
            .any(|h| h.eq_ignore_ascii_case("content-length: 3"))
    );
    assert_eq!(body, b"abc");

    let updated = b"\x00\xff\x01\x02";
    fs::write(&file, updated).unwrap();
    assert_eq!(request(&url, 200).1, b"abc");
    fs::write(&profile, "[profile").unwrap();
    server.send("syncAll");
    server.until("rejected sync", |s| s.logs().contains("Sync failed"));
    assert_eq!(json(PROFILE), initial);
    assert_eq!(json(MANIFEST), manifest);
    assert_eq!(request(&url, 200).1, b"abc");

    fs::write(&profile, SURVIVAL_PROFILE.replace("25565", "25566")).unwrap();
    server.send("syncProfiles");
    server.until("new profile", |_| json(PROFILE)["server"]["port"] == 25566);
    assert_eq!(json(MANIFEST), manifest);
    server.send("syncUpdates");
    server.until("new manifest", |_| {
        json(MANIFEST)["files"][0]["sha256"] != ABC_HASH
    });
    let next = json(MANIFEST);
    let next_url = next["files"][0]["url"].as_str().unwrap();
    assert_eq!(request(next_url, 200).1, updated);
    request(&url, 404);

    let mirrored = defaults.replace(
        "[network]",
        "[network]\nallow_anonymous = true\nmirror_url = 'https://mirror.example.org'",
    );
    fs::write(dir.join("LaunchServer.toml"), mirrored).unwrap();
    server.send("reload");
    server.until("mirror reload", |s| s.logs().contains("Reload complete"));
    assert_eq!(
        json(MANIFEST)["files"][0]["url"],
        format!("https://mirror.example.org{next_url}")
    );
    server.send("stop");
    server.expect_exit(true);
}

#[test]
fn applyworkspace_publishes_neoforge_urls_and_keeps_private_files_local() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tungstenite::Message;

    const PROFILE: &str = r#"[profile]
name = "NovaAera"
version = "1.21.1"
loader = "neoforge"
loader_version = "21.1.268"

[server]
address = "localhost"
port = 25565

[java]
version = 21
min_ram = 1024
max_ram = 4096
"#;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let config = init(dir, addr).replace("[network]", "[network]\nallow_anonymous = true");
    fs::write(dir.join("LaunchServer.toml"), config).unwrap();
    drop(listener);
    let mut server = Server::start(dir, &[]);
    server.until("HTTP startup", |_| health(addr).is_some());

    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let (mut client, _) = tungstenite::client(format!("ws://{addr}/ws"), stream).unwrap();
    let mut profiles = || {
        client
            .send(Message::text(r#"{"type":"profiles"}"#))
            .unwrap();
        let response: Value =
            serde_json::from_str(client.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(response["type"], "profiles");
        response["data"]["profiles"].clone()
    };
    assert_eq!(profiles(), json!([]));

    let profile = dir.join("profiles/NovaAera.toml");
    fs::write(&profile, PROFILE).unwrap();
    let pack = dir.join("updates/NovaAera");
    let cache = pack.join(".minecraft");
    let source = cache.join("manifest.json");
    let downloads = [
        ("versions/1.21.1/1.21.1.jar", "https://piston-data.mojang.com/v1/objects/fixture/client.jar"),
        ("versions/1.21.1/1.21.1.json", "https://piston-meta.mojang.com/v1/packages/fixture/1.21.1.json"),
        ("libraries/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-installer.jar",
         "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-installer.jar"),
    ].map(|(path, url)| {
        let file = cache.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, path).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(path.as_bytes()));
        json!({"path": path, "url": url, "size": path.len(), "sha256": sha256})
    });
    let game = json!({"minecraft": "1.21.1", "neoforge": "21.1.268", "files": downloads});
    fs::write(&source, game.to_string()).unwrap();
    fs::write(pack.join("options.txt"), b"local").unwrap();
    server.send("applyworkspace");
    server.until("workspace published", |s| {
        s.logs().contains("Sync complete")
    });
    let published = profiles();
    assert_eq!(published[0]["id"], "NovaAera");
    assert_eq!(published[0]["profile"]["loader_version"], "21.1.268");

    let request = |path: &str, status| get(addr, path, &format!("Host: {addr}"), status).unwrap();
    let manifest = || {
        let (_, bytes) = request("/api/v1/profiles/NovaAera/manifest", 200);
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let initial = manifest();
    let files = initial["files"].as_array().unwrap();
    assert_eq!(files.len(), downloads.len() + 1);
    for row in &downloads {
        assert!(files.contains(row));
        request(
            &format!("/api/v1/files/{}", row["sha256"].as_str().unwrap()),
            404,
        );
    }
    let local = files
        .iter()
        .find(|row| row["path"] == "options.txt")
        .unwrap();
    let local_url = local["url"].as_str().unwrap();
    assert_eq!(request(local_url, 200).1, b"local");

    let mut forged = game.clone();
    forged["files"][0]["url"] = json!("https://piston-data.mojang.com.invalid/client.jar");
    let mut duplicate = game;
    duplicate["files"]
        .as_array_mut()
        .unwrap()
        .push(downloads[0].clone());
    fs::write(profile, PROFILE.replace("25565", "25566")).unwrap();
    fs::write(pack.join("options.txt"), b"changed").unwrap();
    for (i, invalid) in [forged, duplicate].iter().enumerate() {
        fs::write(&source, invalid.to_string()).unwrap();
        server.send("applyworkspace");
        server.until("invalid workspace rejected", |s| {
            s.logs().matches("Sync failed").count() > i
        });
        assert_eq!(profiles(), published);
        assert_eq!(manifest(), initial);
        assert_eq!(request(local_url, 200).1, b"local");
    }
    client.close(None).unwrap();
    server.send("stop");
    server.expect_exit(true);
}

#[test]
fn websocket_serves_live_status_and_closes_on_stop() {
    use tungstenite::{Message, client::IntoClientRequest, protocol::frame::coding::CloseCode};

    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let config = init(temp.path(), addr).replace(
        "[network]",
        "[network]\nallow_anonymous = true\npublic_url = 'https://play.example.org:443'",
    );
    let path = temp.path().join("LaunchServer.toml");
    fs::write(&path, &config).unwrap();
    drop(listener);
    let mut server = Server::start(temp.path(), &[]);
    server.until("HTTP startup", |_| health(addr).is_some());

    let connect = |origin: Option<&str>| {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
        if let Some(origin) = origin {
            req.headers_mut().insert("Origin", origin.parse().unwrap());
        }
        tungstenite::client(req, stream).map_err(|error| match error {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response)) => {
                response.status().as_u16()
            }
            other => panic!("WebSocket handshake failed: {other}"),
        })
    };
    for origin in [
        "https://foreign.example.org",
        "http://play.example.org",
        "https://play.example.org:444",
    ] {
        assert_eq!(connect(Some(origin)).unwrap_err(), 403);
    }
    let (mut native, _) = connect(None).unwrap();
    native.send(Message::Binary(vec![1].into())).unwrap();
    assert!(
        matches!(native.read().unwrap(), Message::Close(Some(frame)) if frame.code == CloseCode::Unsupported)
    );
    let (mut client, _) = connect(Some("https://play.example.org")).unwrap();
    client.send(Message::Ping(vec![1, 2].into())).unwrap();
    assert_eq!(client.read().unwrap(), Message::Pong(vec![1, 2].into()));
    let mut request = |text: &str| {
        client.send(Message::text(text)).unwrap();
        serde_json::from_str::<Value>(client.read().unwrap().to_text().unwrap()).unwrap()
    };
    assert_eq!(request("not json")["code"], "invalid_request");
    assert_eq!(request(r#"{"type":"ping"}"#)["type"], "pong");
    fs::write(path, config.replace("Abstraction", "Tech")).unwrap();
    server.send("reload");
    server.until("reload", |s| s.logs().contains("Reload complete"));
    let status = request(r#"{"type":"status"}"#);
    assert_eq!(status["type"], "status");
    assert_eq!(status["data"]["project"], "Tech");
    assert_eq!(
        status["data"]["websocket_url"],
        "wss://play.example.org:443/ws"
    );
    server.send("stop");
    assert!(
        matches!(client.read().unwrap(), Message::Close(Some(frame)) if frame.code == CloseCode::Away)
    );
    server.expect_exit(true);
}

#[test]
fn startup_fails_on_occupied_port_or_invalid_config() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    init(dir, listener.local_addr().unwrap());
    Server::start(dir, &[]).expect_exit(false);
    drop(listener);

    let path = dir.join("LaunchServer.toml");
    fs::write(&path, "[invalid").unwrap();
    Server::start(dir, &[]).expect_exit(false);
    assert_eq!(fs::read_to_string(path).unwrap(), "[invalid");
}
