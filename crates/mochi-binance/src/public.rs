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
use mochi_domain::{AssetKind, Candle, InstrumentSpecification, MarketSummary, Quote, Timeframe};
use mochi_plugin_sdk::feed::{
    js_number, summary_row, timeframe_name, unix_ms, whole_ms, FeedProtocol, Merge, Rest,
    SummaryFields,
};
use serde_json::{json, Value};

use crate::client::{PUBLIC_REST, PUBLIC_WS};

pub use mochi_plugin_sdk::feed::{
    backoff, build_quote, BoxFuture, Connection, HttpReply, NetTransport, Partial, Transport,
    CANDLE_CACHE, HANDSHAKE_TIMEOUT_MS, HTTP_TIMEOUT, INSTRUMENT_CACHE, MAX_BACKOFF, PING_EVERY,
    REST_POLL_EVERY, SILENCE_LIMIT,
};

pub const REST_BASE: &str = PUBLIC_REST;
pub const WS_URL: &str = PUBLIC_WS;
/// The name `/api/state` shows for this feed.
pub const PROVIDER: &str = "Binance public";
/// The most candles one call returns, as on OKX and Bybit; Binance itself allows 1500.
pub const MAX_CANDLES: usize = 300;
/// The most one-minute bars one `/fapi/v1/klines` request returns.
pub const HISTORY_PAGE: usize = 1500;
/// Between history requests: a page of 1500 costs 10 of the 2400 request weight Binance allows an
/// IP each minute, so one request every 250 ms stays at the limit's edge. Measured on 2026-12-17
/// with this pause: 30 requests took 0.34 s each.
const HISTORY_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
/// The socket with `bookTicker`, and the one with `markPrice` and `ticker`.
const SOCKET_PUBLIC: usize = 0;
const SOCKET_MARKET: usize = 1;
const PATHS: [&str; 2] = ["/public/stream", "/market/stream"];
/// What Binance documents for a symbol without an adjusted funding interval.
const DEFAULT_FUNDING_HOURS: u32 = 8;

/// Public Binance market data. Dropping it stops the feed.
pub type BinancePublicFeed = mochi_plugin_sdk::feed::PublicFeed<BinanceFeed>;

/// Binance's kline interval names, which are MochiPrep's own.
pub fn interval(timeframe: Timeframe) -> &'static str {
    timeframe_name(timeframe)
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

fn text_field(row: &Value, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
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

    /// The stream's slot in `Partial::group_ts`. Each stream keeps its own clock: the mark and
    /// the ticker share a socket, but either can stop while the other goes on.
    fn slot(self) -> usize {
        match self {
            Stream::BookTicker => BOOK,
            Stream::MarkPrice => MARK,
            Stream::Ticker => LAST,
        }
    }
}

const BOOK: usize = 0;
const MARK: usize = 1;
const LAST: usize = 2;

/// The quote's time is the oldest of the streams whose data it holds: a quote whose book is
/// fresh but whose last or mark comes from a stream that stopped must age, not pass as fresh.
/// Bid, ask and last are required, so until the book and the ticker have both been heard there
/// is no time, and so no quote. The mark counts once it has been heard (without it the quote's
/// mark is estimated from the book).
fn quote_time(slots: [Option<f64>; 3], has_mark: bool) -> Option<f64> {
    let (book, last) = (slots[BOOK]?, slots[LAST]?);
    let oldest = book.min(last);
    if has_mark {
        Some(oldest.min(slots[MARK]?))
    } else {
        Some(oldest)
    }
}

/// Merges one stream message into what is known: a field the message does not carry keeps its
/// earlier value. `E` is the event time in ms, kept per stream. A message without a readable
/// event time, or older than the last one taken from its stream (a late message after a
/// reconnect), is not taken at all: a stream's fields and its time always come from the same
/// message.
fn merged(current: Partial, stream: Stream, row: &Value) -> Option<Partial> {
    let event = row
        .get("E")
        .map(|e| js_number(Some(e)))
        .filter(|e| e.is_finite())?;
    let slot = stream.slot();
    if current.group_ts[slot].is_some_and(|seen| event < seen) {
        return None;
    }
    let mut group_ts = current.group_ts;
    group_ts[slot] = Some(event);
    let next = match stream {
        Stream::BookTicker => Partial {
            bid: text_field(row, "b").or(current.bid),
            ask: text_field(row, "a").or(current.ask),
            group_ts,
            ..current
        },
        Stream::Ticker => Partial {
            last: text_field(row, "c").or(current.last),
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
            group_ts,
            ..current
        },
    };
    Some(Partial {
        ts: quote_time(next.group_ts, next.mark.is_some()),
        ..next
    })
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
/// Binance's `contractType` and `underlyingType`: a `PERPETUAL` is crypto (coins and crypto
/// indexes); a `TRADIFI_PERPETUAL` on an equity of any market (`EQUITY`, `HK_EQUITY`, ...) is an
/// equity, on a `COMMODITY` a commodity. Forex, `PREMARKET` (a company not listed yet) and any
/// type not known here are left out.
fn asset_kind(contract: Option<&str>, underlying: Option<&str>) -> Option<AssetKind> {
    match (contract?, underlying.unwrap_or_default()) {
        ("PERPETUAL", _) => Some(AssetKind::Crypto),
        ("TRADIFI_PERPETUAL", "COMMODITY") => Some(AssetKind::Commodity),
        ("TRADIFI_PERPETUAL", u) if u == "EQUITY" || u.ends_with("_EQUITY") => {
            Some(AssetKind::Equity)
        }
        _ => None,
    }
}

pub fn parse_instrument(
    row: &Value,
    funding_hours: &HashMap<String, Option<u32>>,
) -> Option<InstrumentSpecification> {
    let is = |key: &str, want: &str| text_field(row, key).as_deref() == Some(want);
    if !(is("status", "TRADING") && is("quoteAsset", "USDT")) {
        return None;
    }
    let asset_kind = asset_kind(
        text_field(row, "contractType").as_deref(),
        text_field(row, "underlyingType").as_deref(),
    )?;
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
        asset_kind,
    })
}

/// The funding interval of each symbol in a `fundingInfo` answer, `None` where it is not usable.
fn funding_hours(info: Value) -> Result<HashMap<String, Option<u32>>, String> {
    let rows = array_of(info, "funding intervals")?;
    let hours = rows.iter().filter_map(|row| {
        let symbol = text_field(row, "symbol")?;
        Some((symbol, whole_hours(row.get("fundingIntervalHours"))))
    });
    Ok(hours.collect())
}

/// The contracts in an `exchangeInfo` answer.
fn contract_rows(info: &Value) -> Result<&Vec<Value>, String> {
    info.get("symbols")
        .and_then(Value::as_array)
        .ok_or_else(|| "Binance sent no instruments".to_string())
}

fn array_of(body: Value, what: &str) -> Result<Vec<Value>, String> {
    match body {
        Value::Array(rows) => Ok(rows),
        _ => Err(format!("Binance sent no {what}")),
    }
}

/// The rows of an answer about every symbol, by symbol.
fn by_symbol(rows: &[Value]) -> HashMap<&str, &Value> {
    rows.iter()
        .filter_map(|row| Some((row.get("symbol")?.as_str()?, row)))
        .collect()
}

/// A contract's row in the market summary. Its 24-hour answer has no bid or ask, so those come
/// from the book. `quoteVolume` is in USDT.
fn summary_of(
    symbol: String,
    contract: &Value,
    day: &Value,
    book: &Value,
) -> Option<MarketSummary> {
    let fields = SummaryFields {
        last: text_field(day, "lastPrice"),
        bid: text_field(book, "bidPrice"),
        ask: text_field(book, "askPrice"),
        open: text_field(day, "openPrice"),
        high: text_field(day, "highPrice"),
        low: text_field(day, "lowPrice"),
        turnover: text_field(day, "quoteVolume"),
        listed_at: whole_ms(js_number(contract.get("onboardDate"))).filter(|ms| *ms > 0),
    };
    summary_row(symbol, fields)
}

// ---- the feed -------------------------------------------------------------------------------

/// Binance's side of the public feed: `bookTicker` on one socket and `markPrice@1s` and
/// `ticker` on the other, subscribed by `SUBSCRIBE` frames.
#[derive(Default)]
pub struct BinanceFeed;

impl FeedProtocol for BinanceFeed {
    const PROVIDER: &'static str = PROVIDER;
    /// Binance pings us itself and the socket library answers; this is a harmless request that
    /// keeps an idle socket from being closed. Its answer has no `stream`, so it does not count
    /// as data (`is_data`): only market data shows the socket is alive, so a socket that answers
    /// pings but sends no data still trips the silence limit.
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
        let next = merged(current, stream, row)?;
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
        // their times is the quote's, for every stream, so it never looks fresher than its
        // stalest part (and never takes a newer socket time). With no exchange time at all the
        // snapshot is not taken: this machine's clock would make it look fresh.
        let ts = [&book, &price, &premium]
            .into_iter()
            .filter_map(|body| body.get("time").map(|t| js_number(Some(t))))
            .filter(|t| t.is_finite())
            .fold(None, |best: Option<f64>, t| {
                Some(best.map_or(t, |b| b.min(t)))
            })?;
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
                group_ts: [Some(ts); 3],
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
        parse_candles(&rows, timeframe.ms(), unix_ms())
    }

    /// Binance answers at most [`HISTORY_PAGE`] bars a request, oldest first from `startTime`, so
    /// this pages forward. Only closed bars inside the span are kept.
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
        let mut from = start;
        while from < end {
            let path = format!(
                "/fapi/v1/klines?symbol={symbol}&interval=1m&startTime={from}&endTime={}&limit={HISTORY_PAGE}",
                end - 1
            );
            let rows = array_of(rest.get_json(&path, "Binance").await?, "candles")?;
            let page = parse_candles(&rows, 60_000, unix_ms())?;
            let Some(newest) = page.last().map(|c| c.time) else {
                break;
            };
            if newest < from {
                return Err("Binance sent history out of order".into());
            }
            for candle in page {
                if candle.time >= start && candle.time < end && candle.closed {
                    bars.insert(candle.time, candle);
                }
            }
            from = newest + 60_000;
            progress((((from.min(end) - start) / 60_000) as usize).min(minutes));
            tokio::time::sleep(HISTORY_PAUSE).await;
        }
        progress(minutes);
        Ok(bars.into_values().collect())
    }

    /// Sorted by symbol. A failed `fundingInfo` fails the list: guessing 8 h for a symbol
    /// Binance adjusted would misstate its funding.
    async fn instruments(&self, rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
        let (info, funding) = tokio::join!(
            rest.get_json("/fapi/v1/exchangeInfo", "Binance"),
            rest.get_json("/fapi/v1/fundingInfo", "Binance"),
        );
        let info = info?;
        let funding_hours = funding_hours(funding?)?;
        let mut specs: Vec<_> = contract_rows(&info)?
            .iter()
            .filter_map(|row| parse_instrument(row, &funding_hours))
            .collect();
        specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(specs)
    }

    /// Sorted by symbol. The four requests cost 46 of the 2400 request weight Binance allows an
    /// IP each minute (measured on 2026-12-24; `fundingInfo` adds none).
    async fn market_summary(&self, rest: &Rest) -> Result<Vec<MarketSummary>, String> {
        let (days, books, info, funding) = tokio::join!(
            rest.get_json("/fapi/v1/ticker/24hr", "Binance"),
            rest.get_json("/fapi/v1/ticker/bookTicker", "Binance"),
            rest.get_json("/fapi/v1/exchangeInfo", "Binance"),
            rest.get_json("/fapi/v1/fundingInfo", "Binance"),
        );
        let days = array_of(days?, "24-hour prices")?;
        let books = array_of(books?, "bids and asks")?;
        let (days, books) = (by_symbol(&days), by_symbol(&books));
        // A contract without a usable interval is not in `instruments`, so it is not here either.
        let funding_hours = funding_hours(funding?)?;
        let mut rows: Vec<_> = contract_rows(&info?)?
            .iter()
            .filter_map(|contract| {
                let symbol = parse_instrument(contract, &funding_hours)?.symbol;
                let day = days.get(symbol.as_str())?;
                let book = books.get(symbol.as_str())?;
                summary_of(symbol, contract, day, book)
            })
            .collect();
        rows.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(rows)
    }
}
