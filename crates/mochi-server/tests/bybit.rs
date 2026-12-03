//! Bybit in the server: connecting through every check, trading, protection and the saved key,
//! with the real Bybit plugin (`mochi_exchange_bybit::serve`) run in this process over pipes (the
//! `test-seams` source). Bybit itself is the fake: trading against `FakeBybit`, public data
//! against the small in-memory REST below. No real host is ever reached.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_ai::{AiProvider, AiRequest, AiResponse, CompletionFuture, ProviderKind};
use mochi_bybit::fake::{FakeBybit, API_KEY, SECRET_KEY};
use mochi_bybit::public::{self, BoxFuture, Connection};
use mochi_bybit::{HttpReply, HttpRequest, Transport};
use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{
    default_instrument, default_risk_settings, Candle, DataSource, ExchangeId, FeedState,
    FeedStatus, InstrumentSpecification, Quote, ServerEvent, Timeframe, ToastLevel, VaultStatus,
};
use mochi_exchange_bybit::mochi_bybit;
use mochi_exchange_bybit::{manifest, serve, BybitPluginOptions};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::agents::CycleTrigger;
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::{LiveFeed, PluginStatus};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::rows;
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::sync::broadcast;
use tower::ServiceExt;

const HOST: &str = "localhost:8787";
const REST: &str = "https://bybit.test";
const WS: &str = "wss://bybit.test/v5/public/linear";
const PASSWORD: &str = "mochi-master-password";
const FAST: KdfParams = KdfParams {
    n: 1024,
    r: 8,
    p: 1,
};
const TRANSFER: &str = "This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.";
const NOT_UNIFIED: &str = "This Bybit account is not a Unified Trading Account. MochiPrep trades Bybit perpetuals only in a Unified Trading Account.";
const NOT_ISOLATED: &str = "Set this Bybit account's margin mode to Isolated Margin first. MochiPrep does not support cross or portfolio margin on Bybit.";
const NEEDS_BYBIT: &str = "Needs the Bybit plugin. Install it in Settings > Exchanges.";

fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Bybit's public REST: the fake's instrument list, and a ticker at the fake's own default
/// prices, stamped now. The WebSocket never connects, so the feed polls REST.
struct PublicBybit {
    bybit: Arc<FakeBybit>,
    /// Whether tickers are answered at all; off, Bybit has no quotes.
    tickers: AtomicBool,
    /// How old every answer is stamped, in ms.
    age_ms: AtomicI64,
    /// Every URL asked for, in order.
    urls: Mutex<Vec<String>>,
}

fn price_of(symbol: &str) -> &'static str {
    match symbol {
        "BTCUSDT" => "75000",
        "ETHUSDT" => "3000",
        "SOLUSDT" => "150",
        _ => "100",
    }
}

/// The close of every Bybit candle: neither Bybit's quote nor OKX's price, so a prompt shows
/// which feed its candles came from.
const BYBIT_CLOSE: &str = "74321";
/// The OKX feed's price and candle close in these tests.
const OKX_PRICE: &str = "70000";
const FIFTEEN_MINUTES: i64 = 15 * 60_000;

/// 60 closed 15-minute bars up to now, newest first, as Bybit's kline sends them.
fn bybit_klines() -> Value {
    let last = wall_clock() / FIFTEEN_MINUTES * FIFTEEN_MINUTES;
    let rows: Vec<Value> = (1..=60)
        .map(|n| {
            let start = (last - n * FIFTEEN_MINUTES).to_string();
            json!([
                start,
                BYBIT_CLOSE,
                "74400",
                "74300",
                BYBIT_CLOSE,
                "5",
                "100"
            ])
        })
        .collect();
    json!({ "category": "linear", "list": rows })
}

impl public::Transport for PublicBybit {
    fn get(&self, url: String) -> BoxFuture<'static, Result<public::HttpReply, String>> {
        self.urls.lock().unwrap().push(url.clone());
        let result = if url.contains("/v5/market/instruments-info") {
            let list = self.bybit.state().instruments.clone();
            json!({ "category": "linear", "list": list, "nextPageCursor": "" })
        } else if url.contains("/v5/market/kline") {
            bybit_klines()
        } else if let Some((_, symbol)) = url.split_once("symbol=") {
            let symbol = symbol.split('&').next().unwrap_or_default().to_string();
            let price = price_of(&symbol);
            if self.tickers.load(Ordering::SeqCst) {
                json!({ "category": "linear", "list": [{
                    "symbol": symbol, "bid1Price": price, "ask1Price": price, "lastPrice": price,
                    "markPrice": price, "fundingRate": "0.0001", "nextFundingTime": "0",
                }] })
            } else {
                json!({ "category": "linear", "list": [] })
            }
        } else {
            json!({ "list": [] })
        };
        let time = wall_clock() - self.age_ms.load(Ordering::SeqCst);
        let body =
            json!({ "retCode": 0, "retMsg": "OK", "result": result, "time": time }).to_string();
        Box::pin(async move {
            Ok(public::HttpReply {
                status: 200,
                body: body.into_bytes(),
            })
        })
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        Box::pin(async { Err(io::Error::other("no sockets in tests")) })
    }
}

/// The fake's trading transport, except that the answer to the first order placement after
/// `lose_next_order` is set is lost once Bybit has applied it.
struct Trading {
    inner: Arc<dyn Transport>,
    lose_next_order: AtomicBool,
}

impl Transport for Trading {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let lose = request.url.contains("/v5/order/create")
            && self.lose_next_order.swap(false, Ordering::SeqCst);
        let reply = self.inner.send(request);
        Box::pin(async move {
            let reply = reply.await;
            if lose {
                return Err("connection reset".to_string());
            }
            reply
        })
    }
}

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = PathBuf::from(".");
    config
}

fn plugin(trading: &Arc<Trading>, public: &Arc<PublicBybit>) -> PluginSource {
    let (trading, public) = (trading.clone(), public.clone());
    PluginSource::InProcess(Arc::new(move |input, output| {
        let options = BybitPluginOptions {
            rest_base: REST.into(),
            ws_url: WS.into(),
            trade_base: Some(REST.into()),
            trade_transport: Some(trading.clone() as Arc<dyn Transport>),
            feed_transport: Some(public.clone()),
        };
        Box::pin(serve(BufReader::new(input), output, options))
    }))
}

// ---- OKX market data, for the tests that need both exchanges' ------------------------------

/// OKX's live feed in these tests: a fresh quote at [`OKX_PRICE`] for any pair, and 60 closed
/// 15-minute candles closing there. It lists AVAXUSDT, so that pair can be added.
struct OkxFeed;

fn okx_quote(symbol: &str) -> Quote {
    Quote {
        source: DataSource::Live,
        symbol: symbol.into(),
        bid: OKX_PRICE.into(),
        ask: OKX_PRICE.into(),
        last: OKX_PRICE.into(),
        mark: OKX_PRICE.into(),
        mark_estimated: false,
        funding_rate: None,
        next_funding_time: None,
        ts: wall_clock(),
    }
}

impl LiveFeed for OkxFeed {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        Some(okx_quote(symbol))
    }
    fn status(&self) -> FeedStatus {
        FeedStatus {
            source: DataSource::Live,
            provider: "OKX public".into(),
            state: FeedState::Connected,
            last_message_at: None,
            detail: None,
        }
    }
    fn candles<'a>(&'a self, _: &'a str, _: Timeframe, _: usize) -> FeedResult<'a, Vec<Candle>> {
        let last = wall_clock() / FIFTEEN_MINUTES * FIFTEEN_MINUTES;
        let close: f64 = OKX_PRICE.parse().unwrap();
        let candles = (1..=60)
            .rev()
            .map(|n| Candle {
                time: last - n * FIFTEEN_MINUTES,
                open: close,
                high: close,
                low: close,
                close,
                volume: 1.,
                closed: true,
            })
            .collect();
        Box::pin(async move { Ok(candles) })
    }
    fn list_instruments(&self, _fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        let mut spec = default_instrument("SOLUSDT").unwrap();
        spec.symbol = "AVAXUSDT".into();
        spec.base_currency = "AVAX".into();
        Box::pin(async move { Ok(vec![spec]) })
    }
}

/// The model the agents ask: answers `answer`, and keeps every request.
struct Model {
    answer: Mutex<String>,
    requests: Mutex<Vec<AiRequest>>,
}

impl AiProvider for Model {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            Ok(AiResponse {
                text: self.answer.lock().unwrap().clone(),
                input_tokens: None,
                output_tokens: None,
            })
        })
    }
}

/// What the OKX side of a world is: none at all (no OKX plugin, as most tests here), or the
/// fixed feed above with its quote channel, and a model for agents.
struct Okx {
    quotes: tokio::sync::mpsc::Sender<Quote>,
}

struct World {
    _dir: TempDir,
    path: PathBuf,
    bybit: Arc<FakeBybit>,
    trading: Arc<Trading>,
    public: Arc<PublicBybit>,
    model: Arc<Model>,
    okx: Option<Okx>,
    rt: RuntimeHandle,
    state: AppState,
}

/// A runtime on a database file, with the Bybit plugin when `with_plugin`. Without `okx_feed`
/// there is no OKX plugin; with it OKX's quotes and candles come from [`OkxFeed`].
fn boot(
    path: &Path,
    plugin_source: PluginSource,
    with_plugin: bool,
    model: &Arc<Model>,
    okx_feed: bool,
) -> (RuntimeHandle, Option<Okx>) {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.kdf = FAST;
    let mut okx = None;
    if okx_feed {
        // OKX's market data from this test's feed, and every other exchange's from its plugin.
        let (quotes, receiver) = tokio::sync::mpsc::channel(16);
        options.live = Arc::new(OkxFeed);
        options.live_quotes = Some(receiver);
        options.exchange_feeds_without_okx_plugin = true;
        okx = Some(Okx { quotes });
    } else {
        // Market data from the exchanges' plugins, as online.
        options.plugin_feed = true;
    }
    let model = model.clone();
    options.provider_factory = Some(Arc::new(move |_, _| Ok(model.clone())));
    if with_plugin {
        options
            .plugin_sources
            .insert("bybit".into(), (plugin_source, manifest()));
    }
    (RuntimeHandle::start(options).unwrap(), okx)
}

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A world whose fake Bybit is first changed by `patch`.
    async fn with(patch: impl FnOnce(&mut mochi_bybit::fake::FakeState)) -> Self {
        Self::build(patch, false).await
    }

    /// A world with OKX market data too (see [`OkxFeed`]).
    async fn with_okx() -> Self {
        Self::build(|_| {}, true).await
    }

    async fn build(patch: impl FnOnce(&mut mochi_bybit::fake::FakeState), okx_feed: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let bybit = FakeBybit::new();
        patch(&mut bybit.state());
        let trading = Arc::new(Trading {
            inner: bybit.transport(),
            lose_next_order: AtomicBool::new(false),
        });
        let public = Arc::new(PublicBybit {
            bybit: bybit.clone(),
            tickers: AtomicBool::new(true),
            age_ms: AtomicI64::new(0),
            urls: Mutex::new(Vec::new()),
        });
        let model = Arc::new(Model {
            answer: Mutex::new(hold()),
            requests: Mutex::new(Vec::new()),
        });
        let (rt, okx) = boot(&path, plugin(&trading, &public), true, &model, okx_feed);
        let state = AppState::new(Arc::new(config()), rt.clone());
        World {
            _dir: dir,
            path,
            bybit,
            trading,
            public,
            model,
            okx,
            rt,
            state,
        }
    }

    async fn restart(&mut self, with_plugin: bool) {
        self.rt.shutdown().await;
        let source = plugin(&self.trading, &self.public);
        let (rt, okx) = boot(&self.path, source, with_plugin, &self.model, false);
        self.rt = rt;
        self.okx = okx;
        self.state = AppState::new(Arc::new(config()), self.rt.clone());
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", HOST)
            .header("authorization", format!("Bearer {}", self.state.token));
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let response = app(self.state.clone())
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn connect(&self, environment: &str, remember: bool) -> (u16, Value) {
        self.send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(json!({
                "name": "Bybit", "environment": environment,
                "fields": { "api_key": API_KEY, "secret_key": SECRET_KEY },
                "remember": remember,
            })),
        )
        .await
    }

    async fn statuses(&self) -> Vec<Value> {
        let (status, body) = self.send("GET", "/api/exchange/status", None).await;
        assert_eq!(status, 200);
        body.as_array().unwrap().clone()
    }

    /// Connects a demo account, which arms by default, and returns its id.
    async fn connect_demo(&self) -> String {
        let (status, account) = self.connect("BYBIT_DEMO", false).await;
        assert_eq!(status, 200, "{account}");
        account["id"].as_str().unwrap().to_string()
    }

    /// A paper account on live data.
    async fn paper_account(&self) -> String {
        self.rt
            .call(|r| {
                r.engine_mut()
                    .create_account(CreateAccountArgs {
                        name: "paper".into(),
                        source: DataSource::Live,
                        initial_balance: None,
                        is_demo: None,
                        config: None,
                    })
                    .unwrap()
                    .id
            })
            .await
            .unwrap()
    }

    /// Agent `agent` on `account`, trading `symbols`, with its provider and key.
    async fn add_agent(&self, account: &str, symbols: &[&str], mode: &str) {
        let account = account.to_string();
        let symbols: Vec<String> = symbols.iter().map(|s| s.to_string()).collect();
        let mode = mode.to_string();
        self.rt
            .call(move |r| {
                let provider = json!({"id":"provider","name":"test","kind":"OPENAI","baseUrl":null,"defaultModel":"test","inputPricePerMTok":1,"outputPricePerMTok":2,"createdAt":1});
                rows::insert_provider(r.connection(), &serde_json::from_value(provider).unwrap())
                    .unwrap();
                r.set_key("provider", "agent-provider-key").unwrap();
                rows::insert_agent(
                    r.connection(),
                    &rows::Agent {
                        id: "agent".into(),
                        name: "agent".into(),
                        provider_id: "provider".into(),
                        model: "test".into(),
                        symbol: symbols[0].clone(),
                        symbols,
                        timeframe: "15m".into(),
                        strategy: "test".into(),
                        account_id: account,
                        risk: serde_json::value::to_raw_value(&default_risk_settings()).unwrap(),
                        interval_sec: 900,
                        execution_mode: mode,
                        use_news: false,
                        allow_trailing_stop: false,
                        status: "IDLE".into(),
                        running: false,
                        next_run_at: None,
                        last_run_at: None,
                        status_detail: None,
                        consecutive_errors: 0,
                        is_demo: false,
                        created_at: 1,
                    },
                )
                .unwrap();
            })
            .await
            .unwrap();
    }

    fn answer(&self, text: String) {
        *self.model.answer.lock().unwrap() = text;
    }

    /// One cycle of agent `agent`: its first record.
    async fn cycle(&self) -> Value {
        self.rt
            .run_cycle("agent", CycleTrigger::RunOnce)
            .await
            .unwrap()
            .unwrap()
    }

    /// Agent `agent`'s records, newest first.
    async fn decisions(&self) -> Vec<Value> {
        self.rt
            .call(|r| {
                rows::list_decisions(r.connection(), Some("agent"), 50)
                    .unwrap()
                    .into_iter()
                    .map(|raw| serde_json::from_str(raw.get()).unwrap())
                    .collect()
            })
            .await
            .unwrap()
    }

    /// The user prompts the model was sent, in order.
    fn prompts(&self) -> Vec<String> {
        let requests = self.model.requests.lock().unwrap();
        requests.iter().map(|r| r.user.clone()).collect()
    }

    /// How many Bybit candle requests were made.
    fn kline_requests(&self) -> usize {
        let urls = self.public.urls.lock().unwrap();
        urls.iter()
            .filter(|u| u.contains("/v5/market/kline"))
            .count()
    }

    /// Whether `symbol` is in the Bybit registry.
    async fn bybit_registers(&self, symbol: &str) -> bool {
        let symbol = symbol.to_string();
        self.rt
            .call(move |r| {
                r.contract_registry(&ExchangeId::new("bybit").unwrap())
                    .is_some_and(|registry| registry.get(&symbol).is_some())
            })
            .await
            .unwrap()
    }

    async fn plugin_state(&self) -> PluginStatus {
        self.rt
            .call(|r| r.plugins().state(&ExchangeId::new("bybit").unwrap()))
            .await
            .unwrap()
    }

    /// Waits until the Bybit plugin is in `state`.
    async fn wait_for_plugin(&self, state: PluginStatus) {
        for _ in 0..400 {
            if self.plugin_state().await == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "the Bybit plugin is {:?}, not {state:?}",
            self.plugin_state().await
        );
    }

    /// Waits for the Bybit feed's first quote of `symbol`.
    async fn bybit_quote(&self, symbol: &str) -> Value {
        for _ in 0..600 {
            if let Some(quote) = self
                .rt
                .exchange_quote_for_test("bybit", symbol)
                .await
                .unwrap()
            {
                return serde_json::to_value(quote).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no Bybit quote for {symbol}");
    }

    async fn order(&self, account: &str, client: &str) -> (u16, Value) {
        self.bybit_quote("BTCUSDT").await;
        self.send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account, "clientOrderId": client, "symbol": "BTCUSDT",
                "side": "BUY", "type": "MARKET", "quantity": "0.001", "leverage": 3,
                "stopLoss": "74000",
            })),
        )
        .await
    }

    fn requests(&self, path: &str) -> Vec<mochi_bybit::fake::Recorded> {
        self.bybit
            .state()
            .requests
            .iter()
            .filter(|r| r.path == path)
            .cloned()
            .collect()
    }

    async fn account_count(&self) -> usize {
        let (_, accounts) = self.send("GET", "/api/accounts", None).await;
        accounts.as_array().unwrap().len()
    }
}

fn toasts(events: &mut broadcast::Receiver<ServerEvent>) -> Vec<(ToastLevel, String)> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ServerEvent::Toast { level, message } = event {
            out.push((level, message));
        }
    }
    out
}

// ---- connecting -------------------------------------------------------------------------------

/// A demo key connects through the generic route, arms by default as demo, and trades: the order
/// is sized in Bybit's base-coin units from the Bybit registry and checked against Bybit's own
/// quotes (the OKX feed has no plugin here, so it has none).
#[tokio::test]
async fn bybit_connect_demo() {
    let w = World::new().await;
    let (status, account) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(account["venue"], "BYBIT_DEMO");
    assert_eq!(account["name"], "Bybit");
    // No warnings: none are sent, as for OKX.
    assert!(account.get("warnings").is_none(), "{account}");
    let id = account["id"].as_str().unwrap().to_string();

    let statuses = w.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0]["venue"], "BYBIT_DEMO");
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["armed"], true);
    assert_eq!(statuses[0]["healthy"], true);
    // Only a key that can transfer says so.
    assert!(statuses[0].get("canTransfer").is_none());
    assert_eq!(statuses[0]["plugin"]["state"], "running");

    // The Bybit registry came from the plugin: one contract is one coin.
    let spec =
        w.rt.call(|r| {
            let bybit = mochi_domain::ExchangeId::new("bybit").unwrap();
            r.contract_registry(&bybit).unwrap().get("BTCUSDT").cloned()
        })
        .await
        .unwrap()
        .expect("BTCUSDT is in the Bybit registry");
    assert_eq!(spec.venue_contract_value, "1");
    assert_eq!(spec.venue_lot_size, "0.001");

    let quote = w.bybit_quote("BTCUSDT").await;
    assert_eq!(quote["ask"], "75000");
    let (status, filled) = w.order(&id, "a").await;
    assert_eq!(status, 200, "{filled}");
    assert_eq!(filled["order"]["status"], "FILLED", "{filled}");
    let creates = w.requests("/v5/order/create");
    assert_eq!(creates.len(), 1);
    let body: Value = serde_json::from_str(&creates[0].body).unwrap();
    assert_eq!(body["qty"], "0.001");
    assert_eq!(body["symbol"], "BTCUSDT");
    assert_eq!(w.bybit.position("BTCUSDT").unwrap().1, "0.001");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn bybit_withdraw_key_refused() {
    let w = World::with(|s| s.withdraw = true).await;
    let (status, body) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "This API key has withdrawal permission. Create a key without it." })
        )
    );
    assert_eq!(w.account_count().await, 0);
    assert!(w.requests("/v5/order/create").is_empty());
    w.rt.shutdown().await;
}

/// A key that can transfer connects, and says so in the answer and the account's status.
#[tokio::test]
async fn bybit_transfer_key_warns() {
    let w = World::with(|s| s.transfer = true).await;
    let (status, account) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(account["warnings"], json!([TRANSFER]));
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["canTransfer"], true);
    assert_eq!(statuses[0]["connected"], true);
    // A real account still waits for the typed phrase.
    assert_eq!(statuses[0]["armed"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn bybit_cross_margin_refused() {
    let w = World::with(|s| s.margin_mode = "REGULAR_MARGIN".into()).await;
    let (status, body) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!((status, body), (400, json!({ "error": NOT_ISOLATED })));
    assert_eq!(w.account_count().await, 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn bybit_hedge_refused() {
    let w = World::with(|s| s.hedge_mode = true).await;
    let (status, body) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "Set Bybit position mode to one-way (net) first. MochiPrep does not support hedge mode." })
        )
    );
    assert_eq!(w.account_count().await, 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn bybit_classic_refused() {
    let w = World::with(|s| s.uta_status = 1).await;
    let (status, body) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!((status, body), (400, json!({ "error": NOT_UNIFIED })));
    assert_eq!(w.account_count().await, 0);
    w.rt.shutdown().await;
}

/// The generic route takes exactly the plugin's credential fields, each non-empty.
#[tokio::test]
async fn bybit_connect_checks_fields_against_the_manifest() {
    let w = World::new().await;
    let connect = |fields: Value, environment: &str| json!({ "name": "Bybit", "environment": environment, "fields": fields });
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(connect(json!({ "api_key": API_KEY }), "BYBIT_DEMO")),
        )
        .await;
    assert_eq!(
        (status, body),
        (400, json!({ "error": "Secret key is missing" }))
    );
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(connect(
                json!({ "api_key": API_KEY, "secret_key": SECRET_KEY, "passphrase": "x" }),
                "BYBIT_DEMO",
            )),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "fields: Unrecognized key: \"passphrase\"" })
        )
    );
    let (status, _) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(connect(
                json!({ "api_key": "  ", "secret_key": SECRET_KEY }),
                "BYBIT_DEMO",
            )),
        )
        .await;
    assert_eq!(status, 400);
    // Another exchange's environment is not this exchange's.
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(connect(
                json!({ "api_key": API_KEY, "secret_key": SECRET_KEY }),
                "OKX_DEMO",
            )),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    // Refused for its environment, by name, not for anything else.
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("environment: ")
            && error.contains("BYBIT_DEMO")
            && !error.contains("OKX_DEMO\""),
        "{body}"
    );
    assert_eq!(w.account_count().await, 0);
    assert!(w.bybit.state().requests.is_empty(), "nothing reached Bybit");
    w.rt.shutdown().await;
}

// ---- trading ----------------------------------------------------------------------------------

/// The answer to an order is lost after Bybit applied it: the engine looks it up by its
/// `orderLinkId` and never sends it again.
#[tokio::test]
async fn bybit_unknown_order_resolved_by_lookup() {
    let w = World::new().await;
    let (_, account) = w.connect("BYBIT_DEMO", false).await;
    let id = account["id"].as_str().unwrap().to_string();
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    w.trading.lose_next_order.store(true, Ordering::SeqCst);
    let (status, answer) = w.order(&id, "lost").await;
    assert_eq!(status, 200, "{answer}");
    w.rt.sync_okx_for_test(&id).await.unwrap();
    let (_, orders) = w
        .send("GET", &format!("/api/accounts/{id}/orders"), None)
        .await;
    let entry = orders
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == answer["order"]["id"])
        .unwrap()
        .clone();
    assert_eq!(entry["status"], "FILLED", "{entry}");
    // One placement only, and at least one lookup by its client id.
    let creates = w.requests("/v5/order/create");
    assert_eq!(creates.len(), 1);
    let link: Value = serde_json::from_str(&creates[0].body).unwrap();
    let link = link["orderLinkId"].as_str().unwrap().to_string();
    assert!(w
        .requests("/v5/order/realtime")
        .iter()
        .any(|r| r.query.contains(&link)));
    assert_eq!(w.bybit.order_status(&link).as_deref(), Some("Filled"));
    w.rt.shutdown().await;
}

/// Moving a stop places the new stop before the old one is cancelled, so the position is never
/// left without one.
#[tokio::test]
async fn bybit_stop_replaced_before_cancel() {
    let w = World::new().await;
    let (_, account) = w.connect("BYBIT_DEMO", false).await;
    let id = account["id"].as_str().unwrap().to_string();
    let (_, filled) = w.order(&id, "entry").await;
    assert_eq!(filled["order"]["status"], "FILLED", "{filled}");
    w.rt.sync_okx_for_test(&id).await.unwrap();
    let before = w.bybit.state().requests.len();

    let (status, answer) = w
        .send(
            "PUT",
            &format!("/api/positions/{id}/BTCUSDT/protection"),
            Some(json!({ "stopLoss": "74500", "takeProfit": null })),
        )
        .await;
    assert_eq!(status, 200, "{answer}");
    let requests: Vec<_> = w.bybit.state().requests[before..].to_vec();
    let placed = requests
        .iter()
        .position(|r| r.path == "/v5/order/create" && r.body.contains("\"triggerPrice\":\"74500\""))
        .expect("the new stop was placed");
    let cancelled = requests
        .iter()
        .position(|r| r.path == "/v5/order/cancel" || r.path == "/v5/order/cancel-batch")
        .expect("the old stop was cancelled");
    assert!(
        placed < cancelled,
        "placed at {placed}, cancelled at {cancelled}"
    );
    w.rt.shutdown().await;
}

// ---- the saved key ----------------------------------------------------------------------------

/// A saved Bybit key is sealed in the generic rows and reconnects on unlock through every
/// connect check, never armed.
#[tokio::test]
async fn bybit_saved_key_reconnects_disarmed() {
    let mut w = World::new().await;
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
    let (status, account) = w.connect("BYBIT_LIVE", true).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    let saved = w.rt.open_saved_key_for_test(&id).await.unwrap();
    assert_eq!(
        saved,
        format!(
            r#"{{"apiKey":"{API_KEY}","secretKey":"{SECRET_KEY}","environment":"BYBIT_LIVE"}}"#
        )
    );
    let (status, _) = w
        .send(
            "POST",
            &format!("/api/exchange/bybit/{id}/arm"),
            Some(json!({ "confirmation": "TRADE REAL MONEY" })),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(w.statuses().await[0]["armed"], true);

    w.restart(true).await;
    let checks = w.requests("/v5/user/query-api").len();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.status, VaultStatus::Unlocked);
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    // Every connect check ran again.
    assert_eq!(w.requests("/v5/user/query-api").len(), checks + 1);
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["accountId"], id);
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["saved"], true);
    assert_eq!(statuses[0]["armed"], false);
    w.rt.shutdown().await;
}

/// Unlocking with a saved Bybit key but no Bybit plugin says the plugin is needed.
#[tokio::test]
async fn bybit_saved_key_without_its_plugin_needs_it() {
    let mut w = World::new().await;
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
    let (status, _) = w.connect("BYBIT_LIVE", true).await;
    assert_eq!(status, 200);
    w.restart(false).await;
    let mut events = w.rt.subscribe();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.failed, vec!["Bybit".to_string()]);
    assert!(
        toasts(&mut events).contains(&(
            ToastLevel::Error,
            format!("Bybit: could not reconnect to Bybit. {NEEDS_BYBIT}")
        )),
        "the toast names the missing plugin"
    );
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["connected"], false);
    assert_eq!(statuses[0]["plugin"]["state"], "missing");
    assert_eq!(statuses[0]["plugin"]["problem"], NEEDS_BYBIT);
    w.rt.shutdown().await;
}

// ---- OKX --------------------------------------------------------------------------------------

/// The OKX routes keep their body and texts: the old body is still the one checked there, and
/// with no OKX plugin the connect says so as before. (The OKX route and runtime tests in
/// `okx_runtime.rs` and `okx_trading.rs` cover the rest, unchanged.)
#[tokio::test]
async fn okx_routes_unchanged() {
    let w = World::new().await;
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/okx/connect",
            Some(json!({
                "apiKey": "k", "secretKey": "s", "passphrase": "p", "name": "OKX",
                "environment": "OKX_DEMO",
            })),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "Needs the OKX plugin. Install it in Settings > Exchanges." })
        )
    );
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/okx/connect",
            Some(json!({ "apiKey": "k", "secretKey": "s", "name": "OKX", "environment": "OKX_DEMO" })),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().starts_with("passphrase: "),
        "{body}"
    );
    // OKX keeps its environments: a Bybit one is refused there with OKX's schema text.
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/okx/connect",
            Some(json!({
                "apiKey": "k", "secretKey": "s", "passphrase": "p", "name": "OKX",
                "environment": "BYBIT_DEMO",
            })),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().starts_with("environment: "),
        "{body}"
    );
    w.rt.shutdown().await;
}

// ---- market data per exchange -----------------------------------------------------------------

fn decision(symbol: &str, action: &str, stop: Option<f64>, take: Option<f64>) -> Value {
    json!({
        "symbol": symbol, "action": action, "orderType": "MARKET", "entryPrice": null,
        "stopLoss": stop, "takeProfit": take, "reason": "test", "confidence": 0.8,
        "expiresAt": null,
    })
}

fn hold() -> String {
    decision("BTCUSDT", "HOLD", None, None).to_string()
}

/// The risk check `id` of a record.
fn risk_check(record: &Value, id: &str) -> Value {
    record["risk"]["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("no risk checks: {record}"))
        .iter()
        .find(|check| check["id"] == id)
        .unwrap_or_else(|| panic!("no {id} check: {record}"))
        .clone()
}

/// An agent on a Bybit account is risk-checked against Bybit's quotes, never OKX's, though OKX's
/// are fresh: a stop between the two prices passes against Bybit's 75000 ask (OKX's 70000 would
/// refuse it), and a take profit between them is refused (OKX's would pass it).
#[tokio::test]
async fn bybit_refusal_uses_bybit_quotes() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;

    w.answer(decision("BTCUSDT", "LONG", Some(72000.), None).to_string());
    let record = w.cycle().await;
    assert_eq!(record["snapshot"]["ask"], "75000", "{record}");
    let stop = risk_check(&record, "stop-loss");
    assert_eq!(stop["passed"], true, "{stop}");
    assert_eq!(stop["detail"], "stop 72000 vs entry 75000 for LONG");
    // Sized by Bybit's contract: the account's 100 USDT notional limit buys 0.00133 BTC, which
    // Bybit's 0.001 BTC step takes down to 0.001 (OKX's 0.0001 BTC step would give 0.0013).
    assert_eq!(record["risk"]["sized"]["quantity"], "0.001", "{record}");

    w.answer(decision("BTCUSDT", "LONG", Some(60000.), Some(72000.)).to_string());
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "RISK_REJECTED", "{record}");
    let take = risk_check(&record, "take-profit");
    assert_eq!(take["passed"], false, "{take}");
    assert_eq!(take["detail"], "target 72000 vs entry 75000 for LONG");
    w.rt.shutdown().await;
}

/// Without a Bybit quote, or with a stale one, a Bybit agent goes no further than its data
/// check, though OKX's quote of the same pair is fresh: the model is never asked.
#[tokio::test]
async fn bybit_agent_stops_on_missing_or_stale_bybit_quotes() {
    let w = World::with_okx().await;
    w.public.tickers.store(false, Ordering::SeqCst);
    let id = w.connect_demo().await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "DATA_ERROR", "{record}");
    assert_eq!(record["outcomeDetail"], "No quote available yet");

    // Ten minutes old: past the agent's 30 s limit.
    w.public.age_ms.store(600_000, Ordering::SeqCst);
    w.public.tickers.store(true, Ordering::SeqCst);
    w.bybit_quote("BTCUSDT").await;
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "DATA_ERROR", "{record}");
    let detail = record["outcomeDetail"].as_str().unwrap();
    assert!(
        detail.starts_with("Quote is ") && detail.ends_with("s old, limit 30s"),
        "{detail}"
    );
    assert!(w.prompts().is_empty(), "the model was never asked");
    w.rt.shutdown().await;
}

/// A Bybit agent's prompt is built from Bybit's candles.
#[tokio::test]
async fn bybit_agent_reads_bybit_candles() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "HOLD", "{record}");
    let prompt = w.prompts().pop().unwrap();
    assert!(prompt.contains(BYBIT_CLOSE), "{prompt}");
    assert!(!prompt.contains(OKX_PRICE), "{prompt}");
    let urls = w.public.urls.lock().unwrap().clone();
    assert!(
        urls.iter()
            .any(|u| u.contains("/v5/market/kline") && u.contains("symbol=BTCUSDT")),
        "{urls:?}"
    );
    w.rt.shutdown().await;
}

const XRP_SKIPPED: &str = "Bybit does not list XRPUSDT, so this agent skips it";

/// A pair Bybit does not list is skipped with its reason: alone, the model is not asked; with
/// other pairs, they carry on without it. Such a pair cannot be chosen for a Bybit agent.
#[tokio::test]
async fn unknown_symbol_skipped_with_reason() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["XRPUSDT"], "SIGNAL").await;
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "DATA_ERROR", "{record}");
    assert_eq!(record["outcomeDetail"], XRP_SKIPPED);
    assert!(w.prompts().is_empty());

    w.rt.call(|r| {
        let mut agent = r.require_agent("agent").unwrap();
        agent.symbols = vec!["BTCUSDT".into(), "XRPUSDT".into()];
        agent.symbol = "BTCUSDT".into();
        rows::save_agent(r.connection(), &agent).unwrap();
    })
    .await
    .unwrap();
    w.answer(json!({ "decisions": [decision("BTCUSDT", "HOLD", None, None)] }).to_string());
    w.cycle().await;
    let records = w.decisions().await;
    let latest = |symbol: &str| {
        records
            .iter()
            .find(|r| r["symbol"] == symbol)
            .unwrap()
            .clone()
    };
    assert_eq!(latest("BTCUSDT")["outcome"], "HOLD");
    assert_eq!(latest("XRPUSDT")["outcome"], "DATA_ERROR");
    assert_eq!(latest("XRPUSDT")["outcomeDetail"], XRP_SKIPPED);
    let prompt = w.prompts().pop().unwrap();
    assert!(!prompt.contains("XRPUSDT"), "{prompt}");

    let refused =
        w.rt.call(move |r| r.assert_agent_refs("provider", &id, &["XRPUSDT".into()]))
            .await
            .unwrap()
            .unwrap_err();
    assert_eq!(refused.message(), "Bybit does not list XRPUSDT");
    w.rt.shutdown().await;
}

/// Paper trading keeps OKX's market data while Bybit's feed runs beside it: its agent sees OKX's
/// quote and candles, and asks Bybit for nothing. Live quotes reach the web as before for OKX,
/// and with their exchange for Bybit; the Bybit chart reads Bybit's quotes and candles.
#[tokio::test]
async fn paper_still_uses_okx() {
    let w = World::with_okx().await;
    w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    let paper = w.paper_account().await;
    w.add_agent(&paper, &["BTCUSDT"], "SIGNAL").await;
    let klines = w.kline_requests();
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "HOLD", "{record}");
    assert_eq!(record["snapshot"]["ask"], OKX_PRICE);
    let prompt = w.prompts().pop().unwrap();
    assert!(!prompt.contains(BYBIT_CLOSE), "{prompt}");
    assert_eq!(w.kline_requests(), klines, "nothing was asked of Bybit");

    // The paper quotes are OKX's.
    let (_, quotes) = w.send("GET", "/api/market/quotes?source=LIVE", None).await;
    let btc = quotes
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["symbol"] == "BTCUSDT")
        .unwrap()
        .clone();
    assert_eq!(btc["ask"], OKX_PRICE);
    // Bybit's, for a Bybit account's chart.
    let (status, quotes) = w
        .send("GET", "/api/market/quotes?source=LIVE&exchange=bybit", None)
        .await;
    assert_eq!(status, 200, "{quotes}");
    let btc = quotes
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["symbol"] == "BTCUSDT")
        .unwrap()
        .clone();
    assert_eq!(btc["ask"], "75000");
    let (status, candles) = w
        .send(
            "GET",
            "/api/market/candles?source=LIVE&symbol=BTCUSDT&timeframe=15m&limit=60&exchange=bybit",
            None,
        )
        .await;
    assert_eq!(status, 200, "{candles}");
    assert_eq!(
        candles.as_array().unwrap().last().unwrap()["close"],
        74321.0
    );
    let (_, candles) = w
        .send(
            "GET",
            "/api/market/candles?source=LIVE&symbol=BTCUSDT&timeframe=15m&limit=60",
            None,
        )
        .await;
    assert_eq!(
        candles.as_array().unwrap().last().unwrap()["close"],
        70000.0
    );

    // Quote events: OKX's exactly as before, Bybit's naming Bybit.
    let mut events = w.rt.subscribe();
    let okx = w.okx.as_ref().unwrap();
    okx.quotes.send(okx_quote("ETHUSDT")).await.unwrap();
    let (mut okx_event, mut bybit_event) = (None, None);
    tokio::time::timeout(Duration::from_secs(20), async {
        while okx_event.is_none() || bybit_event.is_none() {
            if let Ok(event @ ServerEvent::Quote { .. }) = events.recv().await {
                let json = serde_json::to_value(&event).unwrap();
                if json.get("exchange").is_some() {
                    bybit_event.get_or_insert(json);
                } else {
                    okx_event.get_or_insert(json);
                }
            }
        }
    })
    .await
    .expect("an OKX and a Bybit quote event");
    // Exactly today's event: its type and the quote, nothing more.
    let okx_event = okx_event.unwrap();
    let mut keys: Vec<&String> = okx_event.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["quote", "type"], "{okx_event}");
    assert_eq!(okx_event["quote"]["ask"], OKX_PRICE);
    let bybit_event = bybit_event.unwrap();
    assert_eq!(bybit_event["exchange"], "bybit");
    assert_eq!(bybit_event["type"], "quote");
    assert_eq!(bybit_event["quote"]["source"], "LIVE");
    w.rt.shutdown().await;
}

/// The Bybit plugin runs only while something uses it: a refused connect leaves it idle and it
/// stops; a connected account keeps it; once that disconnects it stops again, and the next
/// connect starts it anew.
#[tokio::test]
async fn bybit_plugin_stops_when_idle() {
    let w = World::with(|s| s.withdraw = true).await;
    w.rt.set_idle_shutdown_for_test(Duration::from_millis(300))
        .await
        .unwrap();
    let (status, _) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 400);
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    w.wait_for_plugin(PluginStatus::Stopped).await;
    assert!(w
        .rt
        .exchange_quote_for_test("bybit", "BTCUSDT")
        .await
        .unwrap()
        .is_none());

    w.bybit.state().withdraw = false;
    let id = w.connect_demo().await;
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    w.bybit_quote("BTCUSDT").await;

    let (status, body) = w
        .send(
            "POST",
            &format!("/api/exchange/bybit/{id}/disconnect"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.wait_for_plugin(PluginStatus::Stopped).await;

    w.connect_demo().await;
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    w.bybit_quote("BTCUSDT").await;
    w.rt.shutdown().await;
}

/// A connect that arrives after the idle stop's last check, while the stop is still under way,
/// waits for it to end and then starts the plugin anew: the stop never kills a plugin the
/// connect started or a session it opened. Each step is ordered by the test's hooks.
#[tokio::test]
async fn connect_waits_for_an_idle_stop_under_way() {
    let w = World::with(|s| s.withdraw = true).await;
    let (held, release) = w.rt.hold_next_idle_stop_for_test().await.unwrap();
    w.rt.set_idle_shutdown_for_test(Duration::from_millis(300))
        .await
        .unwrap();
    // A refused connect starts the plugin and leaves it unused.
    let (status, _) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 400);
    // The stop is reserved and its feed gone; the plugin itself still runs.
    held.await.unwrap();
    assert_eq!(w.plugin_state().await, PluginStatus::Running);

    w.bybit.state().withdraw = false;
    let waits = w.rt.tell_next_stop_wait_for_test().await.unwrap();
    let connect = w.connect("BYBIT_DEMO", false);
    tokio::pin!(connect);
    tokio::select! {
        answer = &mut connect => panic!("the connect went ahead of the stop: {answer:?}"),
        told = waits => told.unwrap(),
    }
    // Nothing of the connect ran: no account, and the plugin was not started under the stop.
    let (_, accounts) = w.send("GET", "/api/accounts", None).await;
    assert!(!accounts.to_string().contains("BYBIT_DEMO"), "{accounts}");

    release.send(()).unwrap();
    let (status, account) = connect.await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    // The session keeps its plugin well past the idle time, and its feed runs.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    w.bybit_quote("BTCUSDT").await;
    let id = account["id"].as_str().unwrap();
    let (status, body) = w
        .send("GET", &format!("/api/accounts/{id}/positions"), None)
        .await;
    assert_eq!(status, 200, "{body}");
    w.rt.shutdown().await;
}

/// An idle stop that fails after reserving (its step panics, so its answer is lost) still ends
/// its reservation: a later connect goes ahead at once instead of waiting it out and being
/// refused.
#[tokio::test]
async fn failed_idle_stop_leaves_no_reservation() {
    let w = World::with(|s| s.withdraw = true).await;
    let failed = w.rt.fail_next_idle_stop_for_test().await.unwrap();
    w.rt.set_idle_shutdown_for_test(Duration::from_millis(300))
        .await
        .unwrap();
    let (status, _) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 400);
    failed.await.unwrap();

    w.bybit.state().withdraw = false;
    // Well inside the 15 s a stranded reservation would make it wait before refusing.
    let (status, account) =
        tokio::time::timeout(Duration::from_secs(10), w.connect("BYBIT_DEMO", false))
            .await
            .expect("the connect waited on a reservation nobody ends");
    assert_eq!(status, 200, "{account}");
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    w.bybit_quote("BTCUSDT").await;
    w.rt.shutdown().await;
}

/// A pair added after the connect joins the Bybit registry and feed at once, when Bybit lists it;
/// removed, it leaves them.
#[tokio::test]
async fn added_pair_reaches_the_bybit_registry_and_feed() {
    let w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        true,
    )
    .await;
    w.connect_demo().await;
    assert!(!w.bybit_registers("AVAXUSDT").await);
    let (status, body) = w
        .send(
            "POST",
            "/api/instruments",
            Some(json!({ "symbol": "AVAXUSDT" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(w.bybit_registers("AVAXUSDT").await);
    let quote = w.bybit_quote("AVAXUSDT").await;
    assert_eq!(quote["ask"], "100");

    let (status, body) = w.send("DELETE", "/api/instruments/AVAXUSDT", None).await;
    assert_eq!(status, 200, "{body}");
    assert!(!w.bybit_registers("AVAXUSDT").await);
    w.rt.shutdown().await;
}

// ---- final review fixes -----------------------------------------------------------------------

/// Agent `agent` asks for trailing stops and exits by one, as a row saved before the ruling (or
/// by hand) could.
async fn trailing_agent(w: &World) {
    w.rt.call(|r| {
        let mut agent = r.require_agent("agent").unwrap();
        let mut risk = default_risk_settings();
        risk.trail_instead_of_take_profit = true;
        agent.risk = serde_json::value::to_raw_value(&risk).unwrap();
        agent.allow_trailing_stop = true;
        rows::save_agent(r.connection(), &agent).unwrap();
    })
    .await
    .unwrap();
}

/// Ruling 2 for agents: on Bybit, which cannot hold a trailing stop, an agent set to exit by
/// trailing stop still opens positions with a take profit, its prompt says trailing stops are
/// unavailable, and saving such an agent is refused.
#[tokio::test]
async fn bybit_agent_never_needs_a_trailing_stop() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    trailing_agent(&w).await;

    w.answer(decision("BTCUSDT", "LONG", Some(70000.), Some(80000.)).to_string());
    let record = w.cycle().await;
    assert_eq!(record["risk"]["approved"], true, "{record}");
    let system = w
        .model
        .requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .system
        .clone();
    assert!(
        system.ends_with(
            "\n- Trailing stops are unavailable on this exchange. Never send a trailingStop."
        ),
        "{system}"
    );
    assert!(!system.contains("exits by trailing stop"), "{system}");
    assert!(!system.contains("trailingStop\":"), "{system}");

    let input = json!({"name":"Agent","providerId":"provider","model":"m","symbols":["BTCUSDT"],"timeframe":"15m","strategy":"","accountId":id,"risk":default_risk_settings(),"intervalSec":900,"allowTrailingStop":true});
    let (status, body) = w.send("POST", "/api/agents", Some(input.clone())).await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "Trailing stops are not available on Bybit. Turn them off for this agent." })
        )
    );
    let mut trails = input.clone();
    trails["allowTrailingStop"] = json!(false);
    trails["risk"]["trailInsteadOfTakeProfit"] = json!(true);
    let (status, _) = w.send("POST", "/api/agents", Some(trails)).await;
    assert_eq!(status, 400);
    let mut plain = input;
    plain["allowTrailingStop"] = json!(false);
    let (status, body) = w.send("POST", "/api/agents", Some(plain)).await;
    assert_eq!(status, 200, "{body}");
    w.rt.shutdown().await;
}

/// A Bybit agent's Arena row counts its own fills: Bybit's closed history gives no position
/// lifetime, so a count of attributed closed positions would always read 0.
#[tokio::test]
async fn a_bybit_arena_row_counts_the_agents_fills() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "AUTO").await;
    let row = |arena: &Value| {
        arena
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agentId"] == "agent")
            .cloned()
            .unwrap_or_else(|| panic!("no agent row: {arena}"))
    };
    let (status, arena) = w.send("GET", "/api/arena", None).await;
    assert_eq!(status, 200, "{arena}");
    assert_eq!(row(&arena)["tradeCount"], 0);

    w.answer(decision("BTCUSDT", "LONG", Some(70000.), Some(80000.)).to_string());
    let record = w.cycle().await;
    assert_eq!(record["risk"]["approved"], true, "{record}");
    // The order goes out off the cycle's task; a sync records its fill once it is back.
    let mut arena = Value::Null;
    for _ in 0..100 {
        w.rt.sync_exchanges().await.unwrap();
        let (status, body) = w.send("GET", "/api/arena", None).await;
        assert_eq!(status, 200, "{body}");
        arena = body;
        if row(&arena)["tradeCount"] != 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(row(&arena)["tradeCount"], 1, "{arena}");
    w.rt.shutdown().await;
}

/// An agent that proposes a trailing stop on Bybit anyway is refused by the risk check with the
/// exchange as the reason, not the agent's switch (which is on), and nothing reaches Bybit.
#[tokio::test]
async fn a_bybit_agent_trailing_stop_is_refused_for_the_exchange() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    trailing_agent(&w).await;
    let orders = w.requests("/v5/order/create").len();

    let mut proposal = decision("BTCUSDT", "LONG", Some(70000.), Some(80000.));
    proposal["trailingStop"] = json!({"kind":"RATIO","callback":0.02,"activationPrice":null});
    w.answer(proposal.to_string());
    let record = w.cycle().await;
    assert_eq!(record["risk"]["approved"], false, "{record}");
    assert_eq!(
        risk_check(&record, "trailing-allowed")["detail"],
        "Bybit does not hold trailing stops"
    );
    assert!(record["risk"]["rejectionReasons"]
        .as_array()
        .unwrap()
        .contains(&json!(
            "Trailing stops allowed: Bybit does not hold trailing stops"
        )));
    assert_eq!(w.requests("/v5/order/create").len(), orders, "nothing sent");
    w.rt.shutdown().await;
}

/// A Bybit pair in use stays in the registry when a store read fails while it is refreshed, so
/// a position on it can still be sized for its close. Such a pair, listed by Bybit but not an
/// added OKX pair, can be chosen for a Bybit agent (M8).
#[tokio::test]
async fn bybit_registry_keeps_pairs_when_a_read_fails() {
    let w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        true,
    )
    .await;
    let id = w.connect_demo().await;
    w.add_agent(&id, &["AVAXUSDT"], "SIGNAL").await;
    // Another connect reads Bybit's list again and refreshes the registry.
    w.connect("BYBIT_DEMO", false).await;
    assert!(w.bybit_registers("AVAXUSDT").await);

    let rename = |from: &'static str, to: &'static str| {
        w.rt.call(move |r| {
            r.connection()
                .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .unwrap()
        })
    };
    rename("agents", "agents_away").await.unwrap();
    w.connect("BYBIT_DEMO", false).await;
    assert!(
        w.bybit_registers("AVAXUSDT").await,
        "a failed read keeps what was registered"
    );
    rename("agents_away", "agents").await.unwrap();

    let input = json!({"name":"Avax","providerId":"provider","model":"m","symbols":["AVAXUSDT"],"timeframe":"15m","strategy":"","accountId":id,"risk":default_risk_settings(),"intervalSec":900});
    let (status, body) = w.send("POST", "/api/agents", Some(input)).await;
    assert_eq!(status, 200, "{body}");
    w.rt.shutdown().await;
}

/// The generic arm and disconnect routes act only on an account of the exchange their path
/// names; any other answers as unknown, and OKX's own routes refuse a Bybit account the same
/// way. Disarm stays lenient.
#[tokio::test]
async fn generic_routes_check_the_exchange() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    let paper = w.paper_account().await;
    let unknown = json!({ "error": "Unknown account" });
    for account in [&id, &paper] {
        for path in ["arm", "disconnect"] {
            let (status, body) = w
                .send(
                    "POST",
                    &format!("/api/exchange/okxlike/{account}/{path}"),
                    Some(json!({ "confirmation": "TRADE ON DEMO" })),
                )
                .await;
            assert_eq!((status, body), (404, unknown.clone()), "{path}");
        }
    }
    let (status, body) = w
        .send(
            "POST",
            &format!("/api/exchange/bybit/{paper}/arm"),
            Some(json!({ "confirmation": "TRADE ON DEMO" })),
        )
        .await;
    assert_eq!((status, body), (404, unknown.clone()));
    // OKX's own routes never act on a Bybit account either.
    for path in ["arm", "disconnect"] {
        let (status, body) = w
            .send(
                "POST",
                &format!("/api/exchange/okx/{id}/{path}"),
                Some(json!({ "confirmation": "TRADE ON DEMO" })),
            )
            .await;
        assert_eq!((status, body), (404, unknown.clone()), "okx {path}");
    }
    let statuses = w.statuses().await;
    let own = statuses
        .iter()
        .find(|status| status["accountId"] == id.as_str())
        .unwrap();
    assert_eq!(own["connected"], true, "still connected");
    let (status, _) = w
        .send("POST", &format!("/api/exchange/okxlike/{id}/disarm"), None)
        .await;
    assert_eq!(status, 200);
    let (status, body) = w
        .send(
            "POST",
            &format!("/api/exchange/bybit/{id}/disconnect"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.rt.shutdown().await;
}

/// On unlock, a saved key whose environment is not its account's is refused and reported: it is
/// never sent to a plugin.
#[tokio::test]
async fn saved_key_for_another_environment_is_refused() {
    let mut w = World::new().await;
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
    let (status, account) = w.connect("BYBIT_LIVE", true).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    w.restart(true).await;
    w.rt.call(move |r| {
        r.connection()
            .execute(
                "UPDATE accounts SET venue = 'BYBIT_DEMO' WHERE id = ?1",
                [id.as_str()],
            )
            .unwrap()
    })
    .await
    .unwrap();
    let checks = w.requests("/v5/user/query-api").len();
    let mut events = w.rt.subscribe();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.failed, vec!["Bybit".to_string()]);
    assert!(toasts(&mut events).contains(&(
        ToastLevel::Error,
        "Bybit: could not reconnect to Bybit. Its saved key is for a different exchange or environment. Connect it again in Settings.".into()
    )));
    assert_eq!(w.requests("/v5/user/query-api").len(), checks, "never sent");
    assert_eq!(w.statuses().await[0]["connected"], false);
    w.rt.shutdown().await;
}
