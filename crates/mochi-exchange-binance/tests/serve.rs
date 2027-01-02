//! The Binance plugin program over its JSON Lines protocol: each test drives `serve` through
//! in-memory pipes, with private trading against `mochi_binance::fake::FakeBinance` and the
//! public feed against a small in-memory Binance defined here. Nothing touches the network.

use std::io;
use std::sync::{Arc, Mutex};

use futures_util::SinkExt;
use mochi_binance::fake::{credentials, FakeBinance, API_KEY, SECRET_KEY};
use mochi_binance::public::{self, BoxFuture, Connection, HttpReply};
use mochi_binance::BinanceAdapter;
use mochi_domain::{Environment, FeedState, OrderSide, Timeframe};
use mochi_exchange::venue::{
    VenueAccountConfig, VenueAdapter, VenueMarginMode, VenueOrderType, VenuePlaceOrder,
};
use mochi_exchange_binance::{manifest, serve, BinancePluginOptions};
use mochi_plugin_protocol::messages::{Outcome, Request, VenueCall};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use mochi_plugin_sdk::test_support::{
    accept_feed, assert_manifest_matches, assert_no_secret_written, dial_pipe, json_reply, venue,
    FakePlugin, PluginPipe, WAIT,
};
use serde_json::{json, Value};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const REST: &str = "https://binance.test";
const WS: &str = "ws://binance.test";
const BTC: &str = "BTCUSDT";

/// Binance's public side: REST answers one kline row (none to a `startTime` after it) and
/// nothing else, and each WebSocket dial hands its server end to the test.
struct PublicBinance {
    sockets: mpsc::UnboundedSender<DuplexStream>,
    dialled: Arc<Mutex<Vec<String>>>,
}

impl public::Transport for PublicBinance {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        let after_the_bar = url
            .split(['?', '&'])
            .find_map(|pair| pair.strip_prefix("startTime="))
            .is_some_and(|from| from.parse::<i64>().unwrap() > 1767225600000);
        if after_the_bar {
            json_reply("[]".into())
        } else if url.contains("/fapi/v1/klines") {
            json_reply(
                json!([[
                    1767225600000i64,
                    "1",
                    "2",
                    "0.5",
                    "1.5",
                    "10",
                    1767225659999i64,
                    "0",
                    1,
                    "0",
                    "0",
                    "0"
                ]])
                .to_string(),
            )
        } else if url.contains("/fapi/v1/exchangeInfo") {
            json_reply(json!({ "symbols": [] }).to_string())
        } else {
            json_reply(json!([]).to_string())
        }
    }

    fn dial(&self, url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        self.dialled.lock().unwrap().push(url);
        dial_pipe(&self.sockets)
    }
}

/// `serve` on one end of two pipes, with the fake Binance behind it.
type Plugin = FakePlugin<FakeBinance>;

const CREDENTIALS: &[(&str, &str)] = &[("api_key", API_KEY), ("secret_key", SECRET_KEY)];

fn start() -> (Plugin, Arc<Mutex<Vec<String>>>) {
    let binance = FakeBinance::new();
    let transport = binance.transport();
    let (sockets_tx, sockets) = mpsc::unbounded_channel();
    let dialled = Arc::new(Mutex::new(Vec::new()));
    let options = BinancePluginOptions {
        rest_base: REST.into(),
        ws_url: WS.into(),
        // The fake answers by each endpoint's real host, so the clients keep Demo's own.
        trade_base: None,
        trade_transport: Some(transport),
        feed_transport: Some(Arc::new(PublicBinance {
            sockets: sockets_tx,
            dialled: dialled.clone(),
        })),
        private_streams: false,
    };
    let pipe = PluginPipe::start(|input, output| serve(input, output, options));
    (
        FakePlugin::new(pipe, binance, sockets, CREDENTIALS),
        dialled,
    )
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
fn manifest_declares_binance() {
    let manifest = manifest();
    assert_eq!(
        (manifest.id.as_str(), manifest.name.as_str()),
        ("binance", "Binance")
    );
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        manifest.environments,
        [Environment::Demo, Environment::Live]
    );
    let fields: Vec<(&str, &str, bool)> = manifest
        .credential_fields
        .iter()
        .map(|f| (f.name.as_str(), f.label.as_str(), f.secret))
        .collect();
    assert_eq!(
        fields,
        [
            ("api_key", "API Key", true),
            ("secret_key", "Secret Key", true)
        ]
    );
    assert!(manifest.capabilities.key_permissions && manifest.capabilities.demo);
    assert_eq!(
        manifest.domains,
        [
            "fapi.binance.com",
            "demo-fapi.binance.com",
            "api.binance.com",
            "demo-api.binance.com",
            "fstream.binance.com",
            "fstream.binancefuture.com"
        ]
    );
    assert!(manifest.capabilities.account_stream);
    assert_eq!(manifest.instrument_ids.quote_suffix, "USDT");
    assert_eq!(manifest.instrument_ids.template, "{base}USDT");
    assert_eq!(manifest.instrument_ids.keep_if_contains, "");
    let feed = manifest.feed.as_ref().unwrap();
    assert_eq!(
        (
            feed.provider.as_str(),
            feed.history_page,
            feed.instruments_partial
        ),
        (public::PROVIDER, public::HISTORY_PAGE, true)
    );
    assert_eq!((manifest.executable_sha256, manifest.target), (None, None));
}

/// The manifest's rule, pages and capabilities are what `BinanceAdapter` answers itself.
#[test]
fn manifest_matches_the_adapter() {
    let manifest = manifest();
    let adapter = BinanceAdapter::new(FakeBinance::new().client());
    assert_manifest_matches(&manifest, &adapter, &["BTCUSDT", "1000PEPEUSDT", ""]);
    assert_eq!(manifest.capabilities, adapter.capabilities());
}

#[tokio::test]
async fn serve_answers_hello_with_manifest() {
    let (mut plugin, _) = start();
    plugin.assert_hello(1, &manifest()).await;
    plugin.finish().await;
}

#[tokio::test]
async fn open_session_then_account_config() {
    let (mut plugin, _) = start();
    let session = plugin.open_session(1).await;
    let config = plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let config: VenueAccountConfig = serde_json::from_value(config).unwrap();
    assert!(config.can_trade && !config.can_withdraw);

    plugin.fake.state().withdraw = true;
    let config = plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    assert_eq!(config["can_withdraw"], true);
    plugin.finish().await;
}

/// A session reads Binance's clock first, so a clock ten minutes off still signs a timestamp
/// inside the receive window.
#[tokio::test]
async fn a_session_corrects_its_clock_before_the_first_call() {
    let (mut plugin, _) = start();
    plugin.fake.state().clock_skew_ms = 600_000;
    let session = plugin.open_session(1).await;
    plugin.ok(2, venue(session, VenueCall::AccountConfig)).await;
    let first = plugin.fake.state().requests[0].path.clone();
    assert_eq!(first, "/fapi/v1/time");
    plugin.finish().await;
}

#[tokio::test]
async fn missing_credential_is_invalid() {
    let (mut plugin, _) = start();
    plugin
        .assert_missing_credential(&[("api_key", API_KEY)], "secret_key")
        .await;
    plugin.finish().await;
}

/// A call on a closed session says so with `no_session`, so the core opens a new one.
#[tokio::test]
async fn a_closed_session_answers_no_session() {
    let (mut plugin, _) = start();
    let session = plugin.open_session(1).await;
    plugin
        .assert_closed_session_answers_no_session(session)
        .await;
    plugin.finish().await;
}

#[tokio::test]
async fn place_order_goes_to_binance() {
    let (mut plugin, _) = start();
    plugin.fake.set_price(BTC, "100");
    let session = plugin.open_session(1).await;
    let placed = plugin
        .call(
            2,
            venue(
                session,
                VenueCall::PlaceOrder {
                    order: market_buy("ord_1"),
                },
            ),
        )
        .await;
    assert!(matches!(placed, Outcome::Ok(_)), "{placed:?}");
    assert_eq!(plugin.fake.position(BTC).as_deref(), Some("0.01"));
    plugin.finish().await;
}

/// Binance's two public streams are two sockets, each subscribed to its own streams, and the
/// quote merges them.
#[tokio::test]
async fn quotes_stream_from_both_sockets() {
    let (mut plugin, dialled) = start();
    assert_eq!(plugin.ok(1, Request::FeedStart).await, Value::Null);
    assert_eq!(
        plugin
            .ok(
                2,
                Request::Track {
                    symbol: "PEPEUSDT".into()
                }
            )
            .await,
        Value::Null
    );
    let (mut first, first_frame) = accept_feed(&mut plugin.sockets).await;
    let (mut second, second_frame) = accept_feed(&mut plugin.sockets).await;
    let mut urls = dialled.lock().unwrap().clone();
    urls.sort();
    assert_eq!(
        urls,
        [
            "ws://binance.test/market/stream",
            "ws://binance.test/public/stream"
        ]
    );
    // Which server end is which follows from the frame it was sent.
    let (public_end, market_end) = if first_frame.contains("bookTicker") {
        assert!(second_frame.contains("pepeusdt@markPrice@1s"));
        (&mut first, &mut second)
    } else {
        assert!(first_frame.contains("pepeusdt@markPrice@1s"));
        (&mut second, &mut first)
    };
    let event = |stream: &str, data: Value| {
        Message::text(json!({ "stream": stream, "data": data }).to_string())
    };
    market_end
        .send(event(
            "pepeusdt@ticker",
            json!({ "e": "24hrTicker", "E": 1_767_225_600_000i64, "s": "PEPEUSDT", "c": "0.2" }),
        ))
        .await
        .unwrap();
    public_end
        .send(event(
            "pepeusdt@bookTicker",
            json!({ "e": "bookTicker", "E": 1_767_225_600_100i64, "s": "PEPEUSDT", "b": "0.1", "a": "0.3" }),
        ))
        .await
        .unwrap();

    let (quote, states) = plugin.next_quote(public::PROVIDER).await;
    assert_eq!(states.last(), Some(&FeedState::Connected), "{states:?}");
    assert_eq!(
        (
            quote.symbol.as_str(),
            quote.bid.as_str(),
            quote.ask.as_str(),
            quote.last.as_str()
        ),
        ("PEPEUSDT", "0.1", "0.3", "0.2")
    );
    assert_eq!((quote.mark.as_str(), quote.mark_estimated), ("0.2", true));
    assert_eq!(plugin.ok(3, Request::FeedStop).await, Value::Null);
    plugin.finish().await;
}

/// The core asks only a plugin that declares it, so the manifest and the answer go together.
#[tokio::test]
async fn market_summary_is_declared_and_answered() {
    assert!(manifest().feed.unwrap().market_summary);
    let (mut plugin, _dialled) = start();
    let rows = plugin.ok(2, Request::MarketSummary).await;
    // This Binance lists nothing.
    assert_eq!(rows, json!([]));
    plugin.finish().await;
}

#[tokio::test]
async fn candles_answer_oldest_first_through_the_feed() {
    let (mut plugin, _) = start();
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

/// The replay's bars: the in-memory Binance has one, at the span's first minute.
#[tokio::test]
async fn history_bars_answers_the_spans_bars() {
    let (mut plugin, _) = start();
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
    let (mut plugin, _) = start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, Request::FeedStart).await;
    plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    // `finish` closes stdin and fails the test unless `serve` returns and its output ends.
    timeout(WAIT, plugin.finish()).await.expect("serve ends");
}

#[tokio::test]
async fn malformed_lines_are_skipped() {
    let (mut plugin, _) = start();
    plugin.assert_malformed_lines_are_skipped().await;
    plugin.finish().await;
}

#[tokio::test]
async fn credentials_never_echoed() {
    let (mut plugin, _) = start();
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
