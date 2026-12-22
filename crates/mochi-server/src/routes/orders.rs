//! Orders and positions (`app.ts` "orders"). Node sends these through `runtime.execution(id)`,
//! the paper engine or an OKX session, and so does this: through the `ExecutionEngine` trait. An
//! exchange account with no session says it is not connected, as Node does.
//!
//! An order the engine refuses is not an HTTP error: it comes back as a REJECTED order in the
//! result, with the reason, as in Node.
//!
//! Where untrusted text first reaches `Dec`: quantity, price, stopLoss, takeProfit and the
//! trailing stop's callback and activationPrice. Each has passed `decimalString`
//! (`^\d+(\.\d+)?$`, at most 40 characters) in `validate` first. `Dec::parse` itself also
//! refuses `0x…`, Infinity and NaN and caps exponents (accepting leading-zero exponents such as
//! `1e05`), so a bypassed schema would still not produce a value JS would not.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use mochi_core::paper::PaperStore;
use mochi_domain::Topic;
use serde_json::{json, Value};

use super::effect;
use crate::error::ApiError;
use crate::runtime::{ClosePosition, ProtectionMeta};
use crate::validate::{self, ClosePositionInput, PlaceOrderInput, ProtectionInput, Schema};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/orders", post(place))
        .route("/api/orders/{id}", get(read_order).delete(cancel))
        .route("/api/positions/{account_id}/{symbol}/close", post(close))
        .route(
            "/api/positions/{account_id}/{symbol}/protection",
            put(protection),
        )
}

async fn read_order(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let order = state
        .runtime
        .call(move |runtime| {
            let order = runtime
                .engine()
                .store()
                .get_order(&id)
                .map_err(|error| runtime.api_error(error))?
                .ok_or_else(|| ApiError::not_found("Unknown order"))?;
            let account = runtime.require_account(&order.account_id)?;
            let effects = effect::order_effects(runtime, &account, std::slice::from_ref(&order))?;
            let mut value = to_json(order)?;
            effect::mark_one(&mut value, effects.into_iter().next().flatten());
            Ok::<_, ApiError>(value)
        })
        .await??;
    Ok(Json(order))
}

async fn place(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let input: PlaceOrderInput = validate::parse_input(Schema::PlaceOrder, body.as_ref())?;
    let (account_id, symbol) = (input.order.account_id.clone(), input.order.symbol.clone());
    // Only an order marked reduce-only is an exit: a `positionId` alone may still add.
    let exit = input.order.reduce_only == Some(true);
    let target = state
        .runtime
        .call(move |runtime| {
            let account = runtime.require_account(&account_id)?;
            if exit {
                runtime.assert_exit_on(&account, &symbol)?;
            } else {
                runtime.assert_tradable_on(&account, &symbol)?;
            }
            runtime.execution(&account)
        })
        .await??;
    let engine = state.runtime.engine_for(target);
    let result = match input.position_id {
        Some(position_id) => engine.reduce_position(input.order, position_id).await?,
        None => engine.place_order(input.order).await?,
    };
    state.runtime.invalidate(TRADED).await?;
    Ok(Json(to_json(result)?))
}

/// What an order, fill or close can change.
const TRADED: &[Topic] = &[
    Topic::Accounts,
    Topic::Orders,
    Topic::Positions,
    Topic::Arena,
];

fn to_json(value: impl serde::Serialize) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|e| ApiError::bad_request(e.to_string()))
}

async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    validate::read_body(&headers, &body)?;
    let order_id = id.clone();
    let target = state
        .runtime
        .call(move |runtime| {
            let order = runtime
                .engine()
                .store()
                .get_order(&order_id)
                .map_err(|e| runtime.api_error(e))?
                .ok_or_else(|| ApiError::not_found("Unknown order"))?;
            // Node's `execution()` says "Unknown account" (400) when the order's account is gone.
            let account = runtime
                .require_account(&order.account_id)
                .map_err(|e| ApiError::bad_request(e.message()))?;
            runtime.execution(&account)
        })
        .await??;
    state.runtime.engine_for(target).cancel_order(id).await?;
    state
        .runtime
        .invalidate(&[Topic::Accounts, Topic::Orders])
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn close(
    State(state): State<AppState>,
    Path((account_id, symbol)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let input: ClosePositionInput = validate::parse_input(Schema::ClosePosition, body.as_ref())?;
    let symbol = validate::parse_symbol(&symbol)?;
    let engine = state.runtime.execution(&account_id).await?;
    let result = engine
        .close_position(
            account_id,
            symbol,
            input.fraction,
            input.client_order_id,
            input
                .position_id
                .map(|id| ClosePosition { id, agreed: None }),
        )
        .await?;
    state.runtime.invalidate(TRADED).await?;
    Ok(Json(to_json(result)?))
}

async fn protection(
    State(state): State<AppState>,
    Path((account_id, symbol)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let input: ProtectionInput = validate::parse_input(Schema::Protection, body.as_ref())?;
    let symbol = validate::parse_symbol(&symbol)?;
    let engine = state.runtime.execution(&account_id).await?;
    // An absent trailingStop keeps the current one, so a client that only edits SL/TP cannot
    // drop it; an explicit null removes it. The engine reads the current one in the same
    // serialized step as the change, so a trailing edit landing in between is not undone.
    let keep_trailing = input.trailing_stop.is_none();
    // Trailing stages follow the same rule. Setting either kind of trailing stop replaces the
    // other, so only both at once is a contradiction.
    let stages = input.trailing_stages.map(Option::unwrap_or_default);
    if matches!(input.trailing_stop, Some(Some(_)))
        && stages.as_ref().is_some_and(|s| !s.is_empty())
    {
        return Err(ApiError::bad_request(
            "A trailing stop and trailing stages cannot be set together",
        ));
    }
    let protection = mochi_domain::Protection {
        trailing_stages: Vec::new(),
        stop_loss: input.stop_loss,
        take_profit: input.take_profit,
        trailing_stop: input.trailing_stop.flatten(),
    };
    let meta = ProtectionMeta {
        client_order_id: format!("manual:{}", uuid::Uuid::new_v4()),
        agent_id: None,
        decision_id: None,
        keep_trailing,
        stages,
        keep_take_profit: input.keep_take_profit,
        checked: None,
    };
    // A refusal reaches the client as a 400 with its reason.
    let result = match engine
        .set_protection(account_id, symbol, protection, meta)
        .await
    {
        Ok(result) => result,
        Err(failure) => {
            // A part-way refusal has already changed legs on OKX: views must not stay stale. The
            // refusal is what the caller needs, so a failed invalidation never replaces it.
            if failure.after.is_some() {
                let _ = state
                    .runtime
                    .invalidate(&[Topic::Orders, Topic::Positions])
                    .await;
            }
            return Err(failure.error);
        }
    };
    state
        .runtime
        .invalidate(&[Topic::Orders, Topic::Positions])
        .await?;
    Ok(Json(json!({
        "ok": true,
        "pending": result.pending,
        "before": to_json(&result.before)?,
        "after": to_json(&result.after)?,
    })))
}
