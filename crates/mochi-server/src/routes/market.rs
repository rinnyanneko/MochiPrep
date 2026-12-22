//! `/api/market` (`app.ts` "market").
//!
//! Both take an optional `exchange` (`?exchange=bybit`): the live market data of that exchange's
//! own feed, for the chart of an account on it. Without it, or with `okx`, they answer exactly as
//! before there was another exchange: OKX's live data, or the replay's.

use axum::extract::{RawQuery, State};
use axum::routing::get;
use axum::{Json, Router};
use mochi_domain::{Candle, DataSource, ExchangeId, Quote};

use crate::error::ApiError;
use crate::validate::{self, CandleQuery, Schema, SourceQuery};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/market/candles", get(candles))
        .route("/api/market/quotes", get(quotes))
}

/// The `exchange` query parameter when it names an exchange other than OKX. The schemas drop
/// unknown keys, so it is read here, from the same query.
pub(crate) fn other_exchange(query: Option<&str>) -> Result<Option<ExchangeId>, ApiError> {
    let Some(value) = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(key, _)| key == "exchange")
        .map(|(_, value)| value.into_owned())
    else {
        return Ok(None);
    };
    let exchange = exchange_named(&value)?;
    Ok((exchange != ExchangeId::okx()).then_some(exchange))
}

/// The exchange a request names by its lowercase id.
pub(crate) fn exchange_named(value: &str) -> Result<ExchangeId, ApiError> {
    ExchangeId::new(value)
        .filter(|exchange| exchange.as_str() == value)
        .ok_or_else(|| ApiError::bad_request(format!("No exchange is called {value:?}")))
}

/// Oldest first: `RuntimeHandle::market_candles`.
async fn candles(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<Candle>>, ApiError> {
    let exchange = other_exchange(query.as_deref())?;
    let query: CandleQuery =
        validate::parse_query(Schema::CandleQuery, query.as_deref().unwrap_or(""))?;
    let (source, timeframe, limit) = (query.source, query.timeframe, query.limit);
    let candles = state
        .runtime
        .market_candles(exchange, source, &query.symbol, timeframe, limit)
        .await?;
    Ok(Json(candles))
}

/// The latest quote of every registered pair that has one on that source; with another
/// exchange, of every pair in its registry that has a live quote on its own feed.
async fn quotes(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<Quote>>, ApiError> {
    let exchange = other_exchange(query.as_deref())?;
    let query: SourceQuery =
        validate::parse_query(Schema::SourceQuery, query.as_deref().unwrap_or(""))?;
    let quotes = state
        .runtime
        .call(move |runtime| match exchange {
            Some(exchange) if query.source == DataSource::Live => runtime.live_quotes_on(&exchange),
            Some(exchange) => runtime.replay_quotes_on(&exchange),
            None => runtime.quotes(query.source),
        })
        .await?;
    Ok(Json(quotes))
}
