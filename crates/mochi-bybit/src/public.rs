//! Public Bybit USDT-perpetual market data. No API key, ever: every request is an anonymous
//! public one. WebSocket first (`tickers.<SYMBOL>`), REST polling while it is down. Demo
//! accounts use this same mainnet data (bybit-facts: demo public data is mainnet's).
//!
//! The connection lifecycle, reconnects, status and REST polling are the shared driver in
//! `mochi_plugin_sdk::feed`, as OKX's are; this module is what is Bybit's own.
//!
//! Bybit's ticker stream sends one snapshot and then deltas holding only the fields that
//! changed, so every message is merged into what is known about the symbol; a quote needs bid,
//! ask, last and the event time.

use std::collections::HashMap;

use mochi_domain::jsnum::js_string_to_number;
use mochi_domain::{AssetKind, Candle, InstrumentSpecification, MarketSummary, Quote, Timeframe};
use mochi_plugin_sdk::feed::{
    js_number, summary_row, unix_ms, whole_ms, FeedProtocol, Merge, Rest, SummaryFields,
};
use serde_json::Value;

use crate::client::{PUBLIC_REST, PUBLIC_WS_LINEAR};

pub use mochi_plugin_sdk::feed::{
    backoff, build_quote, BoxFuture, Connection, HttpReply, NetTransport, Partial, Transport,
    CANDLE_CACHE, HANDSHAKE_TIMEOUT_MS, HTTP_TIMEOUT, INSTRUMENT_CACHE, MAX_BACKOFF, PING_EVERY,
    REST_POLL_EVERY, SILENCE_LIMIT,
};

pub const REST_BASE: &str = PUBLIC_REST;
pub const WS_URL: &str = PUBLIC_WS_LINEAR;
/// The name `/api/state` shows for this feed.
pub const PROVIDER: &str = "Bybit public";
/// The most candles one call returns, as on OKX; Bybit itself allows 1000.
pub const MAX_CANDLES: usize = 300;
/// Instrument pages are bounded so a server that never empties the cursor cannot hold the call.
const MAX_INSTRUMENT_PAGES: usize = 100;
/// The most one-minute bars one `/v5/market/kline` request returns.
pub const HISTORY_PAGE: usize = 1000;
/// Between history requests: Bybit allows 600 public requests per 5 s per IP, far above this pace.
/// Measured on 2026-12-17 with this pause: 30 requests took 0.20 s each.
const HISTORY_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Public Bybit market data. Dropping it stops the feed.
pub type BybitPublicFeed = mochi_plugin_sdk::feed::PublicFeed<BybitFeed>;

/// Bybit's kline interval names, in minutes.
pub fn interval(timeframe: Timeframe) -> &'static str {
    match timeframe {
        Timeframe::M1 => "1",
        Timeframe::M5 => "5",
        Timeframe::M15 => "15",
        Timeframe::H1 => "60",
        Timeframe::H4 => "240",
    }
}

// ---- parsing --------------------------------------------------------------------------------

/// `/v5/market/kline` rows are newest first, `[start, open, high, low, close, volume, turnover]`.
/// Volume is index 5, in the base coin. Bybit marks no bar closed, so a bar is closed once its
/// period has ended by `now_ms`. A row without a usable time is refused rather than given one.
/// The result is oldest first.
pub fn parse_candles(rows: &[Value], period_ms: i64, now_ms: i64) -> Result<Vec<Candle>, String> {
    let mut candles = Vec::with_capacity(rows.len());
    for row in rows {
        let cell = |i: usize| row.get(i);
        let time = whole_ms(js_number(cell(0)))
            .ok_or_else(|| "Bybit sent a candle without a valid time".to_string())?;
        candles.push(Candle {
            time,
            open: js_number(cell(1)),
            high: js_number(cell(2)),
            low: js_number(cell(3)),
            close: js_number(cell(4)),
            volume: js_number(cell(5)),
            closed: time + period_ms <= now_ms,
        });
    }
    candles.sort_by_key(|candle| candle.time);
    Ok(candles)
}

fn text_field(row: &Value, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Merges one ticker message (snapshot or delta) into what is known: a field the message does
/// not carry keeps its earlier value, which is how Bybit's deltas work. An empty string is a
/// field Bybit has nothing for, and does not replace a value.
fn merged(current: Partial, row: &Value, ts: Option<f64>) -> Partial {
    Partial {
        bid: text_field(row, "bid1Price").or(current.bid),
        ask: text_field(row, "ask1Price").or(current.ask),
        last: text_field(row, "lastPrice").or(current.last),
        mark: text_field(row, "markPrice").or(current.mark),
        funding_rate: text_field(row, "fundingRate").or(current.funding_rate),
        next_funding_time: text_field(row, "nextFundingTime")
            .map(|t| js_string_to_number(&t))
            .or(current.next_funding_time),
        ts: ts.or(current.ts),
        ..Partial::default()
    }
}

fn topic(symbol: &str) -> String {
    format!("tickers.{symbol}")
}

/// An `instruments-info` row to the spec MochiPrep trades under, or `None` for a contract it
/// must not trade: only trading, linear-perpetual, USDT-settled `<BASE>USDT` contracts qualify.
/// Bybit's linear `qty` is in the base coin, so a contract is one base unit (ruling 6).
/// Bybit's `symbolType`: empty (or absent) and `innovation` are crypto, `stock` and `ETF`
/// equities, `commodity` commodities. Forex and any type not known here are left out.
fn asset_kind(symbol_type: Option<&str>) -> Option<AssetKind> {
    match symbol_type.unwrap_or_default() {
        "" | "innovation" => Some(AssetKind::Crypto),
        "stock" | "ETF" => Some(AssetKind::Equity),
        "commodity" => Some(AssetKind::Commodity),
        _ => None,
    }
}

pub fn parse_instrument(row: &Value) -> Option<InstrumentSpecification> {
    let field = |value: &Value, key: &str| text_field(value, key);
    let is = |key: &str, want: &str| field(row, key).as_deref() == Some(want);
    if !(is("status", "Trading")
        && is("contractType", "LinearPerpetual")
        && is("settleCoin", "USDT")
        && is("quoteCoin", "USDT"))
    {
        return None;
    }
    let asset_kind = asset_kind(field(row, "symbolType").as_deref())?;
    let symbol = field(row, "symbol")?;
    let base = symbol.strip_suffix("USDT")?.to_string();
    if base.is_empty()
        || !base
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return None;
    }
    let lot = row.get("lotSizeFilter")?;
    let price = row.get("priceFilter")?;
    let leverage = row.get("leverageFilter")?;
    let qty_step = field(lot, "qtyStep")?;
    let min_quantity = field(lot, "minOrderQty")?;
    let price_tick = field(price, "tickSize")?;
    // Bybit may send a fractional maximum ("12.50"); the whole part is the safe reading.
    let max = js_string_to_number(&field(leverage, "maxLeverage")?);
    if !(max.is_finite() && (1.0..=f64::from(u32::MAX)).contains(&max)) {
        return None;
    }
    // `fundingInterval` is in minutes; 8 h is Bybit's usual and the fallback.
    let funding_interval_hours = match row.get("fundingInterval") {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => Some(js_string_to_number(s)),
        _ => None,
    }
    .map(|minutes| minutes / 60.0)
    .filter(|hours| hours.is_finite() && *hours >= 1.0 && hours.fract() == 0.0)
    .map_or(8, |hours| hours as u32);
    Some(InstrumentSpecification {
        symbol,
        market_type: "CRYPTO_PERP".to_string(),
        base_currency: base,
        quote_currency: "USDT".to_string(),
        settlement_currency: "USDT".to_string(),
        contract_size: "1".to_string(),
        quantity_step: qty_step.clone(),
        min_quantity,
        price_tick,
        max_leverage: max.floor() as u32,
        maintenance_margin_rate: "0.005".to_string(),
        funding_interval_hours,
        venue_contract_value: "1".to_string(),
        venue_lot_size: qty_step,
        asset_kind,
    })
}

/// A cursor holds characters (`%`, `=`) that must not be read as query syntax.
fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// The body of Bybit's `{retCode,retMsg,result,time}` envelope, within 8 s: `result`, with the
/// envelope's `time` copied in as `time` when `result` has none.
async fn get(rest: &Rest, path: &str) -> Result<Value, String> {
    let body = rest.get_json(path, "Bybit").await?;
    if body.get("retCode").and_then(Value::as_i64) != Some(0) {
        let code = match body.get("retCode") {
            None => "undefined".to_string(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        let msg = body.get("retMsg").and_then(Value::as_str).unwrap_or("");
        return Err(format!("Bybit error {code}: {msg}"));
    }
    let mut result = body
        .get("result")
        .filter(|result| result.is_object())
        .cloned()
        .ok_or_else(|| "Bybit sent no data".to_string())?;
    if let (Some(time), Some(map)) = (body.get("time"), result.as_object_mut()) {
        map.entry("time").or_insert_with(|| time.clone());
    }
    Ok(result)
}

fn list_of(result: &Value) -> Result<Vec<Value>, String> {
    match result.get("list") {
        Some(Value::Array(rows)) => Ok(rows.clone()),
        _ => Err("Bybit sent no data".to_string()),
    }
}

/// Every row of Bybit's linear contract list, which it sends in pages.
async fn instrument_rows(rest: &Rest) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_INSTRUMENT_PAGES {
        let mut path = "/v5/market/instruments-info?category=linear&limit=1000".to_string();
        if !cursor.is_empty() {
            path.push_str(&format!("&cursor={}", encode(&cursor)));
        }
        let result = get(rest, &path).await?;
        rows.extend(list_of(&result)?);
        cursor = match result.get("nextPageCursor") {
            None | Some(Value::Null) => return Ok(rows),
            Some(Value::String(next)) if next.is_empty() => return Ok(rows),
            Some(Value::String(next)) => next.clone(),
            // The pages after it stay unread, so the rows so far are not the whole list.
            Some(_) => return Err("Bybit sent an unreadable page cursor".to_string()),
        };
    }
    Err("Bybit's instrument list did not end".to_string())
}

/// A contract's row in the market summary, from its ticker. Bybit's `turnover24h` is in USDT.
fn summary_of(symbol: String, contract: &Value, ticker: &Value) -> Option<MarketSummary> {
    let fields = SummaryFields {
        last: text_field(ticker, "lastPrice"),
        bid: text_field(ticker, "bid1Price"),
        ask: text_field(ticker, "ask1Price"),
        open: text_field(ticker, "prevPrice24h"),
        high: text_field(ticker, "highPrice24h"),
        low: text_field(ticker, "lowPrice24h"),
        turnover: text_field(ticker, "turnover24h"),
        listed_at: whole_ms(js_number(contract.get("launchTime"))).filter(|ms| *ms > 0),
    };
    summary_row(symbol, fields)
}

// ---- the feed -------------------------------------------------------------------------------

/// Bybit's side of the public feed: one `tickers.<SYMBOL>` topic per symbol, and the
/// `{"op":"ping"}` Bybit asks for.
#[derive(Default)]
pub struct BybitFeed;

impl FeedProtocol for BybitFeed {
    const PROVIDER: &'static str = PROVIDER;
    /// Bybit asks for `{"op":"ping"}` every 20 s to keep an idle socket open.
    const PING: &'static str = r#"{"op":"ping"}"#;

    fn subscription(&self, symbol: &str) -> Vec<Value> {
        vec![Value::String(topic(symbol))]
    }

    fn on_message(
        &self,
        raw: &str,
        symbols: &[String],
        partials: &mut HashMap<String, Partial>,
    ) -> Option<Quote> {
        let message: Value = serde_json::from_str(raw).ok()?;
        // Pongs and subscribe acknowledgements have no topic.
        let symbol = message
            .get("topic")
            .and_then(Value::as_str)?
            .strip_prefix("tickers.")?;
        let symbol = symbols.iter().find(|s| *s == symbol)?.clone();
        let row = message.get("data").filter(|row| row.is_object())?;
        let ts = message.get("ts").map(|ts| js_number(Some(ts)));
        let current = partials.get(&symbol).cloned().unwrap_or_default();
        let next = merged(current, row, ts);
        let quote = build_quote(&symbol, &next);
        partials.insert(symbol, next);
        quote
    }

    fn build_quote(&self, symbol: &str, partial: &Partial) -> Option<Quote> {
        build_quote(symbol, partial)
    }

    /// The ticker. A symbol whose request fails is skipped until the next poll.
    async fn poll(&self, rest: &Rest, symbol: &str) -> Option<Merge> {
        let path = format!("/v5/market/tickers?category=linear&symbol={symbol}");
        let result = get(rest, &path).await.ok()?;
        let row = result
            .get("list")
            .and_then(|list| list.get(0))
            .filter(|row| row.is_object())?
            .clone();
        // The REST ticker has no event time of its own: Bybit's envelope time is it.
        let ts = result
            .get("time")
            .map_or(unix_ms() as f64, |t| js_number(Some(t)));
        Some(Box::new(move |current: Partial| {
            Some(merged(current, &row, Some(ts)))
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
            "/v5/market/kline?category=linear&symbol={symbol}&interval={}&limit={}",
            interval(timeframe),
            limit.clamp(1, MAX_CANDLES)
        );
        let result = get(rest, &path).await?;
        let rows = list_of(&result)?;
        parse_candles(&rows, timeframe.ms(), unix_ms())
    }

    /// Bybit answers at most [`HISTORY_PAGE`] bars a request, newest first, ending at `end`
    /// (inclusive), so this pages back from the end. Only closed bars inside the span are kept.
    async fn history_bars(
        &self,
        rest: &Rest,
        symbol: &str,
        start: i64,
        minutes: usize,
        progress: &(dyn Fn(usize) + Send + Sync),
    ) -> Result<Vec<Candle>, String> {
        let end = start + minutes as i64 * 60_000;
        let mut bars = std::collections::BTreeMap::new();
        let mut before = end;
        while before > start {
            let path = format!(
                "/v5/market/kline?category=linear&symbol={symbol}&interval=1&start={start}&end={}&limit={HISTORY_PAGE}",
                before - 1
            );
            let result = get(rest, &path).await?;
            let page = parse_candles(&list_of(&result)?, 60_000, unix_ms())?;
            let Some(oldest) = page.first().map(|c| c.time) else {
                break;
            };
            if oldest >= before {
                return Err("Bybit sent history out of order".into());
            }
            for candle in page {
                if candle.time >= start && candle.time < end && candle.closed {
                    bars.insert(candle.time, candle);
                }
            }
            before = oldest;
            progress((((end - before.max(start)) / 60_000) as usize).min(minutes));
            tokio::time::sleep(HISTORY_PAUSE).await;
        }
        progress(minutes);
        Ok(bars.into_values().collect())
    }

    /// Sorted by symbol.
    async fn instruments(&self, rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
        let rows = instrument_rows(rest).await?;
        let mut specs: Vec<_> = rows.iter().filter_map(parse_instrument).collect();
        specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(specs)
    }

    /// Sorted by symbol.
    async fn market_summary(&self, rest: &Rest) -> Result<Vec<MarketSummary>, String> {
        let (tickers, contracts) = tokio::join!(
            get(rest, "/v5/market/tickers?category=linear"),
            instrument_rows(rest),
        );
        let (tickers, contracts) = (list_of(&tickers?)?, contracts?);
        let by_symbol: HashMap<&str, &Value> = tickers
            .iter()
            .filter_map(|row| Some((row.get("symbol")?.as_str()?, row)))
            .collect();
        let mut rows: Vec<_> = contracts
            .iter()
            .filter_map(|contract| {
                let symbol = parse_instrument(contract)?.symbol;
                let ticker = by_symbol.get(symbol.as_str())?;
                summary_of(symbol, contract, ticker)
            })
            .collect();
        rows.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(rows)
    }
}
