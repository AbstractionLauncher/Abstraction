use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Weak};

use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use serde::Serialize;
use tokio::{io::AsyncReadExt, sync::OnceCell, task::spawn_blocking};

use super::Status;
use crate::{catalog::Catalog, minecraft::Download};

#[derive(Default)]
pub(super) struct ManifestCache {
    catalog: Weak<Catalog>,
    base: String,
    entries: HashMap<String, Arc<OnceCell<Bytes>>>,
}

impl ManifestCache {
    fn cell(&mut self, catalog: &Arc<Catalog>, base: &str, id: &str) -> Arc<OnceCell<Bytes>> {
        let current = Arc::downgrade(catalog);
        if !self.catalog.ptr_eq(&current) || self.base != base {
            self.entries.clear();
            self.catalog = current;
            base.clone_into(&mut self.base);
        }
        self.entries.entry(id.to_owned()).or_default().clone()
    }
}

#[derive(Serialize)]
struct Manifest<'a> {
    id: &'a str,
    files: Vec<&'a Download>,
}

fn render(catalog: &Catalog, id: &str, base: &str) -> serde_json::Result<Bytes> {
    let local: Vec<_> = catalog.manifests[id]
        .iter()
        .map(|entry| Download {
            path: entry.path.clone(),
            size: entry.blob.size,
            sha256: entry.blob.sha256.clone(),
            url: format!("{base}/api/v1/files/{}", entry.blob.sha256),
        })
        .collect();
    let mut files: Vec<_> = local.iter().collect();
    if let Some(game) = catalog.games.get(id) {
        files.extend(&game.files);
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    }
    serde_json::to_vec(&Manifest { id, files }).map(Bytes::from)
}

fn internal_error(error: impl std::fmt::Display) -> StatusCode {
    tracing::error!(%error, "Cannot serve update");
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(super) async fn manifest(
    State(state): State<Status>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    let catalog = state.catalog.borrow().clone();
    if !catalog.manifests.contains_key(&id) {
        return Err(StatusCode::NOT_FOUND);
    }
    let base = {
        let network = &state.config.borrow().network;
        network
            .mirror_url
            .as_ref()
            .or(network.public_url.as_ref())
            .cloned()
            .unwrap_or_default()
    };
    let cell = state.manifests.lock().await.cell(&catalog, &base, &id);
    let bytes = cell
        .get_or_try_init(|| async move {
            spawn_blocking(move || render(&catalog, &id, &base))
                .await
                .map_err(internal_error)?
                .map_err(internal_error)
        })
        .await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes.clone(),
    )
        .into_response())
}

pub(super) async fn file(
    State(state): State<Status>,
    Path(sha256): Path<String>,
) -> Result<Response, StatusCode> {
    let blob = state
        .catalog
        .borrow()
        .blobs
        .get(&sha256)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)?;
    let permit = state
        .downloads
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let snapshot = blob.clone();
    let source = spawn_blocking(move || snapshot.open())
        .await
        .map_err(internal_error)?
        .map_err(internal_error)?;
    attachment(source, blob.size, permit, blob)
}

pub(super) async fn launcher(
    State(state): State<Status>,
    Path(name): Path<String>,
) -> Result<Response, StatusCode> {
    let permit = state
        .downloads
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let release = state.launcher.borrow().clone();
    let (source, size) = spawn_blocking(move || {
        let source = release.download(&name)?;
        let size = source.metadata().ok()?.len();
        Some((source, size))
    })
    .await
    .map_err(internal_error)?
    .ok_or(StatusCode::NOT_FOUND)?;
    attachment(source, size, permit, ())
}

fn attachment(
    source: std::fs::File,
    size: u64,
    permit: tokio::sync::OwnedSemaphorePermit,
    keep_alive: impl Send + 'static,
) -> Result<Response, StatusCode> {
    let file = tokio::fs::File::from_std(source).take(size);
    let chunks = stream::try_unfold(
        (file, keep_alive, permit),
        |(mut file, keep_alive, permit)| async move {
            if file.limit() == 0 {
                return Ok(None);
            }
            let mut bytes = vec![0; file.limit().min(64 * 1024) as usize];
            let count = file.read(&mut bytes).await?;
            if count == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            bytes.truncate(count);
            Ok(Some((bytes, (file, keep_alive, permit))))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, size)
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(chunks))
        .map_err(internal_error)
}
