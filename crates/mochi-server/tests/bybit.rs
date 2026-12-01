//! Bybit in the server: connecting through every check, trading, protection and the saved key,
//! with the real Bybit plugin (`mochi_exchange_bybit::serve`) run in this process over pipes (the
//! `test-seams` source). Bybit itself is the fake: trading against `FakeBybit`, public data
//! against the small in-memory REST below. No real host is ever reached.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_bybit::fake::{FakeBybit, API_KEY, SECRET_KEY};
use mochi_bybit::public::{self, BoxFuture, Connection};
use mochi_bybit::{HttpReply, HttpRequest, Transport};
use mochi_domain::{ServerEvent, ToastLevel, VaultStatus};
use mochi_exchange_bybit::mochi_bybit;
use mochi_exchange_bybit::{manifest, serve, BybitPluginOptions};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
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
}

fn price_of(symbol: &str) -> &'static str {
    match symbol {
        "BTCUSDT" => "75000",
        "ETHUSDT" => "3000",
        "SOLUSDT" => "150",
        _ => "100",
    }
}

impl public::Transport for PublicBybit {
    fn get(&self, url: String) -> BoxFuture<'static, Result<public::HttpReply, String>> {
        let result = if url.contains("/v5/market/instruments-info") {
            let list = self.bybit.state().instruments.clone();
            json!({ "category": "linear", "list": list, "nextPageCursor": "" })
        } else if let Some((_, symbol)) = url.split_once("symbol=") {
            let symbol = symbol.split('&').next().unwrap_or_default().to_string();
            let price = price_of(&symbol);
            json!({ "category": "linear", "list": [{
                "symbol": symbol, "bid1Price": price, "ask1Price": price, "lastPrice": price,
                "markPrice": price, "fundingRate": "0.0001", "nextFundingTime": "0",
            }] })
        } else {
            json!({ "list": [] })
        };
        let body = json!({ "retCode": 0, "retMsg": "OK", "result": result, "time": wall_clock() })
            .to_string();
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

fn plugin(bybit: &Arc<FakeBybit>, trading: &Arc<Trading>) -> PluginSource {
    let (bybit, trading) = (bybit.clone(), trading.clone());
    PluginSource::InProcess(Arc::new(move |input, output| {
        let options = BybitPluginOptions {
            rest_base: REST.into(),
            ws_url: WS.into(),
            trade_base: Some(REST.into()),
            trade_transport: Some(trading.clone() as Arc<dyn Transport>),
            feed_transport: Some(Arc::new(PublicBybit {
                bybit: bybit.clone(),
            })),
        };
        Box::pin(serve(BufReader::new(input), output, options))
    }))
}

struct World {
    _dir: TempDir,
    path: PathBuf,
    bybit: Arc<FakeBybit>,
    trading: Arc<Trading>,
    rt: RuntimeHandle,
    state: AppState,
}

/// A runtime on a database file, with the Bybit plugin when `with_plugin`, and no OKX plugin.
fn boot(
    path: &Path,
    bybit: &Arc<FakeBybit>,
    trading: &Arc<Trading>,
    with_plugin: bool,
) -> RuntimeHandle {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.kdf = FAST;
    // Market data from the exchanges' plugins, as online.
    options.plugin_feed = true;
    if with_plugin {
        options
            .plugin_sources
            .insert("bybit".into(), (plugin(bybit, trading), manifest()));
    }
    RuntimeHandle::start(options).unwrap()
}

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A world whose fake Bybit is first changed by `patch`.
    async fn with(patch: impl FnOnce(&mut mochi_bybit::fake::FakeState)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let bybit = FakeBybit::new();
        patch(&mut bybit.state());
        let trading = Arc::new(Trading {
            inner: bybit.transport(),
            lose_next_order: AtomicBool::new(false),
        });
        let rt = boot(&path, &bybit, &trading, true);
        let state = AppState::new(Arc::new(config()), rt.clone());
        World {
            _dir: dir,
            path,
            bybit,
            trading,
            rt,
            state,
        }
    }

    async fn restart(&mut self, with_plugin: bool) {
        self.rt.shutdown().await;
        self.rt = boot(&self.path, &self.bybit, &self.trading, with_plugin);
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

    /// Waits for the Bybit feed's first quote of `symbol`.
    async fn bybit_quote(&self, symbol: &str) -> Value {
        for _ in 0..200 {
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
