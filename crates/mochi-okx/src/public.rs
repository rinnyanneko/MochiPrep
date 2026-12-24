//! Public OKX USDT-swap market data: a port of `OkxMarketData` (packages/market-data/src/okx.ts).
//! No API key, ever: every request is an anonymous public one. WebSocket first, REST polling
//! while it is down.
//!
//! The connection lifecycle, reconnects, status and REST polling are the shared driver in
//! `mochi_plugin_sdk::feed`; this module is what is OKX's own: the channels, the message and
//! envelope shapes, and quotes, which are only ever built from ticker data.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use mochi_decimal::Dec;
use mochi_domain::jsnum::js_string_to_number;
use mochi_domain::{Candle, DataSource, InstrumentSpecification, MarketSummary, Quote, Timeframe};
use mochi_plugin_sdk::feed::{
    js_number, js_to_string, summary_row, whole_ms, FeedProtocol, Merge, Rest, SummaryFields,
};
use serde_json::{json, Value};

use crate::instrument_parse::{parse_okx_instrument, parse_okx_instruments};

pub use mochi_plugin_sdk::feed::{
    backoff, BoxFuture, Connection, HttpReply, NetTransport, Partial, Transport, CANDLE_CACHE,
    HANDSHAKE_TIMEOUT_MS, HTTP_TIMEOUT, INSTRUMENT_CACHE, MAX_BACKOFF, PING_EVERY, REST_POLL_EVERY,
    SILENCE_LIMIT,
};

pub const REST_BASE: &str = "https://www.okx.com";
pub const WS_URL: &str = "wss://ws.okx.com/ws/v5/public";
/// OKX's most bars for one history-candles request.
pub const HISTORY_PAGE: usize = 100;
/// Between history requests: OKX allows 20 per 2 s per address, and the live feed shares it.
const HISTORY_PAUSE: Duration = Duration::from_millis(150);
/// The name `/api/state` shows for this feed.
pub const PROVIDER: &str = "OKX public";
/// OKX's own page size for candles; the route allows 1000 but the feed returns at most this.
pub const MAX_CANDLES: usize = 300;

/// Public OKX market data. Dropping it stops the feed.
pub type OkxPublicFeed = mochi_plugin_sdk::feed::PublicFeed<OkxFeed>;

/// OKX's bar names, which differ from MochiPrep's for hours.
pub fn bar(timeframe: Timeframe) -> &'static str {
    match timeframe {
        Timeframe::M1 => "1m",
        Timeframe::M5 => "5m",
        Timeframe::M15 => "15m",
        Timeframe::H1 => "1H",
        Timeframe::H4 => "4H",
    }
}

/// `BTCUSDT` -> `BTC-USDT-SWAP`.
pub fn to_inst_id(symbol: &str) -> String {
    format!(
        "{}-USDT-SWAP",
        symbol.strip_suffix("USDT").unwrap_or(symbol)
    )
}

// ---- parsing --------------------------------------------------------------------------------

/// `parseOkxCandles`: OKX rows are newest first, `[ts,o,h,l,c,vol,volCcy,volCcyQuote,confirm]`.
/// Volume is index 6, the size in base currency; index 5 would be contracts. A row without a
/// usable time is refused rather than given one.
pub fn parse_okx_candles(rows: &[Value]) -> Result<Vec<Candle>, String> {
    let mut candles = Vec::with_capacity(rows.len());
    for row in rows {
        let cell = |i: usize| row.get(i);
        let time = whole_ms(js_number(cell(0)))
            .ok_or_else(|| "OKX sent a candle without a valid time".to_string())?;
        candles.push(Candle {
            time,
            open: js_number(cell(1)),
            high: js_number(cell(2)),
            low: js_number(cell(3)),
            close: js_number(cell(4)),
            volume: js_number(cell(6)),
            closed: cell(8).and_then(Value::as_str) == Some("1"),
        });
    }
    // Stable, like Array.prototype.sort.
    candles.sort_by_key(|candle| candle.time);
    Ok(candles)
}

/// `buildQuote`: a quote once bid, ask, last and a timestamp are all known. Without a mark price
/// the mark is the JS-formatted bid/ask mid, flagged `markEstimated`. A present empty string is
/// kept, as Node keeps it.
pub fn build_quote(symbol: &str, p: &Partial) -> Option<Quote> {
    let text = |v: &Option<String>| v.as_ref().filter(|t| !t.is_empty()).cloned();
    let (bid, ask, last) = (text(&p.bid)?, text(&p.ask)?, text(&p.last)?);
    // `!p.ts`: 0 and NaN count as missing. A fraction has no `i64` form; OKX never sends one.
    let ts = p.ts.filter(|ts| *ts != 0.0).and_then(whole_ms)?;
    let mid = (js_string_to_number(&bid) + js_string_to_number(&ask)) / 2.0;
    Some(Quote {
        source: DataSource::Live,
        symbol: symbol.to_string(),
        mark: p.mark.clone().unwrap_or_else(|| js_to_string(mid)),
        mark_estimated: p.mark.as_deref().is_none_or(str::is_empty),
        bid,
        ask,
        last,
        funding_rate: p.funding_rate.clone(),
        // JSON.stringify writes NaN as null.
        next_funding_time: p.next_funding_time.and_then(whole_ms),
        ts,
    })
}

/// A text field of an OKX row. OKX sends every field as a string; anything else counts as absent.
fn text_field(row: &Value, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `applyTicker`'s update: the ticker fields replace what was known; mark and funding stay.
fn with_ticker(current: Partial, row: &Value) -> Partial {
    Partial {
        bid: text_field(row, "bidPx"),
        ask: text_field(row, "askPx"),
        last: text_field(row, "last"),
        ts: Some(js_number(row.get("ts"))),
        ..current
    }
}

/// A contract's row in the market summary, from its ticker. OKX gives a swap's turnover only in
/// coins (`volCcy24h`), so this one is an estimate: those coins at the last price.
fn summary_of(symbol: String, contract: &Value, ticker: &Value) -> Option<MarketSummary> {
    let last = text_field(ticker, "last")?;
    let coins = Dec::parse(&text_field(ticker, "volCcy24h")?).ok()?;
    let turnover = coins.mul(&Dec::parse(&last).ok()?).to_fixed();
    let fields = SummaryFields {
        last: Some(last),
        bid: text_field(ticker, "bidPx"),
        ask: text_field(ticker, "askPx"),
        open: text_field(ticker, "open24h"),
        high: text_field(ticker, "high24h"),
        low: text_field(ticker, "low24h"),
        turnover: Some(turnover),
        listed_at: whole_ms(js_number(contract.get("listTime"))).filter(|ms| *ms > 0),
    };
    summary_row(symbol, fields)
}

/// `${value}` in a JS template, for the parts of an OKX error envelope.
fn js_template(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => js_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Object(_)) => "[object Object]".to_string(),
        Some(other) => other.to_string(),
    }
}

/// `get<T>(path)`: the `data` of OKX's `{code,msg,data}` envelope, within 8 s.
async fn get(rest: &Rest, path: &str) -> Result<Vec<Value>, String> {
    let body = rest.get_json(path, "OKX").await?;
    if body.get("code").and_then(Value::as_str) != Some("0") {
        return Err(format!(
            "OKX error {}: {}",
            js_template(body.get("code")),
            js_template(body.get("msg"))
        ));
    }
    match body.get("data") {
        Some(Value::Array(rows)) => Ok(rows.clone()),
        _ => Err("OKX sent no data".to_string()),
    }
}

// ---- the feed -------------------------------------------------------------------------------

/// OKX's side of the public feed: three channels per symbol (tickers, mark price, funding rate)
/// and a text "ping" that OKX answers "pong".
#[derive(Default)]
pub struct OkxFeed;

impl FeedProtocol for OkxFeed {
    const PROVIDER: &'static str = PROVIDER;
    /// A text "ping" keeps OKX from closing an idle socket; it answers "pong".
    const PING: &'static str = "ping";

    /// The three subscriptions per symbol.
    fn subscription(&self, symbol: &str) -> Vec<Value> {
        let inst_id = to_inst_id(symbol);
        ["tickers", "mark-price", "funding-rate"]
            .iter()
            .map(|channel| json!({ "channel": channel, "instId": inst_id }))
            .collect()
    }

    fn on_message(
        &self,
        raw: &str,
        symbols: &[String],
        partials: &mut HashMap<String, Partial>,
    ) -> Option<Quote> {
        if raw == "pong" {
            return None;
        }
        let message: Value = serde_json::from_str(raw).ok()?;
        let arg = message.get("arg")?;
        let inst_id = arg.get("instId").and_then(Value::as_str)?;
        let symbol = symbols.iter().find(|s| to_inst_id(s) == inst_id)?.clone();
        let row = message.get("data")?.get(0).filter(|row| row.is_object())?;
        let current = partials.get(&symbol).cloned().unwrap_or_default();
        match arg.get("channel").and_then(Value::as_str) {
            Some("tickers") => {
                let next = with_ticker(current, row);
                let quote = build_quote(&symbol, &next);
                partials.insert(symbol, next);
                quote
            }
            Some("mark-price") => {
                let next = Partial {
                    mark: text_field(row, "markPx"),
                    ..current
                };
                partials.insert(symbol, next);
                None
            }
            Some("funding-rate") => {
                let next = Partial {
                    funding_rate: text_field(row, "fundingRate"),
                    next_funding_time: Some(js_number(row.get("fundingTime"))),
                    ..current
                };
                partials.insert(symbol, next);
                None
            }
            _ => None,
        }
    }

    fn build_quote(&self, symbol: &str, partial: &Partial) -> Option<Quote> {
        build_quote(symbol, partial)
    }

    /// `pollRest`: ticker, mark price and funding, all at once. A symbol whose three requests do
    /// not all succeed is skipped until the next poll.
    async fn poll(&self, rest: &Rest, symbol: &str) -> Option<Merge> {
        let inst_id = to_inst_id(symbol);
        let ticker_path = format!("/api/v5/market/ticker?instId={inst_id}");
        let mark_path = format!("/api/v5/public/mark-price?instType=SWAP&instId={inst_id}");
        let funding_path = format!("/api/v5/public/funding-rate?instId={inst_id}");
        let ticker = get(rest, &ticker_path);
        let mark = get(rest, &mark_path);
        let funding = get(rest, &funding_path);
        let (Ok(ticker), Ok(mark), Ok(funding)) = tokio::join!(ticker, mark, funding) else {
            return None;
        };
        Some(Box::new(move |known: Partial| {
            // Mark and funding are replaced, even by nothing, as Node's spread does.
            let current = Partial {
                mark: mark.first().and_then(|row| text_field(row, "markPx")),
                funding_rate: funding
                    .first()
                    .and_then(|row| text_field(row, "fundingRate")),
                next_funding_time: funding.first().map(|row| js_number(row.get("fundingTime"))),
                ..known
            };
            // Without a ticker row nothing is kept: Node only stores the merged state when it
            // applies a ticker.
            Some(with_ticker(current, ticker.first()?))
        }))
    }

    async fn candles(
        &self,
        rest: &Rest,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, String> {
        let path = format!(
            "/api/v5/market/candles?instId={}&bar={}&limit={}",
            to_inst_id(symbol),
            bar(timeframe),
            limit.min(MAX_CANDLES)
        );
        parse_okx_candles(&get(rest, &path).await?)
    }

    async fn instruments(&self, rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
        let rows = get(rest, "/api/v5/public/instruments?instType=SWAP").await?;
        parse_okx_instruments(&rows).map_err(|e| e.to_string())
    }

    /// Sorted by symbol. No spec comes from this answer, so a contract that cannot be read is
    /// left out here, where `instruments` fails.
    async fn market_summary(&self, rest: &Rest) -> Result<Vec<MarketSummary>, String> {
        let (tickers, contracts) = tokio::join!(
            get(rest, "/api/v5/market/tickers?instType=SWAP"),
            get(rest, "/api/v5/public/instruments?instType=SWAP"),
        );
        let (tickers, contracts) = (tickers?, contracts?);
        let by_id: HashMap<&str, &Value> = tickers
            .iter()
            .filter_map(|row| Some((row.get("instId")?.as_str()?, row)))
            .collect();
        let mut rows: Vec<_> = contracts
            .iter()
            .filter_map(|contract| {
                let spec = parse_okx_instrument(contract).ok()??;
                let ticker = by_id.get(contract.get("instId")?.as_str()?)?;
                summary_of(spec.symbol, contract, ticker)
            })
            .collect();
        rows.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(rows)
    }

    /// OKX answers at most [`HISTORY_PAGE`] bars a request, newest first, so this pages back
    /// from the span's end, pausing between requests to stay inside OKX's rate limit. A minute
    /// without a trade has no bar.
    async fn history_bars(
        &self,
        rest: &Rest,
        symbol: &str,
        start: i64,
        minutes: usize,
        progress: &(dyn Fn(usize) + Send + Sync),
    ) -> Result<Vec<Candle>, String> {
        let end = start + minutes as i64 * 60_000;
        let mut bars: BTreeMap<i64, Candle> = BTreeMap::new();
        let mut after = end;
        while after > start {
            let path = format!(
                "/api/v5/market/history-candles?instId={}&bar=1m&limit={HISTORY_PAGE}&after={after}",
                to_inst_id(symbol)
            );
            let page = parse_okx_candles(&get(rest, &path).await?)?;
            let Some(oldest) = page.first().map(|c| c.time) else {
                break;
            };
            if oldest >= after {
                return Err("OKX sent history out of order".into());
            }
            for candle in page {
                if candle.time >= start && candle.time < end && candle.closed {
                    bars.insert(candle.time, candle);
                }
            }
            after = oldest;
            progress((((end - after.max(start)) / 60_000) as usize).min(minutes));
            tokio::time::sleep(HISTORY_PAUSE).await;
        }
        progress(minutes);
        Ok(bars.into_values().collect())
    }
}
