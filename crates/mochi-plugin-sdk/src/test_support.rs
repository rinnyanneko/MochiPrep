//! What the exchange plugins' tests share: `serve` driven through in-memory pipes, and a public
//! feed transport whose WebSocket dials hand their server end to the test. Nothing touches the
//! network.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_domain::{Environment, FeedState, Quote};
use mochi_exchange::venue::VenueAdapter;
use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, CardField, ConnectionState, Destination, IntegrationError,
    IntegrationEvent, IntegrationRequest,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::{
    Envelope, Event, Line, Outcome, Request, VenueCall, WireError,
};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::feed::{BoxFuture, Connection, HttpReply};

/// How long a test waits on the plugin before it fails.
pub const WAIT: Duration = Duration::from_secs(10);

/// A `200` answer with `body`, as a feed transport's `get` returns it.
pub fn json_reply(body: String) -> BoxFuture<'static, Result<HttpReply, String>> {
    Box::pin(async move {
        Ok(HttpReply {
            status: 200,
            body: body.into_bytes(),
        })
    })
}

/// A feed transport's `dial`: an in-memory pipe whose server end goes to `sockets`.
pub fn dial_pipe(
    sockets: &mpsc::UnboundedSender<DuplexStream>,
) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
    let (client, server) = tokio::io::duplex(1 << 16);
    let _ = sockets.send(server);
    Box::pin(async move { Ok(Box::new(client) as Box<dyn Connection>) })
}

/// The next socket the feed dials, accepted as its server, and the first frame the feed sends
/// on it (its subscribe).
pub async fn accept_feed(
    sockets: &mut mpsc::UnboundedReceiver<DuplexStream>,
) -> (WebSocketStream<DuplexStream>, String) {
    let stream = timeout(WAIT, sockets.recv()).await.unwrap().unwrap();
    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
    let subscribe = timeout(WAIT, server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let subscribe = subscribe.to_text().unwrap().to_string();
    (server, subscribe)
}

pub fn venue(session: u64, call: VenueCall) -> Request {
    Request::Venue {
        session,
        call: Box::new(call),
    }
}

/// A serve loop on one end of two pipes; the test holds the other ends and every line read. `R`,
/// `V` and `E` are the protocol's requests, events and errors.
pub struct PipeOf<R, V, E> {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    task: JoinHandle<()>,
    seen: Arc<Mutex<Vec<String>>>,
    protocol: PhantomData<fn(R) -> (V, E)>,
}

pub type PluginPipe = PipeOf<Request, Event, WireError>;
pub type IntegrationPipe = PipeOf<IntegrationRequest, IntegrationEvent, IntegrationError>;

impl<R, V, E> PipeOf<R, V, E>
where
    R: Serialize,
    V: DeserializeOwned,
    E: DeserializeOwned + std::fmt::Debug,
{
    /// Spawns `serve(input, output)`.
    pub fn start<F, S>(serve: S) -> Self
    where
        S: FnOnce(BufReader<DuplexStream>, DuplexStream) -> F,
        F: Future<Output = ()> + Send + 'static,
    {
        let (input, plugin_input) = tokio::io::duplex(1 << 16);
        let (plugin_output, output) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(serve(BufReader::new(plugin_input), plugin_output));
        PipeOf {
            protocol: PhantomData,
            input: Some(input),
            output: BufReader::new(output).lines(),
            task,
            seen: Arc::default(),
        }
    }

    pub async fn send_raw(&mut self, line: &str) {
        let input = self.input.as_mut().unwrap();
        input.write_all(line.as_bytes()).await.unwrap();
        input.write_all(b"\n").await.unwrap();
    }

    pub async fn send(&mut self, id: u64, request: R) {
        let line = serde_json::to_string(&Envelope { id, request }).unwrap();
        self.send_raw(&line).await;
    }

    /// The next line the plugin writes, or `None` at its end of output.
    pub async fn next_line(&mut self) -> Option<Line<V, E>> {
        let line = timeout(WAIT, self.output.next_line())
            .await
            .expect("the plugin writes within the wait")
            .unwrap()?;
        self.seen.lock().unwrap().push(line.clone());
        Some(serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line}: {e}")))
    }

    /// The reply to `id`, skipping events.
    pub async fn reply(&mut self, id: u64) -> Outcome<E> {
        loop {
            match self.next_line().await.expect("a reply before the end") {
                Line::Reply(reply) if reply.id == id => return reply.outcome,
                Line::Reply(reply) => panic!("a reply to {} while waiting on {id}", reply.id),
                Line::Event(_) => {}
            }
        }
    }

    pub async fn call(&mut self, id: u64, request: R) -> Outcome<E> {
        self.send(id, request).await;
        self.reply(id).await
    }

    pub async fn ok(&mut self, id: u64, request: R) -> Value {
        match self.call(id, request).await {
            Outcome::Ok(value) => value,
            Outcome::Err(error) => panic!("request {id} failed: {error:?}"),
        }
    }

    /// Closes stdin, then waits for `serve` to return and its output to end.
    pub async fn finish(mut self) -> Vec<String> {
        drop(self.input.take());
        timeout(WAIT, &mut self.task)
            .await
            .expect("serve returns once stdin ends")
            .unwrap();
        while self.next_line().await.is_some() {}
        self.seen.lock().unwrap().clone()
    }
}

impl PluginPipe {
    /// A demo session for `credentials` (field name, value).
    pub async fn open_session(&mut self, id: u64, credentials: &[(&str, &str)]) -> u64 {
        let credentials: BTreeMap<String, String> = credentials
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let opened = self
            .ok(
                id,
                Request::OpenSession {
                    environment: Environment::Demo,
                    credentials,
                },
            )
            .await;
        opened["session"].as_u64().expect("a session number")
    }

    /// The first quote event, and the feed states reported before it, each from `provider`.
    pub async fn next_quote(&mut self, provider: &str) -> (Quote, Vec<FeedState>) {
        let mut states = Vec::new();
        loop {
            match self.next_line().await.unwrap() {
                Line::Event(Event::Quote(quote)) => return (quote, states),
                Line::Event(Event::FeedStatus(status)) => {
                    assert_eq!(status.provider, provider);
                    states.push(status.state);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    // ---- what every plugin answers the same way ---------------------------------------------

    /// `hello` answers with the plugin's manifest.
    pub async fn assert_hello(&mut self, id: u64, manifest: &Manifest) {
        let hello = self
            .ok(
                id,
                Request::Hello {
                    protocol_version: PROTOCOL_VERSION,
                },
            )
            .await;
        assert_eq!(hello, serde_json::to_value(manifest).unwrap());
    }

    /// An `open_session` without one of its fields is invalid and names the field; a call on a
    /// session that was never opened answers `no_session`.
    pub async fn assert_missing_credential(&mut self, credentials: &[(&str, &str)], missing: &str) {
        let credentials = credentials
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let outcome = self
            .call(
                1,
                Request::OpenSession {
                    environment: Environment::Live,
                    credentials,
                },
            )
            .await;
        assert_eq!(
            outcome,
            Outcome::Err(WireError::Invalid {
                text: format!("The {missing} field is missing")
            })
        );
        let outcome = self.call(2, venue(7, VenueCall::Balance)).await;
        assert_eq!(outcome, Outcome::Err(WireError::NoSession { session: 7 }));
    }

    /// A call on a closed session says so with `no_session`, so the core opens a new one.
    pub async fn assert_closed_session_answers_no_session(&mut self, session: u64) {
        self.ok(2, Request::CloseSession { session }).await;
        let outcome = self.call(3, venue(session, VenueCall::Balance)).await;
        assert_eq!(outcome, Outcome::Err(WireError::NoSession { session }));
    }

    /// A line that is not JSON is skipped; one with an id but no known method is answered
    /// invalid; the plugin goes on answering.
    pub async fn assert_malformed_lines_are_skipped(&mut self) {
        self.send_raw("not json").await;
        self.send_raw(r#"{"id":5,"method":"no_such_method"}"#).await;
        assert_eq!(
            self.reply(5).await,
            Outcome::Err(WireError::Invalid {
                text: "The plugin could not read this request".into()
            })
        );
        self.ok(
            6,
            Request::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await;
    }

    /// Starts the feed and tracks PEPEUSDT; the feed's socket (from `sockets`) is accepted and
    /// must subscribe with `subscribed` in its frame; `tick` (bid 0.1, ask 0.3, last 0.2, no mark)
    /// is sent on it and must come back as a quote, after the feed reported CONNECTED.
    pub async fn assert_quotes_stream_as_events(
        &mut self,
        sockets: &mut mpsc::UnboundedReceiver<DuplexStream>,
        provider: &str,
        subscribed: &str,
        tick: Value,
    ) {
        assert_eq!(self.ok(1, Request::FeedStart).await, Value::Null);
        let track = Request::Track {
            symbol: "PEPEUSDT".into(),
        };
        assert_eq!(self.ok(2, track).await, Value::Null);

        let (mut server, subscribe) = accept_feed(sockets).await;
        assert!(subscribe.contains(subscribed), "{subscribe}");
        server.send(Message::text(tick.to_string())).await.unwrap();

        let (quote, states) = self.next_quote(provider).await;
        // CONNECTING may come before the replies above; CONNECTED only once the socket opened.
        assert_eq!(states.last(), Some(&FeedState::Connected), "{states:?}");
        assert_eq!(
            (
                quote.symbol.as_str(),
                quote.bid.as_str(),
                quote.last.as_str()
            ),
            ("PEPEUSDT", "0.1", "0.2")
        );
        assert_eq!((quote.mark.as_str(), quote.mark_estimated), ("0.2", true));

        assert_eq!(self.ok(3, Request::FeedStop).await, Value::Null);
    }

    /// Requests 3 to 6 of the never-echoed check, each holding secrets: a call on `session`
    /// (whose exchange the test has made refuse the key), `bad` (an `open_session` that cannot
    /// be read), `unreadable` (a line whose id is a secret), an `open_session` with `extra`
    /// fields, and the close of `session`.
    pub async fn send_secret_probes(
        &mut self,
        session: u64,
        bad: &str,
        unreadable: &str,
        extra: &[(&str, String)],
    ) {
        self.call(3, venue(session, VenueCall::Balance)).await;
        self.send_raw(bad).await;
        self.reply(4).await;
        self.send_raw(unreadable).await;
        let extra = extra
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect();
        self.call(
            5,
            Request::OpenSession {
                environment: Environment::Live,
                credentials: extra,
            },
        )
        .await;
        self.ok(6, Request::CloseSession { session }).await;
    }
}

/// No line holds any of `secrets`, and there were at least six.
pub fn assert_no_secret_written(seen: &[String], secrets: &[&str]) {
    assert!(seen.len() >= 6, "{seen:?}");
    for line in seen {
        for secret in secrets {
            assert!(!line.contains(secret), "{line}");
        }
    }
}

/// The manifest's instrument rule and page sizes are what `adapter` answers itself.
pub fn assert_manifest_matches(manifest: &Manifest, adapter: &impl VenueAdapter, symbols: &[&str]) {
    for symbol in symbols {
        assert_eq!(
            manifest.instrument_ids.apply(symbol),
            adapter.instrument_id(symbol),
            "{symbol}"
        );
    }
    assert_eq!(manifest.pages.recent_fills, adapter.recent_fills_page());
    assert_eq!(
        manifest.pages.execution_history,
        adapter.execution_history_page()
    );
    assert_eq!(
        manifest.pages.positions_history,
        adapter.positions_history_page()
    );
}

/// A [`PluginPipe`] with the exchange's fake behind it, the feed's dialled sockets, and the
/// fake's credentials for [`FakePlugin::open_session`].
pub struct FakePlugin<F> {
    pipe: PluginPipe,
    pub fake: Arc<F>,
    pub sockets: mpsc::UnboundedReceiver<DuplexStream>,
    credentials: &'static [(&'static str, &'static str)],
}

impl<F> FakePlugin<F> {
    pub fn new(
        pipe: PluginPipe,
        fake: Arc<F>,
        sockets: mpsc::UnboundedReceiver<DuplexStream>,
        credentials: &'static [(&'static str, &'static str)],
    ) -> Self {
        FakePlugin {
            pipe,
            fake,
            sockets,
            credentials,
        }
    }

    /// A demo session with the fake's credentials.
    pub async fn open_session(&mut self, id: u64) -> u64 {
        self.pipe.open_session(id, self.credentials).await
    }

    /// As [`PluginPipe::assert_quotes_stream_as_events`], on this plugin's own feed sockets.
    pub async fn assert_quotes_stream_as_events(
        &mut self,
        provider: &str,
        subscribed: &str,
        tick: Value,
    ) {
        self.pipe
            .assert_quotes_stream_as_events(&mut self.sockets, provider, subscribed, tick)
            .await;
    }

    pub async fn finish(self) -> Vec<String> {
        self.pipe.finish().await
    }
}

impl<F> Deref for FakePlugin<F> {
    type Target = PluginPipe;
    fn deref(&self) -> &PluginPipe {
        &self.pipe
    }
}

impl<F> DerefMut for FakePlugin<F> {
    fn deref_mut(&mut self) -> &mut PluginPipe {
        &mut self.pipe
    }
}

// ---- an integration plugin, driven as MochiPrep would -------------------------------------------

/// Calls an integration plugin over its pipe, and keeps what it says in between.
pub struct IntegrationDriver {
    pipe: IntegrationPipe,
    events: VecDeque<IntegrationEvent>,
    /// What came while a status was awaited.
    later: VecDeque<IntegrationEvent>,
    calls: u64,
    pub config: BTreeMap<String, String>,
}

impl IntegrationDriver {
    /// Drives the plugin behind `pipe`, whose `token` setting is `token`.
    pub fn new(pipe: IntegrationPipe, token: &str) -> Self {
        IntegrationDriver {
            pipe,
            events: VecDeque::new(),
            later: VecDeque::new(),
            calls: 0,
            config: BTreeMap::from([("token".into(), token.into())]),
        }
    }

    pub async fn call(&mut self, request: IntegrationRequest) -> Result<Value, IntegrationError> {
        let id = self.begin(request).await;
        self.end(id).await
    }

    /// Sends `request` without waiting for its answer; see [`IntegrationDriver::end`].
    pub async fn begin(&mut self, request: IntegrationRequest) -> u64 {
        self.calls += 1;
        let id = self.calls;
        self.pipe.send(id, request).await;
        id
    }

    /// The answer to the call `id`, keeping the events that come first.
    pub async fn end(&mut self, id: u64) -> Result<Value, IntegrationError> {
        loop {
            match self.pipe.next_line().await.expect("a reply") {
                Line::Reply(reply) => {
                    assert_eq!(reply.id, id);
                    return match reply.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Err(error) => Err(error),
                    };
                }
                Line::Event(event) => self.events.push_back(event),
            }
        }
    }

    pub async fn configure(&mut self, users: &[&str], chats: &[&str]) {
        self.configure_open(users, chats, &[]).await;
    }

    /// As [`IntegrationDriver::configure`], with `open` opened to everyone in `chats`.
    pub async fn configure_open(&mut self, users: &[&str], chats: &[&str], open: &[&str]) {
        let all = |ids: &[&str]| ids.iter().map(ToString::to_string).collect();
        let request = IntegrationRequest::Configure {
            config: self.config.clone(),
            users: all(users),
            chats: all(chats),
            open: all(open),
        };
        self.call(request).await.unwrap();
    }

    pub async fn event(&mut self) -> IntegrationEvent {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        match self.pipe.next_line().await.expect("an event") {
            Line::Event(event) => event,
            Line::Reply(reply) => panic!("an answer nobody asked for: {}", reply.id),
        }
    }

    /// The next event, which is a status.
    pub async fn status(&mut self) -> (ConnectionState, Option<String>) {
        match self.event().await {
            IntegrationEvent::Status { state, reason } => (state, reason),
            other => panic!("{other:?}"),
        }
    }

    /// The reason of the next status that is `state`, after any others.
    pub async fn until(&mut self, state: ConnectionState) -> Option<String> {
        loop {
            match self.event().await {
                IntegrationEvent::Status {
                    state: said,
                    reason,
                } if said == state => {
                    return reason;
                }
                IntegrationEvent::Status { .. } => {}
                other => self.later.push_back(other),
            }
        }
    }

    /// The next event that is not a status.
    pub async fn relayed(&mut self) -> IntegrationEvent {
        if let Some(event) = self.later.pop_front() {
            return event;
        }
        loop {
            match self.event().await {
                IntegrationEvent::Status { .. } => {}
                other => return other,
            }
        }
    }

    pub async fn places(&mut self) -> Vec<Destination> {
        let places = self.call(IntegrationRequest::Destinations).await.unwrap();
        serde_json::from_value(places).unwrap()
    }

    pub async fn deliver(
        &mut self,
        destination: &str,
        delivery: CardDelivery,
        users: &[&str],
    ) -> Result<Value, IntegrationError> {
        self.call(IntegrationRequest::Deliver {
            destination: destination.into(),
            delivery,
            users: users.iter().map(ToString::to_string).collect(),
            card: notice(),
        })
        .await
    }

    pub async fn respond(&mut self, id: &str, answer: Answer) -> Result<Value, IntegrationError> {
        let interaction = id.into();
        self.call(IntegrationRequest::Respond {
            interaction,
            answer,
        })
        .await
    }

    /// Ends the plugin. Every line it wrote.
    pub async fn finish(self) -> Vec<String> {
        self.pipe.finish().await
    }
}

/// The notification [`IntegrationDriver::deliver`] posts.
pub fn notice() -> Card {
    Card {
        color: 1,
        mark: "!".into(),
        title: "Agent paused".into(),
        fields: vec![CardField {
            name: "Agent".into(),
            value: "grid_1".into(),
        }],
        note: None,
        at_ms: 0,
        buttons: Vec::new(),
    }
}
