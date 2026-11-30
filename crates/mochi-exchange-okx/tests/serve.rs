//! The OKX plugin program over its JSON Lines protocol: each test drives `serve` through in-memory
//! pipes, with private trading against `mochi_okx::fake::FakeOkx` and the public feed against a
//! small in-memory OKX defined here. Nothing touches the network.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_domain::{Candle, Environment, FeedState, OrderSide, Timeframe};
use mochi_exchange::venue::{
    VenueAccountConfig, VenueAdapter, VenueMarginMode, VenueOrderType, VenuePlaceOrder,
};
use mochi_exchange_okx::{manifest, serve, OkxPluginOptions};
use mochi_okx::fake::{FakeOkx, Refusal, API_KEY, PASSPHRASE, SECRET_KEY};
use mochi_okx::public::{self, Connection, HttpReply};
use mochi_okx::BoxFuture;
use mochi_plugin_protocol::messages::{
    Envelope, Event, Line, Outcome, Request, VenueCall, WireError,
};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(10);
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
        let body = json!({ "code": "0", "msg": "", "data": data }).to_string();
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

/// `serve` on one end of two pipes; the test holds the other ends and every line read.
struct Plugin {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    task: JoinHandle<()>,
    seen: Arc<Mutex<Vec<String>>>,
    okx: Arc<FakeOkx>,
    sockets: mpsc::UnboundedReceiver<DuplexStream>,
}

impl Plugin {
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
        };
        let (input, plugin_input) = tokio::io::duplex(1 << 16);
        let (plugin_output, output) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(serve(BufReader::new(plugin_input), plugin_output, options));
        Plugin {
            input: Some(input),
            output: BufReader::new(output).lines(),
            task,
            seen: Arc::default(),
            okx,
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
            ("passphrase".to_string(), PASSPHRASE.to_string()),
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
        ["www.okx.com", "openapi.okx.com", "ws.okx.com"]
    );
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
    let manifest = manifest();
    let client = mochi_okx::OkxClient::new(
        mochi_okx::fake::credentials(),
        mochi_okx::Venue::OkxDemo,
        FakeOkx::new().transport(),
    );
    let adapter = mochi_okx::OkxAdapter::new(client);
    for symbol in ["BTCUSDT", "PEPEUSDT", "BTC-USD-SWAP", "", "USDT"] {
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

#[tokio::test]
async fn hello_returns_manifest() {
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
    assert_eq!(config.uid.as_deref(), Some("42"));
    assert!(config.can_trade && !config.can_withdraw);
    assert!(config.one_way_mode && config.account_mode_ok);
    // Demo requests carry OKX's simulated-trading header.
    assert_eq!(
        plugin.okx.state().simulated_headers,
        [Some("1".to_string())]
    );

    plugin.okx.state().perm = "read_only,trade,withdraw".into();
    let config = plugin.ok(3, venue(session, VenueCall::AccountConfig)).await;
    assert_eq!(config["can_withdraw"], true);
    plugin.finish().await;
}

#[tokio::test]
async fn missing_credential_is_invalid() {
    let mut plugin = Plugin::start();
    let credentials = BTreeMap::from([
        ("api_key".to_string(), API_KEY.to_string()),
        ("secret_key".to_string(), SECRET_KEY.to_string()),
    ]);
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
            text: "The passphrase field is missing".into()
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
async fn place_order_rejection_keeps_okx_text() {
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin.okx.state().reject_next = Some(Refusal::new(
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
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin.okx.state().lose_next_response = true;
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
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    let hold = plugin.okx.hold_next("POST", "/trade/order");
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
    assert!(plugin.okx.state().calls.is_empty());
    hold.release();
    assert!(matches!(plugin.reply(2).await, Outcome::Ok(_)));
    assert!(matches!(plugin.reply(3).await, Outcome::Ok(_)));
    assert_eq!(
        plugin.okx.state().calls,
        ["POST /api/v5/trade/order", "GET /api/v5/account/positions"]
    );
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
    assert!(subscribe.contains("PEPE-USDT-SWAP"), "{subscribe}");
    let tick = json!({
        "arg": { "channel": "tickers", "instId": "PEPE-USDT-SWAP" },
        "data": [{ "bidPx": "0.1", "askPx": "0.3", "last": "0.2", "ts": "1767225600000" }]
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

    assert_eq!(plugin.ok(3, Request::FeedStop).await, Value::Null);
    plugin.finish().await;
}

#[tokio::test]
async fn history_bars_reports_progress() {
    let mut plugin = Plugin::start();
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
    let mut plugin = Plugin::start();
    let session = plugin.open_session(1).await;
    plugin.ok(2, Request::FeedStart).await;
    // A call still queued when stdin ends is dropped with its session, never sent.
    let hold = plugin.okx.hold_next("GET", "/account/positions");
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
    let okx = plugin.okx.clone();
    plugin.finish().await;
    hold.release();
    tokio::task::yield_now().await;
    assert!(okx.state().placed.is_empty());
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
    plugin.okx.state().down = true;
    plugin.call(3, venue(session, VenueCall::Balance)).await;
    let bad = format!(
        r#"{{"id":4,"method":"open_session","params":{{"environment":"demo","credentials":{{"api_key":"{API_KEY}","secret_key":{SECRET_KEY:?},"passphrase":7}}}}}}"#
    );
    plugin.send_raw(&bad).await;
    plugin.reply(4).await;
    plugin
        .send_raw(&format!("{{\"id\":\"{SECRET_KEY}{PASSPHRASE}\"}}"))
        .await;
    let extra = BTreeMap::from([
        ("api_key".to_string(), API_KEY.to_string()),
        ("secret_key".to_string(), SECRET_KEY.to_string()),
        ("passphrase".to_string(), PASSPHRASE.to_string()),
        ("other".to_string(), format!("{SECRET_KEY}-{PASSPHRASE}")),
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
        assert!(!line.contains(PASSPHRASE), "{line}");
    }
}
