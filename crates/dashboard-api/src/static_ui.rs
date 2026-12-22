//! Embedded static asset handler serving the compiled React/Vite dashboard.

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

include!(concat!(env!("OUT_DIR"), "/embedded_ui.rs"));

/// Returns `true` when `web/dist` assets were embedded at compile time.
#[must_use]
pub const fn has_embedded_ui() -> bool {
    !EMBEDDED_UI.is_empty()
}

/// Serves an embedded static asset or falls back to `/index.html` for SPA routes.
///
/// Requests under `/api/` that do not match a registered API route return JSON `404`.
pub async fn fallback_handler(uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "not_found",
                "message": format!("API endpoint '{path}' not found"),
            })),
        )
            .into_response();
    }

    if let Some((_, mime, bytes)) = EMBEDDED_UI.iter().find(|(p, _, _)| *p == path) {
        return build_asset_response(mime, bytes, path.starts_with("/assets/"));
    }

    if let Some((_, mime, bytes)) = EMBEDDED_UI.iter().find(|(p, _, _)| *p == "/index.html") {
        return build_asset_response(mime, bytes, false);
    }

    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "dashboard_not_built",
            "message": "Dashboard assets are not embedded; run `npm run build` in web/ before compiling fleet.",
        })),
    )
        .into_response()
}

fn build_asset_response(mime: &'static str, bytes: &'static [u8], immutable: bool) -> Response {
    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    resp
}
