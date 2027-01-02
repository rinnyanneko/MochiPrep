//! Bybit in the server: connecting through every check, trading, protection and the saved key,
//! with the real Bybit plugin (`mochi_exchange_bybit::serve`) run in this process over pipes (the
//! `test-seams` source). Bybit itself is the fake: trading against `FakeBybit`, public data
//! against the small in-memory REST below. No real host is ever reached.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_bybit::fake::{FakeBybit, API_KEY, SECRET_KEY};
use mochi_bybit::public::{self, BoxFuture, Connection};
use mochi_bybit::{HttpReply, HttpRequest, Transport};
use mochi_core::paper::{CreateAccountArgs, PaperStore};
use mochi_domain::{
    default_instrument, default_risk_settings, Candle, DataSource, ExchangeId, FeedStatus,
    InstrumentSpecification, Quote, ServerEvent, Timeframe, ToastLevel, Topic, VaultStatus,
};
use mochi_exchange_bybit::mochi_bybit;
use mochi_exchange_bybit::{manifest, serve, BybitPluginOptions};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::{LiveFeed, PluginStatus};
use mochi_server::{AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::rows;
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::sync::broadcast;

#[path = "support/exchange_harness.rs"]
mod exchange_harness;

use exchange_harness::{
    close_alert, decision, ip_refusals, let_a_close_count, okx_quote, wall_clock, Model,
    FIFTEEN_MINUTES, OKX_PRICE,
};

const REST: &str = "https://bybit.test";
const MINUTE: i64 = 60_000;
const DAY: i64 = 86_400_000;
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

/// The query value `key` of `url`.
fn query_value(url: &str, key: &str) -> Option<i64> {
    let (_, query) = url.split_once('?')?;
    let value = query
        .split('&')
        .find_map(|p| p.strip_prefix(&format!("{key}=")))?;
    value.parse().ok()
}

/// A replayed minute's close: `base` plus the minute within its hour, so each exchange's bars are
/// told apart by their price.
fn replayed_close(base: i64, time: i64) -> i64 {
    base + time / MINUTE % 60
}

/// Bybit's one-minute history from `start` to `end` (inclusive), newest first, a page at most.
fn bybit_history(url: &str) -> Value {
    let (start, end) = (
        query_value(url, "start").unwrap(),
        query_value(url, "end").unwrap(),
    );
    let limit = query_value(url, "limit").unwrap();
    let mut rows = Vec::new();
    let mut t = end / MINUTE * MINUTE;
    while t >= start && (rows.len() as i64) < limit {
        let close = replayed_close(75_000, t).to_string();
        rows.push(json!([t.to_string(), close, close, close, close, "1", "1"]));
        t -= MINUTE;
    }
    json!({ "category": "linear", "list": rows })
}

impl public::Transport for PublicBybit {
    fn get(&self, url: String) -> BoxFuture<'static, Result<public::HttpReply, String>> {
        self.urls.lock().unwrap().push(url.clone());
        let result = if url.contains("/v5/market/instruments-info") {
            let list = self.bybit.state().instruments.clone();
            json!({ "category": "linear", "list": list, "nextPageCursor": "" })
        } else if url.contains("/v5/market/kline") && url.contains("&start=") {
            bybit_history(&url)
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
            private_streams: false,
        };
        Box::pin(serve(BufReader::new(input), output, options))
    }))
}

// ---- OKX market data, for the tests that need both exchanges' ------------------------------

/// OKX's live feed in these tests: [`exchange_harness::OkxFeed`], which also lists AVAXUSDT, so
/// that pair can be added.
struct OkxFeed;

impl LiveFeed for OkxFeed {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        exchange_harness::OkxFeed.get_quote(symbol)
    }
    fn status(&self) -> FeedStatus {
        exchange_harness::OkxFeed.status()
    }
    fn candles<'a>(
        &'a self,
        symbol: &'a str,
        timeframe: Timeframe,
        limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        exchange_harness::OkxFeed.candles(symbol, timeframe, limit)
    }
    fn list_instruments(&self, _fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        let mut spec = default_instrument("SOLUSDT").unwrap();
        spec.symbol = "AVAXUSDT".into();
        spec.base_currency = "AVAX".into();
        Box::pin(async move { Ok(vec![spec]) })
    }
    /// OKX's one-minute history: a bar every minute, priced apart from Bybit's.
    fn history_bars<'a>(
        &'a self,
        _symbol: &'a str,
        start: i64,
        minutes: usize,
        progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        let bars = (0..minutes as i64)
            .map(|i| {
                let time = start + i * MINUTE;
                let close = replayed_close(70_000, time) as f64;
                Candle {
                    time,
                    open: close,
                    high: close,
                    low: close,
                    close,
                    volume: 1.0,
                    closed: true,
                }
            })
            .collect();
        progress(minutes);
        Box::pin(async move { Ok(bars) })
    }
    fn history_page(&self) -> Option<usize> {
        Some(100)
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
    boot_with(path, plugin_source, with_plugin, model, okx_feed, false)
}

/// [`boot`], replaying recorded history when `replay_history`, as online.
fn boot_with(
    path: &Path,
    plugin_source: PluginSource,
    with_plugin: bool,
    model: &Arc<Model>,
    okx_feed: bool,
    replay_history: bool,
) -> (RuntimeHandle, Option<Okx>) {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.replay_history = replay_history;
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

    /// A world with OKX market data that replays recorded history, as online.
    async fn replaying() -> Self {
        Self::build_with(|_| {}, true, true).await
    }

    async fn build(patch: impl FnOnce(&mut mochi_bybit::fake::FakeState), okx_feed: bool) -> Self {
        Self::build_with(patch, okx_feed, false).await
    }

    async fn build_with(
        patch: impl FnOnce(&mut mochi_bybit::fake::FakeState),
        okx_feed: bool,
        replay_history: bool,
    ) -> Self {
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
        let model = Arc::new(Model::answering(hold()));
        let source = plugin(&trading, &public);
        let (rt, okx) = boot_with(&path, source, true, &model, okx_feed, replay_history);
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
        exchange_harness::send(&self.state, method, path, body).await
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
                        market_exchange: None,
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
        exchange_harness::add_agent(&self.rt, account, symbols, mode).await;
    }

    fn answer(&self, text: String) {
        self.model.answer(text);
    }

    /// One cycle of agent `agent`: its first record.
    async fn cycle(&self) -> Value {
        exchange_harness::cycle(&self.rt).await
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
        self.model.prompts()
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
        exchange_harness::plugin_state(&self.rt, "bybit").await
    }

    /// Waits until the Bybit plugin is in `state`.
    async fn wait_for_plugin(&self, state: PluginStatus) {
        exchange_harness::wait_for_plugin(&self.rt, "bybit", "Bybit", state).await;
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

/// One row per closing order, and nothing made up for what Bybit does not report. The arena still
/// gets no lifetime from it.
#[tokio::test]
async fn bybit_closed_positions_come_from_its_closed_pnl() {
    let w = World::new().await;
    let id = w.connect_demo().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    let (status, answer) = w.order(&id, "entry").await;
    assert_eq!(status, 200, "{answer}");
    // Closed by Bybit itself: the list is the exchange's, not only MochiPrep's own closes.
    w.bybit.system_close("BTCUSDT", "BustTrade");
    w.rt.sync_okx_for_test(&id).await.unwrap();
    let (_, rows) = w
        .send("GET", &format!("/api/accounts/{id}/closed-positions"), None)
        .await;
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    let row = &rows[0];
    assert_eq!(row["symbol"], "BTCUSDT");
    assert_eq!(row["side"], "LONG");
    assert_eq!(row["status"], "LIQUIDATED");
    assert_eq!(row["maxQuantity"], "0.001");
    assert_eq!(row["fundingPaid"], Value::Null);
    for field in [
        "maxQuantity",
        "entryPrice",
        "exitPrice",
        "feesPaid",
        "netPnl",
    ] {
        assert!(row[field].is_string(), "{field}: {row}");
    }
    let sides: i64 =
        w.rt.call(|r| {
            r.connection()
                .query_row(
                    "SELECT COUNT(opening_side) FROM exchange_position_history",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(sides, 0);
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
    let (status, _) = exchange_harness::arm(&w.state, "bybit", &id).await;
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

/// A pair added to Bybit's own list joins its registry and feed at once; removed, it leaves them.
/// OKX's list is another one: adding the same symbol there changes nothing on Bybit.
#[tokio::test]
async fn added_pair_reaches_the_bybit_registry_and_feed() {
    let w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        true,
    )
    .await;
    w.connect_demo().await;
    let avax = || Some(json!({ "symbol": "AVAXUSDT" }));
    let (status, body) = w.send("POST", "/api/instruments", avax()).await;
    assert_eq!(status, 200, "{body}");
    assert!(!w.bybit_registers("AVAXUSDT").await);
    let there = "/api/instruments?exchange=bybit";
    let (_, left) = w
        .send("GET", "/api/instruments/available?exchange=bybit", None)
        .await;
    assert!(left.to_string().contains("AVAXUSDT"), "{left}");
    let (status, body) = w.send("POST", there, avax()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.send("POST", there, avax()).await.0, 400);
    let unknown = Some(json!({ "symbol": "NOPEUSDT" }));
    assert_eq!(
        w.send("POST", there, unknown).await,
        (
            400,
            json!({ "error": "NOPEUSDT is not a USDT perpetual MochiPrep can trade on Bybit" })
        )
    );
    assert!(w.bybit_registers("AVAXUSDT").await);
    let quote = w.bybit_quote("AVAXUSDT").await;
    assert_eq!(quote["ask"], "100");

    let (status, body) = w.send("DELETE", "/api/instruments/AVAXUSDT", None).await;
    assert_eq!(status, 200, "{body}");
    assert!(w.bybit_registers("AVAXUSDT").await);
    let path = "/api/instruments/AVAXUSDT?exchange=bybit";
    let (status, body) = w.send("DELETE", path, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(!w.bybit_registers("AVAXUSDT").await);
    w.rt.shutdown().await;
}

/// As on OKX: a pair an agent added to Bybit's list can be added by the owner too, and is theirs.
#[tokio::test]
async fn a_bybit_pair_an_agent_added_can_still_be_added() {
    let w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        true,
    )
    .await;
    let account = w.bybit_paper().await;
    w.add_agent(&account, &["BTCUSDT"], "SIGNAL").await;
    w.rt.call(|r| {
        let mut spec = mochi_domain::default_instrument("SOLUSDT").unwrap();
        spec.symbol = "AVAXUSDT".into();
        r.take_pair(&ExchangeId::new("bybit").unwrap(), &spec)
            .unwrap();
        let mut agent = r.require_agent("agent").unwrap();
        agent.set_pairs(vec!["AVAXUSDT".into()]);
        mochi_store::rows::save_agent(r.connection(), &agent).unwrap();
    })
    .await
    .unwrap();
    let there = "/api/instruments/available?exchange=bybit";
    let (_, left) = w.send("GET", there, None).await;
    assert!(left.to_string().contains("AVAXUSDT"), "{left}");
    let add = || Some(json!({ "symbol": "AVAXUSDT" }));
    let path = "/api/instruments?exchange=bybit";
    let (status, spec) = w.send("POST", path, add()).await;
    assert_eq!((status, &spec["symbol"]), (200, &json!("AVAXUSDT")));
    let (_, left) = w.send("GET", there, None).await;
    assert!(!left.to_string().contains("AVAXUSDT"), "{left}");
    assert_eq!(w.send("POST", path, add()).await.0, 400);
    w.rt.shutdown().await;
}

/// Only Bybit's own accounts keep a pair in Bybit's list, and the last pair stays.
#[tokio::test]
async fn a_bybit_pair_is_removed_on_its_own_terms() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    let okx = w.paper_account().await;
    w.add_agent(&okx, &["SOLUSDT"], "SIGNAL").await;
    let remove = |symbol: &str| format!("/api/instruments/{symbol}?exchange=bybit");
    assert_eq!(w.send("DELETE", &remove("SOLUSDT"), None).await.0, 200);
    let order = json!({
        "accountId": id, "clientOrderId": "gone", "symbol": "SOLUSDT", "side": "BUY",
        "type": "MARKET", "quantity": "1", "leverage": 3, "stopLoss": "140",
    });
    assert_eq!(
        w.send("POST", "/api/orders", Some(order)).await,
        (
            400,
            json!({ "error": "SOLUSDT is not in the Bybit pair list. Add it in Settings first." })
        )
    );
    // The same pair is still OKX's.
    let (_, offered) = w.send("GET", "/api/instruments", None).await;
    assert!(offered.to_string().contains("SOLUSDT"));

    // BTCUSDT is held, so it stays.
    let (status, body) = w.order(&id, "held").await;
    assert_eq!(status, 200, "{body}");
    w.rt.sync_okx_for_test(&id).await.unwrap();
    let (status, body) = w.send("DELETE", &remove("BTCUSDT"), None).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(w.send("DELETE", &remove("ETHUSDT"), None).await.0, 200);
    assert_eq!(
        w.send("DELETE", &remove("BTCUSDT"), None).await.1,
        json!({ "error": "Keep at least one pair" })
    );
    let (_, lists) = w.send("GET", "/api/instruments/lists", None).await;
    assert_eq!(lists[0]["exchange"], "okx");
    assert_eq!(
        lists[1],
        json!({ "exchange": "bybit", "name": "Bybit", "symbols": ["BTCUSDT"] })
    );
    w.rt.shutdown().await;
}

/// The first start of this version gives an exchange in use the list it offered until then.
#[tokio::test]
async fn an_exchange_in_use_keeps_the_pairs_it_offered() {
    let mut w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        true,
    )
    .await;
    w.connect_demo().await;
    let body = Some(json!({ "symbol": "AVAXUSDT" }));
    assert_eq!(w.send("POST", "/api/instruments", body).await.0, 200);
    assert_eq!(
        w.send("DELETE", "/api/instruments/ETHUSDT", None).await.0,
        200
    );
    w.rt.call(|r| {
        r.connection()
            .execute(
                "DELETE FROM settings WHERE key='instruments.exchangePairs'",
                [],
            )
            .unwrap()
    })
    .await
    .unwrap();
    w.restart(true).await;
    let bybit = ExchangeId::new("bybit").unwrap();
    let list = w.rt.call(move |r| r.pair_list(&bybit)).await.unwrap();
    assert!(list.contains(&"AVAXUSDT".to_string()), "{list:?}");
    assert!(!list.contains(&"ETHUSDT".to_string()), "{list:?}");
    w.rt.shutdown().await;
}

impl World {
    async fn bybit_paper(&self) -> String {
        let body = json!({ "name": "Bybit paper", "source": "LIVE", "exchange": "bybit" });
        let (status, account) = self.send("POST", "/api/accounts", Some(body)).await;
        assert_eq!(status, 200, "{account}");
        assert_eq!(account["marketExchange"], "bybit");
        assert_eq!(account["venue"], "PAPER");
        account["id"].as_str().unwrap().to_string()
    }

    async fn paper_positions(&self, id: &str) -> Vec<Value> {
        let path = format!("/api/accounts/{id}/positions");
        let (status, positions) = self.send("GET", &path, None).await;
        assert_eq!(status, 200, "{positions}");
        positions.as_array().unwrap().clone()
    }
}

/// A paper account made on Bybit trades Bybit's prices and contracts with no key at all, beside an
/// OKX one on the same symbol. Its plugin stays up for it, and after a restart its position is
/// shown, valued and closed without anyone connecting.
#[tokio::test]
async fn a_bybit_paper_account_trades_bybits_market() {
    let mut w = World::with_okx().await;
    w.rt.set_idle_shutdown_for_test(Duration::from_millis(300))
        .await
        .unwrap();
    let here = w.bybit_paper().await;
    let okx = w.paper_account().await;
    let order = |account: &str, client: &str| {
        Some(json!({
            "accountId": account, "clientOrderId": client, "symbol": "BTCUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "0.01", "leverage": 3,
        }))
    };
    w.bybit_quote("BTCUSDT").await;
    for account in [&here, &okx] {
        let (status, body) = w.send("POST", "/api/orders", order(account, "in")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["order"]["status"], "FILLED", "{body}");
    }
    let entry = |p: &Value| p["entryPrice"].as_str().unwrap().parse::<f64>().unwrap();
    let held = w.paper_positions(&here).await;
    assert!((entry(&held[0]) - 75000.0).abs() < 50.0, "{held:?}");
    assert!((entry(&w.paper_positions(&okx).await[0]) - 70000.0).abs() < 50.0);
    // Its agent reads Bybit's market, and can only use pairs Bybit lists.
    w.add_agent(&here, &["BTCUSDT"], "SIGNAL").await;
    let record = w.cycle().await;
    assert_eq!(record["snapshot"]["ask"], "75000", "{record}");
    assert!(w.prompts().pop().unwrap().contains(BYBIT_CLOSE));
    let account = here.clone();
    let refused =
        w.rt.call(move |r| r.assert_agent_refs("provider", &account, &["XRPUSDT".into()]))
            .await
            .unwrap()
            .unwrap_err();
    assert_eq!(refused.message(), "Bybit does not list XRPUSDT");

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(w.plugin_state().await, PluginStatus::Running);
    assert!(w.bybit.state().requests.is_empty(), "nothing was signed");
    // The arena says whose prices made the result.
    let (_, arena) = w.send("GET", "/api/arena", None).await;
    assert_eq!(arena[0]["venue"], "PAPER", "{arena}");
    assert_eq!(arena[0]["marketExchange"], "bybit", "{arena}");

    w.restart(true).await;
    assert_eq!(w.paper_positions(&here).await.len(), 1);
    w.bybit_quote("BTCUSDT").await;
    let held = w.paper_positions(&here).await;
    assert_eq!(held[0]["markPrice"], "75000", "{held:?}");
    let (status, closed) = w
        .send(
            "POST",
            &format!("/api/positions/{here}/BTCUSDT/close"),
            Some(json!({ "fraction": 1, "clientOrderId": "out" })),
        )
        .await;
    assert_eq!(status, 200, "{closed}");
    assert!(w.paper_positions(&here).await.is_empty());
    w.rt.shutdown().await;
}

/// Without its plugin a Bybit paper account still shows what it holds, without a price: it is
/// neither valued nor closed until Bybit's quotes come again, since nothing invents one. It opens
/// nothing, and no new one can be made.
#[tokio::test]
async fn a_bybit_paper_account_without_its_plugin_only_shows() {
    let mut w = World::new().await;
    let id = w.bybit_paper().await;
    w.bybit_quote("BTCUSDT").await;
    let order = |client: &str| {
        Some(json!({
            "accountId": id, "clientOrderId": client, "symbol": "BTCUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "0.01", "leverage": 3,
        }))
    };
    assert_eq!(w.send("POST", "/api/orders", order("in")).await.0, 200);
    w.restart(false).await;
    let held = w.paper_positions(&id).await;
    assert_eq!(held.len(), 1);
    assert!(held[0]["markPrice"].is_null(), "{held:?}");
    let (_, closed) = w
        .send(
            "POST",
            &format!("/api/positions/{id}/BTCUSDT/close"),
            Some(json!({ "fraction": 1, "clientOrderId": "out" })),
        )
        .await;
    assert_ne!(closed["order"]["status"], "FILLED", "{closed}");
    assert_eq!(w.paper_positions(&id).await.len(), 1);
    let (status, accounts) = w.send("GET", "/api/accounts", None).await;
    assert_eq!(status, 200, "{accounts}");
    let (status, body) = w.send("POST", "/api/orders", order("more")).await;
    assert_eq!(status, 400, "{body}");
    let (_, plugins) = w.send("GET", "/api/exchange-plugins", None).await;
    assert_eq!(plugins["needed"][0]["id"], "bybit", "{plugins}");

    let make = |exchange: &str, source: &str| {
        Some(json!({ "name": "x", "source": source, "exchange": exchange }))
    };
    for (exchange, source) in [("bybit", "LIVE"), ("bybit", "REPLAY"), ("Bybit", "LIVE")] {
        let (status, body) = w
            .send("POST", "/api/accounts", make(exchange, source))
            .await;
        assert_eq!(status, 400, "{body}");
    }
    assert_eq!(w.account_count().await, 1);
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
    let mut staged = input.clone();
    staged["allowTrailingStop"] = json!(false);
    staged["risk"]["stagedTrailingExit"] = json!({ "count": 3, "exact": true });
    let (status, body) = w.send("POST", "/api/agents", Some(staged)).await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "The Bybit plugin in use does not support staged trailing stops. Settings > Exchanges shows whether an update is available." })
        )
    );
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

    let listed = Some(json!({ "symbol": "AVAXUSDT" }));
    let (status, body) = w
        .send("POST", "/api/instruments?exchange=bybit", listed)
        .await;
    assert_eq!(status, 200, "{body}");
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

/// The generic connect route keeps a reconnect to the account it names: another account's key
/// changes neither account.
#[tokio::test]
async fn a_bybit_reconnect_with_another_accounts_key_changes_nothing() {
    let w = World::new().await;
    let (status, own) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 200, "{own}");
    let id = own["id"].as_str().unwrap().to_string();
    w.rt.call(move |r| {
        let store = r.engine().store();
        let mut picked = store.get_account(&id).unwrap().unwrap();
        picked.id = "acct_picked".into();
        picked.name = "Picked".into();
        picked.exchange_uid = Some("2002".into());
        store.insert_account(&picked).unwrap();
    })
    .await
    .unwrap();
    let settled = |mut statuses: Vec<Value>| {
        for status in &mut statuses {
            status["lastSyncAt"] = Value::Null;
        }
        statuses
    };
    let before = settled(w.statuses().await);
    let reconnect = |account: &str| {
        Some(json!({
            "accountId": account, "name": "Bybit", "environment": "BYBIT_LIVE",
            "fields": { "api_key": API_KEY, "secret_key": SECRET_KEY },
            "limits": {"maxLeverage":20,"maxRiskPerTradePct":5,"maxDailyLossPct":50,"maxOpenPositions":9,
                       "requireStopLoss":true,"maxQuoteAgeSec":10,"maxNotional":90000},
        }))
    };
    let (status, answer) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            reconnect("acct_picked"),
        )
        .await;
    assert_eq!(
        (status, answer),
        (
            400,
            json!({"error": "This API key belongs to a different Bybit account than Picked, so nothing was changed. Enter a key made on Picked, or connect the other account separately."})
        )
    );
    assert_eq!(settled(w.statuses().await), before);
    // Its own key reconnects it, session open or not, with the ceilings it brought.
    let own = own["id"].as_str().unwrap();
    let (status, answer) = w
        .send("POST", "/api/exchange/bybit/connect", reconnect(own))
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["id"], own);
    assert_eq!(answer["liveLimits"]["maxNotional"], 90000);
    w.rt.shutdown().await;
}

/// The generic arm route arms only the session whose ceilings the owner was shown.
#[tokio::test]
async fn bybit_arming_is_refused_for_a_session_the_owner_was_not_shown() {
    let w = World::new().await;
    let (status, account) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 200, "{account}");
    let path = format!(
        "/api/exchange/bybit/{}/arm",
        account["id"].as_str().unwrap()
    );
    let arm = |status: &Value| {
        Some(json!({ "confirmation": "TRADE REAL MONEY", "sessionId": status["sessionId"] }))
    };
    let shown = w.statuses().await[0].clone();
    assert!(shown["sessionId"].is_string(), "{shown}");
    let (status, _) = w.connect("BYBIT_LIVE", false).await;
    assert_eq!(status, 200);
    let (status, answer) = w.send("POST", &path, arm(&shown)).await;
    assert_eq!(status, 409, "{answer}");
    let (status, answer) = w
        .send(
            "POST",
            &path,
            Some(json!({ "confirmation": "TRADE REAL MONEY" })),
        )
        .await;
    assert_eq!(status, 400, "{answer}");
    let now = w.statuses().await[0].clone();
    assert_eq!(now["armed"], false);
    let (status, answer) = w.send("POST", &path, arm(&now)).await;
    assert_eq!((status, answer), (200, json!({ "ok": true })));
    assert_eq!(w.statuses().await[0]["armed"], true);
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

/// A sub-account's key records its main account on connect, and the owner can name the group.
#[tokio::test]
async fn sub_account_connect_records_its_main_account() {
    let w = World::with(|s| s.parent_uid = "900".into()).await;
    let (status, account) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    let (_, accounts) = w.send("GET", "/api/accounts", None).await;
    let row = accounts
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id.as_str())
        .unwrap();
    assert_eq!(row["masterUid"], "900", "{accounts}");
    assert!(row.get("groupLabel").is_none(), "{accounts}");

    let path = format!("/api/accounts/{id}/group");
    let (status, named) = w
        .send("PUT", &path, Some(json!({ "groupLabel": " Desk A " })))
        .await;
    assert_eq!(status, 200, "{named}");
    assert_eq!(named["groupLabel"], "Desk A");
    assert_eq!(named["masterUid"], "900");

    let (status, long) = w
        .send("PUT", &path, Some(json!({ "groupLabel": "x".repeat(41) })))
        .await;
    assert_eq!(
        (status, long["error"].as_str()),
        (400, Some("A group name is at most 40 characters."))
    );
    let (status, _) = w.send("PUT", &path, Some(json!({ "other": 1 }))).await;
    assert_eq!(status, 400);
    let (status, _) = w
        .send(
            "PUT",
            "/api/accounts/nope/group",
            Some(json!({ "groupLabel": "A" })),
        )
        .await;
    assert_eq!(status, 404);

    let (status, cleared) = w
        .send("PUT", &path, Some(json!({ "groupLabel": null })))
        .await;
    assert_eq!(status, 200, "{cleared}");
    assert!(cleared.get("groupLabel").is_none(), "{cleared}");

    let paper = w.paper_account().await;
    let (status, refused) = w
        .send(
            "PUT",
            &format!("/api/accounts/{paper}/group"),
            Some(json!({ "groupLabel": "Desk A" })),
        )
        .await;
    assert_eq!(
        (status, refused["error"].as_str()),
        (400, Some("Only exchange accounts have a group."))
    );
    w.rt.shutdown().await;
}

/// A key can be re-issued under another main account, so every connect rewrites the master uid
/// and leaves the owner's group name alone.
#[tokio::test]
async fn reconnect_rewrites_the_main_account_and_keeps_the_group_name() {
    let w = World::with(|s| s.parent_uid = "900".into()).await;
    let (status, account) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    let (status, named) = w
        .send(
            "PUT",
            &format!("/api/accounts/{id}/group"),
            Some(json!({ "groupLabel": "Desk A" })),
        )
        .await;
    assert_eq!(status, 200, "{named}");

    w.bybit.state().parent_uid = "901".into();
    let (status, again) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["id"], id.as_str(), "the same account");
    assert_eq!(again["masterUid"], "901", "{again}");
    assert_eq!(again["groupLabel"], "Desk A", "{again}");

    w.bybit.state().parent_uid = "0".into();
    let (status, main) = w.connect("BYBIT_DEMO", false).await;
    assert_eq!(status, 200, "{main}");
    assert_eq!(main["id"], id.as_str());
    assert!(main.get("masterUid").is_none(), "{main}");
    assert_eq!(main["groupLabel"], "Desk A", "{main}");

    let (_, accounts) = w.send("GET", "/api/accounts", None).await;
    let row = &accounts.as_array().unwrap()[0];
    assert!(row.get("masterUid").is_none(), "{accounts}");
    assert_eq!(row["groupLabel"], "Desk A", "{accounts}");
    w.rt.shutdown().await;
}

/// Bybit keeps no history that tells whose a closed position was, so an agent that learns from
/// past trades is shown the costs there and no record, rather than a record of nothing.
#[tokio::test]
async fn a_bybit_agent_that_learns_is_shown_only_the_costs() {
    let w = World::with_okx().await;
    let id = w.connect_demo().await;
    w.bybit_quote("BTCUSDT").await;
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    w.rt.call(|r| {
        let mut agent = r.require_agent("agent").unwrap();
        agent.learn_from_trades = true;
        rows::save_agent(r.connection(), &agent).unwrap();
    })
    .await
    .unwrap();
    w.answer(decision("BTCUSDT", "HOLD", None, None).to_string());
    let record = w.cycle().await;
    assert_eq!(record["pastTrades"]["closedTrades"], 0, "{record}");
    let prompt = w.model.prompts().pop().unwrap();
    assert!(prompt.contains("\"costs\":{"), "{prompt}");
    assert!(!prompt.contains("trackRecord"), "{prompt}");
    w.rt.shutdown().await;
}

/// Bybit stops listing a pair a Bybit paper account holds. Its quotes keep coming and the web is
/// told, so the position can be closed; nothing may open or add there, by hand or by an agent.
#[tokio::test]
async fn a_delisted_paper_pair_can_only_be_closed() {
    let w = World::build(
        |s| s.add_instrument("AVAXUSDT", "0.1", "0.1", "0.001", "50"),
        false,
    )
    .await;
    let id = w.bybit_paper().await;
    let avax = Some(json!({ "symbol": "AVAXUSDT" }));
    let (status, body) = w
        .send("POST", "/api/instruments?exchange=bybit", avax)
        .await;
    assert_eq!(status, 200, "{body}");
    w.bybit_quote("AVAXUSDT").await;
    let order = |client: &str| {
        Some(json!({
            "accountId": id, "clientOrderId": client, "symbol": "AVAXUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "1", "leverage": 3,
        }))
    };
    let (status, body) = w.send("POST", "/api/orders", order("in")).await;
    assert_eq!(status, 200, "{body}");

    w.bybit
        .state()
        .instruments
        .retain(|spec| spec["symbol"] != "AVAXUSDT");
    let mut events = w.rt.subscribe();
    let bybit = ExchangeId::new("bybit").unwrap();
    w.rt.list_exchange(&bybit, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(ServerEvent::Invalidate { topics }) = events.recv().await {
                if topics.contains(&Topic::Instruments) {
                    return;
                }
            }
        }
    })
    .await
    .expect("the web is told the pairs changed");
    assert!(!w.bybit_registers("AVAXUSDT").await);
    let quote = w.rt.exchange_quote_for_test("bybit", "AVAXUSDT").await;
    assert!(quote.unwrap().is_some(), "its quotes are still followed");
    let (_, pending) = w
        .send("GET", "/api/instruments/pending?exchange=bybit", None)
        .await;
    assert_eq!(pending[0]["symbol"], "AVAXUSDT", "{pending}");
    assert_eq!(pending[0]["notTradable"], "Bybit does not list AVAXUSDT");

    let (status, body) = w.send("POST", "/api/orders", order("more")).await;
    assert_eq!(status, 400, "{body}");
    w.add_agent(&id, &["AVAXUSDT"], "AUTO").await;
    w.answer(decision("AVAXUSDT", "LONG", Some(90.), None).to_string());
    let record = w.cycle().await;
    assert_eq!(record["outcome"], "RISK_REJECTED", "{record}");
    assert_eq!(w.paper_positions(&id).await[0]["quantity"], "1");

    let (status, closed) = w
        .send(
            "POST",
            &format!("/api/positions/{id}/AVAXUSDT/close"),
            Some(json!({ "fraction": 1, "clientOrderId": "out" })),
        )
        .await;
    assert_eq!(status, 200, "{closed}");
    assert!(w.paper_positions(&id).await.is_empty());
    w.rt.shutdown().await;
}

/// A Demo account with a long of 0.001 BTC at 75,000, synced only when the test says so.
async fn with_a_long() -> World {
    let w = World::new().await;
    let id = w.connect_demo().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    let (status, answer) = w.order(&id, "entry").await;
    assert_eq!(status, 200, "{answer}");
    w
}

/// Bybit's closed PnL is one row per closing order. The alert adds up the rows of the position
/// that is gone, and leaves out the ones of a part closed before.
#[tokio::test]
async fn bybit_close_alert_carries_its_closed_pnl() {
    let w = with_a_long().await;
    w.bybit.outside_trade("BTCUSDT", "Buy", "0.001");
    w.rt.sync_exchanges().await.unwrap();
    let_a_close_count().await;
    w.bybit.outside_trade("BTCUSDT", "Sell", "0.001");
    let body = close_alert(&w.rt, || {
        w.bybit.set_price("BTCUSDT", "76000");
        w.bybit.system_close("BTCUSDT", "BustTrade");
    })
    .await;
    // 0.001 BTC from 75,000 to 76,000, less 0.055% of what it closed at.
    assert!(
        body.starts_with(
            "Realized PnL (after fees): +0.9582 USDT · Result: Liquidated · Account: "
        ),
        "{body}"
    );
    assert!(body.contains(" · Size: 0.001 · "), "{body}");
    assert!(body.contains(" · Exit price: 76,000 · "), "{body}");
    w.rt.shutdown().await;
}

/// The position grew and was closed in two orders before the next sync, and Bybit has listed only
/// the first. That one alone is all the position was last seen to hold, but not all it closed.
#[tokio::test]
async fn bybit_close_alert_does_not_take_a_part_for_the_whole() {
    let w = with_a_long().await;
    w.rt.call(|r| r.set_close_lookups_for_test(vec![Duration::ZERO, Duration::from_millis(20)]))
        .await
        .unwrap();
    let body = close_alert(&w.rt, || {
        for side in ["Buy", "Sell", "Sell"] {
            w.bybit.outside_trade("BTCUSDT", side, "0.001");
        }
        w.bybit.state().closed_rows_late = 1;
    })
    .await;
    assert!(
        body.ends_with("Could not get the realized PnL from Bybit."),
        "{body}"
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn ip_refused_once_per_failing_run() {
    let w = World::new().await;
    w.connect_demo().await;
    let refuse = |w: &World| {
        w.bybit.state().refuse_signed = Some((
            10010,
            "Unmatched IP, please check your API key's bound IP addresses.".into(),
        ));
    };
    refuse(&w);
    for _ in 0..3 {
        let _ = w.rt.sync_exchanges().await;
    }
    let notes = ip_refusals(&w.rt).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].0, "Bybit refused the key's IP address");
    assert!(!notes[0].1.contains("IP: "), "{notes:?}");
    assert!(!notes[0].1.contains("also covers"), "{notes:?}");
    w.bybit.state().refuse_signed = None;
    w.rt.sync_exchanges().await.unwrap();
    refuse(&w);
    let _ = w.rt.sync_exchanges().await;
    assert_eq!(ip_refusals(&w.rt).await.len(), 2);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn other_refusals_are_not_ip() {
    let w = World::new().await;
    w.connect_demo().await;
    w.bybit.state().refuse_signed = Some((10003, "API key is invalid.".into()));
    for _ in 0..2 {
        let _ = w.rt.sync_exchanges().await;
    }
    assert!(ip_refusals(&w.rt).await.is_empty());
    w.rt.shutdown().await;
}

/// The key check passes but the contract read is refused for the IP: the reconnect still tells
/// the owner which refusal it was.
#[tokio::test]
async fn ip_refused_on_a_contract_read_during_reconnect() {
    let mut w = World::new().await;
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
    let (status, account) = w.connect("BYBIT_LIVE", true).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    w.add_agent(&id, &["BTCUSDT"], "SIGNAL").await;
    w.restart(true).await;
    {
        let mut state = w.bybit.state();
        state.refuse_signed = Some((
            10010,
            "Unmatched IP, please check your API key's bound IP addresses.".into(),
        ));
        state.refuse_signed_path = Some("/v5/market/instruments-info".into());
    }
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert_eq!(ip_refusals(&w.rt).await.len(), 1);
    w.rt.shutdown().await;
}

/// One replay plays OKX's and Bybit's bars of the same pair on one clock. Each is downloaded from
/// its own exchange at that exchange's page size, and a replay account made on Bybit fills at
/// Bybit's replayed price while one on OKX fills at OKX's.
#[tokio::test]
async fn a_replay_mixes_okx_and_bybit_bars() {
    let w = World::replaying().await;
    let to = wall_clock() / DAY * DAY - 2 * DAY;
    let pairs = json!([
        { "exchange": "okx", "symbol": "BTCUSDT" },
        { "exchange": "bybit", "symbol": "BTCUSDT" },
    ]);
    let body = json!({ "from": to - DAY, "to": to, "pairs": pairs });
    let (status, plan) = w
        .send("POST", "/api/replay/estimate", Some(body.clone()))
        .await;
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["exchanges"], json!(["okx", "bybit"]), "{plan}");
    // Five days with the warm-up, and the hour before: 7,260 minutes a pair, in pages of 100 on
    // OKX and of 1,000 on Bybit.
    assert_eq!(plan["requests"], 73 + 8, "{plan}");
    let (status, state) = w.send("POST", "/api/replay/load", Some(body)).await;
    assert_eq!(status, 200, "{state}");
    let mut state = state;
    for _ in 0..400 {
        if state["loaded"] == true || state.get("loadError").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        state = serde_json::to_value(w.rt.replay_state().await.unwrap()).unwrap();
    }
    assert_eq!(state["loaded"], true, "{state}");
    assert_eq!(state["pairs"], pairs, "{state}");

    let account = |name: &str, exchange: Option<&str>| {
        let mut body = json!({ "name": name, "source": "REPLAY" });
        if let Some(exchange) = exchange {
            body["exchange"] = json!(exchange);
        }
        body
    };
    let (status, on_bybit) = w
        .send("POST", "/api/accounts", Some(account("B", Some("bybit"))))
        .await;
    assert_eq!(status, 200, "{on_bybit}");
    assert_eq!(on_bybit["marketExchange"], "bybit");
    let (_, on_okx) = w
        .send("POST", "/api/accounts", Some(account("O", None)))
        .await;
    let mut entries = Vec::new();
    for id in [&on_bybit["id"], &on_okx["id"]] {
        let order = json!({
            "accountId": id, "clientOrderId": "in", "symbol": "BTCUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "0.01", "leverage": 3,
        });
        let (status, placed) = w.send("POST", "/api/orders", Some(order)).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!(placed["order"]["status"], "FILLED", "{placed}");
        let held = w.paper_positions(id.as_str().unwrap()).await;
        entries.push(
            held[0]["entryPrice"]
                .as_str()
                .unwrap()
                .parse::<f64>()
                .unwrap(),
        );
    }
    assert!((75_000.0..75_100.0).contains(&entries[0]), "{entries:?}");
    assert!((70_000.0..70_100.0).contains(&entries[1]), "{entries:?}");

    // Bybit's replayed quotes and candles are asked for by exchange, and never are OKX's.
    let (_, quotes) = w
        .send(
            "GET",
            "/api/market/quotes?source=REPLAY&exchange=bybit",
            None,
        )
        .await;
    let last: f64 = quotes[0]["last"].as_str().unwrap().parse().unwrap();
    assert!((75_000.0..75_100.0).contains(&last), "{quotes}");
    let path = "/api/market/candles?source=REPLAY&symbol=BTCUSDT&timeframe=1m&limit=3";
    let (status, candles) = w.send("GET", &format!("{path}&exchange=bybit"), None).await;
    assert_eq!(status, 200, "{candles}");
    assert!(
        candles[2]["close"].as_f64().unwrap() >= 75_000.0,
        "{candles}"
    );
    let (_, candles) = w.send("GET", path, None).await;
    assert!(
        candles[2]["close"].as_f64().unwrap() < 71_000.0,
        "{candles}"
    );

    // Stepping fills both markets from their own bars.
    w.rt.step_replay(2).await.unwrap();
    let (_, data) = w.send("GET", "/api/replay/data", None).await;
    assert_eq!(data["saved"][0]["pairs"], pairs, "{data}");

    // The replay keeps the pairs it was loaded with, whatever Bybit's list holds now.
    let order = |key: &str, side: &str, reduce: bool| {
        json!({
            "accountId": on_bybit["id"], "clientOrderId": key, "symbol": "BTCUSDT", "side": side,
            "type": "MARKET", "quantity": "0.01", "leverage": 3, "reduceOnly": reduce,
        })
    };
    let out = Some(order("out", "SELL", true));
    let (status, body) = w.send("POST", "/api/orders", out).await;
    assert_eq!(status, 200, "{body}");
    let path = "/api/instruments/BTCUSDT?exchange=bybit";
    let (status, body) = w.send("DELETE", path, None).await;
    assert_eq!(status, 200, "{body}");
    let again = Some(order("again", "BUY", false));
    let (status, placed) = w.send("POST", "/api/orders", again).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["status"], "FILLED", "{placed}");
    w.rt.shutdown().await;
}
