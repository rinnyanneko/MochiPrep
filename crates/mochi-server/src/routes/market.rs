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
use crate::runtime::plugins::display_name;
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

/// Oldest first. The pair must be tradable on that source, as for an order. Live candles come
/// from OKX REST (at most 300, cached 3 s), awaited outside the runtime task; another exchange's
/// from its own feed, for a pair in its registry: one a partial listing left waiting for its
/// brackets is refused, as for an order.
async fn candles(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<Candle>>, ApiError> {
    let exchange = other_exchange(query.as_deref())?;
    let query: CandleQuery =
        validate::parse_query(Schema::CandleQuery, query.as_deref().unwrap_or(""))?;
    let symbol = query.symbol.clone();
    let source = query.source;
    let live = match exchange {
        // Another exchange's replay bars are the loaded replay's, whatever it lists today.
        Some(exchange) if source == DataSource::Replay => {
            let (timeframe, limit) = (query.timeframe, query.limit);
            let candles = state
                .runtime
                .call(move |runtime| {
                    runtime.replay_candles_on(&exchange, &symbol, timeframe, limit)
                })
                .await??;
            return Ok(Json(candles));
        }
        Some(exchange) => {
            state
                .runtime
                .call(move |runtime| {
                    let name = display_name(&exchange);
                    // A pair waiting for its brackets is not listed yet (ruling 2).
                    if let Some(text) = runtime.not_tradable_on(&exchange, &symbol) {
                        return Err(ApiError::bad_request(text));
                    }
                    runtime.live_feed_of(&exchange).ok_or_else(|| {
                        ApiError::bad_request(format!(
                            "Live {name} market data runs only while a {name} account is connected or a paper account trades there"
                        ))
                    })
                })
                .await??
        }
        None => {
            let replay = state
                .runtime
                .call(move |runtime| {
                    runtime.assert_tradable(&symbol, source)?;
                    Ok(match source {
                        DataSource::Replay => {
                            Some(runtime.replay_candles(&symbol, query.timeframe, query.limit))
                        }
                        DataSource::Live => None,
                    })
                })
                .await??;
            if let Some(candles) = replay {
                return Ok(Json(candles));
            }
            state.runtime.call(|runtime| runtime.live()).await?
        }
    };
    match live
        .candles(&query.symbol, query.timeframe, query.limit)
        .await
    {
        Ok(candles) => Ok(Json(candles)),
        Err(message) => {
            let error = state
                .runtime
                .call(move |runtime| runtime.api_error(message))
                .await?;
            Err(error)
        }
    }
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
