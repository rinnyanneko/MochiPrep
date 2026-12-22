//! Integration plugins (chat platforms): the list, the official ones on offer, an upload, the owner's approval, whether each
//! is on and whom it may serve, and removal. The work is in `runtime/integrations`.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use mochi_store::IntegrationAccess;
use serde::Deserialize;
use serde_json::{json, Value};

use super::plugins::UPLOAD_LIMIT;
use crate::error::ApiError;
use crate::runtime::integrations::{IntegrationListView, IntegrationUpload, IntegrationView};
use crate::runtime::plugins::CatalogView;
use crate::AppState;

/// Its body is a package, not JSON.
pub const UPLOAD_PATH: &str = "/api/integrations/upload";

/// A JSON body. Its rejection can quote the body, which may hold a token, so every route
/// answers with a fixed text instead.
type Body<T> = Result<Json<T>, JsonRejection>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approve {
    token: String,
    confirmation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}

/// No `Debug`: the values are secrets.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Config {
    /// Whose plugin the owner was shown: a token meant for it must not reach another's.
    publisher_key: String,
    values: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Access {
    /// Whose plugin the owner was shown: a list meant for it must not let people use another's.
    publisher_key: String,
    #[serde(flatten)]
    access: IntegrationAccess,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/integrations", get(list))
        .route("/api/integrations/catalog", get(catalog))
        .route("/api/integrations/install", post(install))
        // The guard enforces the limit; axum's own default would refuse a package first.
        .route(
            UPLOAD_PATH,
            post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/api/integrations/approve", post(approve))
        .route("/api/integrations/{id}", delete(remove))
        .route("/api/integrations/{id}/enabled", put(enabled))
        .route("/api/integrations/{id}/access", put(access))
        .route("/api/integrations/{id}/config", put(config))
        .route("/api/integrations/{id}/retry", post(retry))
}

async fn list(State(state): State<AppState>) -> Result<Json<IntegrationListView>, ApiError> {
    Ok(Json(state.runtime.call(|r| r.integration_list()).await??))
}

async fn catalog(State(state): State<AppState>) -> Result<Json<CatalogView>, ApiError> {
    Ok(Json(state.runtime.integration_catalog().await?))
}

/// Downloads the plugin from the official catalog, then goes on as with an upload.
async fn install(
    State(state): State<AppState>,
    input: Body<Install>,
) -> Result<Json<IntegrationUpload>, ApiError> {
    let Json(Install { id }) =
        input.map_err(|_| ApiError::bad_request("Name the plugin to install"))?;
    Ok(Json(state.runtime.download_integration(id).await?))
}

/// The guard has already checked the content type and the size.
async fn upload(
    State(state): State<AppState>,
    bytes: Bytes,
) -> Result<Json<IntegrationUpload>, ApiError> {
    Ok(Json(state.runtime.upload_integration(bytes).await?))
}

async fn approve(
    State(state): State<AppState>,
    input: Body<Approve>,
) -> Result<Json<Value>, ApiError> {
    let Json(Approve {
        token,
        confirmation,
    }) = input.map_err(|_| ApiError::bad_request("Confirm the plugin to install"))?;
    let installed = state
        .runtime
        .approve_integration(token, confirmation)
        .await?;
    Ok(Json(json!({ "installed": installed })))
}

async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.runtime.remove_integration(id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn retry(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<IntegrationView>, ApiError> {
    let view = state
        .runtime
        .call(move |r| r.retry_integration(&id))
        .await??;
    Ok(Json(view))
}

async fn enabled(
    State(state): State<AppState>,
    Path(id): Path<String>,
    input: Body<Enabled>,
) -> Result<Json<IntegrationView>, ApiError> {
    let Json(Enabled { enabled }) =
        input.map_err(|_| ApiError::bad_request("Say whether the plugin is on or off"))?;
    let view = state
        .runtime
        .call(move |r| r.set_integration_enabled(&id, enabled))
        .await??;
    Ok(Json(view))
}

async fn access(
    State(state): State<AppState>,
    Path(id): Path<String>,
    input: Body<Access>,
) -> Result<Json<IntegrationView>, ApiError> {
    let Json(Access {
        publisher_key,
        access,
    }) = input.map_err(|_| ApiError::bad_request("List the users and chats to allow"))?;
    let view = state
        .runtime
        .call(move |r| r.set_integration_access(&id, &publisher_key, &access))
        .await??;
    Ok(Json(view))
}

async fn config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    input: Body<Config>,
) -> Result<Json<IntegrationView>, ApiError> {
    let Json(Config {
        publisher_key,
        values,
    }) = input.map_err(|_| ApiError::bad_request("Fill in the plugin's settings"))?;
    let view = state
        .runtime
        .call(move |r| r.set_integration_config(&id, &publisher_key, values))
        .await??;
    Ok(Json(view))
}
