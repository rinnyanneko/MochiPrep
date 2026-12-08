//! The owner's grace period for failed exchange syncs (see `runtime::exchange_sync`).

use axum::extract::{rejection::JsonRejection, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::{ApiError, AppState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Update {
    grace_seconds: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preference {
    grace_seconds: u32,
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/api/settings/exchange-sync", get(read).put(update))
}

async fn read(State(state): State<AppState>) -> Result<Json<Preference>, ApiError> {
    let grace_seconds = state.runtime.call(|runtime| runtime.sync_grace()).await?;
    Ok(Json(Preference { grace_seconds }))
}

async fn update(
    State(state): State<AppState>,
    input: Result<Json<Update>, JsonRejection>,
) -> Result<Json<Preference>, ApiError> {
    let Json(Update { grace_seconds }) = input.map_err(|_| {
        ApiError::bad_request("Enter a whole number of seconds for the grace period")
    })?;
    state
        .runtime
        .call(move |runtime| runtime.set_sync_grace(grace_seconds))
        .await??;
    Ok(Json(Preference { grace_seconds }))
}
