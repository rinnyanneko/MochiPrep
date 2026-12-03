//! Binance in the server: connecting through every check, trading, protection after the fill and
//! the saved key, with the real Binance plugin (`mochi_exchange_binance::serve`) run in this
//! process over pipes (the `test-seams` source). Binance itself is the fake: trading against
//! `FakeBinance`, public data against the small in-memory REST below. No real host is ever
//! reached.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_ai::{AiProvider, AiRequest, AiResponse, CompletionFuture, ProviderKind};
use mochi_binance::fake::{FakeBinance, FakeState, Fault, Recorded, API_KEY, SECRET_KEY};
use mochi_binance::public::{self, BoxFuture, Connection};
use mochi_binance::{HttpReply, HttpRequest, Transport};
use mochi_domain::{ExchangeId, VaultStatus};
use mochi_exchange_binance::mochi_binance;
use mochi_exchange_binance::{manifest, serve, BinancePluginOptions};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::BufReader;
use tower::ServiceExt;

const HOST: &str = "localhost:8787";
const REST: &str = "https://binance.test";
const WS: &str = "wss://binance.test";
const PASSWORD: &str = "mochi-master-password";
const FAST: KdfParams = KdfParams {
    n: 1024,
    r: 8,
    p: 1,
};
const TRANSFER: &str = "This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.";
const MULTI_ASSETS: &str = "Turn off Multi-Assets Mode on this Binance futures account first. MochiPrep trades Binance perpetuals only in Single-Asset Mode with isolated margin.";
const PORTFOLIO_MARGIN: &str = "This Binance account uses Portfolio Margin. MochiPrep trades Binance perpetuals only in a classic USDⓈ-M futures account.";
const DEMO_UNVERIFIED: &str =
    "Binance Demo cannot report this key's permissions. Demo funds are not real.";
const ALGO: &str = "/fapi/v1/algoOrder";
const ORDER: &str = "/fapi/v1/order";
const RESTRICTIONS: &str = "/sapi/v1/account/apiRestrictions";

fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Binance's public REST: the fake's own instrument and funding lists, and book, price and mark
/// answers at this test's prices, stamped now. The WebSocket never connects, so the feed polls
/// REST.
struct PublicBinance {
    binance: Arc<FakeBinance>,
    /// The price every public answer gives a pair; unset pairs are 100.
    prices: Mutex<HashMap<String, String>>,
}

impl PublicBinance {
    fn price(&self, symbol: &str) -> String {
        self.prices
            .lock()
            .unwrap()
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| "100".into())
    }
}

impl public::Transport for PublicBinance {
    fn get(&self, url: String) -> BoxFuture<'static, Result<public::HttpReply, String>> {
        let symbol = url
            .split_once("symbol=")
            .map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_string())
            .unwrap_or_default();
        let price = self.price(&symbol);
        let time = wall_clock();
        let body = if url.contains("/fapi/v1/exchangeInfo") {
            json!({ "symbols": self.binance.state().symbols.clone() })
        } else if url.contains("/fapi/v1/fundingInfo") {
            Value::Array(self.binance.state().funding.clone())
        } else if url.contains("/fapi/v1/ticker/bookTicker") {
            json!({ "symbol": symbol, "bidPrice": price, "bidQty": "1", "askPrice": price, "askQty": "1", "time": time })
        } else if url.contains("/fapi/v1/ticker/price") {
            json!({ "symbol": symbol, "price": price, "time": time })
        } else if url.contains("/fapi/v1/premiumIndex") {
            json!({
                "symbol": symbol, "markPrice": price, "indexPrice": price,
                "lastFundingRate": "0.0001", "nextFundingTime": 0, "time": time,
            })
        } else {
            json!([])
        };
        Box::pin(async move {
            Ok(public::HttpReply {
                status: 200,
                body: body.to_string().into_bytes(),
            })
        })
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        Box::pin(async { Err(io::Error::other("no sockets in tests")) })
    }
}

/// The fake's trading transport, with two faults a test can switch on: the answer to the next
/// entry order is lost once Binance has applied it, and the next algo is refused for a reason
/// that is not "would trigger now".
struct Trading {
    binance: Arc<FakeBinance>,
    inner: Arc<dyn Transport>,
    lose_next_order: AtomicBool,
    refuse_next_algo: AtomicBool,
}

impl Transport for Trading {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let path = request.url.split('?').next().unwrap_or_default();
        let post = request.method == "POST";
        let lose =
            post && path.ends_with(ORDER) && self.lose_next_order.swap(false, Ordering::SeqCst);
        if post && path.ends_with(ALGO) && self.refuse_next_algo.swap(false, Ordering::SeqCst) {
            // A precision refusal: final, and nothing is applied.
            self.binance.state().next_write_fault = Some(Fault::Code(-1111));
        }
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

fn plugin(trading: &Arc<Trading>, public: &Arc<PublicBinance>) -> PluginSource {
    let (trading, public) = (trading.clone(), public.clone());
    PluginSource::InProcess(Arc::new(move |input, output| {
        let options = BinancePluginOptions {
            rest_base: REST.into(),
            ws_url: WS.into(),
            // The fake answers by each endpoint's real host, so the client keeps its own.
            trade_base: None,
            trade_transport: Some(trading.clone() as Arc<dyn Transport>),
            feed_transport: Some(public.clone()),
        };
        Box::pin(serve(BufReader::new(input), output, options))
    }))
}

/// Agents are not run here; a provider is still needed to boot.
struct Model;

impl AiProvider for Model {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, _: &'a AiRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            Ok(AiResponse {
                text: String::new(),
                input_tokens: None,
                output_tokens: None,
            })
        })
    }
}

struct World {
    _dir: TempDir,
    path: PathBuf,
    binance: Arc<FakeBinance>,
    trading: Arc<Trading>,
    public: Arc<PublicBinance>,
    rt: RuntimeHandle,
    state: AppState,
}

/// A runtime on a database file, with the Binance plugin when `with_plugin`, market data from the
/// exchanges' plugins as online.
fn boot(path: &Path, plugin_source: PluginSource, with_plugin: bool) -> RuntimeHandle {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.kdf = FAST;
    options.plugin_feed = true;
    options.provider_factory = Some(Arc::new(|_, _| Ok(Arc::new(Model))));
    if with_plugin {
        options
            .plugin_sources
            .insert("binance".into(), (plugin_source, manifest()));
    }
    RuntimeHandle::start(options).unwrap()
}

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A world whose fake Binance is first changed by `patch`.
    async fn with(patch: impl FnOnce(&mut FakeState)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let binance = FakeBinance::new();
        patch(&mut binance.state());
        let trading = Arc::new(Trading {
            binance: binance.clone(),
            inner: binance.transport(),
            lose_next_order: AtomicBool::new(false),
            refuse_next_algo: AtomicBool::new(false),
        });
        let prices = [
            ("BTCUSDT", "75000"),
            ("ETHUSDT", "3000"),
            ("SOLUSDT", "150"),
        ]
        .into_iter()
        .map(|(symbol, price)| (symbol.to_string(), price.to_string()))
        .collect();
        let public = Arc::new(PublicBinance {
            binance: binance.clone(),
            prices: Mutex::new(prices),
        });
        let rt = boot(&path, plugin(&trading, &public), true);
        let state = AppState::new(Arc::new(config()), rt.clone());
        World {
            _dir: dir,
            path,
            binance,
            trading,
            public,
            rt,
            state,
        }
    }

    async fn restart(&mut self) {
        self.rt.shutdown().await;
        self.rt = boot(&self.path, plugin(&self.trading, &self.public), true);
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
            "/api/exchange/binance/connect",
            Some(json!({
                "name": "Binance", "environment": environment,
                "fields": { "api_key": API_KEY, "secret_key": SECRET_KEY },
                "remember": remember,
            })),
        )
        .await
    }

    /// Connects a demo account, which arms by default, and returns its id.
    async fn connect_demo(&self) -> String {
        let (status, account) = self.connect("BINANCE_DEMO", false).await;
        assert_eq!(status, 200, "{account}");
        account["id"].as_str().unwrap().to_string()
    }

    async fn statuses(&self) -> Vec<Value> {
        let (status, body) = self.send("GET", "/api/exchange/status", None).await;
        assert_eq!(status, 200);
        body.as_array().unwrap().clone()
    }

    async fn account_count(&self) -> usize {
        let (_, accounts) = self.send("GET", "/api/accounts", None).await;
        accounts.as_array().unwrap().len()
    }

    /// Waits for the Binance feed's first quote of `symbol`.
    async fn binance_quote(&self, symbol: &str) -> Value {
        for _ in 0..600 {
            if let Some(quote) = self
                .rt
                .exchange_quote_for_test("binance", symbol)
                .await
                .unwrap()
            {
                return serde_json::to_value(quote).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no Binance quote for {symbol}");
    }

    /// A market buy of 0.001 BTCUSDT at 3x with a stop at 74000.
    async fn order(&self, account: &str, client: &str) -> (u16, Value) {
        self.binance_quote("BTCUSDT").await;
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

    /// The requests the fake saw to `path` by `method`.
    fn requests(&self, method: &str, path: &str) -> Vec<Recorded> {
        self.binance
            .state()
            .requests
            .iter()
            .filter(|r| r.method == method && r.path == path)
            .cloned()
            .collect()
    }

    /// A parameter of a recorded request, from its query or form body.
    fn param(request: &Recorded, name: &str) -> Option<String> {
        url::form_urlencoded::parse(request.query.as_bytes())
            .chain(url::form_urlencoded::parse(request.body.as_bytes()))
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }

    /// `symbol`'s spec in the Binance registry.
    async fn spec(&self, symbol: &str) -> Option<mochi_domain::InstrumentSpecification> {
        let symbol = symbol.to_string();
        self.rt
            .call(move |r| {
                r.contract_registry(&ExchangeId::new("binance").unwrap())
                    .and_then(|registry| registry.get(&symbol).cloned())
            })
            .await
            .unwrap()
    }

    /// Syncs `account` until `done` holds, for up to `secs` seconds.
    async fn sync_until(&self, account: &str, secs: u64, done: impl Fn(&Self) -> bool) {
        let until = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            self.rt.sync_okx_for_test(account).await.unwrap();
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("not done after {secs} s of syncs");
    }
}

/// A refused connect: 400 with `text`, no account written, and nothing traded.
async fn assert_refused(w: &World, environment: &str, text: &str) {
    let (status, body) = w.connect(environment, false).await;
    assert_eq!((status, body), (400, json!({ "error": text })));
    assert_eq!(w.account_count().await, 0);
    assert!(w.requests("POST", ORDER).is_empty());
}

// ---- connecting -------------------------------------------------------------------------------

/// A demo key connects through the generic route, arms by default as demo, and trades: the order
/// is sized in base-coin units from the Binance registry, whose leverage and maintenance margin
/// came from this account's brackets, and its stop is placed as an algo after the fill.
#[tokio::test]
async fn binance_connect_demo() {
    let w = World::new().await;
    let (status, account) = w.connect("BINANCE_DEMO", false).await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(account["venue"], "BINANCE_DEMO");
    assert_eq!(account["name"], "Binance");
    assert_eq!(account["exchangeUid"], mochi_binance::fake::UID.to_string());
    assert!(account.get("warnings").is_none(), "{account}");
    let id = account["id"].as_str().unwrap().to_string();

    let statuses = w.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0]["venue"], "BINANCE_DEMO");
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["armed"], true);
    assert_eq!(statuses[0]["healthy"], true);
    assert!(statuses[0].get("canTransfer").is_none());
    assert!(statuses[0].get("permissionsUnverified").is_none());
    assert!(statuses[0].get("unprotectedFills").is_none());
    assert_eq!(statuses[0]["plugin"]["state"], "running");

    // The public list is partial; the signed bracket read completed it (ruling 7).
    let spec = w.spec("BTCUSDT").await.expect("BTCUSDT is registered");
    assert_eq!(spec.venue_contract_value, "1");
    assert_eq!(spec.venue_lot_size, "0.001");
    assert_eq!(spec.max_leverage, 125);
    assert_eq!(spec.maintenance_margin_rate, "0.004");
    let sol = w.spec("SOLUSDT").await.unwrap();
    assert_eq!((sol.max_leverage, sol.funding_interval_hours), (75, 4));

    let (status, filled) = w.order(&id, "a").await;
    assert_eq!(status, 200, "{filled}");
    assert_eq!(filled["order"]["status"], "FILLED", "{filled}");
    let entries = w.requests("POST", ORDER);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        World::param(&entries[0], "quantity").as_deref(),
        Some("0.001")
    );
    assert_eq!(
        World::param(&entries[0], "symbol").as_deref(),
        Some("BTCUSDT")
    );
    assert_eq!(w.binance.margin_type("BTCUSDT"), "ISOLATED");
    assert_eq!(w.binance.position("BTCUSDT").as_deref(), Some("0.001"));
    // The stop, a standalone reduce-only algo for the filled amount, sent in the same submit.
    let algos = w.requests("POST", ALGO);
    assert_eq!(algos.len(), 1);
    assert_eq!(
        World::param(&algos[0], "type").as_deref(),
        Some("STOP_MARKET")
    );
    assert_eq!(
        World::param(&algos[0], "triggerPrice").as_deref(),
        Some("74000")
    );
    assert_eq!(
        World::param(&algos[0], "reduceOnly").as_deref(),
        Some("true")
    );
    assert_eq!(
        World::param(&algos[0], "quantity").as_deref(),
        Some("0.001")
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn binance_withdraw_key_refused() {
    let w = World::with(|s| s.withdraw = true).await;
    assert_refused(
        &w,
        "BINANCE_LIVE",
        "This API key has withdrawal permission. Create a key without it.",
    )
    .await;
    w.rt.shutdown().await;
}

/// A key that can transfer connects, and says so in the answer and the account's status.
#[tokio::test]
async fn binance_transfer_key_warns() {
    let w = World::with(|s| s.internal_transfer = true).await;
    let (status, account) = w.connect("BINANCE_LIVE", false).await;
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
async fn binance_hedge_refused() {
    let w = World::with(|s| s.hedge_mode = true).await;
    assert_refused(
        &w,
        "BINANCE_DEMO",
        "Set Binance position mode to one-way (net) first. MochiPrep does not support hedge mode.",
    )
    .await;
    w.rt.shutdown().await;
}

#[tokio::test]
async fn binance_multi_assets_refused() {
    let w = World::with(|s| s.multi_assets = true).await;
    assert_refused(&w, "BINANCE_DEMO", MULTI_ASSETS).await;
    w.rt.shutdown().await;
}

#[tokio::test]
async fn binance_portfolio_margin_refused() {
    let w = World::with(|s| s.portfolio_margin = true).await;
    assert_refused(&w, "BINANCE_LIVE", PORTFOLIO_MARGIN).await;
    w.rt.shutdown().await;
}

/// Binance futures has no uid; an unreadable spot uid would merge accounts, so it refuses.
#[tokio::test]
async fn binance_uid_unreadable_refused() {
    let w = World::with(|s| s.uid = 0).await;
    assert_refused(
        &w,
        "BINANCE_DEMO",
        "Binance answered without a readable uid",
    )
    .await;
    w.rt.shutdown().await;
}

/// Owner decision A: Binance Demo may have no permission endpoint. Its key connects, with the
/// warning in the answer and on the account's status.
#[tokio::test]
async fn binance_demo_without_sapi_connects_with_warning() {
    let w = World::with(|s| s.sapi_missing = true).await;
    let (status, account) = w.connect("BINANCE_DEMO", false).await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(account["warnings"], json!([DEMO_UNVERIFIED]));
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["permissionsUnverified"], true);
    assert!(statuses[0].get("canTransfer").is_none());
    w.rt.shutdown().await;
}

/// A live key must have its permissions read: without `/sapi` it never connects.
#[tokio::test]
async fn binance_live_without_sapi_refused() {
    let w = World::with(|s| s.sapi_missing = true).await;
    // The plugin's own client refuses the missing read on live before the core sees a config;
    // were a plugin to report the permissions unverified there, the core refuses it with its
    // own text (`key_refusal_tests::unverified_permissions_refuse_live_and_warn_on_demo`).
    assert_refused(&w, "BINANCE_LIVE", "Binance returned HTTP 404").await;
    // The read was tried on the live spot host.
    assert!(w
        .requests("GET", RESTRICTIONS)
        .iter()
        .any(|r| r.host == "api.binance.com"));
    w.rt.shutdown().await;
}

/// Ruling 7, two accounts: the registry keeps the lower leverage and the higher maintenance
/// margin either account reported, whichever connects last.
#[tokio::test]
async fn binance_brackets_keep_the_stricter_account() {
    let w = World::new().await;
    w.connect_demo().await;
    let tighter = json!([{
        "bracket": 1, "initialLeverage": 50, "notionalCap": 50_000, "notionalFloor": 0,
        "maintMarginRatio": 0.01, "cum": 0.0,
    }]);
    w.binance
        .state()
        .brackets
        .insert("BTCUSDT".into(), vec![tighter[0].clone()]);
    let (status, live) = w.connect("BINANCE_LIVE", false).await;
    assert_eq!(status, 200, "{live}");
    let spec = w.spec("BTCUSDT").await.unwrap();
    assert_eq!(
        (spec.max_leverage, spec.maintenance_margin_rate.as_str()),
        (50, "0.01")
    );
    // The demo account connecting again with its looser brackets loosens nothing.
    w.binance.state().brackets.insert(
        "BTCUSDT".into(),
        vec![json!({
            "bracket": 1, "initialLeverage": 125, "notionalCap": 50_000, "notionalFloor": 0,
            "maintMarginRatio": 0.004, "cum": 0.0,
        })],
    );
    w.connect_demo().await;
    let spec = w.spec("BTCUSDT").await.unwrap();
    assert_eq!(
        (spec.max_leverage, spec.maintenance_margin_rate.as_str()),
        (50, "0.01")
    );
    w.rt.shutdown().await;
}

// ---- trading ----------------------------------------------------------------------------------

/// The answer to an order is lost after Binance applied it: the engine looks it up by its
/// client id and never sends it again.
#[tokio::test]
async fn binance_unknown_order_resolved_by_lookup() {
    let w = World::new().await;
    let id = w.connect_demo().await;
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
    let entries = w.requests("POST", ORDER);
    assert_eq!(entries.len(), 1);
    let client = World::param(&entries[0], "newClientOrderId").unwrap();
    assert!(w
        .requests("GET", ORDER)
        .iter()
        .any(|r| World::param(r, "origClientOrderId").as_deref() == Some(client.as_str())));
    assert_eq!(w.binance.order_status(&client).as_deref(), Some("FILLED"));
    w.rt.shutdown().await;
}

/// Ruling 1: a fill's stop refused as already triggered (`-2021`) is not resent blindly; a
/// quote seen after the refusal still past the stop closes the position reduce-only.
#[tokio::test]
async fn binance_stop_would_fire_closes() {
    let w = World::new().await;
    let id = w.connect_demo().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    w.binance.state().next_algo_would_fire = true;
    let (status, filled) = w.order(&id, "entry").await;
    assert_eq!(status, 200, "{filled}");
    assert_eq!(filled["order"]["status"], "FILLED", "{filled}");
    assert_eq!(w.requests("POST", ALGO).len(), 1);
    assert_eq!(w.binance.position("BTCUSDT").as_deref(), Some("0.001"));

    // The price is past the stop now, on Binance and in its public data.
    w.binance.set_price("BTCUSDT", "73900");
    w.public
        .prices
        .lock()
        .unwrap()
        .insert("BTCUSDT".into(), "73900".into());
    w.sync_until(&id, 20, |w| w.binance.position("BTCUSDT").is_none())
        .await;
    let entries = w.requests("POST", ORDER);
    assert_eq!(entries.len(), 2, "the entry, then one close");
    let close = &entries[1];
    assert_eq!(World::param(close, "side").as_deref(), Some("SELL"));
    assert_eq!(World::param(close, "type").as_deref(), Some("MARKET"));
    assert_eq!(World::param(close, "reduceOnly").as_deref(), Some("true"));
    assert_eq!(World::param(close, "quantity").as_deref(), Some("0.001"));
    // The refused stop was the only algo: nothing was resent.
    assert_eq!(w.requests("POST", ALGO).len(), 1);
    w.rt.shutdown().await;
}

/// A pair Binance holds in cross margin with a position cannot be set to isolated (`-4048`), so
/// the entry is refused before it is sent.
#[tokio::test]
async fn binance_cross_position_blocks_entry() {
    let w = World::new().await;
    let id = w.connect_demo().await;
    // Opened on Binance's own site after the last sync, so only Binance can refuse the entry.
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    w.binance.cross_position("BTCUSDT", "BUY", "0.002");
    let before = w.requests("POST", ORDER).len();
    let (status, answer) = w.order(&id, "blocked").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["order"]["status"], "REJECTED", "{answer}");
    assert_eq!(
        answer["order"]["rejectReason"],
        "Binance -4048: Margin type cannot be changed if there exists position."
    );
    assert_eq!(w.requests("POST", ORDER).len(), before, "no entry was sent");
    assert_eq!(w.binance.margin_type("BTCUSDT"), "CROSSED");
    assert_eq!(w.binance.position("BTCUSDT").as_deref(), Some("0.002"));
    w.rt.shutdown().await;
}

/// A fill whose stop Binance refused for good is shown on the account's status, so the owner
/// sees the position has no exchange-held stop.
#[tokio::test]
async fn binance_unprotected_fill_shows_on_status() {
    let w = World::new().await;
    let id = w.connect_demo().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    w.trading.refuse_next_algo.store(true, Ordering::SeqCst);
    let (status, filled) = w.order(&id, "bare").await;
    assert_eq!(status, 200, "{filled}");
    assert_eq!(filled["order"]["status"], "FILLED", "{filled}");
    w.rt.sync_okx_for_test(&id).await.unwrap();
    let statuses = w.statuses().await;
    let unprotected = statuses[0]["unprotectedFills"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", statuses[0]));
    assert_eq!(unprotected.len(), 1, "{unprotected:?}");
    assert_eq!(unprotected[0]["symbol"], "BTCUSDT");
    assert_eq!(unprotected[0]["side"], "LONG");
    assert_eq!(
        unprotected[0]["reason"],
        "Binance refused the stop loss for a fill: Binance -1111: injected"
    );
    assert!(unprotected[0]["since"].as_i64().unwrap() > 0);
    w.rt.shutdown().await;
}

// ---- the saved key ----------------------------------------------------------------------------

/// A saved Binance key is sealed in the generic rows and reconnects on unlock through every
/// connect check, never armed.
#[tokio::test]
async fn binance_saved_key_reconnects_disarmed() {
    let mut w = World::new().await;
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
    let (status, account) = w.connect("BINANCE_LIVE", true).await;
    assert_eq!(status, 200, "{account}");
    let id = account["id"].as_str().unwrap().to_string();
    let saved = w.rt.open_saved_key_for_test(&id).await.unwrap();
    assert_eq!(
        saved,
        format!(
            r#"{{"apiKey":"{API_KEY}","secretKey":"{SECRET_KEY}","environment":"BINANCE_LIVE"}}"#
        )
    );
    let (status, _) = w
        .send(
            "POST",
            &format!("/api/exchange/binance/{id}/arm"),
            Some(json!({ "confirmation": "TRADE REAL MONEY" })),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(w.statuses().await[0]["armed"], true);

    w.restart().await;
    let checks = w.requests("GET", RESTRICTIONS).len();
    let modes = w.requests("GET", "/fapi/v1/multiAssetsMargin").len();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.status, VaultStatus::Unlocked);
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    // Every connect check ran again.
    assert_eq!(w.requests("GET", RESTRICTIONS).len(), checks + 1);
    assert_eq!(
        w.requests("GET", "/fapi/v1/multiAssetsMargin").len(),
        modes + 1
    );
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["accountId"], id);
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["saved"], true);
    assert_eq!(statuses[0]["armed"], false);
    w.rt.shutdown().await;
}

// ---- other exchanges --------------------------------------------------------------------------

/// OKX's and Bybit's routes are as they were: OKX's body and texts, Bybit's environments, and
/// neither accepts a Binance environment. (Their own suites, `okx_runtime.rs`, `okx_trading.rs`
/// and `bybit.rs`, cover the rest, unchanged.)
#[tokio::test]
async fn okx_and_bybit_routes_unchanged() {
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
            Some(json!({
                "apiKey": "k", "secretKey": "s", "passphrase": "p", "name": "OKX",
                "environment": "BINANCE_DEMO",
            })),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().starts_with("environment: "),
        "{body}"
    );
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/bybit/connect",
            Some(json!({
                "name": "Bybit", "environment": "BYBIT_DEMO",
                "fields": { "api_key": "k", "secret_key": "s" },
            })),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "Needs the Bybit plugin. Install it in Settings > Exchanges." })
        )
    );
    // A Binance account cannot be armed or disconnected on the other exchanges' routes.
    let (status, live) = w.connect("BINANCE_LIVE", false).await;
    assert_eq!(status, 200, "{live}");
    let id = live["id"].as_str().unwrap();
    for exchange in ["okx", "bybit"] {
        for (action, body) in [
            ("arm", Some(json!({ "confirmation": "TRADE REAL MONEY" }))),
            ("disconnect", None),
        ] {
            let (status, answer) = w
                .send(
                    "POST",
                    &format!("/api/exchange/{exchange}/{id}/{action}"),
                    body,
                )
                .await;
            assert_eq!(
                (status, answer),
                (404, json!({ "error": "Unknown account" })),
                "{exchange} {action}"
            );
        }
    }
    assert_eq!(w.statuses().await[0]["connected"], true);
    assert_eq!(w.statuses().await[0]["armed"], false);
    assert!(w.requests("POST", ORDER).is_empty());
    w.rt.shutdown().await;
}
