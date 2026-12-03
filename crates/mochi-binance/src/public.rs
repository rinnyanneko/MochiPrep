//! Public Binance USDⓈ-M market data. No API key, ever: every request is an anonymous public
//! one. WebSocket first, REST polling while it is down. Demo accounts use this same mainnet
//! data (ruling 10; whether Demo prices match is UNCONFIRMED).
//!
//! The connection lifecycle, reconnects, status and REST polling are the shared driver in
//! `mochi_plugin_sdk::feed`; this module is what is Binance's own.
//!
//! Binance splits its public streams over two endpoints (the legacy combined one was retired on
//! 2026-04-23), so the feed keeps two sockets: `/public/stream` carries `bookTicker` (bid and
//! ask), `/market/stream` carries `markPrice@1s` (mark, funding) and `ticker` (last). Each
//! message holds only its own fields, so every one is merged into what is known about the
//! symbol; a quote needs bid, ask, last and an event time.

use std::collections::HashMap;

use mochi_domain::jsnum::js_string_to_number;
use mochi_domain::{Candle, DataSource, InstrumentSpecification, Quote, Timeframe};
use mochi_plugin_sdk::feed::{
    js_number, js_to_string, unix_ms, whole_ms, FeedProtocol, Merge, Rest,
};
use serde_json::{json, Value};

use crate::client::{PUBLIC_REST, PUBLIC_WS};

pub use mochi_plugin_sdk::feed::{
    backoff, BoxFuture, Connection, HttpReply, NetTransport, Partial, Transport, CANDLE_CACHE,
    HANDSHAKE_TIMEOUT_MS, HTTP_TIMEOUT, INSTRUMENT_CACHE, MAX_BACKOFF, PING_EVERY, REST_POLL_EVERY,
    SILENCE_LIMIT,
};

pub const REST_BASE: &str = PUBLIC_REST;
pub const WS_URL: &str = PUBLIC_WS;
/// The name `/api/state` shows for this feed.
pub const PROVIDER: &str = "Binance public";
/// The most candles one call returns, as on OKX and Bybit; Binance itself allows 1500.
pub const MAX_CANDLES: usize = 300;
/// The socket with `bookTicker`, and the one with `markPrice` and `ticker`.
const SOCKET_PUBLIC: usize = 0;
const SOCKET_MARKET: usize = 1;
const PATHS: [&str; 2] = ["/public/stream", "/market/stream"];
/// What Binance documents for a symbol without an adjusted funding interval.
const DEFAULT_FUNDING_HOURS: u32 = 8;

/// Public Binance market data. Dropping it stops the feed.
pub type BinancePublicFeed = mochi_plugin_sdk::feed::PublicFeed<BinanceFeed>;

/// Binance's kline interval names.
pub fn interval(timeframe: Timeframe) -> &'static str {
    match timeframe {
        Timeframe::M1 => "1m",
        Timeframe::M5 => "5m",
        Timeframe::M15 => "15m",
        Timeframe::H1 => "1h",
        Timeframe::H4 => "4h",
    }
}

fn period_ms(timeframe: Timeframe) -> i64 {
    match timeframe {
        Timeframe::M1 => 60_000,
        Timeframe::M5 => 5 * 60_000,
        Timeframe::M15 => 15 * 60_000,
        Timeframe::H1 => 60 * 60_000,
        Timeframe::H4 => 240 * 60_000,
    }
}

// ---- parsing --------------------------------------------------------------------------------

/// `/fapi/v1/klines` rows, oldest first as Binance sends them: `[openTime, open, high, low,
/// close, volume, closeTime, ...]`, volume in the base asset. A bar is closed once its period
/// has ended by `now_ms`. A row without a usable time is refused rather than given one.
pub fn parse_candles(rows: &[Value], period_ms: i64, now_ms: i64) -> Result<Vec<Candle>, String> {
    rows.iter()
        .map(|row| {
            let cell = |i: usize| row.get(i);
            let time = whole_ms(js_number(cell(0)))
                .ok_or_else(|| "Binance sent a candle without a valid time".to_string())?;
            Ok(Candle {
                time,
                open: js_number(cell(1)),
                high: js_number(cell(2)),
                low: js_number(cell(3)),
                close: js_number(cell(4)),
                volume: js_number(cell(5)),
                closed: time + period_ms <= now_ms,
            })
        })
        .collect()
}

/// A quote once bid, ask, last and a timestamp are all known. Without a mark price the mark is
/// the bid/ask mid, flagged `mark_estimated`.
pub fn build_quote(symbol: &str, p: &Partial) -> Option<Quote> {
    let text = |v: &Option<String>| v.as_ref().filter(|t| !t.is_empty()).cloned();
    let (bid, ask, last) = (text(&p.bid)?, text(&p.ask)?, text(&p.last)?);
    let ts = p.ts.filter(|ts| *ts != 0.0).and_then(whole_ms)?;
    let mark = text(&p.mark);
    let mid = (js_string_to_number(&bid) + js_string_to_number(&ask)) / 2.0;
    Some(Quote {
        source: DataSource::Live,
        symbol: symbol.to_string(),
        mark_estimated: mark.is_none(),
        mark: mark.unwrap_or_else(|| js_to_string(mid)),
        bid,
        ask,
        last,
        funding_rate: text(&p.funding_rate),
        next_funding_time: p.next_funding_time.filter(|t| *t != 0.0).and_then(whole_ms),
        ts,
    })
}

fn text_field(row: &Value, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// The later of two event times: a message that is late on its socket must not move a group
/// back.
fn latest(current: Option<f64>, event: Option<f64>) -> Option<f64> {
    match (current, event) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => Some(a.max(b)),
        (_, Some(b)) if b.is_finite() => Some(b),
        (current, _) => current,
    }
}

/// Which stream a combined-stream message came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stream {
    BookTicker,
    MarkPrice,
    Ticker,
}

impl Stream {
    /// From a stream name such as `btcusdt@markPrice@1s`.
    fn of(name: &str) -> Option<Stream> {
        match name.split('@').nth(1)? {
            "bookTicker" => Some(Stream::BookTicker),
            "markPrice" => Some(Stream::MarkPrice),
            "ticker" => Some(Stream::Ticker),
            _ => None,
        }
    }
}

/// The two groups whose clocks move separately: the book (its own socket), and the market
/// (mark, funding and last, on the other).
const BOOK: usize = 0;
const MARKET: usize = 1;

/// The quote's time is the older group's: a quote whose book is fresh but whose last, mark and
/// funding come from a quiet socket must age, not pass as fresh. Until both groups have been
/// heard there is no time, and so no quote.
fn quote_time(groups: [Option<f64>; 2]) -> Option<f64> {
    match groups {
        [Some(book), Some(market)] => Some(book.min(market)),
        _ => None,
    }
}

/// Merges one stream message into what is known: a field the message does not carry keeps its
/// earlier value. `E` is the event time in ms, kept per group.
fn merged(current: Partial, stream: Stream, row: &Value) -> Partial {
    let event = row.get("E").map(|e| js_number(Some(e)));
    let group = if stream == Stream::BookTicker {
        BOOK
    } else {
        MARKET
    };
    let mut group_ts = current.group_ts;
    group_ts[group] = latest(group_ts[group], event);
    let ts = quote_time(group_ts);
    match stream {
        Stream::BookTicker => Partial {
            bid: text_field(row, "b").or(current.bid),
            ask: text_field(row, "a").or(current.ask),
            ts,
            group_ts,
            ..current
        },
        Stream::Ticker => Partial {
            last: text_field(row, "c").or(current.last),
            ts,
            group_ts,
            ..current
        },
        Stream::MarkPrice => Partial {
            mark: text_field(row, "p").or(current.mark),
            funding_rate: text_field(row, "r").or(current.funding_rate),
            next_funding_time: row
                .get("T")
                .map(|t| js_number(Some(t)))
                .or(current.next_funding_time),
            ts,
            group_ts,
            ..current
        },
    }
}

fn whole_hours(value: Option<&Value>) -> Option<u32> {
    let hours = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => Some(js_string_to_number(s)),
        _ => None,
    }?;
    (hours.is_finite() && (1.0..=24.0).contains(&hours) && hours.fract() == 0.0)
        .then_some(hours as u32)
}

/// The value of the first filter of `kind` in an exchangeInfo row.
fn filter_field(row: &Value, kind: &str, key: &str) -> Option<String> {
    row.get("filters")?
        .as_array()?
        .iter()
        .find(|f| f.get("filterType").and_then(Value::as_str) == Some(kind))
        .and_then(|f| text_field(f, key))
}

/// An `exchangeInfo` row to the spec MochiPrep trades under, or `None` for a contract it must
/// not trade: only trading, perpetual, USDT-quoted `<BASE>USDT` contracts qualify. Binance's
/// `quantity` is in the base asset, so a contract is one base unit.
///
/// The spec is partial (ruling 7): max leverage and maintenance margin are per account and have
/// no public source, so they are `0` and empty here, which the server never treats as tradable
/// until the signed bracket read fills them in. `funding_hours` is the adjusted interval of
/// each symbol Binance lists in `fundingInfo`; the rest are 8 h.
pub fn parse_instrument(
    row: &Value,
    funding_hours: &HashMap<String, Option<u32>>,
) -> Option<InstrumentSpecification> {
    let is = |key: &str, want: &str| text_field(row, key).as_deref() == Some(want);
    if !(is("status", "TRADING") && is("contractType", "PERPETUAL") && is("quoteAsset", "USDT")) {
        return None;
    }
    let symbol = text_field(row, "symbol")?;
    let base = symbol.strip_suffix("USDT")?.to_string();
    if base.is_empty()
        || !base
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return None;
    }
    let step = filter_field(row, "LOT_SIZE", "stepSize")?;
    let min_quantity = filter_field(row, "LOT_SIZE", "minQty")?;
    let price_tick = filter_field(row, "PRICE_FILTER", "tickSize")?;
    // A symbol Binance adjusted but gave no usable interval is left out: 8 h would misstate it.
    let funding_interval_hours = match funding_hours.get(&symbol) {
        None => DEFAULT_FUNDING_HOURS,
        Some(hours) => (*hours)?,
    };
    Some(InstrumentSpecification {
        symbol,
        market_type: "CRYPTO_PERP".to_string(),
        base_currency: base,
        quote_currency: "USDT".to_string(),
        settlement_currency: "USDT".to_string(),
        contract_size: "1".to_string(),
        quantity_step: step.clone(),
        min_quantity,
        price_tick,
        max_leverage: 0,
        maintenance_margin_rate: String::new(),
        funding_interval_hours,
        venue_contract_value: "1".to_string(),
        venue_lot_size: step,
    })
}

fn array_of(body: Value, what: &str) -> Result<Vec<Value>, String> {
    match body {
        Value::Array(rows) => Ok(rows),
        _ => Err(format!("Binance sent no {what}")),
    }
}

// ---- the feed -------------------------------------------------------------------------------

/// Binance's side of the public feed: `bookTicker` on one socket and `markPrice@1s` and
/// `ticker` on the other, subscribed by `SUBSCRIBE` frames.
#[derive(Default)]
pub struct BinanceFeed;

impl FeedProtocol for BinanceFeed {
    const PROVIDER: &'static str = PROVIDER;
    /// Binance pings us itself and the socket library answers; this is a harmless request whose
    /// answer shows the socket is alive, and it keeps an idle one from being closed.
    const PING: &'static str = r#"{"method":"LIST_SUBSCRIPTIONS","id":2}"#;
    const SOCKETS: usize = 2;

    /// Acknowledgements and `LIST_SUBSCRIPTIONS` answers have no `stream`.
    fn is_data(&self, raw: &str) -> bool {
        serde_json::from_str::<Value>(raw).is_ok_and(|message| message.get("stream").is_some())
    }

    fn subscription(&self, symbol: &str) -> Vec<Value> {
        (0..Self::SOCKETS)
            .flat_map(|socket| self.socket_subscription(socket, symbol))
            .collect()
    }

    fn socket_url(&self, base: &str, socket: usize) -> String {
        format!("{}{}", base.trim_end_matches('/'), PATHS[socket])
    }

    /// Stream names are lower-case symbols.
    fn socket_subscription(&self, socket: usize, symbol: &str) -> Vec<Value> {
        let s = symbol.to_ascii_lowercase();
        match socket {
            SOCKET_PUBLIC => vec![json!(format!("{s}@bookTicker"))],
            SOCKET_MARKET => vec![
                json!(format!("{s}@markPrice@1s")),
                json!(format!("{s}@ticker")),
            ],
            _ => Vec::new(),
        }
    }

    fn frame(&self, op: &str, args: Vec<Value>) -> String {
        json!({ "method": op.to_ascii_uppercase(), "params": args, "id": 1 }).to_string()
    }

    fn on_message(
        &self,
        raw: &str,
        symbols: &[String],
        partials: &mut HashMap<String, Partial>,
    ) -> Option<Quote> {
        let message: Value = serde_json::from_str(raw).ok()?;
        // Acknowledgements and list answers have no stream.
        let stream = Stream::of(message.get("stream").and_then(Value::as_str)?)?;
        let row = message.get("data").filter(|row| row.is_object())?;
        let symbol = symbols
            .iter()
            .find(|s| Some(s.as_str()) == row.get("s").and_then(Value::as_str))?
            .clone();
        let current = partials.get(&symbol).cloned().unwrap_or_default();
        let next = merged(current, stream, row);
        let quote = build_quote(&symbol, &next);
        partials.insert(symbol, next);
        quote
    }

    fn build_quote(&self, symbol: &str, partial: &Partial) -> Option<Quote> {
        build_quote(symbol, partial)
    }

    /// The book, the last price and the mark price, all three or the symbol is skipped until
    /// the next poll.
    async fn poll(&self, rest: &Rest, symbol: &str) -> Option<Merge> {
        let book_path = format!("/fapi/v1/ticker/bookTicker?symbol={symbol}");
        let price_path = format!("/fapi/v1/ticker/price?symbol={symbol}");
        let premium_path = format!("/fapi/v1/premiumIndex?symbol={symbol}");
        let (book, price, premium) = tokio::join!(
            rest.get_json(&book_path, "Binance"),
            rest.get_json(&price_path, "Binance"),
            rest.get_json(&premium_path, "Binance"),
        );
        let (book, price, premium) = (book.ok()?, price.ok()?, premium.ok()?);
        if !(book.is_object() && price.is_object() && premium.is_object()) {
            return None;
        }
        // The three answers are one snapshot that replaces what the sockets left. The OLDEST of
        // their times is the quote's, for both groups, so it never looks fresher than its
        // stalest part (and never takes a newer socket time).
        let ts = [&book, &price, &premium]
            .into_iter()
            .filter_map(|body| body.get("time").map(|t| js_number(Some(t))))
            .filter(|t| t.is_finite())
            .fold(None, |best: Option<f64>, t| {
                Some(best.map_or(t, |b| b.min(t)))
            })
            .unwrap_or(unix_ms() as f64);
        Some(Box::new(move |current: Partial| {
            let next = Partial {
                bid: text_field(&book, "bidPrice").or(current.bid),
                ask: text_field(&book, "askPrice").or(current.ask),
                last: text_field(&price, "price").or(current.last),
                mark: text_field(&premium, "markPrice").or(current.mark),
                funding_rate: text_field(&premium, "lastFundingRate").or(current.funding_rate),
                next_funding_time: premium
                    .get("nextFundingTime")
                    .map(|t| js_number(Some(t)))
                    .or(current.next_funding_time),
                ts: Some(ts),
                group_ts: [Some(ts), Some(ts)],
            };
            Some(next)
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
            "/fapi/v1/klines?symbol={symbol}&interval={}&limit={}",
            interval(timeframe),
            limit.clamp(1, MAX_CANDLES)
        );
        let rows = array_of(rest.get_json(&path, "Binance").await?, "candles")?;
        parse_candles(&rows, period_ms(timeframe), unix_ms())
    }

    /// Sorted by symbol. A failed `fundingInfo` fails the list: guessing 8 h for a symbol
    /// Binance adjusted would misstate its funding.
    async fn instruments(&self, rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
        let (info, funding) = tokio::join!(
            rest.get_json("/fapi/v1/exchangeInfo", "Binance"),
            rest.get_json("/fapi/v1/fundingInfo", "Binance"),
        );
        let info = info?;
        let funding = array_of(funding?, "funding intervals")?;
        let funding_hours: HashMap<String, Option<u32>> = funding
            .iter()
            .filter_map(|row| {
                Some((
                    text_field(row, "symbol")?,
                    whole_hours(row.get("fundingIntervalHours")),
                ))
            })
            .collect();
        let rows = info
            .get("symbols")
            .and_then(Value::as_array)
            .ok_or_else(|| "Binance sent no instruments".to_string())?;
        let mut specs: Vec<_> = rows
            .iter()
            .filter_map(|row| parse_instrument(row, &funding_hours))
            .collect();
        specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(specs)
    }
}
