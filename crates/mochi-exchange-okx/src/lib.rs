//! The OKX plugin: answers the core's JSON Lines requests (`mochi-plugin-protocol`) with
//! `OkxAdapter` for trading and `OkxPublicFeed` for market data. It only translates: every
//! safety rule (refusals, arming, resending, the ledger, withdraw keys) stays in the core.
//!
//! Each session's calls run one at a time in arrival order, so the engine's write ordering holds
//! on OKX. Sessions and feed calls run concurrently with each other. Replies and events share one
//! output, a whole line at a time.

use std::collections::{BTreeMap, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use mochi_domain::Environment;
use mochi_exchange::venue::{VenueAdapter, VenueError};
use mochi_okx::public::{OkxPublicFeed, REST_BASE, WS_URL};
use mochi_okx::{Credentials, NetTransport, OkxAdapter, OkxClient, Transport, Venue};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::{
    Envelope, Event, Line, Outcome, Reply, Request, VenueCall, WireError,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;
use zeroize::{Zeroize, Zeroizing};

/// The OKX crate, for tests that drive the fake OKX this plugin talks to.
#[cfg(feature = "fake")]
pub use mochi_okx;

/// Where the plugin reaches OKX. Tests swap in fakes.
pub struct OkxPluginOptions {
    /// OKX's REST host for the public feed.
    pub rest_base: String,
    pub ws_url: String,
    /// The REST host for trading. `None` is each environment's own host (`OKX_LIVE`, or
    /// `OKX_DEMO` for demo); tests point it at a fake.
    pub trade_base: Option<String>,
    pub trade_transport: Option<Arc<dyn Transport>>,
    pub feed_transport: Option<Arc<dyn mochi_okx::public::Transport>>,
}

impl Default for OkxPluginOptions {
    fn default() -> Self {
        OkxPluginOptions {
            rest_base: REST_BASE.to_string(),
            ws_url: WS_URL.to_string(),
            trade_base: None,
            trade_transport: None,
            feed_transport: None,
        }
    }
}

/// What this plugin declares in its `hello` answer.
pub fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../manifest.json"))
        .expect("manifest.json is a valid manifest")
}

/// Fixed texts, so nothing from a request (which may hold credentials) is ever echoed.
const UNREADABLE: &str = "The plugin could not read this request";
const UNWRITABLE: &str = "The plugin could not write its answer";
/// The session's worker is gone, so a call sent to it may or may not have reached OKX.
const SESSION_STOPPED: &str = "The OKX session stopped";
/// The read buffer's size: requests are a few hundred bytes.
const LINE_CAPACITY: usize = 64 * 1024;

type Sink = Box<dyn AsyncWrite + Unpin + Send>;

/// The plugin's stdout, shared by replies and events; each line is written whole under the lock.
#[derive(Clone)]
struct Output(Arc<Mutex<Sink>>);

impl Output {
    async fn write(&self, line: &Line) {
        let Ok(mut text) = serde_json::to_string(line) else {
            eprintln!("mochi-exchange-okx: a line could not be written");
            return;
        };
        text.push('\n');
        let mut sink = self.0.lock().await;
        // A core that stopped reading has gone away; the end of stdin then ends `serve`.
        if sink.write_all(text.as_bytes()).await.is_ok() {
            let _ = sink.flush().await;
        }
    }

    async fn reply(&self, id: u64, result: Result<Value, WireError>) {
        let outcome = match result {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Err(error),
        };
        self.write(&Line::Reply(Reply { id, outcome })).await;
    }

    async fn event(&self, event: Event) {
        self.write(&Line::Event(event)).await;
    }
}

fn to_value<T: Serialize>(value: T) -> Result<Value, WireError> {
    serde_json::to_value(value).map_err(|_| WireError::Invalid {
        text: UNWRITABLE.into(),
    })
}

/// A session's queue: its calls, then possibly the request that closes it.
enum Work {
    Call(u64, Box<VenueCall>),
    Close(u64),
}

/// Serves `input` until it ends, then closes every session (dropping calls not yet sent) and
/// stops the feed before returning.
pub async fn serve<R, W>(mut input: R, output: W, options: OkxPluginOptions)
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let out = Output(Arc::new(Mutex::new(Box::new(output))));
    let feed = Arc::new(match options.feed_transport {
        Some(transport) => {
            OkxPublicFeed::with_transport(&options.rest_base, &options.ws_url, transport)
        }
        None => OkxPublicFeed::new(&options.rest_base, &options.ws_url),
    });
    let mut server = Server {
        out: out.clone(),
        feed: feed.clone(),
        trade_base: options.trade_base,
        trade_transport: options.trade_transport,
        sessions: HashMap::new(),
        next_session: 1,
        workers: JoinSet::new(),
        feed_tasks: JoinSet::new(),
    };
    server.forward_feed_events();

    // Request lines can hold credentials, so the buffer is wiped after each one. It is allocated
    // once, larger than any real request, so it never reallocates; a line longer than this would
    // grow it and leave the old, unwiped allocation behind.
    let mut line = Zeroizing::new(Vec::with_capacity(LINE_CAPACITY));
    loop {
        line.zeroize();
        match input.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => server.handle_line(&line).await,
            Err(_) => {
                eprintln!("mochi-exchange-okx: stdin could not be read; stopping");
                break;
            }
        }
        server.reap();
    }
    line.zeroize();

    server.workers.shutdown().await;
    server.feed_tasks.shutdown().await;
    feed.stop();
}

struct Server {
    out: Output,
    feed: Arc<OkxPublicFeed>,
    trade_base: Option<String>,
    /// Built on the first session, so a plugin that only serves the feed never makes it.
    trade_transport: Option<Arc<dyn Transport>>,
    sessions: HashMap<u64, mpsc::UnboundedSender<Work>>,
    next_session: u64,
    workers: JoinSet<()>,
    /// Feed calls in flight, and the two event forwarders.
    feed_tasks: JoinSet<()>,
}

/// Enough of an unreadable request to answer it.
#[derive(Deserialize)]
struct IdOnly {
    id: u64,
}

impl Server {
    fn forward_feed_events(&mut self) {
        let mut quotes = self.feed.quotes();
        let out = self.out.clone();
        self.feed_tasks.spawn(async move {
            while let Some(quote) = quotes.recv().await {
                out.event(Event::Quote(quote)).await;
            }
        });
        let mut statuses = self.feed.statuses();
        let out = self.out.clone();
        self.feed_tasks.spawn(async move {
            while let Some(status) = statuses.recv().await {
                out.event(Event::FeedStatus(status)).await;
            }
        });
    }

    /// Drops the results of finished tasks, and the sessions whose worker has ended.
    fn reap(&mut self) {
        self.sessions.retain(|_, work| !work.is_closed());
        while self.workers.try_join_next().is_some() {}
        while self.feed_tasks.try_join_next().is_some() {}
    }

    async fn handle_line(&mut self, line: &[u8]) {
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Envelope>(line) {
            Ok(envelope) => self.handle(envelope).await,
            Err(_) => {
                // Never the line itself or serde's text, which quotes from it.
                eprintln!("mochi-exchange-okx: skipped a request that could not be read");
                if let Ok(IdOnly { id }) = serde_json::from_slice(line) {
                    let unreadable = WireError::Invalid {
                        text: UNREADABLE.into(),
                    };
                    self.out.reply(id, Err(unreadable)).await;
                }
            }
        }
    }

    async fn handle(&mut self, envelope: Envelope) {
        let id = envelope.id;
        let feed = self.feed.clone();
        let result = match envelope.request {
            Request::Hello { .. } => to_value(manifest()),
            Request::OpenSession {
                environment,
                mut credentials,
            } => {
                let opened = self.open_session(environment, &mut credentials);
                for value in credentials.values_mut() {
                    value.zeroize();
                }
                opened.map(|session| json!({ "session": session }))
            }
            Request::CloseSession { session } => match self.sessions.remove(&session) {
                // The worker answers once the calls queued before it are done.
                Some(work) => match work.send(Work::Close(id)) {
                    Ok(()) => return,
                    // Its worker had already ended: the session is gone all the same.
                    Err(_) => Ok(Value::Null),
                },
                None => Err(no_session(session)),
            },
            Request::Venue { session, call } => match self.sessions.get(&session) {
                Some(work) => match work.send(Work::Call(id, call)) {
                    Ok(()) => return,
                    // Its worker had ended, so the call never reached it and nothing was sent
                    // to OKX: the session is gone, and the core opens a new one.
                    Err(_) => {
                        self.sessions.remove(&session);
                        Err(no_session(session))
                    }
                },
                None => Err(no_session(session)),
            },
            Request::FeedStart => {
                feed.start();
                Ok(Value::Null)
            }
            Request::FeedStop => {
                feed.stop();
                Ok(Value::Null)
            }
            Request::Track { symbol } => {
                feed.track(&symbol);
                Ok(Value::Null)
            }
            Request::Untrack { symbol } => {
                feed.untrack(&symbol);
                Ok(Value::Null)
            }
            Request::Candles {
                symbol,
                timeframe,
                limit,
            } => {
                let (feed, out) = (feed.clone(), self.out.clone());
                self.feed_tasks.spawn(async move {
                    let candles = feed.get_candles(&symbol, timeframe, limit).await;
                    out.reply(id, feed_result(candles)).await;
                });
                return;
            }
            Request::ListInstruments { fresh } => {
                let (feed, out) = (feed.clone(), self.out.clone());
                self.feed_tasks.spawn(async move {
                    let specs = feed.list_instruments(fresh).await;
                    out.reply(id, feed_result(specs)).await;
                });
                return;
            }
            Request::HistoryBars {
                symbol,
                start,
                minutes,
            } => {
                let (feed, out) = (feed.clone(), self.out.clone());
                self.feed_tasks
                    .spawn(history_bars(feed, out, id, symbol, start, minutes));
                return;
            }
        };
        self.out.reply(id, result).await;
    }

    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<u64, WireError> {
        let mut take = |name: &str| {
            credentials
                .remove(name)
                .map(Zeroizing::new)
                .ok_or_else(|| WireError::Invalid {
                    text: format!("The {name} field is missing"),
                })
        };
        let api_key = take("api_key")?;
        let secret_key = take("secret_key")?;
        let passphrase = take("passphrase")?;
        let credentials =
            Credentials::new(api_key.as_str(), secret_key.as_str(), passphrase.as_str());
        let venue = match environment {
            Environment::Demo => Venue::OkxDemo,
            Environment::Live => Venue::OkxLive,
        };
        let transport = self
            .trade_transport
            .get_or_insert_with(|| Arc::new(NetTransport::new()))
            .clone();
        let mut client = OkxClient::new(credentials, venue, transport);
        if let Some(base) = &self.trade_base {
            client = client.with_base_url(base.clone());
        }
        let session = self.next_session;
        self.next_session += 1;
        let (work, queue) = mpsc::unbounded_channel();
        self.sessions.insert(session, work);
        self.workers.spawn(run_session(
            OkxAdapter::new(client),
            queue,
            self.out.clone(),
        ));
        Ok(session)
    }
}

fn no_session(session: u64) -> WireError {
    WireError::NoSession { session }
}

fn session_stopped() -> WireError {
    WireError::Unknown {
        text: SESSION_STOPPED.into(),
    }
}

fn feed_result<T: Serialize>(result: Result<T, String>) -> Result<Value, WireError> {
    result
        .map_err(|text| WireError::Feed { text })
        .and_then(to_value)
}

/// One session: its calls in arrival order, each answered before the next is sent.
async fn run_session(adapter: OkxAdapter, mut queue: mpsc::UnboundedReceiver<Work>, out: Output) {
    let mut closed_by = None;
    while let Some(work) = queue.recv().await {
        match work {
            Work::Call(id, call) => {
                let answer = AssertUnwindSafe(venue_call(&adapter, *call))
                    .catch_unwind()
                    .await;
                let Ok(answer) = answer else {
                    eprintln!("mochi-exchange-okx: an OKX session failed and was closed");
                    out.reply(id, Err(session_stopped())).await;
                    drop(adapter);
                    answer_stopped(queue, &out).await;
                    return;
                };
                out.reply(id, answer).await;
            }
            Work::Close(id) => {
                closed_by = Some(id);
                break;
            }
        }
    }
    // The credentials are wiped as the adapter drops, before the close is confirmed.
    drop(adapter);
    if let Some(id) = closed_by {
        out.reply(id, Ok(Value::Null)).await;
    }
}

/// Answers every call still queued on a session whose worker failed. The queue is closed first,
/// so the main loop sees the session gone and sends nothing more to it.
async fn answer_stopped(mut queue: mpsc::UnboundedReceiver<Work>, out: &Output) {
    queue.close();
    while let Some(work) = queue.recv().await {
        match work {
            Work::Call(id, _) => out.reply(id, Err(session_stopped())).await,
            Work::Close(id) => out.reply(id, Ok(Value::Null)).await,
        }
    }
}

async fn venue_call(adapter: &OkxAdapter, call: VenueCall) -> Result<Value, WireError> {
    fn answer<T: Serialize>(result: Result<T, VenueError>) -> Result<Value, WireError> {
        result.map_err(WireError::from).and_then(to_value)
    }
    match call {
        VenueCall::AccountConfig => answer(adapter.account_config().await),
        VenueCall::Contract { symbol } => answer(adapter.contract(&symbol).await),
        VenueCall::Balance => answer(adapter.balance().await),
        VenueCall::Positions => answer(adapter.positions().await),
        VenueCall::PositionsHistory { after } => answer(adapter.positions_history(after).await),
        VenueCall::ExecutionHistory { after } => answer(adapter.execution_history(after).await),
        VenueCall::RecentFills { symbol } => answer(adapter.recent_fills(&symbol).await),
        VenueCall::SetLeverage { symbol, leverage } => {
            answer(adapter.set_leverage(&symbol, leverage).await)
        }
        VenueCall::PlaceOrder { order } => answer(adapter.place_order(order).await),
        VenueCall::GetOrder {
            symbol,
            client_order_id,
        } => answer(adapter.get_order(&symbol, &client_order_id).await),
        VenueCall::CancelOrder {
            symbol,
            client_order_id,
        } => answer(adapter.cancel_order(&symbol, &client_order_id).await),
        VenueCall::PlaceAlgo { algo } => answer(adapter.place_algo(algo).await),
        VenueCall::PendingAlgos { kind } => answer(adapter.pending_algos(kind).await),
        VenueCall::GetAlgo { client_algo_id, .. } => {
            answer(adapter.get_algo(&client_algo_id).await)
        }
        VenueCall::CancelAlgos { items } => answer(adapter.cancel_algos(items).await),
    }
}

/// The download, with a progress event after each page so the core's timeout counts from the
/// last one. Every progress event is written before the reply.
async fn history_bars(
    feed: Arc<OkxPublicFeed>,
    out: Output,
    id: u64,
    symbol: String,
    start: i64,
    minutes: usize,
) {
    let (progress_tx, mut progress) = mpsc::unbounded_channel();
    let report = move |done: usize| {
        let _ = progress_tx.send(done);
    };
    let bars = feed.history_bars(&symbol, start, minutes, &report);
    tokio::pin!(bars);
    let result = loop {
        tokio::select! {
            biased;
            Some(done) = progress.recv() => {
                out.event(Event::HistoryProgress { id, minutes: done }).await;
            }
            result = &mut bars => break result,
        }
    };
    while let Ok(done) = progress.try_recv() {
        out.event(Event::HistoryProgress { id, minutes: done })
            .await;
    }
    out.reply(id, feed_result(result)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    /// The plugin says the version it is built as; `scripts/plugin-package.mjs` refuses to pack
    /// a manifest that says another.
    #[test]
    fn the_manifest_carries_the_crate_version() {
        assert_eq!(manifest().version, env!("CARGO_PKG_VERSION"));
    }

    /// A failed worker answers what was still queued: calls as unknown, a close as done.
    #[tokio::test]
    async fn queued_calls_of_a_stopped_session_are_answered_unknown() {
        let (writer, reader) = tokio::io::duplex(1 << 16);
        let out = Output(Arc::new(Mutex::new(Box::new(writer))));
        let (work, queue) = mpsc::unbounded_channel();
        work.send(Work::Call(3, Box::new(VenueCall::Balance)))
            .unwrap();
        work.send(Work::Close(4)).unwrap();
        answer_stopped(queue, &out).await;
        assert!(work.is_closed());
        assert!(work
            .send(Work::Call(5, Box::new(VenueCall::Balance)))
            .is_err());
        drop(out);
        let mut lines = BufReader::new(reader).lines();
        let mut replies = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            replies.push(serde_json::from_str::<Line>(&line).unwrap());
        }
        let reply = |id, outcome| Line::Reply(Reply { id, outcome });
        let stopped = WireError::Unknown {
            text: SESSION_STOPPED.into(),
        };
        assert_eq!(
            replies,
            [
                reply(3, Outcome::Err(stopped)),
                reply(4, Outcome::Ok(Value::Null))
            ]
        );
    }
}
