//! The OKX plugin program over its JSON Lines protocol: each test drives `serve` through in-memory
//! pipes, with private trading against `mochi_okx::fake::FakeOkx` and the public feed against a
//! small in-memory OKX defined here. Nothing touches the network.

use std::io;
use std::sync::Arc;

use mochi_domain::{Candle, OrderSide, Timeframe};
use mochi_exchange::venue::{VenueAccountConfig, VenueMarginMode, VenueOrderType, VenuePlaceOrder};
use mochi_exchange_okx::{manifest, serve, OkxPluginOptions};
use mochi_okx::fake::{FakeOkx, Refusal, API_KEY, PASSPHRASE, SECRET_KEY};
use mochi_okx::public::{self, Connection, HttpReply};
use mochi_okx::BoxFuture;
use mochi_plugin_protocol::messages::{Event, Line, Outcome, Request, VenueCall, WireError};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use mochi_plugin_sdk::test_support::{
    assert_manifest_matches, assert_no_secret_written, dial_pipe, json_reply, venue, FakePlugin,
    PluginPipe, WAIT,
};
use serde_json::{json, Value};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::time::timeout;

const REST: &str = "https://okx.test";
const WS: &str = "ws://okx.test/ws/v5/public";
const MINUTE: i64 = 60_000;
const START: i64 = 1_767_225_600_000;

/// OKX's public side: REST answers with no market data except history candles (one bar a
/// minute, newest first, `limit` older than `after`, back to `START`), and each WebSocket dial
/// hands its server end to the test.
struct PublicOkx {
    sockets: mpsc::UnboundedSender<DuplexStream>,
}

fn query(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")).map(str::to_string))
}

impl public::Transport for PublicOkx {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        let data = if url.contains("/market/history-candles") {
            let after: i64 = query(&url, "after").unwrap().parse().unwrap();
            let limit: usize = query(&url, "limit").unwrap().parse().unwrap();
            let mut rows = Vec::new();
            let mut t = after - MINUTE;
            while t >= START && rows.len() < limit {
                rows.push(json!([
                    t.to_string(),
                    "1",
                    "2",
                    "0.5",
                    "1.5",
                    "10",
                    "11",
                    "12",
                    "1"
                ]));
                t -= MINUTE;
            }
            Value::Array(rows)
        } else {
            json!([])
        };
        json_reply(json!({ "code": "0", "msg": "", "data": data }).to_string())
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        dial_pipe(&self.sockets)
    }
}

/// `serve` on one end of two pipes, with the fake OKX behind it.
type Plugin = FakePlugin<FakeOkx>;

const CREDENTIALS: &[(&str, &str)] = &[
    ("api_key", API_KEY),
    ("secret_key", SECRET_KEY),
    ("passphrase", PASSPHRASE),
];

fn start() -> Plugin {
    let okx = FakeOkx::new();
    let (sockets_tx, sockets) = mpsc::unbounded_channel();
    let options = OkxPluginOptions {
        rest_base: REST.into(),
        ws_url: WS.into(),
        trade_base: Some(REST.into()),
        trade_transport: Some(okx.transport()),
        feed_transport: Some(Arc::new(PublicOkx {
            sockets: sockets_tx,
        })),
        private_streams: false,
    };
    let pipe = PluginPipe::start(|input, output| serve(input, output, options));
    FakePlugin::new(pipe, okx, sockets, CREDENTIALS)
}

fn market_buy() -> VenuePlaceOrder {
    VenuePlaceOrder {
        symbol: "BTCUSDT".into(),
        margin_mode: VenueMarginMode::Isolated,
        side: OrderSide::Buy,
        order_type: VenueOrderType::Market,
        size: "1".into(),
        client_order_id: mochi_okx::to_cl_ord_id("ord_1"),
        price: None,
        reduce_only: None,
        attached_algos: None,
    }
}

#[test]
fn manifest_declares_okx() {
    let manifest = manifest();
    assert_eq!(
        (manifest.id.as_str(), manifest.name.as_str()),
        ("okx", "OKX")
    );
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);
    let fields: Vec<(&str, bool)> = manifest
        .credential_fields
        .iter()
        .map(|f| (f.name.as_str(), f.secret))
        .collect();
    assert_eq!(
        fields,
        [
            ("api_key", true),
            ("secret_key", true),
            ("passphrase", true)
        ]
    );
    let native = manifest.capabilities.native_protection;
    assert!(native.stop_loss && native.take_profit && native.trailing);
    assert!(manifest.capabilities.key_permissions && manifest.capabilities.demo);
    assert_eq!(manifest.capabilities.client_order_lookup_window_secs, None);
    assert_eq!(
        manifest.domains,
        [
            "www.okx.com",
            "openapi.okx.com",
            "ws.okx.com",
            "wspap.okx.com"
        ]
    );
    assert!(manifest.capabilities.account_stream);
    let feed = manifest.feed.as_ref().unwrap();
    assert_eq!(
        (feed.provider.as_str(), feed.history_page),
        (public::PROVIDER, public::HISTORY_PAGE)
    );
    assert_eq!((manifest.executable_sha256, manifest.target), (None, None));
}

/// The manifest's rule and page sizes are what `OkxAdapter` answers itself.
#[test]
fn manifest_matches_the_adapter() {
    let client = mochi_okx::OkxClient::new(
        mochi_okx::fake::credentials(),
        mochi_okx::Venue::OkxDemo,
        FakeOkx::new().transport(),
    );
    let adapter = mochi_okx::OkxAdapter::new(client);
    let symbols = ["BTCUSDT", "PEPEUSDT", "BTC-USD-SWAP", "", "USDT"];
    assert_manifest_matches(&manifest(), &adapter, &symbols);
}

#[tokio::test]
async fn hello_returns_manifest() {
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
    assert_eq!(config.uid.as_deref(), Some("42"));
    assert!(config.can_trade && !config.can_withdraw);
    assert!(config.one_way_mode && config.account_mode_ok);
    // Demo requests carry OKX's simulated-trading header.
    assert_eq!(
        plugin.fake.state().simulated_headers,
        [Some("1".to_string())]
    );

    plugin.fake.state().perm = "read_only,trade,withdraw".into();
    let config = plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    assert_eq!(config["can_withdraw"], true);
    plugin.finish().await;
}

#[tokio::test]
async fn missing_credential_is_invalid() {
    let mut plugin = start();
    let credentials = [("api_key", API_KEY), ("secret_key", SECRET_KEY)];
    plugin
        .assert_missing_credential(&credentials, "passphrase")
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
async fn place_order_rejection_keeps_okx_text() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    plugin.fake.state().reject_next = Some(Refusal::new(
        "51008",
        "Order failed. Insufficient USDT margin in account",
    ));
    let outcome = plugin
        .call(
            2,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy(),
                },
            ),
        )
        .await;
    assert_eq!(
        outcome,
        Outcome::Err(WireError::Rejection {
            code: "51008".into(),
            message: "Order failed. Insufficient USDT margin in account".into(),
            display: "OKX 51008: Order failed. Insufficient USDT margin in account".into(),
            reject_kind: None,
        })
    );
    plugin.finish().await;
}

#[tokio::test]
async fn lost_answer_is_unknown() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    plugin.fake.state().lose_next_response = true;
    let outcome = plugin
        .call(
            2,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy(),
                },
            ),
        )
        .await;
    assert!(
        matches!(outcome, Outcome::Err(WireError::Unknown { .. })),
        "{outcome:?}"
    );
    // The order reached OKX all the same: the core resolves it by lookup.
    let order = plugin
        .ok(
            3,
            venue(
                session,
                VenueCall::GetOrder {
                    symbol: "BTCUSDT".into(),
                    client_order_id: mochi_okx::to_cl_ord_id("ord_1"),
                },
            ),
        )
        .await;
    assert_eq!(order["state"], json!({ "text": "filled" }));
    plugin.finish().await;
}

/// A session's calls reach OKX one at a time, in the order they were sent.
#[tokio::test]
async fn session_calls_keep_their_order() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    let hold = plugin.fake.hold_next("POST", "/trade/order");
    plugin
        .send(
            2,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy(),
                },
            ),
        )
        .await;
    plugin.send(3, venue(session, VenueCall::Positions)).await;
    timeout(WAIT, hold.reached()).await.unwrap();
    // Feed calls do not wait behind a session.
    let candles = plugin
        .ok(
            4,
            Request::Candles {
                symbol: "BTCUSDT".into(),
                timeframe: Timeframe::M1,
                limit: 10,
            },
        )
        .await;
    assert_eq!(candles, json!([]));
    // The fake records a held request once released: the positions read was never sent.
    assert!(plugin.fake.state().calls.is_empty());
    hold.release();
    assert!(matches!(plugin.reply(2).await, Outcome::Ok(_)));
    assert!(matches!(plugin.reply(3).await, Outcome::Ok(_)));
    assert_eq!(
        plugin.fake.state().calls,
        ["POST /api/v5/trade/order", "GET /api/v5/account/positions"]
    );
    plugin.finish().await;
}

#[tokio::test]
async fn quotes_stream_as_events() {
    let mut plugin = start();
    let tick = json!({
        "arg": { "channel": "tickers", "instId": "PEPE-USDT-SWAP" },
        "data": [{ "bidPx": "0.1", "askPx": "0.3", "last": "0.2", "ts": "1767225600000" }]
    });
    plugin
        .assert_quotes_stream_as_events(public::PROVIDER, "PEPE-USDT-SWAP", tick)
        .await;
    plugin.finish().await;
}

/// The core asks only a plugin that declares it, so the manifest and the answer go together.
#[tokio::test]
async fn market_summary_is_declared_and_answered() {
    assert!(manifest().feed.unwrap().market_summary);
    let mut plugin = start();
    let rows = plugin.ok(2, Request::MarketSummary).await;
    // This OKX lists nothing.
    assert_eq!(rows, json!([]));
    plugin.finish().await;
}

#[tokio::test]
async fn history_bars_reports_progress() {
    let mut plugin = start();
    plugin
        .send(
            9,
            Request::HistoryBars {
                symbol: "BTCUSDT".into(),
                start: START,
                minutes: 150,
            },
        )
        .await;
    let mut progress = Vec::new();
    let bars = loop {
        match plugin.next_line().await.unwrap() {
            Line::Event(Event::HistoryProgress { id, minutes }) => {
                assert_eq!(id, 9);
                progress.push(minutes);
            }
            Line::Reply(reply) => {
                assert_eq!(reply.id, 9);
                break reply.outcome;
            }
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(progress, [100, 150, 150]);
    let Outcome::Ok(bars) = bars else {
        panic!("{bars:?}")
    };
    let bars: Vec<Candle> = serde_json::from_value(bars).unwrap();
    assert_eq!(bars.len(), 150);
    assert_eq!(bars[0].time, START);
    assert_eq!(bars[149].time, START + 149 * MINUTE);
    plugin.finish().await;
}

#[tokio::test]
async fn serve_returns_on_stdin_eof() {
    let mut plugin = start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, Request::FeedStart).await;
    // A call still queued when stdin ends is dropped with its session, never sent.
    let hold = plugin.fake.hold_next("GET", "/account/positions");
    plugin.send(3, venue(session, VenueCall::Positions)).await;
    timeout(WAIT, hold.reached()).await.unwrap();
    plugin
        .send(
            4,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy(),
                },
            ),
        )
        .await;
    let okx = plugin.fake.clone();
    plugin.finish().await;
    hold.release();
    tokio::task::yield_now().await;
    assert!(okx.state().placed.is_empty());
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
        r#"{{"id":4,"method":"open_session","params":{{"environment":"demo","credentials":{{"api_key":"{API_KEY}","secret_key":{SECRET_KEY:?},"passphrase":7}}}}}}"#
    );
    let unreadable = format!("{{\"id\":\"{SECRET_KEY}{PASSPHRASE}\"}}");
    let extra = [
        ("api_key", API_KEY.to_string()),
        ("secret_key", SECRET_KEY.to_string()),
        ("passphrase", PASSPHRASE.to_string()),
        ("other", format!("{SECRET_KEY}-{PASSPHRASE}")),
    ];
    plugin
        .send_secret_probes(session, &bad, &unreadable, &extra)
        .await;
    let seen = plugin.finish().await;
    assert_no_secret_written(&seen, &[SECRET_KEY, PASSPHRASE]);
}
