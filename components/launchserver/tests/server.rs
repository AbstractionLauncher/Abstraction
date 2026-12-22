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

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(dir: &Path, args: &[&str]) -> Self {
        let output = dir.join("test-output.log");
        let file = File::create(&output).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_launchserver"))
            .current_dir(dir)
            .args(args)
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
    let timeout = Duration::from_secs(1);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    write!(
        stream,
        "GET /health HTTP/1.1\r\n{headers}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let (headers, body) = response.split_once("\r\n\r\n")?;
    assert!(headers.starts_with("HTTP/1.1 200 "), "{response}");
    Some(serde_json::from_str(body).unwrap())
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

#[test]
fn websocket_serves_live_status_and_closes_on_stop() {
    use tungstenite::{Message, client::IntoClientRequest, protocol::frame::coding::CloseCode};

    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let config = init(temp.path(), addr).replace(
        "[network]",
        "[network]\npublic_url = 'https://play.example.org:443'",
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
