use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use super::{Status, auth};
use crate::runtime::Runtime;

const CSP: &str = concat!(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; ",
    "font-src 'self'; media-src 'self'; connect-src 'self'; ",
    "form-action 'none'; frame-ancestors 'none'; base-uri 'none'"
);

fn content(runtime: &Runtime, name: &str) -> Response {
    let Some((mime, data)) = runtime.asset(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CONTENT_SECURITY_POLICY, CSP),
        ],
        data,
    )
        .into_response()
}

pub(super) async fn index(State(state): State<Status>) -> Response {
    content(&state.launcher.borrow().runtime, "index.html")
}

pub(super) async fn asset(
    State(state): State<Status>,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let private = name
        .split_once('/')
        .is_some_and(|(dir, _)| dir.eq_ignore_ascii_case("private"));
    if !private {
        return content(&state.launcher.borrow().runtime, &name);
    }
    let response = if uri.path().starts_with("/app/private/") && auth::ui_access(&state, &headers) {
        content(&state.launcher.borrow().runtime, &name)
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    };
    (
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        response,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_snapshot_with_local_only_csp_and_without_settings() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        crate::workspace::init(dir.path())?;
        let root = dir.path().join("runtime");
        std::fs::create_dir(root.join("media"))?;
        std::fs::write(root.join("media/text.woff2"), b"font")?;
        let runtime = Runtime::load(&root)?;
        let response = content(&runtime, "media/text.woff2");
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::CONTENT_SECURITY_POLICY], CSP);
        for name in ["launcher.toml", "../index.html", "unknown.css", "/app.js"] {
            assert_eq!(content(&runtime, name).status(), StatusCode::NOT_FOUND);
        }
        Ok(())
    }
}
