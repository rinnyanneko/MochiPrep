//! The Bybit plugin program over its JSON Lines protocol: each test drives `serve` through
//! in-memory pipes, with private trading against `mochi_bybit::fake::FakeBybit` and the public
//! feed against a small in-memory Bybit defined here. Nothing touches the network.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mochi_bybit::fake::{credentials, FakeBybit, API_KEY, SECRET_KEY};
use mochi_bybit::public::{self, BoxFuture, Connection, HttpReply};
use mochi_bybit::{BybitAdapter, HttpReply as TradeReply, HttpRequest, Transport};
use mochi_domain::{Environment, OrderSide, Timeframe};
use mochi_exchange::venue::{
    AttachedRef, VenueAccountConfig, VenueAdapter, VenueAlgo, VenueAttachedAlgo, VenueMarginMode,
    VenueOrderType, VenuePlaceOrder,
};
use mochi_exchange_bybit::{manifest, serve, BybitPluginOptions};
use mochi_plugin_protocol::messages::{Outcome, Request, VenueCall, WireError};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use mochi_plugin_sdk::test_support::{
    assert_manifest_matches, assert_no_secret_written, dial_pipe, json_reply, venue, FakePlugin,
    PluginPipe, WAIT,
};
use serde_json::{json, Value};
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;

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
        json_reply(json!({ "retCode": 0, "retMsg": "OK", "result": result, "time": 1 }).to_string())
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        dial_pipe(&self.sockets)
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

/// `serve` on one end of two pipes, with the fake Bybit behind it.
type Plugin = FakePlugin<FakeBybit>;

const CREDENTIALS: &[(&str, &str)] = &[("api_key", API_KEY), ("secret_key", SECRET_KEY)];

fn start() -> Plugin {
    let bybit = FakeBybit::new();
    let transport = bybit.transport();
    start_with(bybit, transport)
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
        private_streams: false,
    };
    let pipe = PluginPipe::start(|input, output| serve(input, output, options));
    FakePlugin::new(pipe, bybit, sockets, CREDENTIALS)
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
        [
            "api.bybit.com",
            "api-demo.bybit.com",
            "stream.bybit.com",
            "stream-demo.bybit.com"
        ]
    );
    assert!(manifest.capabilities.account_stream);
    assert_eq!(manifest.instrument_ids.template, "{base}USDT");
    assert_eq!(manifest.instrument_ids.keep_if_contains, "");
    let feed = manifest.feed.as_ref().unwrap();
    assert_eq!(
        (feed.provider.as_str(), feed.history_page),
        (public::PROVIDER, public::HISTORY_PAGE)
    );
    assert_eq!((manifest.executable_sha256, manifest.target), (None, None));
}

/// The manifest's rule, pages and capabilities are what `BybitAdapter` answers itself.
#[test]
fn manifest_matches_the_adapter() {
    let manifest = manifest();
    let adapter = BybitAdapter::new(FakeBybit::new().client());
    assert_manifest_matches(&manifest, &adapter, &["BTCUSDT", "PEPEUSDT", ""]);
    assert_eq!(manifest.capabilities, adapter.capabilities());
}

#[tokio::test]
async fn serve_answers_hello_with_manifest() {
    let mut plugin = start();
    plugin.assert_hello(1, &manifest()).await;
    plugin.finish().await;
}

#[tokio::test]
async fn open_session_then_account_config() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    let config = plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let config: VenueAccountConfig = serde_json::from_value(config).unwrap();
    assert!(config.can_trade && !config.can_withdraw);
    assert!(config.one_way_mode && config.account_mode_ok);

    plugin.fake.state().withdraw = true;
    let config = plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    assert_eq!(config["can_withdraw"], true);
    plugin.finish().await;
}

/// Ruling 12: a session reads Bybit's clock first, so a clock ten minutes off still signs a
/// timestamp inside the receive window.
#[tokio::test]
async fn a_session_corrects_its_clock_before_the_first_call() {
    let mut plugin = start();
    plugin.fake.state().clock_skew_ms = 600_000;
    let session = plugin.open_session(1).await;
    plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let first = plugin.fake.state().requests[0].path.clone();
    assert_eq!(first, "/v5/market/time");
    plugin.finish().await;
}

/// Fails as a bug would: Bybit's clock read, which a new session makes first, panics once
/// released.
struct PanicsOnTime {
    inner: Arc<dyn Transport>,
    release: Arc<Notify>,
}

impl Transport for PanicsOnTime {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<TradeReply, String>> {
        if !request.url.contains("/v5/market/time") {
            return self.inner.send(request);
        }
        let release = self.release.clone();
        Box::pin(async move {
            release.notified().await;
            panic!("the clock read failed")
        })
    }
}

/// A session whose preparation panics answers the calls queued behind it as stopped, as a
/// session whose call panics does, instead of leaving them to the core's timeout.
#[tokio::test]
async fn a_session_whose_clock_read_panics_answers_its_calls() {
    let bybit = FakeBybit::new();
    let release = Arc::new(Notify::new());
    let transport: Arc<dyn Transport> = Arc::new(PanicsOnTime {
        inner: bybit.transport(),
        release: release.clone(),
    });
    let mut plugin = start_with(bybit, transport);
    let session = plugin.open_session(1).await;
    plugin
        .send(2, venue(session, VenueCall::AccountConfig))
        .await;
    // The serve loop queues the call behind the preparation before it fails.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.notify_one();
    let outcome = timeout(WAIT, plugin.reply(2))
        .await
        .expect("the queued call is answered");
    assert_eq!(
        outcome,
        Outcome::Err(WireError::Unknown {
            text: "The Bybit session stopped".into()
        })
    );
    plugin.finish().await;
}

#[tokio::test]
async fn missing_credential_is_invalid() {
    let mut plugin = start();
    plugin
        .assert_missing_credential(&[("api_key", API_KEY)], "secret_key")
        .await;
    plugin.finish().await;
}

/// A call on a closed session says so with `no_session`, so the core opens a new one.
#[tokio::test]
async fn a_closed_session_answers_no_session() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    plugin
        .assert_closed_session_answers_no_session(session)
        .await;
    plugin.finish().await;
}

#[tokio::test]
async fn place_order_goes_to_bybit_and_a_rejection_keeps_its_text() {
    let mut plugin = start();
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
        plugin.fake.position(BTC).map(|(side, _)| side),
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
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    let adapter = BybitAdapter::new(plugin.fake.client());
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
    let mut plugin = start();
    let tick = json!({
        "topic": "tickers.PEPEUSDT", "type": "snapshot", "ts": 1_767_225_600_000i64,
        "data": { "symbol": "PEPEUSDT", "bid1Price": "0.1", "ask1Price": "0.3", "lastPrice": "0.2" }
    });
    plugin
        .assert_quotes_stream_as_events(public::PROVIDER, "tickers.PEPEUSDT", tick)
        .await;
    plugin.finish().await;
}

/// The core asks only a plugin that declares it, so the manifest and the answer go together.
#[tokio::test]
async fn market_summary_is_declared_and_answered() {
    assert!(manifest().feed.unwrap().market_summary);
    let mut plugin = start();
    let rows = plugin.ok(2, Request::MarketSummary).await;
    // This Bybit lists nothing.
    assert_eq!(rows, json!([]));
    plugin.finish().await;
}

#[tokio::test]
async fn candles_answer_oldest_first_through_the_feed() {
    let mut plugin = start();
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

/// The replay's bars: the in-memory Bybit has one, at the span's first minute.
#[tokio::test]
async fn history_bars_answers_the_spans_bars() {
    let mut plugin = start();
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
    let Outcome::Ok(bars) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(bars[0]["time"], 1_767_225_600_000i64);
    assert_eq!(bars.as_array().unwrap().len(), 1);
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
    let mut plugin = start_with(bybit, gate.clone());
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
    let bybit = plugin.fake.clone();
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
    let mut plugin = start();
    plugin.assert_malformed_lines_are_skipped().await;
    plugin.finish().await;
}

#[tokio::test]
async fn credentials_never_echoed() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    // A bad key, a request that cannot be read, and an unknown field, each holding the secrets.
    plugin.fake.state().down = true;
    let bad = format!(
        r#"{{"id":4,"method":"open_session","params":{{"environment":"demo","credentials":{{"api_key":"{API_KEY}","secret_key":{SECRET_KEY:?},"extra":7}}}}}}"#
    );
    let unreadable = format!("{{\"id\":\"{SECRET_KEY}{API_KEY}\"}}");
    let extra = [
        ("api_key", API_KEY.to_string()),
        ("secret_key", SECRET_KEY.to_string()),
        ("other", format!("{SECRET_KEY}-{API_KEY}")),
    ];
    plugin
        .send_secret_probes(session, &bad, &unreadable, &extra)
        .await;
    let seen = plugin.finish().await;
    assert_no_secret_written(&seen, &[SECRET_KEY, API_KEY]);
    // The fake's own credentials are the ones the plugin used.
    let _ = credentials();
}
