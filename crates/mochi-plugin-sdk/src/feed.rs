//! The public market-data feed every exchange plugin runs: a port of the driver in
//! `OkxMarketData` (packages/market-data/src/okx.ts). No API key, ever: every request is an
//! anonymous public one. WebSocket first, REST polling while it is down.
//!
//! The feed runs two tasks once started: the connection loop (connect, subscribe, read, ping,
//! reconnect with backoff) and the 5 s REST poll timer, which only polls while the socket is not
//! CONNECTED. Quotes and status changes go out on the channels from [`PublicFeed::quotes`] and
//! [`PublicFeed::statuses`].
//!
//! What differs per exchange (the subscription arguments, the keep-alive frame, how a message or
//! a REST answer becomes a quote, candles and instruments) is a [`FeedProtocol`]. The network
//! sits behind [`Transport`], so tests can run the whole feed against an in-process fake under
//! tokio's paused clock without waiting on a real socket.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use mochi_decimal::Dec;
use mochi_domain::jsnum::{js_number_string, js_string_to_number};
use mochi_domain::{
    Candle, DataSource, FeedState, FeedStatus, InstrumentSpecification, MarketSummary, Quote,
    Timeframe, DEFAULT_SYMBOLS,
};
pub use mochi_exchange::http::HttpReply;
use mochi_exchange::http::TIMEOUT_TEXT;
pub use mochi_exchange::venue::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{interval_at, sleep, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};

/// Both exchanges ask for a keep-alive every 20 s to keep an idle socket open.
pub const PING_EVERY: Duration = Duration::from_secs(20);
/// No message for this long means the socket is dead even if it never closed.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(30);
pub const REST_POLL_EVERY: Duration = Duration::from_secs(5);
pub const CANDLE_CACHE: Duration = Duration::from_secs(3);
pub const INSTRUMENT_CACHE: Duration = Duration::from_secs(300);
/// Reading a whole market is the feed's costliest request, and a day's turnover hardly moves in
/// a minute.
pub const MARKET_SUMMARY_CACHE: Duration = Duration::from_secs(60);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A socket not open by then is dropped and redialled; a hung handshake would never end itself.
pub const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
/// Node's `AbortSignal.timeout(8_000)` on every REST request, body included.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
/// Quotes waiting for the runtime. When it falls this far behind the feed waits for it rather
/// than dropping quotes the paper engine needs.
const QUOTE_QUEUE: usize = 1024;

/// The wait before reconnect attempt `attempt` (from 0): 1, 2, 4, 8, 16, then 30 s.
pub fn backoff(attempt: u32) -> Duration {
    let ms = 1000u64.saturating_mul(2u64.saturating_pow(attempt));
    Duration::from_millis(ms).min(MAX_BACKOFF)
}

// ---- parsing helpers ------------------------------------------------------------------------

/// JS `Number(value)` for a JSON value an exchange sent; absent is NaN, as `Number(undefined)`.
pub fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_string_to_number(s),
        Some(_) => f64::NAN,
    }
}

/// A timestamp as a whole number of ms, or `None` where JS would hold NaN or a fraction.
pub fn whole_ms(x: f64) -> Option<i64> {
    (x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15).then_some(x as i64)
}

/// JS `Number.prototype.toString` for any double, NaN and infinities included.
pub fn js_to_string(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        js_number_string(x)
    }
}

/// MochiPrep's name for a timeframe, as the TS cache key writes it.
pub fn timeframe_name(timeframe: Timeframe) -> &'static str {
    match timeframe {
        Timeframe::M1 => "1m",
        Timeframe::M5 => "5m",
        Timeframe::M15 => "15m",
        Timeframe::H1 => "1h",
        Timeframe::H4 => "4h",
    }
}

pub fn unix_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

/// What is known about one symbol so far, from any channel or poll. Absent fields are
/// `undefined` in Node; how a present empty string counts is the exchange's own rule.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Partial {
    pub bid: Option<String>,
    pub ask: Option<String>,
    pub last: Option<String>,
    pub mark: Option<String>,
    pub funding_rate: Option<String>,
    /// `Number(fundingTime)`, NaN included.
    pub next_funding_time: Option<f64>,
    /// The event time, `Number(ts)`, NaN included.
    pub ts: Option<f64>,
    /// Event times of the streams whose clocks move separately, for an exchange that splits its
    /// quote over several streams (Binance: book, mark, last). Unused by the others.
    pub group_ts: [Option<f64>; 3],
}

/// A quote once bid, ask, last and a timestamp are all known. Without a mark price the mark is
/// the bid/ask mid, flagged `mark_estimated`. A present empty string counts as missing, as on
/// Binance and Bybit; OKX keeps its own rule.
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

/// What an exchange said about one contract, before [`summary_row`] decides whether it is
/// enough.
#[derive(Debug, Clone, Default)]
pub struct SummaryFields {
    pub last: Option<String>,
    pub bid: Option<String>,
    pub ask: Option<String>,
    pub open: Option<String>,
    pub high: Option<String>,
    pub low: Option<String>,
    /// In USDT.
    pub turnover: Option<String>,
    /// ms. `None` is kept: the core decides what an unknown listing time means.
    pub listed_at: Option<i64>,
}

/// The longest price or turnover a row may hold. The core stops a plugin whose answer is too long
/// for one line, and with it every other request in flight, so no number may grow without end.
const MAX_NUMBER_TEXT: usize = 64;

/// A row of the market summary, or `None` when a price or the turnover is missing or unusable,
/// or the prices contradict each other: a contract is left out rather than given a guess. A
/// turnover of zero is a contract nobody traded, and is kept.
pub fn summary_row(symbol: String, fields: SummaryFields) -> Option<MarketSummary> {
    let read = |text: Option<String>| {
        let text = text.filter(|t| t.len() <= MAX_NUMBER_TEXT)?;
        let value = Dec::parse(&text).ok().filter(|v| !v.is_negative())?;
        Some((text, value))
    };
    let price = |text| read(text).filter(|(_, value)| !value.is_zero());
    let (last, _) = price(fields.last)?;
    let (bid, bid_value) = price(fields.bid)?;
    let (ask, ask_value) = price(fields.ask)?;
    let (open_24h, _) = price(fields.open)?;
    let (high_24h, high_value) = price(fields.high)?;
    let (low_24h, low_value) = price(fields.low)?;
    let (turnover_24h, _) = read(fields.turnover)?;
    if ask_value.lt(&bid_value) || high_value.lt(&low_value) {
        return None;
    }
    Some(MarketSummary {
        symbol,
        last,
        bid,
        ask,
        open_24h,
        high_24h,
        low_24h,
        turnover_24h,
        listed_at: fields.listed_at,
    })
}

/// How one REST poll changes a symbol's [`Partial`]: applied under the feed's lock to what is
/// known then. `None` keeps nothing.
pub type Merge = Box<dyn FnOnce(Partial) -> Option<Partial> + Send>;

/// One exchange's public market data: everything the shared driver cannot know.
pub trait FeedProtocol: Default + Send + Sync + 'static {
    /// The name `/api/state` shows for this feed.
    const PROVIDER: &'static str;
    /// Whether a text message carries market data, as opposed to an acknowledgement or a
    /// keep-alive answer. Only data counts as the socket being alive, so a socket that answers
    /// pings but delivers nothing still goes silent. Every message counts by default.
    fn is_data(&self, _raw: &str) -> bool {
        true
    }

    /// The text frame that keeps the exchange from closing an idle socket.
    const PING: &'static str;

    /// How many WebSockets the feed keeps open. An exchange that splits its public streams over
    /// several endpoints (Binance) sets this above one; every other exchange has one.
    const SOCKETS: usize = 1;

    /// The `args` of a `{"op":"subscribe"|"unsubscribe","args":[...]}` frame for one symbol.
    fn subscription(&self, symbol: &str) -> Vec<Value>;

    /// The URL of socket `socket` (from 0), given the base the feed was built with. One socket
    /// dials the base as it is.
    fn socket_url(&self, base: &str, _socket: usize) -> String {
        base.to_string()
    }

    /// The `args` socket `socket` takes for one symbol; none when that socket carries nothing
    /// for it. One socket takes all of [`FeedProtocol::subscription`].
    fn socket_subscription(&self, _socket: usize, symbol: &str) -> Vec<Value> {
        self.subscription(symbol)
    }

    /// The text frame that (un)subscribes `args`; `op` is `subscribe` or `unsubscribe`.
    fn frame(&self, op: &str, args: Vec<Value>) -> String {
        json!({ "op": op, "args": args }).to_string()
    }

    /// One text message from the socket: merges what it says into `partials` (only for a
    /// symbol in `symbols`) and returns the quote it makes, if any.
    fn on_message(
        &self,
        raw: &str,
        symbols: &[String],
        partials: &mut HashMap<String, Partial>,
    ) -> Option<Quote>;

    /// A quote from what is known, once enough is.
    fn build_quote(&self, symbol: &str, partial: &Partial) -> Option<Quote>;

    /// The REST requests for one symbol's quote. `None` (a failed request) skips the symbol
    /// until the next poll.
    fn poll(&self, rest: &Rest, symbol: &str) -> impl Future<Output = Option<Merge>> + Send;

    /// Oldest first, at most the exchange's page.
    fn candles(
        &self,
        rest: &Rest,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Candle>, String>> + Send;

    /// Everything MochiPrep could trade on the exchange.
    fn instruments(
        &self,
        rest: &Rest,
    ) -> impl Future<Output = Result<Vec<InstrumentSpecification>, String>> + Send;

    /// Closed one-minute bars for replay. An exchange without them never has this called: its
    /// plugin refuses the request first (`serve::Exchange::NO_HISTORY`).
    fn history_bars(
        &self,
        _rest: &Rest,
        _symbol: &str,
        _start: i64,
        _minutes: usize,
        _progress: &(dyn Fn(usize) + Send + Sync),
    ) -> impl Future<Output = Result<Vec<Candle>, String>> + Send {
        async { Err(format!("{} serves no replay history", Self::PROVIDER)) }
    }

    /// One row per contract MochiPrep could trade, from [`summary_row`]. An exchange without it
    /// leaves `feed.market_summary` out of its manifest, and is not asked.
    fn market_summary(
        &self,
        _rest: &Rest,
    ) -> impl Future<Output = Result<Vec<MarketSummary>, String>> + Send {
        async { Err(format!("{} has no market summary", Self::PROVIDER)) }
    }
}

// ---- transport ------------------------------------------------------------------------------

/// A byte stream the WebSocket runs over: a TCP connection, or an in-memory pipe in tests.
pub trait Connection: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Connection for T {}

/// How the feed reaches the exchange. Errors are the text a failed `fetch` gives in Node.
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
            // Node's fetch ignores proxy variables; so does this.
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
            // Node's undici says only "fetch failed", and so does this: the cause can include the
            // URL, which is harmless here, but the text the web app shows stays the same.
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

/// The exchange's public REST host, for a [`FeedProtocol`]'s requests.
pub struct Rest {
    base: String,
    transport: Arc<dyn Transport>,
}

impl Rest {
    /// The JSON body of `GET {base}{path}` within 8 s. `exchange` names the exchange in the
    /// error texts ("OKX HTTP 503"); the envelope inside is the protocol's to read.
    pub async fn get_json(&self, path: &str, exchange: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.base);
        let reply = match timeout(HTTP_TIMEOUT, self.transport.get(url)).await {
            Err(_) => return Err(TIMEOUT_TEXT.to_string()),
            Ok(reply) => reply?,
        };
        if !(200..300).contains(&reply.status) {
            return Err(format!("{exchange} HTTP {}", reply.status));
        }
        serde_json::from_slice(&reply.body)
            .map_err(|_| format!("{exchange} sent a response that is not JSON"))
    }
}

// ---- the feed -------------------------------------------------------------------------------

type Socket = WebSocketStream<MaybeTlsStream<Box<dyn Connection>>>;

struct State {
    /// Tracked symbols in insertion order, like Node's Set.
    symbols: Vec<String>,
    partials: HashMap<String, Partial>,
    candle_cache: HashMap<String, (Instant, Vec<Candle>)>,
    instrument_cache: Option<(Instant, Vec<InstrumentSpecification>)>,
    running: bool,
    /// Moves on at every stop, so a REST poll or a task still running from before it never
    /// lands: every task carries the generation it was started in.
    generation: u64,
    connection: FeedState,
    detail: Option<String>,
    /// Wall clock, for `status()`.
    last_message_at: Option<i64>,
    /// Monotonic, for the silence check.
    last_message: Option<Instant>,
    /// Per socket: reconnect attempts since its last successful open.
    attempts: Vec<u32>,
    /// Per socket: text frames for the open socket. `None` while it is not open.
    outboxes: Vec<Option<mpsc::UnboundedSender<String>>>,
    /// Per socket: whether it is open and subscribed. The feed is CONNECTED when all are.
    socket_up: Vec<bool>,
    /// Per socket: when it last received anything, for the silence check of a feed with
    /// several sockets (one dead socket must not hide behind a live one or a REST poll).
    socket_seen: Vec<Option<Instant>>,
    tasks: Vec<JoinHandle<()>>,
    quote_tx: Option<mpsc::Sender<Quote>>,
    status_tx: Option<mpsc::UnboundedSender<FeedStatus>>,
}

struct Shared<P> {
    protocol: P,
    rest: Rest,
    ws_url: String,
    tls: Arc<rustls::ClientConfig>,
    state: Mutex<State>,
    /// The last read and when it ended. Apart from `state`, whose lock is never held across an
    /// await: this one is, so whoever asks during a read waits for it and shares its answer.
    market_summary: tokio::sync::Mutex<Option<(Instant, SummaryAnswer)>>,
}

type SummaryAnswer = Result<Vec<MarketSummary>, String>;

/// The data behind a poisoned lock is still consistent: no update panics halfway.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One exchange's public market data. Dropping it stops the feed.
pub struct PublicFeed<P: FeedProtocol> {
    shared: Arc<Shared<P>>,
}

impl<P: FeedProtocol> PublicFeed<P> {
    /// The real network, with rustls over the Mozilla roots for both REST and the WebSocket.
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
            generation: 0,
            connection: FeedState::Disconnected,
            detail: None,
            last_message_at: None,
            last_message: None,
            attempts: vec![0; P::SOCKETS],
            outboxes: vec![None; P::SOCKETS],
            socket_up: vec![false; P::SOCKETS],
            socket_seen: vec![None; P::SOCKETS],
            tasks: Vec::new(),
            quote_tx: None,
            status_tx: None,
        };
        PublicFeed {
            shared: Arc::new(Shared {
                protocol: P::default(),
                rest: Rest {
                    base: rest_base.to_string(),
                    transport,
                },
                ws_url: ws_url.to_string(),
                tls,
                state: Mutex::new(state),
                market_summary: tokio::sync::Mutex::new(None),
            }),
        }
    }

    /// Every quote from now on, in arrival order (Node's `onQuote`). A second call replaces the
    /// first receiver, which then ends.
    pub fn quotes(&self) -> mpsc::Receiver<Quote> {
        let (tx, rx) = mpsc::channel(QUOTE_QUEUE);
        lock(&self.shared.state).quote_tx = Some(tx);
        rx
    }

    /// Every status change from now on (Node's `onStatus`). Unbounded: changes are rare, and
    /// each one matters to the web app's feed badge.
    pub fn statuses(&self) -> mpsc::UnboundedReceiver<FeedStatus> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.shared.state).status_tx = Some(tx);
        rx
    }

    /// Connects, polls REST once, and starts the 5 s poll timer. Must run inside tokio. A
    /// feed already running is left as it is.
    pub fn start(&self) {
        let shared = &self.shared;
        let generation = {
            let mut state = lock(&shared.state);
            if state.running {
                return;
            }
            state.running = true;
            set_connection::<P>(&mut state, FeedState::Connecting, None);
            state.generation
        };
        let mut tasks: Vec<JoinHandle<()>> = (0..P::SOCKETS)
            .map(|socket| tokio::spawn(run_connection(shared.clone(), socket, generation)))
            .collect();
        tasks.push(tokio::spawn(run_poll_timer(shared.clone(), generation)));
        install_tasks(&shared.state, generation, tasks);
        tokio::spawn(poll_rest(shared.clone()));
    }

    pub fn stop(&self) {
        let mut state = lock(&self.shared.state);
        state.running = false;
        state.generation += 1;
        for task in state.tasks.drain(..) {
            task.abort();
        }
        // Dropping the outboxes and the aborted tasks' sockets closes the connections.
        state.outboxes.iter_mut().for_each(|outbox| *outbox = None);
        state.socket_up.iter_mut().for_each(|up| *up = false);
        set_connection::<P>(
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
            send_op(&self.shared, &state, "subscribe", symbol);
            state.running
        };
        if running {
            tokio::spawn(poll_rest(self.shared.clone()));
        }
    }

    pub fn untrack(&self, symbol: &str) {
        let mut state = lock(&self.shared.state);
        send_op(&self.shared, &state, "unsubscribe", symbol);
        state.symbols.retain(|s| s != symbol);
        state.partials.remove(symbol);
    }

    /// The latest quote, or `None` until a complete ticker has arrived.
    pub fn get_quote(&self, symbol: &str) -> Option<Quote> {
        let state = lock(&self.shared.state);
        state
            .partials
            .get(symbol)
            .and_then(|partial| self.shared.protocol.build_quote(symbol, partial))
    }

    pub fn status(&self) -> FeedStatus {
        status_of::<P>(&lock(&self.shared.state))
    }

    /// Everything that arrives on the socket lands here (Node's `handleMessage`). Returns the
    /// quote it makes, if any.
    pub fn handle_message(&self, raw: &str) -> Option<Quote> {
        handle_message(&self.shared, 0, raw)
    }

    /// One REST poll of every tracked symbol, as the timer runs it.
    pub async fn poll_rest(&self) {
        poll_rest(self.shared.clone()).await;
    }

    /// Oldest first, cached for 3 s per symbol, timeframe and limit.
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
        let shared = &self.shared;
        let candles = shared
            .protocol
            .candles(&shared.rest, symbol, timeframe, limit)
            .await?;
        lock(&shared.state)
            .candle_cache
            .insert(key, (Instant::now(), candles.clone()));
        Ok(candles)
    }

    /// The exchange's closed one-minute bars of `symbol` from `start` for `minutes` minutes,
    /// oldest first. `progress` hears how many of the minutes are done.
    pub async fn history_bars(
        &self,
        symbol: &str,
        start: i64,
        minutes: usize,
        progress: &(dyn Fn(usize) + Send + Sync),
    ) -> Result<Vec<Candle>, String> {
        let shared = &self.shared;
        shared
            .protocol
            .history_bars(&shared.rest, symbol, start, minutes, progress)
            .await
    }

    /// Everything MochiPrep could trade on the exchange, cached for 5 minutes. Pass `fresh` when
    /// the result decides a real spec.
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
        let shared = &self.shared;
        let specs = shared.protocol.instruments(&shared.rest).await?;
        lock(&shared.state).instrument_cache = Some((Instant::now(), specs.clone()));
        Ok(specs)
    }

    /// One row per contract MochiPrep could trade, cached for a minute. A failure goes only to
    /// those who were already waiting for that read; the next to ask reads again.
    pub async fn market_summary(&self) -> Result<Vec<MarketSummary>, String> {
        let asked = Instant::now();
        let shared = &self.shared;
        let mut cache = shared.market_summary.lock().await;
        match &*cache {
            Some((at, Ok(rows))) if at.elapsed() < MARKET_SUMMARY_CACHE => return Ok(rows.clone()),
            Some((at, Err(text))) if *at > asked => return Err(text.clone()),
            _ => {}
        }
        let answer = shared.protocol.market_summary(&shared.rest).await;
        *cache = Some((Instant::now(), answer.clone()));
        answer
    }
}

impl<P: FeedProtocol> Drop for PublicFeed<P> {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        // The tasks hold their own `Arc<Shared>`; clearing `running` stops one that is past
        // its last await when the abort lands.
        state.running = false;
        state.outboxes.iter_mut().for_each(|outbox| *outbox = None);
        for task in state.tasks.drain(..) {
            task.abort();
        }
    }
}

/// Whether a task started in `generation` still belongs to the running feed. A `stop()` and a
/// `start()` can both land while an older task is past its last await (on a multi-thread
/// runtime an abort is not instant); `running` alone would let that task act for the new run.
fn is_current(state: &State, generation: u64) -> bool {
    state.running && state.generation == generation
}

/// Keeps the tasks of a run, unless the feed was stopped (and perhaps started again) while they
/// were being spawned: they are then aborted, and the newer run's tasks stay.
fn install_tasks(state: &Mutex<State>, generation: u64, tasks: Vec<JoinHandle<()>>) {
    let mut state = lock(state);
    if is_current(&state, generation) {
        state.tasks = tasks;
    } else {
        drop(state);
        tasks.iter().for_each(JoinHandle::abort);
    }
}

fn status_of<P: FeedProtocol>(state: &State) -> FeedStatus {
    FeedStatus {
        source: DataSource::Live,
        provider: P::PROVIDER.to_string(),
        state: state.connection,
        last_message_at: state.last_message_at,
        detail: state.detail.clone(),
    }
}

fn set_connection<P: FeedProtocol>(
    state: &mut State,
    connection: FeedState,
    detail: Option<String>,
) {
    state.connection = connection;
    state.detail = detail;
    if let Some(tx) = &state.status_tx {
        // A closed receiver means nobody listens any more, which is fine.
        let _ = tx.send(status_of::<P>(state));
    }
}

fn note_socket_message<P>(shared: &Shared<P>, socket: usize) {
    let mut state = lock(&shared.state);
    note_message(&mut state);
    state.socket_seen[socket] = Some(Instant::now());
}

fn note_message(state: &mut State) {
    state.last_message_at = Some(unix_ms());
    state.last_message = Some(Instant::now());
}

/// Sends a (un)subscribe for one symbol on each open socket; a socket not open takes it from
/// its next open's subscribe, which covers every tracked symbol. A socket with nothing for the
/// symbol is sent nothing, except when it is the only socket, as it always was.
fn send_op<P: FeedProtocol>(shared: &Shared<P>, state: &State, op: &str, symbol: &str) {
    for (socket, outbox) in state.outboxes.iter().enumerate() {
        let Some(outbox) = outbox else { continue };
        let args = shared.protocol.socket_subscription(socket, symbol);
        if args.is_empty() && P::SOCKETS > 1 {
            continue;
        }
        let _ = outbox.send(shared.protocol.frame(op, args));
    }
}

fn handle_message<P: FeedProtocol>(shared: &Shared<P>, socket: usize, raw: &str) -> Option<Quote> {
    let mut guard = lock(&shared.state);
    let state = &mut *guard;
    if shared.protocol.is_data(raw) {
        note_message(state);
        state.socket_seen[socket] = Some(Instant::now());
    }
    shared
        .protocol
        .on_message(raw, &state.symbols, &mut state.partials)
}

/// Hands a quote to whoever listens, waiting if the queue is full.
async fn emit_quote<P>(shared: &Shared<P>, quote: Quote) {
    let tx = lock(&shared.state).quote_tx.clone();
    if let Some(tx) = tx {
        let _ = tx.send(quote).await;
    }
}

/// `pollRest`: every tracked symbol, all at once. A symbol whose requests do not all succeed is
/// skipped until the next poll.
async fn poll_rest<P: FeedProtocol>(shared: Arc<Shared<P>>) {
    let (symbols, generation) = {
        let state = lock(&shared.state);
        (state.symbols.clone(), state.generation)
    };
    let polls = symbols.into_iter().map(|symbol| {
        let shared = shared.clone();
        async move {
            let Some(merge) = shared.protocol.poll(&shared.rest, &symbol).await else {
                return;
            };
            let (quote, tx) = {
                let mut state = lock(&shared.state);
                // A pair removed while the poll was in flight stays removed, and a feed stopped
                // meanwhile takes nothing from it.
                if !state.symbols.contains(&symbol) || state.generation != generation {
                    return;
                }
                note_message(&mut state);
                let current = state.partials.get(&symbol).cloned().unwrap_or_default();
                let Some(next) = merge(current) else {
                    return;
                };
                let quote = shared.protocol.build_quote(&symbol, &next);
                state.partials.insert(symbol, next);
                (quote, state.quote_tx.clone())
            };
            if let (Some(quote), Some(tx)) = (quote, tx) {
                let _ = tx.send(quote).await;
            }
        }
    });
    join_all(polls).await;
}

/// Every 5 s, a REST poll while the socket is not CONNECTED. Polls are not awaited, as Node's
/// `void this.pollRest()`: a slow one does not delay the next.
async fn run_poll_timer<P: FeedProtocol>(shared: Arc<Shared<P>>, generation: u64) {
    let mut timer = interval_at(Instant::now() + REST_POLL_EVERY, REST_POLL_EVERY);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let state = lock(&shared.state);
        // As in `run_connection`: a tick that raced `stop()` must not poll.
        if !is_current(&state, generation) {
            return;
        }
        if state.connection != FeedState::Connected {
            drop(state);
            tokio::spawn(poll_rest(shared.clone()));
        }
    }
}

/// Connect, serve the socket until it ends, wait out the backoff, and again, until stopped.
async fn run_connection<P: FeedProtocol>(shared: Arc<Shared<P>>, socket: usize, generation: u64) {
    loop {
        let reason = match open_socket(&shared, socket).await {
            Ok(stream) => serve_socket(&shared, socket, stream, generation).await,
            Err(reason) => reason.to_string(),
        };
        let Some(delay) = socket_ended(&shared, socket, generation, &reason) else {
            return;
        };
        sleep(delay).await;
        let mut state = lock(&shared.state);
        // `stop()` aborts this task, but on a multi-thread runtime it can land while the task is
        // already past the sleep; checking under the lock means a stopped feed never redials.
        if !is_current(&state, generation) {
            return;
        }
        // With another socket still open the feed stays as it is: DEGRADED until all are back.
        if !state.socket_up.iter().any(|up| *up) {
            set_connection::<P>(&mut state, FeedState::Connecting, None);
        }
    }
}

/// A socket of the run `generation` closed or failed to open: the feed is DEGRADED, and the
/// backoff before the next dial is returned. `None` when that run is over, which changes nothing.
fn socket_ended<P: FeedProtocol>(
    shared: &Shared<P>,
    socket: usize,
    generation: u64,
    reason: &str,
) -> Option<Duration> {
    let mut state = lock(&shared.state);
    if !is_current(&state, generation) {
        return None;
    }
    set_connection::<P>(
        &mut state,
        FeedState::Degraded,
        Some(format!("{reason}; reconnecting, REST polling meanwhile")),
    );
    let delay = backoff(state.attempts[socket]);
    state.attempts[socket] += 1;
    Some(delay)
}

/// Dials and completes the handshake within [`HANDSHAKE_TIMEOUT_MS`], or says why not. On a
/// timeout the half-open connection is dropped, which closes it.
async fn open_socket<P: FeedProtocol>(
    shared: &Shared<P>,
    socket: usize,
) -> Result<Socket, &'static str> {
    let url = shared.protocol.socket_url(&shared.ws_url, socket);
    let open = async {
        let stream = shared
            .rest
            .transport
            .dial(url.clone())
            .await
            .map_err(|_| "WebSocket error")?;
        let connector = Connector::Rustls(shared.tls.clone());
        let (socket, _response) =
            client_async_tls_with_config(url.as_str(), stream, None, Some(connector))
                .await
                .map_err(|_| "WebSocket error")?;
        Ok(socket)
    };
    timeout(Duration::from_millis(HANDSHAKE_TIMEOUT_MS), open)
        .await
        .unwrap_or(Err("WebSocket handshake timed out"))
}

/// Runs an open socket until it closes, fails or falls silent. Returns why it ended.
async fn serve_socket<P: FeedProtocol>(
    shared: &Shared<P>,
    index: usize,
    mut socket: Socket,
    generation: u64,
) -> String {
    let (outbox, mut frames) = mpsc::unbounded_channel();
    {
        // Under one lock: a pair tracked from here on is subscribed through the outbox, and
        // every pair tracked before is in this first subscribe.
        let mut state = lock(&shared.state);
        // A socket that finished opening after `stop()` must not mark the feed CONNECTED or
        // take the outbox; dropping it here closes it.
        if !is_current(&state, generation) {
            return "Feed stopped".to_string();
        }
        state.attempts[index] = 0;
        note_message(&mut state);
        state.socket_seen[index] = Some(Instant::now());
        let args: Vec<Value> = state
            .symbols
            .iter()
            .flat_map(|s| shared.protocol.socket_subscription(index, s))
            .collect();
        if !args.is_empty() || P::SOCKETS == 1 {
            let _ = outbox.send(shared.protocol.frame("subscribe", args));
        }
        state.outboxes[index] = Some(outbox.clone());
        state.socket_up[index] = true;
        if state.socket_up.iter().all(|up| *up) {
            set_connection::<P>(&mut state, FeedState::Connected, None);
        }
    }
    let mut ping = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let reason = loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if let Some(quote) = handle_message(shared, index, text.as_str()) {
                        emit_quote(shared, quote).await;
                    }
                }
                // Node sees a binary message as a message too (and fails to parse it).
                Some(Ok(Message::Binary(_))) => note_socket_message(shared, index),
                // Protocol pings are answered by tungstenite; Node never sees them either.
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
                let silent = {
                    let state = lock(&shared.state);
                    // One socket: any message the feed noted, as before. Several: this socket's own.
                    let seen = if P::SOCKETS == 1 { state.last_message } else { state.socket_seen[index] };
                    seen.is_some_and(|at| at.elapsed() > SILENCE_LIMIT)
                };
                if silent {
                    // A dead peer may never take the close frame; do not wait on it for long.
                    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
                    break "Connection closed";
                }
                if socket.send(Message::text(P::PING)).await.is_err() {
                    break "WebSocket error";
                }
            }
        }
    };
    let mut state = lock(&shared.state);
    if state.outboxes[index]
        .as_ref()
        .is_some_and(|o| o.same_channel(&outbox))
    {
        state.outboxes[index] = None;
        state.socket_up[index] = false;
    }
    reason.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Quiet;

    impl FeedProtocol for Quiet {
        const PROVIDER: &'static str = "quiet";
        const PING: &'static str = "ping";

        fn subscription(&self, symbol: &str) -> Vec<Value> {
            vec![json!(symbol)]
        }

        fn on_message(
            &self,
            _raw: &str,
            _symbols: &[String],
            _partials: &mut HashMap<String, Partial>,
        ) -> Option<Quote> {
            None
        }

        fn build_quote(&self, _symbol: &str, _partial: &Partial) -> Option<Quote> {
            None
        }

        async fn poll(&self, _rest: &Rest, _symbol: &str) -> Option<Merge> {
            None
        }

        async fn candles(
            &self,
            _rest: &Rest,
            _symbol: &str,
            _timeframe: Timeframe,
            _limit: usize,
        ) -> Result<Vec<Candle>, String> {
            Ok(Vec::new())
        }

        async fn instruments(&self, _rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
            Ok(Vec::new())
        }
    }

    /// Never answers: every socket stays dialling and every poll pending.
    struct Silent;

    impl Transport for Silent {
        fn get(&self, _url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
            Box::pin(std::future::pending())
        }

        fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
            Box::pin(std::future::pending())
        }
    }

    fn full_row() -> SummaryFields {
        let text = |t: &str| Some(t.to_string());
        SummaryFields {
            last: text("2"),
            bid: text("1.90"),
            ask: text("2.1"),
            open: text("1"),
            high: text("3"),
            low: text("1"),
            turnover: text("500"),
            listed_at: None,
        }
    }

    #[test]
    fn a_summary_row_keeps_the_exchanges_own_text() {
        let row = summary_row("BTCUSDT".into(), full_row()).unwrap();
        assert_eq!(
            serde_json::to_value(&row).unwrap(),
            json!({
                "symbol": "BTCUSDT", "last": "2", "bid": "1.90", "ask": "2.1", "open24h": "1",
                "high24h": "3", "low24h": "1", "turnover24h": "500"
            })
        );
        let listed = SummaryFields {
            listed_at: Some(1_600_000_000_000),
            ..full_row()
        };
        let row = summary_row("BTCUSDT".into(), listed).unwrap();
        assert_eq!(row.listed_at, Some(1_600_000_000_000));
    }

    /// One absurd number, such as a turnover worked out from "1e100000", must not make the whole
    /// answer too long to send.
    #[test]
    fn a_summary_row_with_an_endless_number_is_left_out() {
        let with_turnover = |digits: usize| {
            let turnover = Some("1".repeat(digits));
            summary_row(
                "BTCUSDT".into(),
                SummaryFields {
                    turnover,
                    ..full_row()
                },
            )
        };
        assert!(with_turnover(MAX_NUMBER_TEXT).is_some());
        assert!(with_turnover(MAX_NUMBER_TEXT + 1).is_none());
    }

    /// Guessing any of these would put a made-up number in front of whoever ranks the pairs.
    #[test]
    fn a_summary_row_needs_every_price() {
        type Field = fn(&mut SummaryFields) -> &mut Option<String>;
        let prices: [(&str, Field); 6] = [
            ("last", |f| &mut f.last),
            ("bid", |f| &mut f.bid),
            ("ask", |f| &mut f.ask),
            ("open", |f| &mut f.open),
            ("high", |f| &mut f.high),
            ("low", |f| &mut f.low),
        ];
        let kept = |field: Field, value: Option<&str>| {
            let mut fields = full_row();
            *field(&mut fields) = value.map(str::to_string);
            summary_row("BTCUSDT".into(), fields).is_some()
        };
        for (name, field) in prices {
            for bad in [None, Some(""), Some("0"), Some("-1"), Some("abc")] {
                assert!(!kept(field, bad), "{name} {bad:?}");
            }
        }
        // A pair nobody traded today is real; one with no turnover at all is not known.
        let turnover: Field = |f| &mut f.turnover;
        assert!(kept(turnover, Some("0")));
        for bad in [None, Some(""), Some("-1"), Some("abc")] {
            assert!(!kept(turnover, bad), "turnover {bad:?}");
        }
        // Crossed prices: OKX documents an ask below the bid before a pair opens.
        assert!(!kept(|f| &mut f.ask, Some("1.8")));
        assert!(kept(|f| &mut f.ask, Some("1.9")));
        assert!(!kept(|f| &mut f.high, Some("0.5")));
    }

    /// Counts its reads of the whole market, each taking a second; the first `failing` fail.
    #[derive(Default)]
    struct Counting {
        reads: AtomicUsize,
        failing: AtomicUsize,
    }

    impl FeedProtocol for Counting {
        const PROVIDER: &'static str = "counting";
        const PING: &'static str = "ping";

        fn subscription(&self, symbol: &str) -> Vec<Value> {
            Quiet.subscription(symbol)
        }

        fn on_message(
            &self,
            raw: &str,
            symbols: &[String],
            partials: &mut HashMap<String, Partial>,
        ) -> Option<Quote> {
            Quiet.on_message(raw, symbols, partials)
        }

        fn build_quote(&self, symbol: &str, partial: &Partial) -> Option<Quote> {
            Quiet.build_quote(symbol, partial)
        }

        async fn poll(&self, rest: &Rest, symbol: &str) -> Option<Merge> {
            Quiet.poll(rest, symbol).await
        }

        async fn candles(
            &self,
            rest: &Rest,
            symbol: &str,
            timeframe: Timeframe,
            limit: usize,
        ) -> Result<Vec<Candle>, String> {
            Quiet.candles(rest, symbol, timeframe, limit).await
        }

        async fn instruments(&self, rest: &Rest) -> Result<Vec<InstrumentSpecification>, String> {
            Quiet.instruments(rest).await
        }

        async fn market_summary(&self, _rest: &Rest) -> Result<Vec<MarketSummary>, String> {
            let read = self.reads.fetch_add(1, Ordering::SeqCst);
            sleep(Duration::from_secs(1)).await;
            if read < self.failing.load(Ordering::SeqCst) {
                return Err("counting HTTP 503".into());
            }
            Ok(vec![summary_row("BTCUSDT".into(), full_row()).unwrap()])
        }
    }

    fn counting(failing: usize) -> PublicFeed<Counting> {
        let feed = PublicFeed::<Counting>::with_transport(
            "http://x.test",
            "ws://x.test",
            Arc::new(Silent),
        );
        let protocol = &feed.shared.protocol;
        protocol.failing.store(failing, Ordering::SeqCst);
        feed
    }

    /// Agents that scan at the same moment share one read, and so do those within a minute.
    #[tokio::test(start_paused = true)]
    async fn the_market_summary_is_read_once_a_minute() {
        let feed = counting(0);
        let reads = || feed.shared.protocol.reads.load(Ordering::SeqCst);
        let (first, second) = tokio::join!(feed.market_summary(), feed.market_summary());
        assert_eq!(first.unwrap().len(), 1);
        assert_eq!(second.unwrap().len(), 1);
        assert_eq!(reads(), 1);
        sleep(Duration::from_secs(59)).await;
        feed.market_summary().await.unwrap();
        assert_eq!(reads(), 1);
        sleep(Duration::from_secs(1)).await;
        feed.market_summary().await.unwrap();
        assert_eq!(reads(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_market_summary_is_not_kept() {
        let feed = counting(1);
        assert_eq!(
            feed.market_summary().await.unwrap_err(),
            "counting HTTP 503"
        );
        assert_eq!(feed.market_summary().await.unwrap().len(), 1);
        assert_eq!(feed.shared.protocol.reads.load(Ordering::SeqCst), 2);
    }

    /// Whoever waited for a read that failed hears why at once. Reading again for each of them
    /// would load an exchange that is already refusing, and outlast the core's timeout.
    #[tokio::test(start_paused = true)]
    async fn a_failed_market_summary_is_shared_with_those_who_waited() {
        let feed = counting(1);
        let started = Instant::now();
        let (first, second, third) = tokio::join!(
            feed.market_summary(),
            feed.market_summary(),
            feed.market_summary()
        );
        for answer in [first, second, third] {
            assert_eq!(answer.unwrap_err(), "counting HTTP 503");
        }
        assert_eq!(started.elapsed(), Duration::from_secs(1));
        assert_eq!(feed.shared.protocol.reads.load(Ordering::SeqCst), 1);
        assert_eq!(feed.market_summary().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_feed_without_a_market_summary_says_so() {
        let feed =
            PublicFeed::<Quiet>::with_transport("http://x.test", "ws://x.test", Arc::new(Silent));
        assert_eq!(
            feed.market_summary().await.unwrap_err(),
            "quiet has no market summary"
        );
    }

    /// A task of an earlier run that is past its last await when `stop()` and `start()` land
    /// changes nothing for the new run: neither its status nor its tasks.
    #[tokio::test(start_paused = true)]
    async fn an_earlier_run_does_not_touch_the_next() {
        let feed =
            PublicFeed::<Quiet>::with_transport("http://x.test", "ws://x.test", Arc::new(Silent));
        feed.start();
        let first = lock(&feed.shared.state).generation;
        feed.stop();
        feed.start();
        assert_eq!(feed.status().state, FeedState::Connecting);
        let running = lock(&feed.shared.state).tasks.len();
        assert_eq!(running, 2);

        // The first run's socket ends now: the new run stays CONNECTING.
        assert_eq!(
            socket_ended(&feed.shared, 0, first, "Connection closed"),
            None
        );
        assert_eq!(feed.status().state, FeedState::Connecting);
        assert_eq!(lock(&feed.shared.state).attempts[0], 0);

        // The first run's tasks arriving late are aborted, never kept over the new run's.
        let late = tokio::spawn(std::future::pending::<()>());
        let watch = late.abort_handle();
        install_tasks(&feed.shared.state, first, vec![late]);
        assert_eq!(lock(&feed.shared.state).tasks.len(), running);
        tokio::task::yield_now().await;
        assert!(watch.is_finished());

        // The current run's socket still degrades the feed.
        let current = lock(&feed.shared.state).generation;
        assert!(socket_ended(&feed.shared, 0, current, "Connection closed").is_some());
        assert_eq!(feed.status().state, FeedState::Degraded);

        // A second start while running is a no-op: the same tasks stay.
        feed.start();
        assert_eq!(lock(&feed.shared.state).tasks.len(), running);
        assert_eq!(lock(&feed.shared.state).generation, current);
    }
}
