//! Exchange accounts (`app.ts` "exchange accounts"): status, connect, disconnect, arm and
//! disarm, each with Node's check order. Fastify parses the body first, then the handler checks
//! the account, then the schema.
//!
//! Every exchange has the same routes under its lowercase id: `/api/exchange/{exchange}/...`.
//! OKX's keep their exact request shapes: a connect there takes Node's body (`apiKey`,
//! `secretKey`, `passphrase`), and the other exchanges take `{ name, environment, fields, limits,
//! remember }` with exactly their plugin's credential fields.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use mochi_domain::ExchangeId;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::providers::{body, call};
use crate::error::ApiError;
use crate::runtime::{Connected, ExchangeConnect, ExchangeStatus, Runtime};
use crate::validate::{self, ArmInput, OkxConnectInput, Schema};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/exchange/status", get(status))
        .route("/api/exchange/okx/connect", post(connect))
        .route("/api/exchange/okx/{id}/disconnect", post(disconnect))
        .route("/api/exchange/okx/{id}/arm", post(arm))
        .route("/api/exchange/okx/{id}/disarm", post(disarm))
        .route("/api/exchange/{exchange}/connect", post(connect_exchange))
        .route(
            "/api/exchange/{exchange}/{id}/disconnect",
            post(disconnect_on),
        )
        .route("/api/exchange/{exchange}/{id}/arm", post(arm_on))
        .route("/api/exchange/{exchange}/{id}/disarm", post(disarm_on))
}

/// Node's `requireAccount`: 404 `Unknown account`.
fn require_account(r: &Runtime, id: &str) -> Result<(), ApiError> {
    r.require_account(id).map(|_| ())
}

/// Which accounts an arm or disconnect route may act on.
#[derive(Clone)]
enum Owner {
    /// OKX's own routes: any account except one on another exchange. A paper account reaches
    /// the handler exactly as it always has.
    Okx,
    /// The generic routes: only an account on this exchange.
    On(ExchangeId),
}

/// The account, when `owner` allows it. An account on another exchange (and, on the generic
/// routes, a paper one) answers as an unknown one, so `/api/exchange/bybit/{id}/arm` never arms
/// an OKX account and `/api/exchange/okx/{id}/arm` never a Bybit one.
fn require_account_on(r: &Runtime, id: &str, owner: &Owner) -> Result<(), ApiError> {
    let account = r.require_account(id)?;
    let own = match &account.venue {
        mochi_domain::AccountVenue::Exchange { exchange, .. } => Some(exchange),
        _ => None,
    };
    let allowed = match (owner, own) {
        (Owner::Okx, Some(own)) => *own == ExchangeId::okx(),
        (Owner::Okx, None) => true,
        (Owner::On(exchange), Some(own)) => own == exchange,
        (Owner::On(_), None) => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(ApiError::not_found("Unknown account"))
    }
}

/// The exchange a path names, as plugins are named: lowercase. `okx` has its own routes above.
fn path_exchange(segment: &str) -> Result<ExchangeId, ApiError> {
    ExchangeId::new(segment)
        .filter(|exchange| exchange.as_str() == segment)
        .ok_or_else(|| ApiError::not_found(format!("No exchange is called {segment:?}")))
}

async fn status(State(state): State<AppState>) -> Result<Json<Vec<ExchangeStatus>>, ApiError> {
    Ok(Json(call(&state, |r| r.exchange_statuses()).await?))
}

/// The account as `GET /api/accounts` shows it, with what the owner should know about the key
/// under `warnings`. Left out when there is none, so OKX's answer stays exactly as it was (OKX
/// keys never have any): absent means none.
async fn answer(state: &AppState, connected: Connected) -> Result<Json<Value>, ApiError> {
    let Connected { account, warnings } = connected;
    let mut view = call(state, move |r| r.account_view(&account.id)).await?;
    if let (Value::Object(fields), false) = (&mut view, warnings.is_empty()) {
        fields.insert("warnings".to_string(), json!(warnings));
    }
    Ok(Json(view))
}

async fn connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    // OKX is one exchange like any other: the generic body is accepted here too.
    if body
        .as_ref()
        .is_some_and(|body| body.get("fields").is_some())
    {
        return connect_generic(&state, ExchangeId::okx(), body).await;
    }
    let input: OkxConnectInput = match validate::parse_input(Schema::OkxConnect, body.as_ref()) {
        Ok(input) => input,
        Err(error) => return call(&state, move |_| Err(error)).await,
    };
    let connected = state
        .runtime
        .connect(ExchangeConnect::from(&input), None)
        .await?;
    answer(&state, connected).await
}

async fn connect_exchange(
    State(state): State<AppState>,
    Path(exchange): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let exchange = path_exchange(&exchange)?;
    let body = body(&state, &headers, &bytes).await?;
    connect_generic(&state, exchange, body).await
}

/// A connect with the plugin's credential fields by name: checked against the plugin's
/// environments here, and against its fields when the connect starts.
async fn connect_generic(
    state: &AppState,
    exchange: ExchangeId,
    body: Option<Value>,
) -> Result<Json<Value>, ApiError> {
    let environments = {
        let exchange = exchange.clone();
        // No plugin to read them from: say why, as the connect itself would.
        call(state, move |r| {
            r.plugins()
                .venue(&exchange)
                .map(|(_, manifest)| manifest.environments)
        })
        .await?
    };
    let input = validate::exchange_connect(body.as_ref(), &exchange, &environments)?;
    let connect = ExchangeConnect {
        name: input.name.clone(),
        environment: input.environment.clone(),
        fields: input
            .fields
            .iter()
            .map(|(name, value)| (name.clone(), Zeroizing::new(value.clone())))
            .collect(),
        limits: input.limits.clone(),
        remember: input.remember,
    };
    drop(input);
    let connected = state.runtime.connect(connect, None).await?;
    answer(state, connected).await
}

async fn disconnect(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    disconnect_from(state, id, Owner::Okx, headers, bytes).await
}

async fn disconnect_from(
    state: AppState,
    id: String,
    owner: Owner,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    call(&state, move |r| {
        require_account_on(r, &id, &owner)?;
        r.disconnect_exchange(&id)
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn arm(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    arm_from(state, id, Owner::Okx, headers, bytes).await
}

async fn arm_from(
    state: AppState,
    id: String,
    owner: Owner,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = body(&state, &headers, &bytes).await?;
    call(&state, move |r| {
        require_account_on(r, &id, &owner)?;
        let input: ArmInput = validate::parse_input(Schema::Arm, body.as_ref())?;
        r.arm(&id, &input.confirmation)
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn disarm(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    body(&state, &headers, &bytes).await?;
    call(&state, move |r| {
        // Cleared before the account lookup: an unreadable store must not leave it armed.
        r.disarm(Some(&id));
        require_account(r, &id)?;
        r.pause_disarmed_auto_agents(&id)
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

// The account id decides which session these act on, as on OKX's routes. Arm and disconnect
// also require the account to trade on the exchange the path names.

async fn disconnect_on(
    State(state): State<AppState>,
    Path((exchange, id)): Path<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let exchange = path_exchange(&exchange)?;
    disconnect_from(state, id, Owner::On(exchange), headers, bytes).await
}

async fn arm_on(
    State(state): State<AppState>,
    Path((exchange, id)): Path<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let exchange = path_exchange(&exchange)?;
    arm_from(state, id, Owner::On(exchange), headers, bytes).await
}

async fn disarm_on(
    state: State<AppState>,
    Path((exchange, id)): Path<(String, String)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    // A disarm is never refused for its path: clearing arming is always safe.
    let _ = path_exchange(&exchange);
    disarm(state, Path(id), headers, bytes).await
}
