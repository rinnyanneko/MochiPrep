//! Public Bybit USDT-perpetual market data. No API key, ever: every request is an anonymous
//! public one. WebSocket first (`tickers.<SYMBOL>`), REST polling while it is down. Demo
//! accounts use this same mainnet data (bybit-facts: demo public data is mainnet's).
//!
//! It has the shape of `mochi_okx::public::OkxPublicFeed`: two tasks once started (the
//! connection loop and the 5 s REST poll timer, which only polls while the socket is not
//! CONNECTED), quotes and status changes on channels, and the network behind [`Transport`] so
//! tests run the whole feed in memory under tokio's paused clock.
//!
//! Bybit's ticker stream sends one snapshot and then deltas holding only the fields that
//! changed, so every message is merged into what is known about the symbol; a quote needs bid,
//! ask, last and the event time.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use mochi_domain::jsnum::{js_number_string, js_string_to_number};
use mochi_domain::{
    Candle, DataSource, FeedState, FeedStatus, InstrumentSpecification, Quote, Timeframe,
    DEFAULT_SYMBOLS,
};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{interval_at, sleep, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};

pub use crate::client::BoxFuture;
use crate::client::{PUBLIC_REST, PUBLIC_WS_LINEAR};

pub const REST_BASE: &str = PUBLIC_REST;
pub const WS_URL: &str = PUBLIC_WS_LINEAR;
/// The name `/api/state` shows for this feed.
pub const PROVIDER: &str = "Bybit public";

/// Bybit asks for `{"op":"ping"}` every 20 s to keep an idle socket open.
pub const PING_EVERY: Duration = Duration::from_secs(20);
/// No message for this long means the socket is dead even if it never closed.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(30);
pub const REST_POLL_EVERY: Duration = Duration::from_secs(5);
pub const CANDLE_CACHE: Duration = Duration::from_secs(3);
pub const INSTRUMENT_CACHE: Duration = Duration::from_secs(300);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A socket not open by then is dropped and redialled; a hung handshake would never end itself.
pub const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
/// The most candles one call returns, as on OKX; Bybit itself allows 1000.
pub const MAX_CANDLES: usize = 300;
/// Instrument pages are bounded so a server that never empties the cursor cannot hold the call.
const MAX_INSTRUMENT_PAGES: usize = 100;
/// Quotes waiting for the runtime. When it falls this far behind the feed waits for it rather
/// than dropping quotes the paper engine needs.
const QUOTE_QUEUE: usize = 1024;
const TIMEOUT_TEXT: &str = "The operation was aborted due to timeout";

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

fn timeframe_name(timeframe: Timeframe) -> &'static str {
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

/// The wait before reconnect attempt `attempt` (from 0): 1, 2, 4, 8, 16, then 30 s.
pub fn backoff(attempt: u32) -> Duration {
    let ms = 1000u64.saturating_mul(2u64.saturating_pow(attempt));
    Duration::from_millis(ms).min(MAX_BACKOFF)
}

// ---- parsing --------------------------------------------------------------------------------

/// JS `Number(value)` for a JSON value Bybit sent; absent is NaN.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_string_to_number(s),
        Some(_) => f64::NAN,
    }
}

/// A timestamp as a whole number of ms, or `None` for NaN or a fraction.
fn whole_ms(x: f64) -> Option<i64> {
    (x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15).then_some(x as i64)
}

fn js_to_string(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        js_number_string(x)
    }
}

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

/// What is known about one symbol so far, from any message or poll.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Partial {
    pub bid: Option<String>,
    pub ask: Option<String>,
    pub last: Option<String>,
    pub mark: Option<String>,
    pub funding_rate: Option<String>,
    pub next_funding_time: Option<f64>,
    /// The event time, ms.
    pub ts: Option<f64>,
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
    }
}

fn topic(symbol: &str) -> String {
    format!("tickers.{symbol}")
}

fn unix_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

/// An `instruments-info` row to the spec MochiPrep trades under, or `None` for a contract it
/// must not trade: only trading, linear-perpetual, USDT-settled `<BASE>USDT` contracts qualify.
/// Bybit's linear `qty` is in the base coin, so a contract is one base unit (ruling 6).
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
    })
}

// ---- transport ------------------------------------------------------------------------------

/// A byte stream the WebSocket runs over: a TCP connection, or an in-memory pipe in tests.
pub trait Connection: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Connection for T {}

pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// How the feed reaches Bybit.
pub trait Transport: Send + Sync {
    /// An anonymous GET: no credentials, no cookies.
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>>;
    /// A connection to the host and port of `url`, over which the feed opens the WebSocket.
    fn dial(&self, url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>>;
}

/// The real network, with rustls over the Mozilla root store.
pub struct NetTransport {
    client: reqwest::Client,
}

impl NetTransport {
    pub fn new(tls: Arc<rustls::ClientConfig>) -> Self {
        let client = reqwest::Client::builder()
            .use_preconfigured_tls((*tls).clone())
            .no_proxy()
            .build()
            .expect("an HTTP client with a preconfigured TLS config always builds");
        NetTransport { client }
    }
}

impl Transport for NetTransport {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        let request = self.client.get(url);
        Box::pin(async move {
            // The cause can name the URL; the text shown stays fixed.
            let response = request
                .send()
                .await
                .map_err(|_| "fetch failed".to_string())?;
            let status = response.status().as_u16();
            let body = response
                .bytes()
                .await
                .map_err(|_| "fetch failed".to_string())?;
            Ok(HttpReply {
                status,
                body: body.to_vec(),
            })
        })
    }

    fn dial(&self, url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        Box::pin(async move {
            let url = url::Url::parse(&url)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            let host = url
                .host_str()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no host"))?
                .to_string();
            let port = url
                .port_or_known_default()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no port"))?;
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            stream.set_nodelay(true)?;
            Ok(Box::new(stream) as Box<dyn Connection>)
        })
    }
}

// ---- the feed -------------------------------------------------------------------------------

type Socket = WebSocketStream<MaybeTlsStream<Box<dyn Connection>>>;

struct State {
    symbols: Vec<String>,
    partials: HashMap<String, Partial>,
    candle_cache: HashMap<String, (Instant, Vec<Candle>)>,
    instrument_cache: Option<(Instant, Vec<InstrumentSpecification>)>,
    running: bool,
    connection: FeedState,
    detail: Option<String>,
    last_message_at: Option<i64>,
    last_message: Option<Instant>,
    attempts: u32,
    outbox: Option<mpsc::UnboundedSender<String>>,
    tasks: Vec<JoinHandle<()>>,
    quote_tx: Option<mpsc::Sender<Quote>>,
    status_tx: Option<mpsc::UnboundedSender<FeedStatus>>,
}

struct Shared {
    rest_base: String,
    ws_url: String,
    transport: Arc<dyn Transport>,
    tls: Arc<rustls::ClientConfig>,
    state: Mutex<State>,
}

/// The data behind a poisoned lock is still consistent: no update panics halfway.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Public Bybit market data. Dropping it stops the feed.
pub struct BybitPublicFeed {
    shared: Arc<Shared>,
}

impl BybitPublicFeed {
    /// The real network. `rest_base` and `ws_url` are normally [`REST_BASE`] and [`WS_URL`].
    pub fn new(rest_base: &str, ws_url: &str) -> Self {
        let tls = Arc::new(mochi_exchange::http::tls_config());
        let transport = Arc::new(NetTransport::new(tls.clone()));
        Self::build(rest_base, ws_url, transport, tls)
    }

    /// Any transport; tests use an in-memory one.
    pub fn with_transport(rest_base: &str, ws_url: &str, transport: Arc<dyn Transport>) -> Self {
        let tls = Arc::new(mochi_exchange::http::tls_config());
        Self::build(rest_base, ws_url, transport, tls)
    }

    fn build(
        rest_base: &str,
        ws_url: &str,
        transport: Arc<dyn Transport>,
        tls: Arc<rustls::ClientConfig>,
    ) -> Self {
        let state = State {
            symbols: DEFAULT_SYMBOLS.iter().map(|s| s.to_string()).collect(),
            partials: HashMap::new(),
            candle_cache: HashMap::new(),
            instrument_cache: None,
            running: false,
            connection: FeedState::Disconnected,
            detail: None,
            last_message_at: None,
            last_message: None,
            attempts: 0,
            outbox: None,
            tasks: Vec::new(),
            quote_tx: None,
            status_tx: None,
        };
        BybitPublicFeed {
            shared: Arc::new(Shared {
                rest_base: rest_base.to_string(),
                ws_url: ws_url.to_string(),
                transport,
                tls,
                state: Mutex::new(state),
            }),
        }
    }

    /// Every quote from now on, in arrival order. A second call replaces the first receiver.
    pub fn quotes(&self) -> mpsc::Receiver<Quote> {
        let (tx, rx) = mpsc::channel(QUOTE_QUEUE);
        lock(&self.shared.state).quote_tx = Some(tx);
        rx
    }

    /// Every status change from now on. Unbounded: changes are rare, and each one matters to
    /// the web app's feed badge.
    pub fn statuses(&self) -> mpsc::UnboundedReceiver<FeedStatus> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.shared.state).status_tx = Some(tx);
        rx
    }

    /// Connects, polls REST once, and starts the 5 s poll timer. Must run inside tokio.
    pub fn start(&self) {
        let shared = &self.shared;
        {
            let mut state = lock(&shared.state);
            if state.running {
                return;
            }
            state.running = true;
            set_connection(&mut state, FeedState::Connecting, None);
        }
        let connection = tokio::spawn(run_connection(shared.clone()));
        let poller = tokio::spawn(run_poll_timer(shared.clone()));
        lock(&shared.state).tasks = vec![connection, poller];
        tokio::spawn(poll_rest(shared.clone()));
    }

    pub fn stop(&self) {
        let mut state = lock(&self.shared.state);
        state.running = false;
        for task in state.tasks.drain(..) {
            task.abort();
        }
        state.outbox = None;
        set_connection(
            &mut state,
            FeedState::Disconnected,
            Some("Feed stopped".into()),
        );
    }

    pub fn track(&self, symbol: &str) {
        let running = {
            let mut state = lock(&self.shared.state);
            if state.symbols.iter().any(|s| s == symbol) {
                return;
            }
            state.symbols.push(symbol.to_string());
            send_op(&state, "subscribe", symbol);
            state.running
        };
        if running {
            tokio::spawn(poll_rest(self.shared.clone()));
        }
    }

    pub fn untrack(&self, symbol: &str) {
        let mut state = lock(&self.shared.state);
        send_op(&state, "unsubscribe", symbol);
        state.symbols.retain(|s| s != symbol);
        state.partials.remove(symbol);
    }

    /// The latest quote, or `None` until a complete ticker has arrived.
    pub fn get_quote(&self, symbol: &str) -> Option<Quote> {
        let state = lock(&self.shared.state);
        state
            .partials
            .get(symbol)
            .and_then(|partial| build_quote(symbol, partial))
    }

    pub fn status(&self) -> FeedStatus {
        status_of(&lock(&self.shared.state))
    }

    /// Everything that arrives on the socket lands here. Returns the quote it makes, if any.
    pub fn handle_message(&self, raw: &str) -> Option<Quote> {
        handle_message(&self.shared, raw)
    }

    /// One REST poll of every tracked symbol, as the timer runs it.
    pub async fn poll_rest(&self) {
        poll_rest(self.shared.clone()).await;
    }

    /// Oldest first, at most [`MAX_CANDLES`], cached for 3 s per symbol, timeframe and limit.
    pub async fn get_candles(
        &self,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, String> {
        let key = format!("{symbol}:{}:{limit}", timeframe_name(timeframe));
        if let Some((at, candles)) = lock(&self.shared.state).candle_cache.get(&key) {
            if at.elapsed() < CANDLE_CACHE {
                return Ok(candles.clone());
            }
        }
        let path = format!(
            "/v5/market/kline?category=linear&symbol={symbol}&interval={}&limit={}",
            interval(timeframe),
            limit.clamp(1, MAX_CANDLES)
        );
        let result = get(&self.shared, &path).await?;
        let rows = list_of(&result)?;
        let candles = parse_candles(&rows, period_ms(timeframe), unix_ms())?;
        lock(&self.shared.state)
            .candle_cache
            .insert(key, (Instant::now(), candles.clone()));
        Ok(candles)
    }

    /// Everything MochiPrep could trade on Bybit, sorted by symbol and cached for 5 minutes.
    /// Pass `fresh` when the result decides a real spec.
    pub async fn list_instruments(
        &self,
        fresh: bool,
    ) -> Result<Vec<InstrumentSpecification>, String> {
        if !fresh {
            if let Some((at, specs)) = &lock(&self.shared.state).instrument_cache {
                if at.elapsed() < INSTRUMENT_CACHE {
                    return Ok(specs.clone());
                }
            }
        }
        let mut specs = Vec::new();
        let mut cursor = String::new();
        let mut complete = false;
        for _ in 0..MAX_INSTRUMENT_PAGES {
            let mut path = "/v5/market/instruments-info?category=linear&limit=1000".to_string();
            if !cursor.is_empty() {
                path.push_str(&format!("&cursor={}", encode(&cursor)));
            }
            let result = get(&self.shared, &path).await?;
            specs.extend(list_of(&result)?.iter().filter_map(parse_instrument));
            cursor = result
                .get("nextPageCursor")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if cursor.is_empty() {
                complete = true;
                break;
            }
        }
        if !complete {
            return Err("Bybit's instrument list did not end".to_string());
        }
        specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        lock(&self.shared.state).instrument_cache = Some((Instant::now(), specs.clone()));
        Ok(specs)
    }
}

/// A cursor holds characters (`%`, `=`) that must not be read as query syntax.
fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

impl Drop for BybitPublicFeed {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        // The tasks hold their own `Arc<Shared>`; clearing `running` stops one that is past
        // its last await when the abort lands.
        state.running = false;
        state.outbox = None;
        for task in state.tasks.drain(..) {
            task.abort();
        }
    }
}

fn status_of(state: &State) -> FeedStatus {
    FeedStatus {
        source: DataSource::Live,
        provider: PROVIDER.to_string(),
        state: state.connection,
        last_message_at: state.last_message_at,
        detail: state.detail.clone(),
    }
}

fn set_connection(state: &mut State, connection: FeedState, detail: Option<String>) {
    state.connection = connection;
    state.detail = detail;
    if let Some(tx) = &state.status_tx {
        // A closed receiver means nobody listens any more, which is fine.
        let _ = tx.send(status_of(state));
    }
}

fn note_message(state: &mut State) {
    state.last_message_at = Some(unix_ms());
    state.last_message = Some(Instant::now());
}

/// Sends a (un)subscribe for one symbol if a socket is open; otherwise the next open's
/// subscribe covers every tracked symbol.
fn send_op(state: &State, op: &str, symbol: &str) {
    if let Some(outbox) = &state.outbox {
        let _ = outbox.send(json!({ "op": op, "args": [topic(symbol)] }).to_string());
    }
}

fn handle_message(shared: &Shared, raw: &str) -> Option<Quote> {
    let mut state = lock(&shared.state);
    note_message(&mut state);
    let message: Value = serde_json::from_str(raw).ok()?;
    // Pongs and subscribe acknowledgements have no topic.
    let symbol = message
        .get("topic")
        .and_then(Value::as_str)?
        .strip_prefix("tickers.")?;
    let symbol = state.symbols.iter().find(|s| *s == symbol)?.clone();
    let row = message.get("data").filter(|row| row.is_object())?;
    let ts = message.get("ts").map(|ts| js_number(Some(ts)));
    let current = state.partials.get(&symbol).cloned().unwrap_or_default();
    let next = merged(current, row, ts);
    let quote = build_quote(&symbol, &next);
    state.partials.insert(symbol, next);
    quote
}

/// Hands a quote to whoever listens, waiting if the queue is full.
async fn emit_quote(shared: &Shared, quote: Quote) {
    let tx = lock(&shared.state).quote_tx.clone();
    if let Some(tx) = tx {
        let _ = tx.send(quote).await;
    }
}

/// The body of Bybit's `{retCode,retMsg,result,time}` envelope, within 8 s: `result`, with the
/// envelope's `time` copied in as `time` when `result` has none.
async fn get(shared: &Shared, path: &str) -> Result<Value, String> {
    let url = format!("{}{path}", shared.rest_base);
    let reply = match timeout(HTTP_TIMEOUT, shared.transport.get(url)).await {
        Err(_) => return Err(TIMEOUT_TEXT.to_string()),
        Ok(reply) => reply?,
    };
    if !(200..300).contains(&reply.status) {
        return Err(format!("Bybit HTTP {}", reply.status));
    }
    let body: Value = serde_json::from_slice(&reply.body)
        .map_err(|_| "Bybit sent a response that is not JSON".to_string())?;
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

/// The ticker of every tracked symbol, all at once. A symbol whose request fails is skipped
/// until the next poll.
async fn poll_rest(shared: Arc<Shared>) {
    let symbols = lock(&shared.state).symbols.clone();
    let polls = symbols.into_iter().map(|symbol| {
        let shared = shared.clone();
        async move {
            let path = format!("/v5/market/tickers?category=linear&symbol={symbol}");
            let Ok(result) = get(&shared, &path).await else {
                return;
            };
            let Some(row) = result
                .get("list")
                .and_then(|list| list.get(0))
                .filter(|row| row.is_object())
            else {
                return;
            };
            // The REST ticker has no event time of its own: Bybit's envelope time is it.
            let ts = result
                .get("time")
                .map_or(unix_ms() as f64, |t| js_number(Some(t)));
            let quote = {
                let mut state = lock(&shared.state);
                // A pair removed while the poll was in flight stays removed.
                if !state.symbols.contains(&symbol) {
                    return;
                }
                note_message(&mut state);
                let current = state.partials.get(&symbol).cloned().unwrap_or_default();
                let next = merged(current, row, Some(ts));
                let quote = build_quote(&symbol, &next);
                state.partials.insert(symbol, next);
                quote
            };
            if let Some(quote) = quote {
                emit_quote(&shared, quote).await;
            }
        }
    });
    join_all(polls).await;
}

/// Every 5 s, a REST poll while the socket is not CONNECTED. Polls are not awaited: a slow one
/// does not delay the next.
async fn run_poll_timer(shared: Arc<Shared>) {
    let mut timer = interval_at(Instant::now() + REST_POLL_EVERY, REST_POLL_EVERY);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let state = lock(&shared.state);
        // A tick that raced `stop()` must not poll.
        if !state.running {
            return;
        }
        if state.connection != FeedState::Connected {
            drop(state);
            tokio::spawn(poll_rest(shared.clone()));
        }
    }
}

/// Connect, serve the socket until it ends, wait out the backoff, and again, until stopped.
async fn run_connection(shared: Arc<Shared>) {
    loop {
        let reason = match open_socket(&shared).await {
            Ok(socket) => serve_socket(&shared, socket).await,
            Err(reason) => reason.to_string(),
        };
        let delay = {
            let mut state = lock(&shared.state);
            if !state.running {
                return;
            }
            set_connection(
                &mut state,
                FeedState::Degraded,
                Some(format!("{reason}; reconnecting, REST polling meanwhile")),
            );
            let delay = backoff(state.attempts);
            state.attempts += 1;
            delay
        };
        sleep(delay).await;
        let mut state = lock(&shared.state);
        // `stop()` can land while the task is already past the sleep; checking under the lock
        // means a stopped feed never redials.
        if !state.running {
            return;
        }
        set_connection(&mut state, FeedState::Connecting, None);
    }
}

/// Dials and completes the handshake within [`HANDSHAKE_TIMEOUT_MS`], or says why not.
async fn open_socket(shared: &Shared) -> Result<Socket, &'static str> {
    let open = async {
        let stream = shared
            .transport
            .dial(shared.ws_url.clone())
            .await
            .map_err(|_| "WebSocket error")?;
        let connector = Connector::Rustls(shared.tls.clone());
        let (socket, _response) =
            client_async_tls_with_config(shared.ws_url.as_str(), stream, None, Some(connector))
                .await
                .map_err(|_| "WebSocket error")?;
        Ok(socket)
    };
    timeout(Duration::from_millis(HANDSHAKE_TIMEOUT_MS), open)
        .await
        .unwrap_or(Err("WebSocket handshake timed out"))
}

/// Runs an open socket until it closes, fails or falls silent. Returns why it ended.
async fn serve_socket(shared: &Shared, mut socket: Socket) -> String {
    let (outbox, mut frames) = mpsc::unbounded_channel();
    {
        // Under one lock: a pair tracked from here on is subscribed through the outbox, and
        // every pair tracked before is in this first subscribe.
        let mut state = lock(&shared.state);
        if !state.running {
            return "Feed stopped".to_string();
        }
        state.attempts = 0;
        note_message(&mut state);
        let args: Vec<String> = state.symbols.iter().map(|s| topic(s)).collect();
        let _ = outbox.send(json!({ "op": "subscribe", "args": args }).to_string());
        state.outbox = Some(outbox.clone());
        set_connection(&mut state, FeedState::Connected, None);
    }
    let mut ping = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let reason = loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if let Some(quote) = handle_message(shared, text.as_str()) {
                        emit_quote(shared, quote).await;
                    }
                }
                Some(Ok(Message::Binary(_))) => note_message(&mut lock(&shared.state)),
                // Protocol pings are answered by tungstenite.
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Ok(Message::Close(_))) | None => break "Connection closed",
                Some(Err(_)) => break "WebSocket error",
            },
            Some(frame) = frames.recv() => {
                if socket.send(Message::text(frame)).await.is_err() {
                    break "WebSocket error";
                }
            }
            _ = ping.tick() => {
                let silent = lock(&shared.state)
                    .last_message
                    .is_some_and(|at| at.elapsed() > SILENCE_LIMIT);
                if silent {
                    // A dead peer may never take the close frame; do not wait on it for long.
                    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
                    break "Connection closed";
                }
                if socket.send(Message::text(r#"{"op":"ping"}"#)).await.is_err() {
                    break "WebSocket error";
                }
            }
        }
    };
    let mut state = lock(&shared.state);
    if state
        .outbox
        .as_ref()
        .is_some_and(|o| o.same_channel(&outbox))
    {
        state.outbox = None;
    }
    reason.to_string()
}
