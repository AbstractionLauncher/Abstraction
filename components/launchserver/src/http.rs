use std::{sync::Arc, time::Instant};

use abstraction_config::{ClientProfile, Config};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::{Mutex, Semaphore, watch};

use crate::{builder::Release, catalog::Catalog};

mod auth;
mod ui;
mod updates;
mod ws;

#[derive(Clone)]
pub struct Status {
    pub config: watch::Sender<Config>,
    pub catalog: watch::Sender<Arc<Catalog>>,
    pub launcher: watch::Sender<Arc<Release>>,
    started: Instant,
    connections: Arc<Semaphore>,
    sessions: Arc<auth::Sessions>,
    downloads: Arc<Semaphore>,
    manifests: Arc<Mutex<updates::ManifestCache>>,
    pub shutdown: watch::Sender<bool>,
}

impl Status {
    pub fn new(config: Config, catalog: Catalog, launcher: Release) -> Self {
        Self {
            launcher: watch::Sender::new(Arc::new(launcher)),
            config: watch::Sender::new(config),
            catalog: watch::Sender::new(Arc::new(catalog)),
            started: Instant::now(),
            sessions: Arc::default(),
            connections: Arc::new(Semaphore::new(256)),
            downloads: Arc::new(Semaphore::new(32)),
            manifests: Arc::default(),
            shutdown: watch::Sender::new(false),
        }
    }

    pub fn replace_config(&self, next: Config) {
        self.config.send_modify(move |current| {
            if current.auth != next.auth {
                self.sessions.invalidate();
            }
            *current = next;
        });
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

async fn runtime_api() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        include_str!("../../launcher/runtime.js"),
    )
}

#[derive(Serialize)]
struct Profile<'a> {
    id: &'a str,
    #[serde(flatten)]
    details: &'a ClientProfile,
}

#[derive(Serialize)]
struct Profiles<'a> {
    profiles: Vec<Profile<'a>>,
}

fn profile_list(catalog: &Catalog) -> Profiles<'_> {
    Profiles {
        profiles: catalog
            .profiles
            .iter()
            .map(|(id, details)| Profile { id, details })
            .collect(),
    }
}

async fn profiles(State(state): State<Status>) -> Response {
    let catalog = state.catalog.borrow().clone();
    Json(profile_list(&catalog)).into_response()
}

async fn profile(
    State(state): State<Status>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    let catalog = state.catalog.borrow().clone();
    let details = catalog.profiles.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(Profile { id: &id, details }).into_response())
}

pub fn router(status: Status) -> Router {
    let protected = Router::new()
        .route("/api/v1/auth/me", get(auth::me))
        .route("/ws", get(ws::upgrade))
        .route("/api/v1/profiles", get(profiles))
        .route("/api/v1/profiles/{id}", get(profile))
        .route("/api/v1/profiles/{id}/manifest", get(updates::manifest))
        .route("/api/v1/files/{sha256}", get(updates::file))
        .route_layer(middleware::from_fn_with_state(
            status.clone(),
            auth::protect,
        ));
    Router::new()
        .merge(protected)
        .route("/health", get(health))
        .route("/api/v1/runtime.js", get(runtime_api))
        .route(
            "/api/v1/auth/login",
            post(auth::login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/app/", get(ui::index))
        .route("/app/{*file}", get(ui::asset))
        .route("/downloads/{file}", get(updates::launcher))
        .with_state(status)
}
