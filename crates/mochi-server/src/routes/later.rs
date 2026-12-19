//! Reads of suggestions, decisions and the arena.
//!
//! The web app refetches their lists every time its event stream opens, so their GETs answer
//! with what the database really holds, exactly as Node reads it.

use axum::extract::{RawQuery, State};
use axum::routing::get;
use axum::{Json, Router};
use mochi_store::rows;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::error::ApiError;
use crate::runtime::{arena, Runtime};
use crate::validate::{self, DecisionQuery, Schema};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/signals", get(signals))
        .route("/api/decisions", get(decisions))
        .route("/api/arena", get(arena))
}

/// A store read on the runtime task, its failure as Node's 400.
async fn read<T: Serialize + Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&Runtime) -> Result<T, ApiError> + Send + 'static,
) -> Result<Json<T>, ApiError> {
    Ok(Json(
        state.runtime.call(move |runtime| work(runtime)).await??,
    ))
}

async fn signals(State(state): State<AppState>) -> Result<Json<Vec<Box<RawValue>>>, ApiError> {
    read(&state, |runtime| {
        rows::list_pending_signals(runtime.connection()).map_err(|e| runtime.api_error(e))
    })
    .await
}

async fn decisions(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<Box<RawValue>>>, ApiError> {
    let DecisionQuery { limit, agent_id } =
        validate::parse_query(Schema::DecisionQuery, query.as_deref().unwrap_or(""))?;
    read(&state, move |runtime| {
        // `...(agentId ? { agentId } : {})`: an empty agentId filters nothing.
        let agent_id = agent_id.filter(|id| !id.is_empty());
        rows::list_decisions(runtime.connection(), agent_id.as_deref(), limit)
            .map_err(|e| runtime.api_error(e))
    })
    .await
}

async fn arena(State(state): State<AppState>) -> Result<Json<Vec<arena::ArenaRow>>, ApiError> {
    read(&state, arena::arena_rows).await
}
