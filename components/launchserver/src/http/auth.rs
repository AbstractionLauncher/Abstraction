use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rand::{TryRngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::Status;
use crate::accounts;

type Ticket = [u8; 32];
const UI_COOKIE: &str = "__Secure-abstraction-ui";

#[derive(Default)]
struct Attempts {
    addresses: HashMap<IpAddr, (Instant, u8)>,
    accounts: HashMap<String, (Instant, u8)>,
}

fn accept<K: std::hash::Hash + Eq>(
    map: &mut HashMap<K, (Instant, u8)>,
    key: K,
    now: Instant,
    limit: u8,
) -> bool {
    map.retain(|_, (end, _)| *end > now);
    if map.len() >= 8192 && !map.contains_key(&key) {
        return false;
    }
    let (_, count) = map.entry(key).or_insert((now + Duration::from_secs(60), 0));
    if *count >= limit {
        return false;
    }
    *count += 1;
    true
}

impl Attempts {
    fn allow(&mut self, address: IpAddr, login: &str, now: Instant) -> bool {
        accept(&mut self.addresses, address, now, 12)
            && accept(&mut self.accounts, login.to_lowercase(), now, 6)
    }
}

pub(super) struct Sessions {
    tickets: Mutex<HashMap<Ticket, (Instant, String)>>,
    attempts: Mutex<Attempts>,
    workers: Arc<Semaphore>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            tickets: Mutex::default(),
            attempts: Mutex::default(),
            workers: Arc::new(Semaphore::new(2)),
        }
    }
}

impl Sessions {
    fn issue(&self, expires: Instant, login: &str) -> Result<String, StatusCode> {
        let mut bytes = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let token = format!("{:x}", Sha256::digest(bytes));
        let mut tickets = self.tickets.lock().unwrap();
        let now = Instant::now();
        tickets.retain(|_, (expiry, _)| *expiry > now);
        if tickets.len() >= 8192 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        tickets.insert(digest(&ui_token(&token)), (expires, login.to_owned()));
        Ok(token)
    }

    fn valid(&self, ticket: &Ticket) -> bool {
        self.tickets
            .lock()
            .unwrap()
            .get(ticket)
            .is_some_and(|(expires, _)| *expires > Instant::now())
    }

    pub(super) fn invalidate(&self) {
        self.tickets.lock().unwrap().clear();
    }
}

fn digest(token: &str) -> Ticket {
    Sha256::digest(token.as_bytes()).into()
}

fn ui_token(bearer: &str) -> String {
    format!("{:x}", Sha256::digest(bearer.as_bytes()))
}

fn ui_cookie(value: &str, lifetime: u64) -> String {
    format!(
        "{UI_COOKIE}={value}; Path=/app/private/; Max-Age={lifetime}; HttpOnly; Secure; SameSite=Strict"
    )
}

fn valid_format(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ticket(headers: &HeaderMap) -> Option<Ticket> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if values.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") || !valid_format(token) {
        return None;
    }
    Some(digest(&ui_token(token)))
}

fn ui_ticket(headers: &HeaderMap) -> Option<Ticket> {
    let mut token = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().ok()?.split(';') {
            let (name, value) = pair.trim().split_once('=')?;
            if name.trim() == UI_COOKIE {
                if token.is_some() || !valid_format(value) {
                    return None;
                }
                token = Some(value);
            }
        }
    }
    token.map(digest)
}

pub(super) fn ui_access(state: &Status, headers: &HeaderMap) -> bool {
    state.config.borrow().auth.is_some()
        && headers
            .get_all("sec-fetch-site")
            .iter()
            .all(|site| site == "same-origin")
        && ui_ticket(headers).is_some_and(|key| state.sessions.valid(&key))
}

#[derive(Clone, Copy)]
pub(super) struct Access(Option<Ticket>);

impl Access {
    pub(super) fn valid(self, state: &Status) -> bool {
        let config = state.config.borrow();
        if config.auth.is_none() {
            return config.network.allow_anonymous;
        }
        self.0.is_some_and(|key| state.sessions.valid(&key))
    }
}

pub(super) async fn protect(
    State(state): State<Status>,
    mut request: Request,
    next: Next,
) -> Response {
    let access = Access(ticket(request.headers()));
    if !access.valid(&state) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    request.extensions_mut().insert(access);
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credentials {
    login: String,
    password: String,
}

fn address(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    if peer.is_loopback()
        && let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|s| s.rsplit(',').next())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return ip.to_canonical();
    }
    peer.to_canonical()
}

pub(super) async fn login(
    State(state): State<Status>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Result<Response, StatusCode> {
    let config = state
        .config
        .borrow()
        .auth
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let login = input.login.trim().to_owned();
    if !(1..=128).contains(&login.len())
        || login.contains(char::is_control)
        || !(1..=72).contains(&input.password.len())
        || input.password.contains('\0')
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let ip = address(peer.ip(), &headers);
    if !state
        .sessions
        .attempts
        .lock()
        .unwrap()
        .allow(ip, &login, Instant::now())
    {
        return Ok((StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "60")]).into_response());
    }
    let permit = state
        .sessions
        .workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let auth = config.clone();
    let verified = tokio::spawn(async move {
        let _slot = permit;
        accounts::verify(&auth, &login, input.password).await
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| {
        tracing::warn!("Account verification unavailable");
        StatusCode::SERVICE_UNAVAILABLE
    })?
    .ok_or(StatusCode::UNAUTHORIZED)?;
    let current = state.config.borrow();
    if current.auth.as_ref() != Some(&config) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    start_session(&state, &verified, u64::from(config.session_minutes) * 60)
}

fn start_session(state: &Status, verified: &str, lifetime: u64) -> Result<Response, StatusCode> {
    let token = state
        .sessions
        .issue(Instant::now() + Duration::from_secs(lifetime), verified)?;
    state
        .sessions
        .attempts
        .lock()
        .unwrap()
        .accounts
        .remove(&verified.to_lowercase());
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        [(header::SET_COOKIE, ui_cookie(&ui_token(&token), lifetime))],
        Json(json!({
            "login":verified, "token":token, "expires_in":lifetime
        })),
    )
        .into_response())
}

pub(super) async fn me(
    State(state): State<Status>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let key = ticket(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let tickets = state.sessions.tickets.lock().unwrap();
    let (_, login) = tickets
        .get(&key)
        .filter(|(expires, _)| *expires > Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Json(json!({"login": login})))
}

pub(super) async fn logout(State(state): State<Status>, headers: HeaderMap) -> Response {
    if let Some(key) = ticket(&headers) {
        state.sessions.tickets.lock().unwrap().remove(&key);
    }
    (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
        [(header::SET_COOKIE, ui_cookie("", 0))],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{builder::Release, catalog::Catalog};
    use abstraction_config::{Auth, Config};
    use axum::{ServiceExt, body::Body, http::request::Builder};

    fn configured_server() -> anyhow::Result<Status> {
        let dir = tempfile::tempdir()?;
        crate::workspace::init(dir.path())?;
        let config = Config {
            auth: Some(Auth {
                host: "localhost".into(),
                port: 5432,
                database: "accounts".into(),
                user: "reader".into(),
                password: "unused".into(),
                schema: "public".into(),
                table: "players".into(),
                login_column: "username".into(),
                password_column: "password".into(),
                hash: "bcrypt".into(),
                session_minutes: 5,
            }),
            ..Config::default()
        };
        Ok(Status::new(
            config,
            Catalog::default(),
            Release::load(dir.path())?,
        ))
    }

    async fn send(
        mut app: impl ServiceExt<Request, Response = Response, Error = std::convert::Infallible>,
        request: Builder,
    ) -> Response {
        app.call(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn private_cookie_is_scoped_and_revoked_on_logout() -> anyhow::Result<()> {
        let state = configured_server()?;
        let app = crate::http::router(state.clone());
        let fetch = |request| send(app.clone(), request);
        let login = start_session(&state, "Alice", 300).unwrap();
        let cookie = login.headers()[header::SET_COOKIE].to_str()?.to_owned();
        let body = axum::body::to_bytes(login.into_body(), 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        let bearer = json["token"].as_str().unwrap();
        assert_eq!(json["login"], "Alice");
        assert_eq!(json["expires_in"], 300);
        assert!(!cookie.contains(bearer));
        let (cookie, flags) = cookie.split_once(';').unwrap();
        assert_eq!(
            flags,
            " Path=/app/private/; Max-Age=300; HttpOnly; Secure; SameSite=Strict"
        );
        let value = cookie.strip_prefix(&format!("{UI_COOKIE}=")).unwrap();
        let authorization = format!("Bearer {bearer}");
        let path = "/app/private/library.js";
        let private = || Request::get(path).header(header::COOKIE, cookie);
        let me = "/api/v1/auth/me";
        let api = || Request::get(me).header(header::AUTHORIZATION, &authorization);
        assert_eq!(fetch(api()).await.status(), StatusCode::OK);
        for ext in ["js", "html", "css"] {
            let path = format!("/app/private/library.{ext}");
            let request =
                Request::get(&path).header(header::COOKIE, format!("theme=dark; {cookie}"));
            let response = fetch(request.header("sec-fetch-site", "same-origin")).await;
            assert_eq!(response.status(), StatusCode::OK);
            let headers = response.headers();
            assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
            assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
            assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
            assert_eq!(
                fetch(Request::get(path)).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        for request in [
            Request::get(path).header(header::AUTHORIZATION, &authorization),
            Request::get(path).header(header::COOKIE, format!("{UI_COOKIE}={bearer}")),
            Request::get(path).header(header::COOKIE, format!("{cookie}; {cookie}")),
            private().header(header::COOKIE, cookie),
            private().header("sec-fetch-site", "same-site"),
            Request::get("/app/PrIvAtE/library.js"),
            Request::get("/app/%70rivate/library.js"),
            Request::get("/app/private%2flibrary.js"),
            Request::get(me).header(header::COOKIE, cookie),
            Request::get(me).header(header::AUTHORIZATION, format!("Bearer {value}")),
        ] {
            assert_eq!(fetch(request).await.status(), StatusCode::UNAUTHORIZED);
        }
        for path in [
            "/downloads/private/library.js",
            "/downloads/runtime%2fprivate%2flibrary.js",
        ] {
            assert_eq!(
                fetch(Request::get(path)).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        let logout =
            Request::post("/api/v1/auth/logout").header(header::AUTHORIZATION, &authorization);
        let response = fetch(logout).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(response.headers()[header::SET_COOKIE], ui_cookie("", 0));
        assert_eq!(fetch(api()).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(fetch(private()).await.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    }

    #[tokio::test]
    async fn private_cookie_expires_and_is_invalidated_on_reload() -> anyhow::Result<()> {
        let state = configured_server()?;
        let app = crate::http::router(state.clone());
        let fetch = |request| send(app.clone(), request);
        let private = || Request::get("/app/private/library.js");
        let session = |seconds| {
            let expires = Instant::now() + Duration::from_secs(seconds);
            let token = state.sessions.issue(expires, "Alice").unwrap();
            private().header(header::COOKIE, format!("{UI_COOKIE}={}", ui_token(&token)))
        };
        assert_eq!(fetch(session(0)).await.status(), StatusCode::UNAUTHORIZED);
        let before_reload = session(300);
        let mut config = state.config.borrow().clone();
        config.auth.as_mut().unwrap().session_minutes = 1;
        state.replace_config(config.clone());
        assert_eq!(
            fetch(before_reload).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let before_anonymous = session(60);
        config.auth = None;
        config.network.allow_anonymous = true;
        state.replace_config(config);
        for request in [before_anonymous, private()] {
            let response = fetch(request).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }
        assert_eq!(fetch(Request::get("/app/")).await.status(), StatusCode::OK);
        Ok(())
    }

    #[test]
    fn rejects_expired_ambiguous_and_revoked_bearers() {
        let sessions = Sessions::default();
        let end = Instant::now() + Duration::from_secs(300);
        let token = sessions.issue(end, "Alice").unwrap();
        let mut headers = HeaderMap::new();
        assert_ne!(sessions.issue(end, "Alice").unwrap(), token);
        let value = header::HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
        headers.insert(header::AUTHORIZATION, value.clone());
        assert!(sessions.valid(&ticket(&headers).unwrap()));
        headers.append(header::AUTHORIZATION, value);
        assert!(ticket(&headers).is_none());
        let expired = sessions.issue(Instant::now(), "Alice").unwrap();
        assert!(!sessions.valid(&digest(&ui_token(&expired))));
        sessions.invalidate();
        assert!(!sessions.valid(&digest(&ui_token(&token))));
    }

    #[test]
    fn throttling_is_bounded_by_login_and_ip() {
        let mut attempts = Attempts::default();
        let ip = "127.0.0.1".parse().unwrap();
        let now = Instant::now();
        for _ in 0..6 {
            assert!(attempts.allow(ip, "Alice", now));
        }
        assert!(!attempts.allow("127.0.0.2".parse().unwrap(), "ALICE", now));
        for n in 0..6 {
            assert!(attempts.allow(ip, &format!("test{n}"), now));
        }
        assert!(!attempts.allow(ip, "other", now));
        assert!(attempts.allow(ip, "alice", now + Duration::from_secs(60)));
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "203.0.113.1, 198.51.100.10".parse().unwrap(),
        );
        assert_eq!(address(ip, &headers).to_string(), "198.51.100.10");
        let external = "192.0.2.1".parse().unwrap();
        assert_eq!(address(external, &headers), external);
    }
}
