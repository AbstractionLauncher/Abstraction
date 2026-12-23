use std::time::Duration;

use axum::{
    Extension,
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket, close_code},
    },
    http::{HeaderMap, StatusCode, header::ORIGIN},
    response::Response,
};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{Instant, timeout};

use super::{Status, profile_list};

const MAX_MESSAGE: usize = 8 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) async fn upgrade(
    State(state): State<Status>,
    Extension(access): Extension<super::auth::Access>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let mut origins = headers.get_all(ORIGIN).iter();
    if let Some(origin) = origins.next() {
        let expected = state.config.borrow().network.endpoints().http;
        if origins.next().is_some() || !same_origin(origin.to_str().unwrap_or_default(), &expected)
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let permit = state
        .connections
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut shutdown = state.shutdown.subscribe();
    Ok(upgrade
        .read_buffer_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |mut socket| async move {
            let _slot = permit;
            tokio::select! {
                _ = shutdown.wait_for(|done| *done) => {}
                _ = serve(&mut socket, &state, access) => return,
            }
            close(&mut socket, close_code::AWAY, "Server stopping").await;
        }))
}

fn same_origin(origin: &str, expected: &str) -> bool {
    let default_port = if expected.starts_with("https://") {
        ":443"
    } else {
        ":80"
    };
    origin
        .strip_suffix(default_port)
        .unwrap_or(origin)
        .eq_ignore_ascii_case(expected.strip_suffix(default_port).unwrap_or(expected))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Request {
    Ping,
    Status,
    Profiles,
}

async fn serve(socket: &mut WebSocket, state: &Status, access: super::auth::Access) {
    let mut window = Instant::now();
    let mut count = 0;
    loop {
        let message = match timeout(IDLE_TIMEOUT, socket.recv()).await {
            Ok(Some(Ok(message))) => message,
            Ok(_) => return,
            Err(_) => return close(socket, close_code::AWAY, "Idle timeout").await,
        };
        if !access.valid(state) {
            return close(socket, close_code::POLICY, "Session expired").await;
        }
        if window.elapsed() >= Duration::from_secs(1) {
            window = Instant::now();
            count = 0;
        }
        count += 1;
        if count > 32 {
            return close(socket, close_code::POLICY, "Too many messages").await;
        }
        let text = match message {
            Message::Text(text) => text,
            Message::Binary(_) => {
                return close(socket, close_code::UNSUPPORTED, "Expected JSON").await;
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => {
                let _ = timeout(Duration::from_secs(1), socket.recv()).await;
                return;
            }
        };
        let response = match serde_json::from_str::<Request>(&text) {
            Ok(Request::Ping) => json!({"type": "pong"}),
            Ok(Request::Status) => json!({"type": "status", "data": state.health()}),
            Ok(Request::Profiles) => {
                let catalog = state.catalog.borrow().clone();
                json!({"type": "profiles", "data": profile_list(&catalog)})
            }
            Err(_) => json!({"type": "error", "code": "invalid_request"}),
        };
        let reply = Message::Text(response.to_string().into());
        if !matches!(
            timeout(Duration::from_secs(3), socket.send(reply)).await,
            Ok(Ok(()))
        ) {
            return;
        }
    }
}

async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = timeout(
        Duration::from_secs(1),
        socket.send(Message::Close(Some(frame))),
    )
    .await;
}
