//! The live feed through the HTTP surface: adding and removing pairs (`addInstrument`,
//! `removeInstrument` in runtime.ts), live candles, and live quotes from the real OKX public
//! feed reaching the paper engine. OKX is a local fake throughout; nothing leaves the machine.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, Uri};
use axum::response::IntoResponse;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use mochi_domain::{
    default_instrument, DataSource, FeedState, FeedStatus, InstrumentSpecification, Quote,
    ServerEvent, Topic,
};
use mochi_exchange_okx::OkxPluginOptions;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::LiveFeed;
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

#[path = "support/okx_plugin.rs"]
mod okx_plugin;

const HOST: &str = "localhost:8787";

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = PathBuf::from(".");
    config
}

fn short_tape(mut options: RuntimeOptions) -> RuntimeOptions {
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options
}

async fn send(state: &AppState, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token));
    let body = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = app(state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn error(status: u16, text: &str) -> (u16, Value) {
    (status, json!({ "error": text }))
}

fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as i64
}

fn spec(symbol: &str, base: &str) -> InstrumentSpecification {
    let mut spec = default_instrument("SOLUSDT").unwrap();
    spec.symbol = symbol.into();
    spec.base_currency = base.into();
    spec
}

/// OKX's list and live quotes, from memory; it records what it was asked to track.
#[derive(Default)]
struct FakeFeed {
    tracked: Mutex<Vec<String>>,
    listed: Mutex<Vec<(bool, Vec<InstrumentSpecification>)>>,
}

impl FakeFeed {
    fn list() -> Vec<InstrumentSpecification> {
        vec![spec("ADAUSDT", "ADA"), spec("PEPEUSDT", "PEPE")]
    }
}

impl LiveFeed for FakeFeed {
    fn track(&self, symbol: &str) {
        self.tracked.lock().unwrap().push(symbol.to_string());
    }
    fn untrack(&self, symbol: &str) {
        self.tracked.lock().unwrap().retain(|s| s != symbol);
    }
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        Some(Quote {
            source: DataSource::Live,
            symbol: symbol.to_string(),
            bid: "0.3".into(),
            ask: "0.3".into(),
            last: "0.3".into(),
            mark: "0.3".into(),
            mark_estimated: false,
            funding_rate: None,
            next_funding_time: None,
            ts: now_ms(),
        })
    }
    fn status(&self) -> FeedStatus {
        mochi_server::runtime::OfflineFeed.status()
    }
    fn list_instruments(
        &self,
        fresh: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<Vec<InstrumentSpecification>, String>> {
        self.listed.lock().unwrap().push((fresh, Self::list()));
        Box::pin(async { Ok(FakeFeed::list()) })
    }
}

#[tokio::test]
async fn instrument_add_and_remove_texts() {
    let feed = Arc::new(FakeFeed::default());
    let mut options = short_tape(RuntimeOptions::new(mochi_store::open_in_memory().unwrap()));
    options.live = feed.clone();
    let state = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    let mut events = state.runtime.subscribe();

    // Available: OKX's list (cached) minus what is registered.
    let (status, available) = send(&state, "GET", "/api/instruments/available", None).await;
    assert_eq!(status, 200);
    let symbols: Vec<&str> = available
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["symbol"].as_str().unwrap())
        .collect();
    assert_eq!(symbols, ["ADAUSDT", "PEPEUSDT"]);
    assert!(
        !feed.listed.lock().unwrap()[0].0,
        "the list may come from cache"
    );

    let add = |symbol: &str| Some(json!({ "symbol": symbol }));
    assert_eq!(
        send(&state, "POST", "/api/instruments", add("BTCUSDT")).await,
        error(400, "BTCUSDT is already added")
    );
    assert_eq!(
        send(&state, "POST", "/api/instruments", add("FAKEUSDT")).await,
        error(
            400,
            "FAKEUSDT is not a USDT perpetual MochiPrep can trade on OKX"
        )
    );
    assert_eq!(
        send(&state, "POST", "/api/instruments", add("ada")).await,
        error(400, "symbol: expected a pair like DOGEUSDT")
    );
    let (status, added) = send(&state, "POST", "/api/instruments", add("ADAUSDT")).await;
    assert_eq!(status, 200);
    assert_eq!(added, serde_json::to_value(spec("ADAUSDT", "ADA")).unwrap());
    // Looked up fresh, never from cache: the spec decides real order sizes.
    assert!(feed.listed.lock().unwrap().last().unwrap().0);
    assert_eq!(*feed.tracked.lock().unwrap(), ["ADAUSDT"]);
    assert_eq!(
        send(&state, "POST", "/api/instruments", add("ADAUSDT")).await,
        error(400, "ADAUSDT is already added")
    );
    let (_, list) = send(&state, "GET", "/api/instruments", None).await;
    assert_eq!(
        list.as_array().unwrap().len(),
        mochi_domain::DEFAULT_SYMBOLS.len() + 1
    );
    let (_, available) = send(&state, "GET", "/api/instruments/available", None).await;
    assert_eq!(available.as_array().unwrap().len(), 1);
    let saved = state
        .runtime
        .call(|rt| mochi_store::list_instruments(rt.connection()).unwrap())
        .await
        .unwrap();
    assert_eq!(saved, [spec("ADAUSDT", "ADA")]);
    loop {
        if let ServerEvent::Invalidate { topics } = events.recv().await.unwrap() {
            assert_eq!(topics, [Topic::Instruments]);
            break;
        }
    }

    // Removal refusals, in Node's order.
    let remove = |symbol: &str| format!("/api/instruments/{symbol}");
    assert_eq!(
        send(&state, "DELETE", &remove("AVAXUSDT"), None).await,
        error(400, "AVAXUSDT is not an added pair")
    );
    assert_eq!(
        send(&state, "DELETE", &remove("ada"), None).await,
        error(400, "input: expected a pair like DOGEUSDT")
    );

    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(json!({ "name": "Ada desk", "source": "LIVE", "initialBalance": "1000" })),
    )
    .await;
    let account_id = account["id"].as_str().unwrap().to_string();
    let agent = format!(
        "INSERT OR IGNORE INTO providers (id,name,kind,base_url,default_model,input_price,output_price,extra_headers,created_at) VALUES ('p','Gateway','OPENAI_COMPATIBLE',NULL,'m',NULL,NULL,'{{}}',1);
         INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,account_id,risk,
         interval_sec,status,running,created_at)
         VALUES ('agent_1','A','p','m','ADAUSDT','15m','','{account_id}','{{}}',900,'IDLE',0,1)"
    );
    let run = |statement: String| {
        state
            .runtime
            .call(move |rt| rt.connection().execute_batch(&statement).unwrap())
    };
    run(agent).await.unwrap();
    assert_eq!(
        send(&state, "DELETE", &remove("ADAUSDT"), None).await,
        error(400, "Agents still use this pair")
    );
    run("DELETE FROM agents".into()).await.unwrap();

    let order = |client: &str, kind: &str, price: Value| {
        json!({
            "accountId": account_id, "clientOrderId": client, "symbol": "ADAUSDT", "side": "BUY",
            "type": kind, "quantity": "100", "price": price, "leverage": 2,
        })
    };
    let (status, placed) = send(
        &state,
        "POST",
        "/api/orders",
        Some(order("m1", "MARKET", Value::Null)),
    )
    .await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(
        send(&state, "DELETE", &remove("ADAUSDT"), None).await,
        error(400, "Ada desk has an open ADAUSDT position")
    );
    let (status, _) = send(
        &state,
        "POST",
        &format!("/api/positions/{account_id}/ADAUSDT/close"),
        Some(json!({ "fraction": 1, "clientOrderId": "c1" })),
    )
    .await;
    assert_eq!(status, 200);
    let (status, placed) = send(
        &state,
        "POST",
        "/api/orders",
        Some(order("l1", "LIMIT", json!("0.1"))),
    )
    .await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(
        send(&state, "DELETE", &remove("ADAUSDT"), None).await,
        error(400, "Ada desk has open ADAUSDT orders")
    );
    let order_id = placed["order"]["id"].as_str().unwrap().to_string();
    let (status, _) = send(&state, "DELETE", &format!("/api/orders/{order_id}"), None).await;
    assert_eq!(status, 200);

    assert_eq!(
        send(&state, "DELETE", &remove("ADAUSDT"), None).await,
        (200, json!({ "ok": true }))
    );
    assert!(feed.tracked.lock().unwrap().is_empty());
    let (_, list) = send(&state, "GET", "/api/instruments", None).await;
    assert_eq!(
        list.as_array().unwrap().len(),
        mochi_domain::DEFAULT_SYMBOLS.len()
    );
    let saved = state
        .runtime
        .call(|rt| mochi_store::list_instruments(rt.connection()).unwrap())
        .await
        .unwrap();
    assert!(saved.is_empty());
    let in_engine = state
        .runtime
        .call(|rt| rt.engine().instruments().get("ADAUSDT").is_some())
        .await
        .unwrap();
    assert!(!in_engine);
    state.runtime.shutdown().await;
}

/// A removed built-in pair is neither listed, quoted, followed nor traded, survives a restart, and
/// comes back without asking OKX. The last one stays.
#[tokio::test]
async fn built_in_pairs_can_be_removed_and_added_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.sqlite");
    let feed = Arc::new(FakeFeed::default());
    let boot = || {
        let mut options = short_tape(RuntimeOptions::new(
            mochi_store::open_database(&path).unwrap(),
        ));
        options.live = feed.clone();
        AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap())
    };
    let symbols = |list: &Value| -> Vec<String> {
        let list = list.as_array().unwrap().iter();
        list.map(|s| s["symbol"].as_str().unwrap().to_string())
            .collect()
    };
    let state = boot();
    let mut account_ids = Vec::new();
    for source in ["LIVE", "REPLAY"] {
        let body = json!({ "name": source, "source": source, "initialBalance": "10000" });
        let (_, account) = send(&state, "POST", "/api/accounts", Some(body)).await;
        account_ids.push(account["id"].as_str().unwrap().to_string());
    }
    let order = |account: &str, client: &str, side: &str, reduce: bool| {
        Some(json!({
            "accountId": account, "clientOrderId": client, "symbol": "BTCUSDT", "side": side,
            "type": "MARKET", "quantity": "1", "leverage": 2, "reduceOnly": reduce,
        }))
    };

    // As with an added pair, not while it is held.
    let (status, placed) = send(
        &state,
        "POST",
        "/api/orders",
        order(&account_ids[0], "a", "BUY", false),
    )
    .await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(
        send(&state, "DELETE", "/api/instruments/BTCUSDT", None).await,
        error(400, "LIVE has an open BTCUSDT position")
    );
    let (status, _) = send(
        &state,
        "POST",
        "/api/orders",
        order(&account_ids[0], "b", "SELL", true),
    )
    .await;
    assert_eq!(status, 200);
    feed.track("BTCUSDT");
    assert_eq!(
        send(&state, "DELETE", "/api/instruments/BTCUSDT", None).await,
        (200, json!({ "ok": true }))
    );
    assert!(feed.tracked.lock().unwrap().is_empty());

    state.runtime.shutdown().await;
    feed.track("BTCUSDT");
    let state = boot();
    assert!(feed.tracked.lock().unwrap().is_empty());
    let (_, list) = send(&state, "GET", "/api/instruments", None).await;
    assert_eq!(symbols(&list), mochi_domain::DEFAULT_SYMBOLS[1..]);
    let (_, body) = send(&state, "GET", "/api/state", None).await;
    assert!(body["instruments"]["BTCUSDT"].is_null());
    for source in ["LIVE", "REPLAY"] {
        let path = format!("/api/market/quotes?source={source}");
        let (_, quotes) = send(&state, "GET", &path, None).await;
        assert_eq!(symbols(&quotes), mochi_domain::DEFAULT_SYMBOLS[1..]);
    }
    for account in &account_ids {
        assert_eq!(
            send(
                &state,
                "POST",
                "/api/orders",
                order(account, "c", "BUY", false)
            )
            .await,
            error(400, "BTCUSDT was removed. Add it in Settings first.")
        );
    }
    assert_eq!(
        send(&state, "DELETE", "/api/instruments/BTCUSDT", None).await,
        error(400, "BTCUSDT is not an added pair")
    );

    // Every built-in pair can go while an added one stays; the last pair of all cannot.
    let body = Some(json!({ "symbol": "ADAUSDT" }));
    assert_eq!(send(&state, "POST", "/api/instruments", body).await.0, 200);
    for symbol in &mochi_domain::DEFAULT_SYMBOLS[1..] {
        let path = format!("/api/instruments/{symbol}");
        assert_eq!(send(&state, "DELETE", &path, None).await.0, 200);
    }
    assert_eq!(
        send(&state, "DELETE", "/api/instruments/ADAUSDT", None).await,
        error(400, "Keep at least one pair")
    );
    state.runtime.shutdown().await;
    let state = boot();
    let (_, list) = send(&state, "GET", "/api/instruments", None).await;
    assert_eq!(symbols(&list), ["ADAUSDT"]);

    let asked = feed.listed.lock().unwrap().len();
    let body = Some(json!({ "symbol": "BTCUSDT" }));
    let (status, added) = send(&state, "POST", "/api/instruments", body).await;
    assert_eq!((status, &added["symbol"]), (200, &json!("BTCUSDT")));
    assert_eq!(feed.listed.lock().unwrap().len(), asked);
    assert!(feed.tracked.lock().unwrap().contains(&"BTCUSDT".into()));
    let (status, placed) = send(
        &state,
        "POST",
        "/api/orders",
        order(&account_ids[0], "d", "BUY", false),
    )
    .await;
    assert_eq!(status, 200, "{placed}");
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn the_offline_feed_says_so() {
    let options = short_tape(RuntimeOptions::new(mochi_store::open_in_memory().unwrap()));
    let state = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    let offline = "Live OKX market data is turned off (MOCHIPREP_OFFLINE=1)";
    assert_eq!(
        send(
            &state,
            "GET",
            "/api/market/candles?source=LIVE&symbol=BTCUSDT&timeframe=1m",
            None
        )
        .await,
        error(400, offline)
    );
    assert_eq!(
        send(&state, "GET", "/api/instruments/available", None).await,
        error(400, offline)
    );
    assert_eq!(
        send(
            &state,
            "POST",
            "/api/instruments",
            Some(json!({ "symbol": "ADAUSDT" }))
        )
        .await,
        error(400, offline)
    );
    state.runtime.shutdown().await;
}

/// A local OKX: REST on one loopback port, the WebSocket on another.
struct LocalOkx {
    rest_base: String,
    ws: TcpListener,
    candle_urls: Arc<Mutex<Vec<String>>>,
}

async fn local_okx() -> LocalOkx {
    let candle_urls: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = candle_urls.clone();
    let router = Router::new().fallback(move |uri: Uri| {
        let seen = seen.clone();
        async move {
            let data = if uri.path().ends_with("/market/candles") {
                seen.lock().unwrap().push(uri.to_string());
                json!([
                    ["1767229200000", "2", "3", "1", "2.5", "10", "20", "50", "0"],
                    [
                        "1767225600000",
                        "1",
                        "2",
                        "0.5",
                        "1.5",
                        "11",
                        "21",
                        "51",
                        "1"
                    ],
                ])
            } else {
                // No REST quotes, so every quote below came over the socket.
                json!([])
            };
            axum::Json(json!({ "code": "0", "msg": "", "data": data })).into_response()
        }
    });
    let rest = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rest_base = format!("http://{}", rest.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(rest, router).await.unwrap() });
    let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    LocalOkx {
        rest_base,
        ws,
        candle_urls,
    }
}

#[tokio::test]
async fn okx_quotes_reach_the_paper_engine_and_candles_are_served() {
    let okx = local_okx().await;
    let ws_url = format!("ws://{}/ws/v5/public", okx.ws.local_addr().unwrap());
    let mut options = short_tape(RuntimeOptions::with_live_feed(
        mochi_store::open_in_memory().unwrap(),
    ));
    let rest_base = okx.rest_base.clone();
    let plugin_ws_url = ws_url.clone();
    okx_plugin::install(
        &mut options,
        okx_plugin::source(move || OkxPluginOptions {
            rest_base: rest_base.clone(),
            ws_url: plugin_ws_url.clone(),
            ..OkxPluginOptions::default()
        }),
    );
    let state = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    let mut events = state.runtime.subscribe();
    let wait = Duration::from_secs(10);

    let (stream, _) = timeout(wait, okx.ws.accept()).await.unwrap().unwrap();
    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
    let subscribe = timeout(wait, server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(subscribe
        .to_text()
        .unwrap()
        .contains("\"op\":\"subscribe\""));

    // The connection change reaches the web app as a feed event.
    let connected = timeout(wait, async {
        loop {
            if let ServerEvent::Feed { status } = events.recv().await.unwrap() {
                if status.state == FeedState::Connected {
                    return status;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(connected.provider, "OKX public");

    let tick = json!({
        "arg": { "channel": "tickers", "instId": "BTC-USDT-SWAP" },
        "data": [{ "bidPx": "67890", "askPx": "67890.2", "last": "67890.1", "ts": now_ms().to_string() }]
    });
    server.send(Message::text(tick.to_string())).await.unwrap();
    let quote = timeout(wait, async {
        loop {
            if let ServerEvent::Quote {
                quote,
                exchange: None,
            } = events.recv().await.unwrap()
            {
                return quote;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        (quote.symbol.as_str(), quote.last.as_str()),
        ("BTCUSDT", "67890.1")
    );
    assert!(quote.mark_estimated);
    let (_, quotes) = send(&state, "GET", "/api/market/quotes?source=LIVE", None).await;
    assert_eq!(quotes[0]["last"], "67890.1");

    // The engine prices a live paper market order from that quote: the ask plus slippage.
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(json!({ "name": "Live", "source": "LIVE", "initialBalance": "10000" })),
    )
    .await;
    let account_id = account["id"].as_str().unwrap();
    let (status, placed) = send(
        &state,
        "POST",
        "/api/orders",
        Some(json!({
            "accountId": account_id, "clientOrderId": "live-1", "symbol": "BTCUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "0.01", "leverage": 2,
        })),
    )
    .await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["status"], "FILLED", "{placed}");
    let price: f64 = placed["fills"][0]["price"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((67890.2..67900.0).contains(&price), "{placed}");

    // Live candles come from OKX REST, oldest first, at most 300.
    let (status, candles) = send(
        &state,
        "GET",
        "/api/market/candles?source=LIVE&symbol=BTCUSDT&timeframe=4h&limit=1000",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        candles,
        json!([
            { "time": 1767225600000i64, "open": 1, "high": 2, "low": 0.5, "close": 1.5, "volume": 21, "closed": true },
            { "time": 1767229200000i64, "open": 2, "high": 3, "low": 1, "close": 2.5, "volume": 20, "closed": false },
        ])
    );
    assert_eq!(
        *okx.candle_urls.lock().unwrap(),
        ["/api/v5/market/candles?instId=BTC-USDT-SWAP&bar=4H&limit=300"]
    );
    state.runtime.shutdown().await;
}

/// Online without the OKX plugin: the live feed says it is needed, and live requests refuse.
#[tokio::test]
async fn without_the_okx_plugin_the_feed_says_so() {
    let options = short_tape(RuntimeOptions::with_live_feed(
        mochi_store::open_in_memory().unwrap(),
    ));
    let state = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    let (status, body) = send(&state, "GET", "/api/state", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["feeds"][1],
        json!({
            "source": "LIVE", "provider": "OKX public", "state": "DISCONNECTED",
            "lastMessageAt": null, "detail": "Install the OKX plugin for live market data",
        })
    );
    let needs = "Needs the OKX plugin. Install it in Settings > Exchanges.";
    assert_eq!(
        send(
            &state,
            "GET",
            "/api/market/candles?source=LIVE&symbol=BTCUSDT&timeframe=1m",
            None
        )
        .await,
        error(400, needs)
    );
    assert_eq!(
        send(&state, "GET", "/api/instruments/available", None).await,
        error(400, needs)
    );
    state.runtime.shutdown().await;
}

/// A restarted OKX plugin is started on its feed again, with the pairs the owner added: the
/// first run dies on the owner's `track`, and the next run hears `feed_start`, that `track`, and
/// which built-in pair the owner removed.
#[tokio::test]
async fn a_restarted_plugin_is_subscribed_again() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    // Each run's request methods and params, as the plugin received them.
    type Requests = Vec<(String, Value)>;
    let runs: Arc<Mutex<Vec<Requests>>> = Arc::default();
    let seen = runs.clone();
    let source = mochi_plugin_host::PluginSource::InProcess(Arc::new(move |input, output| {
        let run = {
            let mut runs = seen.lock().unwrap();
            runs.push(Vec::new());
            runs.len() - 1
        };
        let seen = seen.clone();
        // Nothing listens there: the feed only tries to connect.
        let options = OkxPluginOptions {
            rest_base: "http://127.0.0.1:9".into(),
            ws_url: "ws://127.0.0.1:9/ws/v5/public".into(),
            ..OkxPluginOptions::default()
        };
        Box::pin(async move {
            let (mut to_plugin, plugin_in) = tokio::io::duplex(1 << 16);
            let pump = async {
                let mut lines = tokio::io::BufReader::new(input).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let method = request["method"].as_str().unwrap_or_default().to_string();
                    let params = request["params"].clone();
                    seen.lock().unwrap()[run].push((method.clone(), params.clone()));
                    if run == 0 && method == "track" && params["symbol"] == "ADAUSDT" {
                        return;
                    }
                    to_plugin
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .unwrap();
                }
            };
            let plugin =
                mochi_exchange_okx::serve(tokio::io::BufReader::new(plugin_in), output, options);
            tokio::select! {
                () = plugin => {}
                () = pump => {}
            }
        })
    }));
    let mut options = short_tape(RuntimeOptions::with_live_feed(
        mochi_store::open_in_memory().unwrap(),
    ));
    okx_plugin::install(&mut options, source);
    let state = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    state
        .runtime
        .call(|r| {
            r.remove_instrument("BTCUSDT").unwrap();
            r.add_instrument(spec("ADAUSDT", "ADA")).unwrap();
        })
        .await
        .unwrap();

    let methods = |run: &[(String, Value)]| -> Vec<(String, Value)> {
        run.iter()
            .filter(|(method, _)| method != "hello")
            .cloned()
            .collect()
    };
    timeout(Duration::from_secs(10), async {
        loop {
            let second = runs.lock().unwrap().get(1).map(|run| methods(run));
            if second.as_ref().is_some_and(|run| run.len() >= 3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the plugin was started again and subscribed");
    let runs = runs.lock().unwrap().clone();
    assert_eq!(methods(&runs[0]).first().unwrap().0, "feed_start");
    assert_eq!(
        methods(&runs[1])[..3],
        [
            ("feed_start".to_string(), Value::Null),
            ("track".to_string(), json!({ "symbol": "ADAUSDT" })),
            ("untrack".to_string(), json!({ "symbol": "BTCUSDT" })),
        ]
    );
    state.runtime.shutdown().await;
}
