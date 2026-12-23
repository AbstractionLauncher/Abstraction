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
        tickets.insert(digest(&token), (expires, login.to_owned()));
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

fn ticket(headers: &HeaderMap) -> Option<Ticket> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if values.next().is_some()
        || !scheme.eq_ignore_ascii_case("bearer")
        || token.len() != 64
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(digest(token))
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
    let lifetime = u64::from(config.session_minutes) * 60;
    let token = state
        .sessions
        .issue(Instant::now() + Duration::from_secs(lifetime), &verified)?;
    state
        .sessions
        .attempts
        .lock()
        .unwrap()
        .accounts
        .remove(&verified.to_lowercase());
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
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

pub(super) async fn logout(State(state): State<Status>, headers: HeaderMap) -> StatusCode {
    if let Some(key) = ticket(&headers) {
        state.sessions.tickets.lock().unwrap().remove(&key);
    }
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(!sessions.valid(&digest(&expired)));
        sessions.invalidate();
        assert!(!sessions.valid(&digest(&token)));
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
