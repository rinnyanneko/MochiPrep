//! The Bybit plugin program over its JSON Lines protocol: each test drives `serve` through
//! in-memory pipes, with private trading against `mochi_bybit::fake::FakeBybit` and the public
//! feed against a small in-memory Bybit defined here. Nothing touches the network.

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_bybit::fake::{credentials, FakeBybit, API_KEY, SECRET_KEY};
use mochi_bybit::public::{self, BoxFuture, Connection, HttpReply};
use mochi_bybit::{BybitAdapter, HttpReply as TradeReply, HttpRequest, Transport};
use mochi_domain::{Environment, FeedState, OrderSide, Timeframe};
use mochi_exchange::venue::{
    AttachedRef, VenueAccountConfig, VenueAdapter, VenueAlgo, VenueAttachedAlgo, VenueMarginMode,
    VenueOrderType, VenuePlaceOrder,
};
use mochi_exchange_bybit::{manifest, serve, BybitPluginOptions};
use mochi_plugin_protocol::messages::{
    Envelope, Event, Line, Outcome, Request, VenueCall, WireError,
};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(10);
const REST: &str = "https://bybit.test";
const WS: &str = "ws://bybit.test/v5/public/linear";
const BTC: &str = "BTCUSDT";

/// Bybit's public side: REST answers one kline row and no other market data, and each
/// WebSocket dial hands its server end to the test.
struct PublicBybit {
    sockets: mpsc::UnboundedSender<DuplexStream>,
}

impl public::Transport for PublicBybit {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        let result = if url.contains("/v5/market/kline") {
            json!({ "list": [["1767225600000", "1", "2", "0.5", "1.5", "10", "11"]] })
        } else {
            json!({ "list": [] })
        };
        let body = json!({ "retCode": 0, "retMsg": "OK", "result": result, "time": 1 }).to_string();
        Box::pin(async move {
            Ok(HttpReply {
                status: 200,
                body: body.into_bytes(),
            })
        })
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        let (client, server) = tokio::io::duplex(1 << 16);
        let _ = self.sockets.send(server);
        Box::pin(async move { Ok(Box::new(client) as Box<dyn Connection>) })
    }
}

/// Holds the first request whose URL contains `part` until released, so a test can stop a call
/// midway; every other request goes straight to the fake.
struct Gate {
    inner: Arc<dyn Transport>,
    part: &'static str,
    armed: AtomicBool,
    reached: Arc<Notify>,
    release: Arc<Notify>,
    sent: Mutex<Vec<String>>,
}

impl Transport for Gate {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<TradeReply, String>> {
        self.sent.lock().unwrap().push(request.url.clone());
        let hold = request.url.contains(self.part) && self.armed.swap(false, Ordering::SeqCst);
        let (reached, release) = (self.reached.clone(), self.release.clone());
        let reply = self.inner.send(request);
        Box::pin(async move {
            if hold {
                reached.notify_one();
                release.notified().await;
            }
            reply.await
        })
    }
}

/// `serve` on one end of two pipes; the test holds the other ends and every line read.
struct Plugin {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    task: JoinHandle<()>,
    seen: Arc<Mutex<Vec<String>>>,
    bybit: Arc<FakeBybit>,
    sockets: mpsc::UnboundedReceiver<DuplexStream>,
}

impl Plugin {
    fn start() -> Plugin {
        let bybit = FakeBybit::new();
        let transport = bybit.transport();
        Plugin::start_with(bybit, transport)
    }

    fn start_with(bybit: Arc<FakeBybit>, transport: Arc<dyn Transport>) -> Plugin {
        let (sockets_tx, sockets) = mpsc::unbounded_channel();
        let options = BybitPluginOptions {
            rest_base: REST.into(),
            ws_url: WS.into(),
            trade_base: Some(REST.into()),
            trade_transport: Some(transport),
            feed_transport: Some(Arc::new(PublicBybit {
                sockets: sockets_tx,
            })),
        };
        let (input, plugin_input) = tokio::io::duplex(1 << 16);
        let (plugin_output, output) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(serve(BufReader::new(plugin_input), plugin_output, options));
        Plugin {
            input: Some(input),
            output: BufReader::new(output).lines(),
            task,
            seen: Arc::default(),
            bybit,
            sockets,
        }
    }

    async fn send_raw(&mut self, line: &str) {
        let input = self.input.as_mut().unwrap();
        input.write_all(line.as_bytes()).await.unwrap();
        input.write_all(b"\n").await.unwrap();
    }

    async fn send(&mut self, id: u64, request: Request) {
        let line = serde_json::to_string(&Envelope { id, request }).unwrap();
        self.send_raw(&line).await;
    }

    /// The next line the plugin writes, or `None` at its end of output.
    async fn next_line(&mut self) -> Option<Line> {
        let line = timeout(WAIT, self.output.next_line())
            .await
            .expect("the plugin writes within the wait")
            .unwrap()?;
        self.seen.lock().unwrap().push(line.clone());
        Some(serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line}: {e}")))
    }

    /// The reply to `id`, skipping events.
    async fn reply(&mut self, id: u64) -> Outcome {
        loop {
            match self.next_line().await.expect("a reply before the end") {
                Line::Reply(reply) if reply.id == id => return reply.outcome,
                Line::Reply(reply) => panic!("a reply to {} while waiting on {id}", reply.id),
                Line::Event(_) => {}
            }
        }
    }

    async fn call(&mut self, id: u64, request: Request) -> Outcome {
        self.send(id, request).await;
        self.reply(id).await
    }

    async fn ok(&mut self, id: u64, request: Request) -> Value {
        match self.call(id, request).await {
            Outcome::Ok(value) => value,
            Outcome::Err(error) => panic!("request {id} failed: {error:?}"),
        }
    }

    async fn open_session(&mut self, id: u64) -> u64 {
        let credentials = BTreeMap::from([
            ("api_key".to_string(), API_KEY.to_string()),
            ("secret_key".to_string(), SECRET_KEY.to_string()),
        ]);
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

    /// Closes stdin, then waits for `serve` to return and its output to end.
    async fn finish(mut self) -> Vec<String> {
        drop(self.input.take());
        timeout(WAIT, &mut self.task)
            .await
            .expect("serve returns once stdin ends")
            .unwrap();
        while self.next_line().await.is_some() {}
        self.seen.lock().unwrap().clone()
    }
}

fn venue(session: u64, call: VenueCall) -> Request {
    Request::Venue {
        session,
        call: Box::new(call),
    }
}

fn market_buy(local: &str) -> VenuePlaceOrder {
    VenuePlaceOrder {
        symbol: BTC.into(),
        margin_mode: VenueMarginMode::Isolated,
        side: OrderSide::Buy,
        order_type: VenueOrderType::Market,
        size: "0.01".into(),
        client_order_id: mochi_exchange::ids::to_cl_ord_id(local),
        price: None,
        reduce_only: None,
        attached_algos: None,
    }
}

#[test]
fn manifest_declares_bybit() {
    let manifest = manifest();
    assert_eq!(
        (manifest.id.as_str(), manifest.name.as_str()),
        ("bybit", "Bybit")
    );
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        manifest.environments,
        [Environment::Demo, Environment::Live]
    );
    let fields: Vec<(&str, bool)> = manifest
        .credential_fields
        .iter()
        .map(|f| (f.name.as_str(), f.secret))
        .collect();
    assert_eq!(fields, [("api_key", true), ("secret_key", true)]);
    let native = manifest.capabilities.native_protection;
    assert!(native.stop_loss && native.take_profit && !native.trailing);
    assert!(manifest.capabilities.key_permissions && manifest.capabilities.demo);
    assert_eq!(manifest.capabilities.client_order_lookup_window_secs, None);
    assert!(!manifest.capabilities.attached_algo_ids);
    assert_eq!(
        manifest.domains,
        ["api.bybit.com", "api-demo.bybit.com", "stream.bybit.com"]
    );
    assert_eq!(manifest.instrument_ids.template, "{base}USDT");
    assert_eq!(manifest.instrument_ids.keep_if_contains, "");
    let feed = manifest.feed.as_ref().unwrap();
    assert_eq!(
        (feed.provider.as_str(), feed.history_page),
        (public::PROVIDER, 0)
    );
    assert_eq!((manifest.executable_sha256, manifest.target), (None, None));
}

/// The manifest's rule, pages and capabilities are what `BybitAdapter` answers itself.
#[test]
fn manifest_matches_the_adapter() {
    let manifest = manifest();
    let adapter = BybitAdapter::new(FakeBybit::new().client());
    for symbol in ["BTCUSDT", "PEPEUSDT", ""] {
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
    assert_eq!(manifest.capabilities, adapter.capabilities());
}

#[tokio::test]
async fn serve_answers_hello_with_manifest() {
    let mut plugin = Plugin::start();
    let hello = plugin
        .ok(
            1,
            Request::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await;
    assert_eq!(hello, serde_json::to_value(manifest()).unwrap());
    plugin.finish().await;
}

#[tokio::test]
async fn open_session_then_account_config() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    let config = plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let config: VenueAccountConfig = serde_json::from_value(config).unwrap();
    assert!(config.can_trade && !config.can_withdraw);
    assert!(config.one_way_mode && config.account_mode_ok);

    plugin.bybit.state().withdraw = true;
    let config = plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    assert_eq!(config["can_withdraw"], true);
    plugin.finish().await;
}

/// Ruling 12: a session reads Bybit's clock first, so a clock ten minutes off still signs a
/// timestamp inside the receive window.
#[tokio::test]
async fn a_session_corrects_its_clock_before_the_first_call() {
    let mut plugin = Plugin::start();
    plugin.bybit.state().clock_skew_ms = 600_000;
    let session = plugin.open_session(1).await;
    plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let first = plugin.bybit.state().requests[0].path.clone();
    assert_eq!(first, "/v5/market/time");
    plugin.finish().await;
}

#[tokio::test]
async fn missing_credential_is_invalid() {
    let mut plugin = Plugin::start();
    let credentials = BTreeMap::from([("api_key".to_string(), API_KEY.to_string())]);
    let outcome = plugin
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
            text: "The secret_key field is missing".into()
        })
    );
    let outcome = plugin.call(2, venue(7, VenueCall::Balance)).await;
    assert_eq!(outcome, Outcome::Err(WireError::NoSession { session: 7 }));
    plugin.finish().await;
}

/// A call on a closed session says so with `no_session`, so the core opens a new one.
#[tokio::test]
async fn a_closed_session_answers_no_session() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, Request::CloseSession { session }).await;
    let outcome = plugin.call(3, venue(session, VenueCall::Balance)).await;
    assert_eq!(outcome, Outcome::Err(WireError::NoSession { session }));
    plugin.finish().await;
}

#[tokio::test]
async fn place_order_goes_to_bybit_and_a_rejection_keeps_its_text() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin
        .ok(
            2,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy("ord_1"),
                },
            ),
        )
        .await;
    assert_eq!(
        plugin.bybit.position(BTC).map(|(side, _)| side),
        Some("Buy".to_string())
    );

    // A zero quantity is refused by Bybit with 110017; the wire error is a rejection that
    // carries Bybit's code and text.
    let mut order = market_buy("ord_2");
    order.size = "0".into();
    let outcome = plugin
        .call(3, venue(session, VenueCall::PlaceOrder { order }))
        .await;
    let Outcome::Err(WireError::Rejection { display: text, .. }) = outcome else {
        panic!("{outcome:?}")
    };
    assert!(text.contains("Bybit"), "{text}");
    plugin.finish().await;
}

/// `get_algo` with an `attached` reference asks by (parent, leg); without one it asks by id.
#[tokio::test]
async fn get_algo_with_attached_dispatches_to_get_attached_algo() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    let adapter = BybitAdapter::new(plugin.bybit.client());
    let mut entry = market_buy("e1");
    entry.attached_algos = Some(vec![
        VenueAttachedAlgo {
            client_algo_id: Some(adapter.client_algo_id("e1:sl")),
            sl_trigger_price: Some("70000".into()),
            sl_order_price: Some("-1".into()),
            ..Default::default()
        },
        VenueAttachedAlgo {
            client_algo_id: Some(adapter.client_algo_id("e1:tp")),
            tp_trigger_price: Some("80000".into()),
            tp_order_price: Some("-1".into()),
            ..Default::default()
        },
    ]);
    let parent = entry.client_order_id.clone();
    plugin
        .ok(2, venue(session, VenueCall::PlaceOrder { order: entry }))
        .await;
    let attached = AttachedRef {
        symbol: BTC.into(),
        parent_client_order_id: parent,
        leg: "sl".into(),
    };
    let found = plugin
        .ok(
            3,
            venue(
                session,
                VenueCall::GetAlgo {
                    client_algo_id: "ignored".into(),
                    attached: Some(attached.clone()),
                },
            ),
        )
        .await;
    let found: VenueAlgo = serde_json::from_value(found).unwrap();
    let direct = adapter
        .get_attached_algo("ignored", attached)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, direct);
    assert_eq!(found.sl_trigger_price, direct.sl_trigger_price);

    // Asked by id alone, nothing is named "ignored".
    let none = plugin
        .ok(
            4,
            venue(
                session,
                VenueCall::GetAlgo {
                    client_algo_id: "ignored".into(),
                    attached: None,
                },
            ),
        )
        .await;
    assert_eq!(none, Value::Null);
    plugin.finish().await;
}

#[tokio::test]
async fn quotes_stream_as_events() {
    let mut plugin = Plugin::start();
    assert_eq!(plugin.ok(1, Request::FeedStart).await, Value::Null);
    let track = Request::Track {
        symbol: "PEPEUSDT".into(),
    };
    assert_eq!(plugin.ok(2, track).await, Value::Null);

    let stream = timeout(WAIT, plugin.sockets.recv()).await.unwrap().unwrap();
    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
    let subscribe = timeout(WAIT, server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let subscribe = subscribe.to_text().unwrap();
    assert!(subscribe.contains("tickers.PEPEUSDT"), "{subscribe}");
    let tick = json!({
        "topic": "tickers.PEPEUSDT", "type": "snapshot", "ts": 1_767_225_600_000i64,
        "data": { "symbol": "PEPEUSDT", "bid1Price": "0.1", "ask1Price": "0.3", "lastPrice": "0.2" }
    });
    server.send(Message::text(tick.to_string())).await.unwrap();

    let mut states = Vec::new();
    let quote = loop {
        match plugin.next_line().await.unwrap() {
            Line::Event(Event::Quote(quote)) => break quote,
            Line::Event(Event::FeedStatus(status)) => {
                assert_eq!(status.provider, public::PROVIDER);
                states.push(status.state);
            }
            other => panic!("{other:?}"),
        }
    };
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

    assert_eq!(plugin.ok(3, Request::FeedStop).await, Value::Null);
    plugin.finish().await;
}

#[tokio::test]
async fn candles_answer_oldest_first_through_the_feed() {
    let mut plugin = Plugin::start();
    let candles = plugin
        .ok(
            1,
            Request::Candles {
                symbol: BTC.into(),
                timeframe: Timeframe::M1,
                limit: 1,
            },
        )
        .await;
    assert_eq!(candles[0]["time"], 1_767_225_600_000i64);
    plugin.finish().await;
}

/// Replay stays on OKX's recorded bars: Bybit serves no history, and says so.
#[tokio::test]
async fn history_bars_is_invalid() {
    let mut plugin = Plugin::start();
    let outcome = plugin
        .call(
            9,
            Request::HistoryBars {
                symbol: BTC.into(),
                start: 1_767_225_600_000,
                minutes: 150,
            },
        )
        .await;
    assert!(
        matches!(outcome, Outcome::Err(WireError::Invalid { .. })),
        "{outcome:?}"
    );
    plugin.finish().await;
}

#[tokio::test]
async fn serve_returns_on_stdin_eof() {
    let bybit = FakeBybit::new();
    let gate = Arc::new(Gate {
        inner: bybit.transport(),
        part: "/v5/position/list",
        armed: AtomicBool::new(false),
        reached: Arc::default(),
        release: Arc::default(),
        sent: Mutex::default(),
    });
    let mut plugin = Plugin::start_with(bybit, gate.clone());
    let session = plugin.open_session(1).await;
    plugin.ok(2, Request::FeedStart).await;
    // A call still queued when stdin ends is dropped with its session, never sent.
    gate.armed.store(true, Ordering::SeqCst);
    plugin.send(3, venue(session, VenueCall::Positions)).await;
    timeout(WAIT, gate.reached.notified()).await.unwrap();
    plugin
        .send(
            4,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy("ord_1"),
                },
            ),
        )
        .await;
    let bybit = plugin.bybit.clone();
    plugin.finish().await;
    gate.release.notify_one();
    tokio::task::yield_now().await;
    assert!(bybit.position(BTC).is_none());
    assert!(!gate
        .sent
        .lock()
        .unwrap()
        .iter()
        .any(|url| url.contains("/v5/order/create")));
}

#[tokio::test]
async fn malformed_lines_are_skipped() {
    let mut plugin = Plugin::start();
    plugin.send_raw("not json").await;
    plugin
        .send_raw(r#"{"id":5,"method":"no_such_method"}"#)
        .await;
    assert_eq!(
        plugin.reply(5).await,
        Outcome::Err(WireError::Invalid {
            text: "The plugin could not read this request".into()
        })
    );
    plugin
        .ok(
            6,
            Request::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await;
    plugin.finish().await;
}

#[tokio::test]
async fn credentials_never_echoed() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    // A bad key, a request that cannot be read, and an unknown field, each holding the secrets.
    plugin.bybit.state().down = true;
    plugin.call(3, venue(session, VenueCall::Balance)).await;
    let bad = format!(
        r#"{{"id":4,"method":"open_session","params":{{"environment":"demo","credentials":{{"api_key":"{API_KEY}","secret_key":{SECRET_KEY:?},"extra":7}}}}}}"#
    );
    plugin.send_raw(&bad).await;
    plugin.reply(4).await;
    plugin
        .send_raw(&format!("{{\"id\":\"{SECRET_KEY}{API_KEY}\"}}"))
        .await;
    let extra = BTreeMap::from([
        ("api_key".to_string(), API_KEY.to_string()),
        ("secret_key".to_string(), SECRET_KEY.to_string()),
        ("other".to_string(), format!("{SECRET_KEY}-{API_KEY}")),
    ]);
    plugin
        .call(
            5,
            Request::OpenSession {
                environment: Environment::Live,
                credentials: extra,
            },
        )
        .await;
    plugin.ok(6, Request::CloseSession { session }).await;
    let seen = plugin.finish().await;
    assert!(seen.len() >= 6, "{seen:?}");
    for line in seen {
        assert!(!line.contains(SECRET_KEY), "{line}");
        assert!(!line.contains(API_KEY), "{line}");
    }
    // The fake's own credentials are the ones the plugin used.
    let _ = credentials();
}
