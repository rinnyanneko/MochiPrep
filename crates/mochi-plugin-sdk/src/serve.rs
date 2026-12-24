//! The plugin program's serve loop: answers the core's JSON Lines requests
//! (`mochi-plugin-protocol`) with an exchange's sessions for trading and its [`PublicFeed`] for
//! market data. It only translates: every safety rule (refusals, arming, resending, the ledger,
//! withdraw keys) stays in the core.
//!
//! Each session's calls run one at a time in arrival order, so the engine's write ordering holds
//! on the exchange. Sessions and feed calls run concurrently with each other. Replies and events
//! share one output, a whole line at a time.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use mochi_domain::Environment;
use mochi_exchange::venue::{VenueAdapter, VenueError};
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

use crate::feed::{FeedProtocol, PublicFeed};
use crate::private::{AccountChanged, BoxFuture};

/// One exchange's plugin: its texts, its manifest and how it opens a trading session.
pub trait Exchange: Send + 'static {
    type Feed: FeedProtocol;
    type Session: VenueAdapter + 'static;

    /// The program's name, which starts every line it logs.
    const PROGRAM: &'static str;
    /// The answer to a call whose session worker is gone, so the call may or may not have
    /// reached the exchange.
    const SESSION_STOPPED: &'static str;
    /// The log line for a session whose worker failed.
    const SESSION_FAILED: &'static str;
    /// `Some` for an exchange that serves no replay history: the refusal of a history request.
    const NO_HISTORY: Option<&'static str> = None;

    /// What the plugin declares in its `hello` answer.
    fn manifest() -> Manifest;

    /// A session for `credentials`, which hold only this exchange's own fields. Take each field
    /// with [`take_credential`]; whatever is left is wiped after this returns.
    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<Self::Session, WireError>;

    /// Runs once in a new session's worker, before its first call.
    fn prepare(_session: &Self::Session) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// The session's private stream (see [`crate::private`]), run for as long as the session
    /// lives, calling `changed` when the account changes. None for no stream: the plugin then
    /// sends no `account_update` events, and its manifest must not declare `account_stream`.
    fn account_stream(
        &mut self,
        _session: &Self::Session,
        _changed: AccountChanged,
    ) -> Option<BoxFuture<'static, ()>> {
        None
    }
}

/// Removes one credential field, wiped when dropped, or says it is missing.
pub fn take_credential(
    credentials: &mut BTreeMap<String, String>,
    name: &str,
) -> Result<Zeroizing<String>, WireError> {
    credentials
        .remove(name)
        .map(Zeroizing::new)
        .ok_or_else(|| WireError::Invalid {
            text: format!("The {name} field is missing"),
        })
}

/// Fixed texts, so nothing from a request (which may hold credentials) is ever echoed.
/// The least time between two `account_update` events for one session.
const ACCOUNT_UPDATE_GAP: std::time::Duration = std::time::Duration::from_millis(250);

pub(crate) const UNREADABLE: &str = "The plugin could not read this request";
const UNWRITABLE: &str = "The plugin could not write its answer";
/// The read buffer's size: requests are a few hundred bytes.
const LINE_CAPACITY: usize = 64 * 1024;

pub(crate) type Sink = Box<dyn AsyncWrite + Unpin + Send>;

/// The plugin's stdout, shared by replies and events; each line is written whole under the lock.
#[derive(Clone)]
pub(crate) struct Output {
    sink: Arc<Mutex<Sink>>,
    program: &'static str,
}

impl Output {
    pub(crate) fn new(sink: Sink, program: &'static str) -> Output {
        Output {
            sink: Arc::new(Mutex::new(sink)),
            program,
        }
    }

    /// Writes one [`Line`] of either protocol.
    pub(crate) async fn write<T: Serialize>(&self, line: &T) {
        let Ok(mut text) = serde_json::to_string(line) else {
            eprintln!("{}: a line could not be written", self.program);
            return;
        };
        text.push('\n');
        let mut sink = self.sink.lock().await;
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
        let line: Line = Line::Reply(Reply { id, outcome });
        self.write(&line).await;
    }

    async fn event(&self, event: Event) {
        let line: Line = Line::Event(event);
        self.write(&line).await;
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
pub async fn serve<E, R, W>(mut input: R, output: W, exchange: E, feed: PublicFeed<E::Feed>)
where
    E: Exchange,
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let out = Output::new(Box::new(output), E::PROGRAM);
    let feed = Arc::new(feed);
    let mut server = Server {
        exchange,
        out: out.clone(),
        feed: feed.clone(),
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
                eprintln!("{}: stdin could not be read; stopping", E::PROGRAM);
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

struct Server<E: Exchange> {
    exchange: E,
    out: Output,
    feed: Arc<PublicFeed<E::Feed>>,
    sessions: HashMap<u64, mpsc::UnboundedSender<Work>>,
    next_session: u64,
    workers: JoinSet<()>,
    /// Feed calls in flight, and the two event forwarders.
    feed_tasks: JoinSet<()>,
}

/// Enough of an unreadable request to answer it.
#[derive(Deserialize)]
pub(crate) struct IdOnly {
    pub(crate) id: u64,
}

impl<E: Exchange> Server<E> {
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
                eprintln!("{}: skipped a request that could not be read", E::PROGRAM);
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
            Request::Hello { .. } => to_value(E::manifest()),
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
                    // to the exchange: the session is gone, and the core opens a new one.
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
            Request::MarketSummary => {
                let (feed, out) = (feed.clone(), self.out.clone());
                self.feed_tasks.spawn(async move {
                    let rows = feed.market_summary().await;
                    out.reply(id, feed_result(rows)).await;
                });
                return;
            }
            Request::HistoryBars {
                symbol,
                start,
                minutes,
            } => match E::NO_HISTORY {
                // Its manifest declares `history_page: 0`, and a core that asks anyway is told so.
                Some(text) => Err(WireError::Invalid { text: text.into() }),
                None => {
                    let (feed, out) = (feed.clone(), self.out.clone());
                    self.feed_tasks
                        .spawn(history_bars(feed, out, id, symbol, start, minutes));
                    return;
                }
            },
        };
        self.out.reply(id, result).await;
    }

    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<u64, WireError> {
        let adapter = self.exchange.open_session(environment, credentials)?;
        let session = self.next_session;
        self.next_session += 1;
        let changed = AccountChanged::new();
        let stream = self.exchange.account_stream(&adapter, changed.clone());
        let (work, queue) = mpsc::unbounded_channel();
        self.sessions.insert(session, work);
        let out = self.out.clone();
        let worker = run_session::<E>(adapter, queue, out.clone());
        self.workers.spawn(async move {
            let Some(stream) = stream else {
                return worker.await;
            };
            // The stream and its forwarder live exactly as long as the session's worker.
            let stream = async move {
                stream.await;
                std::future::pending::<()>().await
            };
            let forward = forward_updates(changed, out, session);
            tokio::select! {
                () = worker => {}
                () = stream => {}
                () = forward => {}
            }
        });
        Ok(session)
    }
}

/// Tells the core each time `session`'s account changed, at most once per
/// [`ACCOUNT_UPDATE_GAP`]. Runs until dropped.
async fn forward_updates(changed: AccountChanged, out: Output, session: u64) {
    loop {
        changed.changed().await;
        out.event(Event::AccountUpdate { session }).await;
        // Updates come in bursts (an order, its fill, the position, the balance): one event per
        // burst is enough, since the core syncs everything anyway.
        tokio::time::sleep(ACCOUNT_UPDATE_GAP).await;
    }
}

fn no_session(session: u64) -> WireError {
    WireError::NoSession { session }
}

fn session_stopped(text: &str) -> WireError {
    WireError::Unknown { text: text.into() }
}

fn feed_result<T: Serialize>(result: Result<T, String>) -> Result<Value, WireError> {
    result
        .map_err(|text| WireError::Feed { text })
        .and_then(to_value)
}

/// One session: its calls in arrival order, each answered before the next is sent.
async fn run_session<E: Exchange>(
    adapter: E::Session,
    mut queue: mpsc::UnboundedReceiver<Work>,
    out: Output,
) {
    // A panic while preparing fails the session as a panicking call does, so the calls already
    // queued are answered instead of left waiting on the core's timeout.
    if AssertUnwindSafe(E::prepare(&adapter))
        .catch_unwind()
        .await
        .is_err()
    {
        eprintln!("{}: {}", E::PROGRAM, E::SESSION_FAILED);
        drop(adapter);
        answer_stopped(queue, &out, E::SESSION_STOPPED).await;
        return;
    }
    let mut closed_by = None;
    while let Some(work) = queue.recv().await {
        match work {
            Work::Call(id, call) => {
                let answer = AssertUnwindSafe(venue_call(&adapter, *call))
                    .catch_unwind()
                    .await;
                let Ok(answer) = answer else {
                    eprintln!("{}: {}", E::PROGRAM, E::SESSION_FAILED);
                    out.reply(id, Err(session_stopped(E::SESSION_STOPPED)))
                        .await;
                    drop(adapter);
                    answer_stopped(queue, &out, E::SESSION_STOPPED).await;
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
async fn answer_stopped(
    mut queue: mpsc::UnboundedReceiver<Work>,
    out: &Output,
    stopped: &'static str,
) {
    queue.close();
    while let Some(work) = queue.recv().await {
        match work {
            Work::Call(id, _) => out.reply(id, Err(session_stopped(stopped))).await,
            Work::Close(id) => out.reply(id, Ok(Value::Null)).await,
        }
    }
}

async fn venue_call<A: VenueAdapter>(adapter: &A, call: VenueCall) -> Result<Value, WireError> {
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
        // An exchange that names its attached legs itself is asked by (parent, leg); for the
        // others `get_attached_algo` is the plain lookup by id.
        VenueCall::GetAlgo {
            client_algo_id,
            attached: Some(attached),
        } => answer(adapter.get_attached_algo(&client_algo_id, attached).await),
        VenueCall::GetAlgo {
            client_algo_id,
            attached: None,
        } => answer(adapter.get_algo(&client_algo_id).await),
        VenueCall::CancelAlgos { items } => answer(adapter.cancel_algos(items).await),
    }
}

/// The download, with a progress event after each page so the core's timeout counts from the
/// last one. Every progress event is written before the reply.
async fn history_bars<P: FeedProtocol>(
    feed: Arc<PublicFeed<P>>,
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

    /// A burst of changes is one `account_update` for the session; a change after the gap is
    /// another.
    #[tokio::test(start_paused = true)]
    async fn a_burst_of_changes_is_one_account_update() {
        let (writer, reader) = tokio::io::duplex(1 << 16);
        let out = Output::new(Box::new(writer), "mochi-exchange-test");
        let changed = AccountChanged::new();
        let forward = tokio::spawn(forward_updates(changed.clone(), out, 7));
        for _ in 0..3 {
            changed.notify();
        }
        tokio::time::sleep(ACCOUNT_UPDATE_GAP * 2).await;
        changed.notify();
        tokio::time::sleep(ACCOUNT_UPDATE_GAP * 2).await;
        forward.abort();
        let _ = forward.await;
        let mut lines = BufReader::new(reader).lines();
        let mut events = Vec::new();
        while let Ok(Ok(Some(line))) =
            tokio::time::timeout(std::time::Duration::from_millis(10), lines.next_line()).await
        {
            events.push(serde_json::from_str::<Line>(&line).unwrap());
        }
        let update = Line::Event(Event::AccountUpdate { session: 7 });
        assert_eq!(events, [update.clone(), update]);
    }

    /// A failed worker answers what was still queued: calls as unknown, a close as done.
    #[tokio::test]
    async fn queued_calls_of_a_stopped_session_are_answered_unknown() {
        const STOPPED: &str = "The OKX session stopped";
        let (writer, reader) = tokio::io::duplex(1 << 16);
        let out = Output::new(Box::new(writer), "mochi-exchange-test");
        let (work, queue) = mpsc::unbounded_channel();
        work.send(Work::Call(3, Box::new(VenueCall::Balance)))
            .unwrap();
        work.send(Work::Close(4)).unwrap();
        answer_stopped(queue, &out, STOPPED).await;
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
            text: STOPPED.into(),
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
