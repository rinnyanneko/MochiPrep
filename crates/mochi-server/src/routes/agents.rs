//! Agent API parity. The asynchronous runtime runner owns all model-to-order paths.
use super::providers::{body, call};
use crate::{
    error::ApiError,
    runtime::agents::CycleTrigger,
    validate::{self, AgentInput, Schema},
    AppState,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post, put},
    Json, Router,
};
use mochi_store::rows;
use serde_json::{json, value::RawValue, Value};

/// How many scans one agent's list goes back.
const SCANS_SHOWN: usize = 50;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/agents", get(list).post(create))
        .route("/api/agents/{id}", put(update).delete(remove))
        .route("/api/agents/stop-all", post(stop_all))
        .route(
            "/api/agents/{id}/start",
            post(|s, p, h, b| action(s, p, h, b, "start")),
        )
        .route(
            "/api/agents/{id}/pause",
            post(|s, p, h, b| action(s, p, h, b, "pause")),
        )
        .route(
            "/api/agents/{id}/resume",
            post(|s, p, h, b| action(s, p, h, b, "resume")),
        )
        .route(
            "/api/agents/{id}/stop",
            post(|s, p, h, b| action(s, p, h, b, "stop")),
        )
        .route(
            "/api/agents/{id}/analyze",
            post(|s, p, h, b| action(s, p, h, b, "analyze")),
        )
        .route(
            "/api/agents/{id}/run",
            post(|s, p, h, b| action(s, p, h, b, "run")),
        )
        .route("/api/agents/{id}/message", post(message))
        .route("/api/agents/{id}/scan", post(scan))
        .route("/api/agents/{id}/scans", get(scans))
        .route("/api/signals/{id}/execute", post(execute))
        .route("/api/signals/{id}/dismiss", post(dismiss))
}
async fn list(State(state): State<AppState>) -> Result<Json<Vec<rows::Agent>>, ApiError> {
    Ok(Json(
        call(&state, |r| {
            rows::list_agents(r.connection()).map_err(|e| r.api_error(e))
        })
        .await?,
    ))
}
async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<rows::Agent>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    Ok(Json(
        call(&state, move |r| {
            let input: AgentInput = validate::parse_input(Schema::AgentInput, body.as_ref())?;
            r.create_agent(input)
        })
        .await?,
    ))
}
async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<rows::Agent>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    Ok(Json(
        call(&state, move |r| {
            let input: AgentInput = validate::parse_input(Schema::AgentInput, body.as_ref())?;
            r.update_agent(&id, input)
        })
        .await?,
    ))
}
async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    call(&state, move |r| r.delete_agent(&id)).await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(serde::Deserialize)]
struct AgentMessage {
    text: String,
}
/// A message for the agent's next decision, and that cycle run now. The reply says whether the
/// cycle ran (its record) or the message waits for the cycle already running.
async fn message(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    let input: AgentMessage = validate::parse_input(Schema::AgentMessage, body.as_ref())?;
    let id = call(&state, move |r| Ok(r.api_agent(&id)?.id)).await?;
    let record = state.runtime.message_agent(id, input.text).await?;
    Ok(Json(
        json!({ "queued": record.is_none(), "record": record }),
    ))
}
/// Looks for pairs now, whether or not a scan is due, and nothing else. Answers with the scan's
/// record, also for one that failed or was stopped.
async fn scan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    Ok(Json(state.runtime.scan_pairs(id).await?))
}
/// The agent's newest scans, newest first.
async fn scans(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Box<RawValue>>>, ApiError> {
    let list = call(&state, move |r| {
        r.api_agent(&id)?;
        rows::list_pair_scans(r.connection(), &id, SCANS_SHOWN).map_err(|e| r.api_error(e))
    });
    Ok(Json(list.await?))
}
async fn action(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
    action: &'static str,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    if action == "run" || action == "analyze" {
        let id = call(&state, move |r| Ok(r.api_agent(&id)?.id)).await?;
        let result = state
            .runtime
            .run_cycle(
                id,
                if action == "run" {
                    CycleTrigger::RunOnce
                } else {
                    CycleTrigger::Analyze
                },
            )
            .await;
        return Ok(Json(
            call(&state, move |_| {
                result?
                    .ok_or_else(|| ApiError::conflict("A cycle is already running for this agent"))
            })
            .await?,
        ));
    }
    Ok(Json(
        call(&state, move |r| {
            r.api_agent(&id)?;
            match action {
                "start" => r.start_agent(&id)?,
                "resume" => r.resume_agent(&id)?,
                "pause" => r.pause_agent(&id, Some("Paused by user".into()))?,
                "stop" => r.stop_agent(&id)?,
                _ => return Err(ApiError::not_found("Not Found")),
            };
            serde_json::to_value(r.api_agent(&id)?).map_err(|e| r.api_error(e))
        })
        .await?,
    ))
}
async fn stop_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    Ok(Json(
        call(&state, |r| Ok(json!({"stopped":r.stop_everything()?}))).await?,
    ))
}
async fn execute(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    let signal = id.clone();
    // Checked before the suggestion is used, so a refusal does not burn it.
    call(&state, move |r| {
        let record = r.api_signal(&signal)?;
        r.assert_can_execute_signal(&record)
    })
    .await?;
    Ok(Json(state.runtime.execute_signal(id).await?))
}
async fn dismiss(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    Ok(Json(
        call(&state, move |r| {
            r.api_signal(&id)?;
            r.dismiss_signal(&id)
        })
        .await?,
    ))
}
