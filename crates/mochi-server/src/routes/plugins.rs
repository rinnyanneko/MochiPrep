//! Exchange plugins: the list, an upload, the owner's approval of a third-party key, removal and
//! a retry after a crash. No Node counterpart. The work is in `runtime/plugins.rs`.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::providers::{body, call};
use crate::error::ApiError;
use crate::runtime::{PluginListView, PluginUpload};
use crate::validate::{self, PluginApproveInput, Schema};
use crate::AppState;

/// The one route whose body is a package, not JSON.
pub const UPLOAD_PATH: &str = "/api/exchange-plugins/upload";
/// The largest package an upload takes: 64 MiB. A larger body is refused before it is parsed.
pub const UPLOAD_LIMIT: usize = 64 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/exchange-plugins", get(list))
        // The guard enforces the limit; axum's own default (2 MB) would refuse a package first.
        .route(
            UPLOAD_PATH,
            post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/api/exchange-plugins/approve", post(approve))
        .route("/api/exchange-plugins/{id}", delete(remove))
        .route("/api/exchange-plugins/{id}/retry", post(retry))
}

async fn list(State(state): State<AppState>) -> Result<Json<PluginListView>, ApiError> {
    Ok(Json(call(&state, |r| r.plugin_list()).await?))
}

/// The guard has already checked the content type and the size.
async fn upload(
    State(state): State<AppState>,
    bytes: Bytes,
) -> Result<Json<PluginUpload>, ApiError> {
    Ok(Json(state.runtime.upload_plugin(bytes).await?))
}

async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    let input: PluginApproveInput =
        match validate::parse_input(Schema::PluginApprove, body.as_ref()) {
            Ok(input) => input,
            Err(error) => return call(&state, move |_| Err(error)).await,
        };
    let installed = state
        .runtime
        .approve_plugin(input.token, input.confirmation)
        .await?;
    Ok(Json(json!({ "installed": installed })))
}

async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.runtime.remove_plugin(id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn retry(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let installed = state.runtime.retry_plugin(id).await?;
    Ok(Json(json!({ "installed": installed })))
}
