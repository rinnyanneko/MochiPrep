//! `/api/instruments` (`app.ts` "trading pairs"): the registered pairs, OKX's list of pairs that
//! could be added, and adding or removing one.
//!
//! The OKX list is awaited here, outside the runtime task, so a slow OKX never holds up quotes
//! or other requests. Specs always come from OKX at the moment of adding, never from a guess.

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get};
use axum::{Json, Router};
use mochi_domain::{ExchangeId, InstrumentSpecification};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::runtime::{PairList, Runtime};
use crate::validate::{self, AddInstrumentInput, Schema};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/instruments", get(list).post(add))
        .route("/api/instruments/lists", get(lists))
        .route("/api/instruments/available", get(available))
        .route("/api/instruments/pending", get(pending))
        .route("/api/instruments/{symbol}", delete(remove))
}

/// Built-ins first, then added pairs, as `Object.values(INSTRUMENTS)`, without the built-ins the
/// owner removed. With `?exchange=bybit`,
/// that exchange's own registry instead, by symbol: the pairs its accounts and agents can trade
/// there, with its own contract specs. Empty until its plugin has listed its contracts. A pair its
/// partial listing left waiting for a bracket read is not in it, never shown with a guessed
/// leverage or margin rate.
async fn list(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<InstrumentSpecification>>, ApiError> {
    let exchange = super::market::other_exchange(query.as_deref())?;
    let specs = state
        .runtime
        .call(move |runtime| match exchange {
            Some(exchange) => runtime.offered_on(&exchange, runtime.contract_specs(&exchange)),
            None => runtime.offered(runtime.instruments().to_vec()),
        })
        .await?;
    Ok(Json(specs))
}

/// Each exchange's own pair list: OKX's, and those of the other installed exchanges.
async fn lists(State(state): State<AppState>) -> Result<Json<Vec<PairList>>, ApiError> {
    Ok(Json(
        state.runtime.call(|runtime| runtime.pair_lists()).await?,
    ))
}

/// A pair listed but waiting for its brackets (ruling 2): its public spec, enough to size a
/// reduce-only exit, and the text an entry on it is refused with.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingPair {
    #[serde(flatten)]
    spec: InstrumentSpecification,
    not_tradable: String,
}

/// With `?exchange=binance`, the pairs that exchange lists but has not reported brackets for.
/// Always empty for OKX and for an exchange whose listing is complete, so nothing changes there.
async fn pending(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<PendingPair>>, ApiError> {
    let Some(exchange) = super::market::other_exchange(query.as_deref())? else {
        return Ok(Json(Vec::new()));
    };
    let pairs = state
        .runtime
        .call(move |runtime| runtime.pending_pairs(&exchange))
        .await?;
    Ok(Json(
        pairs
            .into_iter()
            .map(|(spec, not_tradable)| PendingPair { spec, not_tradable })
            .collect(),
    ))
}

/// A failed OKX request as Node's error handler answers it: a 400 with secrets removed.
async fn feed_error(state: &AppState, message: String) -> ApiError {
    match state
        .runtime
        .call(move |runtime| runtime.api_error(message))
        .await
    {
        Ok(error) | Err(error) => error,
    }
}

/// Whether the owner has `symbol` on `exchange`'s list. One an agent added leaves by itself, so
/// the owner can still add it.
fn owned(runtime: &Runtime, exchange: &ExchangeId, symbol: &str) -> bool {
    runtime.offers_on(exchange, symbol)
        && !runtime.agent_added(exchange).iter().any(|s| s == symbol)
}

/// `availableInstruments`: OKX's list (5 min cache) minus the pairs the owner has. With
/// `?exchange=bybit`, that exchange's, read without a key through its plugin, which starts for it.
async fn available(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<InstrumentSpecification>>, ApiError> {
    if let Some(exchange) = super::market::other_exchange(query.as_deref())? {
        let mut specs = state.runtime.list_exchange(&exchange, false).await?;
        let specs = state
            .runtime
            .call(move |runtime| {
                specs.retain(|spec| !owned(runtime, &exchange, &spec.symbol));
                specs
            })
            .await?;
        return Ok(Json(specs));
    }
    let live = state.runtime.call(|runtime| runtime.live()).await?;
    let specs = match live.list_instruments(false).await {
        Ok(specs) => specs,
        Err(message) => return Err(feed_error(&state, message).await),
    };
    let specs = state
        .runtime
        .call(move |runtime| {
            specs
                .into_iter()
                .filter(|spec| !owned(runtime, &ExchangeId::okx(), &spec.symbol))
                .collect::<Vec<_>>()
        })
        .await?;
    Ok(Json(specs))
}

/// `addInstrument`: refused if already added, then looked up in a fresh OKX list. A built-in pair
/// the owner removed comes back with the spec it kept, without asking OKX, and one an agent added
/// becomes the owner's.
async fn add(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<InstrumentSpecification>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let input: AddInstrumentInput = validate::parse_input(Schema::AddInstrument, body.as_ref())?;
    let symbol = input.symbol;
    if let Some(exchange) = super::market::other_exchange(query.as_deref())? {
        return add_on(&state, exchange, symbol).await.map(Json);
    }
    let (known, live) = {
        let symbol = symbol.clone();
        state
            .runtime
            .call(move |runtime| {
                if runtime.keep_pair(&ExchangeId::okx(), &symbol)? {
                    let mut specs = runtime.instruments().iter();
                    let kept = specs.find(|spec| spec.symbol == symbol).cloned();
                    return Ok((kept, runtime.live()));
                }
                if runtime.offers(&symbol) {
                    return Err(ApiError::bad_request(format!("{symbol} is already added")));
                }
                Ok((runtime.restore_builtin(&symbol)?, runtime.live()))
            })
            .await??
    };
    if let Some(spec) = known {
        return Ok(Json(spec));
    }
    let specs = match live.list_instruments(true).await {
        Ok(specs) => specs,
        Err(message) => return Err(feed_error(&state, message).await),
    };
    let Some(spec) = specs.into_iter().find(|spec| spec.symbol == symbol) else {
        return Err(state.runtime.unlisted(ExchangeId::okx(), symbol).await);
    };
    let saved = spec.clone();
    state
        .runtime
        .call(move |runtime| runtime.add_instrument(saved))
        .await??;
    Ok(Json(spec))
}

/// [`add`] for another exchange's list. The spec comes fresh from that exchange, and stays its
/// plugin's: only the symbol is saved.
async fn add_on(
    state: &AppState,
    exchange: ExchangeId,
    symbol: String,
) -> Result<InstrumentSpecification, ApiError> {
    let specs = state.runtime.list_exchange(&exchange, true).await?;
    let Some(spec) = specs.into_iter().find(|spec| spec.symbol == symbol) else {
        return Err(state.runtime.unlisted(exchange, symbol).await);
    };
    state
        .runtime
        .call(move |runtime| {
            if runtime.keep_pair(&exchange, &symbol)? {
                return Ok(());
            }
            runtime.add_exchange_pair(&exchange, &symbol)
        })
        .await??;
    Ok(spec)
}

async fn remove(
    State(state): State<AppState>,
    Path(symbol): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    validate::read_body(&headers, &body)?;
    let symbol = validate::parse_symbol(&symbol)?;
    let exchange = super::market::other_exchange(query.as_deref())?.unwrap_or_else(ExchangeId::okx);
    state
        .runtime
        .call(move |runtime| runtime.remove_exchange_pair(&exchange, &symbol))
        .await??;
    Ok(Json(json!({ "ok": true })))
}
