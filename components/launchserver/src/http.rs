use std::{sync::Arc, time::Instant};

use abstraction_config::Config;
use axum::{Json, Router, extract::State, routing::get};
use serde::Serialize;
use tokio::sync::{Semaphore, watch};

mod ws;

#[derive(Clone)]
pub struct Status {
    pub config: watch::Sender<Config>,
    started: Instant,
    connections: Arc<Semaphore>,
    pub shutdown: watch::Sender<bool>,
}

impl Status {
    pub fn new(config: Config) -> Self {
        Self {
            config: watch::Sender::new(config),
            started: Instant::now(),
            connections: Arc::new(Semaphore::new(256)),
            shutdown: watch::Sender::new(false),
        }
    }

    fn health(&self) -> Health {
        let config = self.config.borrow();
        let network = &config.network;
        Health {
            status: "ok",
            version: crate::VERSION,
            project: config.project.name.clone(),
            uptime_seconds: self.uptime(),
            public_url: network.public_url.clone(),
            websocket_url: network.public_url.as_ref().map(|_| network.endpoints().ws),
        }
    }

    pub fn uptime(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    project: String,
    uptime_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    websocket_url: Option<String>,
}

async fn health(State(state): State<Status>) -> Json<Health> {
    Json(state.health())
}

pub fn router(status: Status) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws::upgrade))
        .with_state(status)
}
