//! OKX in the runtime, ported from `apps/server/test/okx-live.test.ts`: connecting through every
//! check, arming, the sync loop, agents on exchange accounts, restart, and the OKX half of the
//! master password. Everything runs against the in-process fake OKX on a real database file, so
//! the file itself can be searched for credentials.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_ai::{AiProvider, AiRequest, AiResponse, CompletionFuture, ProviderKind};
use mochi_core::paper::{CreateAccountArgs, PaperStore};
use mochi_domain::{
    default_account_config, default_live_limits, default_risk_settings, AccountVenue, Candle,
    DataSource, Environment, ExchangeId, FeedState, FeedStatus, OrderRequest, PaperAccount, Quote,
    ServerEvent, Timeframe, ToastLevel, Topic, VaultStatus,
};
use mochi_exchange_okx::mochi_okx;
use mochi_okx::fake::{FakeOkx, API_KEY, PASSPHRASE, SECRET_KEY};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::agents::CycleTrigger;
use mochi_server::runtime::{live_feed::FeedResult, ClosePosition, LiveFeed, ARM_PHRASE};
use mochi_server::validate::{self, AgentInput, OkxConnectInput, Schema};
use mochi_server::{app, ApiError, AppState, RuntimeHandle, RuntimeOptions};
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast;
use tower::ServiceExt;

#[path = "support/exchange_harness.rs"]
mod exchange_harness;
#[path = "support/okx_plugin.rs"]
mod okx_plugin;

const HOST: &str = "localhost:8787";
const CREDS: [&str; 3] = [API_KEY, SECRET_KEY, PASSPHRASE];
const PASSWORD: &str = "mochi-master-password";
const FAST: KdfParams = KdfParams {
    n: 1024,
    r: 8,
    p: 1,
};

fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Node's `FakeFeed`: bid 74999, ask 75001, last 75000, stamped now, and 60 closed 15m bars.
struct Feed;

impl LiveFeed for Feed {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        Some(Quote {
            source: DataSource::Live,
            symbol: symbol.into(),
            bid: "74999".into(),
            ask: "75001".into(),
            last: "75000".into(),
            mark: "75000".into(),
            mark_estimated: false,
            funding_rate: None,
            next_funding_time: None,
            ts: wall_clock(),
        })
    }
    fn status(&self) -> FeedStatus {
        FeedStatus {
            source: DataSource::Live,
            provider: "fixture".into(),
            state: FeedState::Connected,
            last_message_at: None,
            detail: None,
        }
    }
    fn candles<'a>(&'a self, _: &'a str, _: Timeframe, _: usize) -> FeedResult<'a, Vec<Candle>> {
        let size = 900_000;
        let last = (wall_clock() / size) * size - size;
        let bars = (0..60)
            .map(|i| Candle {
                time: last - (59 - i) * size,
                open: 75_000.0,
                high: 75_050.0,
                low: 74_950.0,
                close: 75_000.0,
                volume: 1.0,
                closed: true,
            })
            .collect();
        Box::pin(async move { Ok(bars) })
    }
}

/// Node's `longDecision`, recording what the model is shown. The answer can be swapped.
struct Model {
    seen: Arc<Mutex<Vec<String>>>,
    answer: Arc<Mutex<String>>,
}

impl AiProvider for Model {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a> {
        let shown = format!(
            "{}\n{}\n{}\n{}",
            request.model,
            request.system,
            request.user,
            serde_json::to_string(&request.context).unwrap()
        );
        self.seen.lock().unwrap().push(shown);
        let text = self.answer.lock().unwrap().clone();
        Box::pin(async move {
            Ok(AiResponse {
                text,
                input_tokens: Some(1.0),
                output_tokens: Some(1.0),
            })
        })
    }
}

fn decision(action: &str, stop_loss: f64, take_profit: Option<f64>) -> String {
    json!({
        "symbol": "BTCUSDT", "action": action, "orderType": "MARKET", "entryPrice": null,
        "stopLoss": stop_loss, "takeProfit": take_profit, "reason": "test", "confidence": 0.7,
        "expiresAt": null,
    })
    .to_string()
}

fn long() -> String {
    // PRICE * 0.99 and PRICE * 1.02.
    decision("LONG", 74_250.0, Some(76_500.0))
}

struct World {
    _dir: TempDir,
    path: PathBuf,
    okx: Arc<FakeOkx>,
    seen: Arc<Mutex<Vec<String>>>,
    answer: Arc<Mutex<String>>,
    rt: RuntimeHandle,
    state: AppState,
}

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = PathBuf::from(".");
    config
}

fn boot(
    path: &Path,
    okx: &Arc<FakeOkx>,
    seen: &Arc<Mutex<Vec<String>>>,
    answer: &Arc<Mutex<String>>,
) -> RuntimeHandle {
    let okx = okx.clone();
    let plugin = okx_plugin::source(move || okx_plugin::trading_options(&okx));
    boot_with(path, seen, answer, Some(plugin))
}

/// [`boot`] with the OKX plugin running from `plugin`, or with no OKX plugin at all.
fn boot_with(
    path: &Path,
    seen: &Arc<Mutex<Vec<String>>>,
    answer: &Arc<Mutex<String>>,
    plugin: Option<PluginSource>,
) -> RuntimeHandle {
    boot_with_options(path, seen, answer, plugin, |_| {})
}

/// [`boot_with`], with `tweak` applied to the options last.
fn boot_with_options(
    path: &Path,
    seen: &Arc<Mutex<Vec<String>>>,
    answer: &Arc<Mutex<String>>,
    plugin: Option<PluginSource>,
    tweak: impl FnOnce(&mut RuntimeOptions),
) -> RuntimeHandle {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.live = Arc::new(Feed);
    options.kdf = FAST;
    // Beside the database, so the owner can remove the plugin.
    options.plugins_dir = Some(path.with_file_name("plugins"));
    let (seen, answer) = (seen.clone(), answer.clone());
    options.provider_factory = Some(Arc::new(move |_, _| {
        Ok(Arc::new(Model {
            seen: seen.clone(),
            answer: answer.clone(),
        }))
    }));
    if let Some(plugin) = plugin {
        okx_plugin::install(&mut options, plugin);
    }
    tweak(&mut options);
    RuntimeHandle::start(options).unwrap()
}

impl World {
    async fn new() -> Self {
        Self::with_plugin(|okx| {
            let okx = okx.clone();
            Some(okx_plugin::source(move || {
                okx_plugin::trading_options(&okx)
            }))
        })
        .await
    }

    /// A world whose OKX plugin comes from `plugin`, given the fake OKX; `None` has none.
    async fn with_plugin(plugin: impl FnOnce(&Arc<FakeOkx>) -> Option<PluginSource>) -> Self {
        Self::with_boot(|path, seen, answer, okx| boot_with(path, seen, answer, plugin(okx))).await
    }

    /// A world whose runtime `boot` starts, given the database path, the model's record and
    /// answer, and the fake OKX.
    async fn with_boot(
        boot: impl FnOnce(
            &Path,
            &Arc<Mutex<Vec<String>>>,
            &Arc<Mutex<String>>,
            &Arc<FakeOkx>,
        ) -> RuntimeHandle,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let okx = FakeOkx::new();
        let seen = Arc::default();
        let answer = Arc::new(Mutex::new(long()));
        let rt = boot(&path, &seen, &answer, &okx);
        rt.call(|r| {
            r.connection()
                .execute_batch(
                    "INSERT INTO providers (id,name,kind,base_url,default_model,input_price,
                       output_price,extra_headers,created_at)
                     VALUES ('remote','r','OPENAI',NULL,'m',NULL,NULL,'{}',1)",
                )
                .unwrap();
            r.set_key("remote", "ai-key").unwrap();
        })
        .await
        .unwrap();
        let state = AppState::new(Arc::new(config()), rt.clone());
        World {
            _dir: dir,
            path,
            okx,
            seen,
            answer,
            rt,
            state,
        }
    }

    /// Node's `runtime.stop(); db.close(); boot()`.
    async fn restart(&mut self) {
        self.rt.shutdown().await;
        self.rt = boot(&self.path, &self.okx, &self.seen, &self.answer);
        self.state = AppState::new(Arc::new(config()), self.rt.clone());
    }

    fn file_holds(&self, value: &str) -> bool {
        let wal = PathBuf::from(format!("{}-wal", self.path.display()));
        [self.path.clone(), wal].iter().any(|file| {
            std::fs::read(file).is_ok_and(|bytes| {
                bytes
                    .windows(value.len())
                    .any(|window| window == value.as_bytes())
            })
        })
    }

    async fn connect_with(
        &self,
        environment: &str,
        remember: bool,
    ) -> Result<PaperAccount, ApiError> {
        self.rt
            .connect_okx(connect_input(environment, remember), None)
            .await
    }

    async fn connect(&self, environment: &str) -> PaperAccount {
        self.connect_with(environment, false).await.unwrap()
    }

    async fn statuses(&self) -> Vec<Value> {
        self.rt
            .call(|r| serde_json::to_value(r.exchange_statuses().unwrap()).unwrap())
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }

    async fn account_count(&self) -> usize {
        self.rt
            .call(|r| r.engine().store().list_accounts().unwrap().len())
            .await
            .unwrap()
    }

    /// Arms the session the account has now.
    async fn arm(&self, id: &str, phrase: &str) -> Result<(), ApiError> {
        let (id, phrase) = (id.to_string(), phrase.to_string());
        self.rt
            .call(move |r| {
                let session = exchange_harness::session_of(r, &id);
                r.arm(&id, &phrase, session.as_deref())
            })
            .await
            .unwrap()
    }

    async fn place(&self, account_id: &str) -> Value {
        let request: OrderRequest = serde_json::from_value(json!({
            "accountId": account_id, "clientOrderId": uuid::Uuid::new_v4().to_string(),
            "symbol": "BTCUSDT", "side": "BUY", "type": "MARKET", "quantity": "0.001",
            "leverage": 3, "stopLoss": "74000",
        }))
        .unwrap();
        let engine = self.rt.execution(account_id).await.unwrap();
        serde_json::to_value(engine.place_order(request).await.unwrap()).unwrap()
    }

    async fn agent_on(&self, account_id: &str, mode: &str) -> String {
        let input: AgentInput = validate::parse_body(
            Schema::AgentInput,
            &json!({
                "name": "auto", "providerId": "remote", "model": "m", "symbols": ["BTCUSDT"],
                "timeframe": "15m", "strategy": "", "accountId": account_id,
                "risk": default_risk_settings(), "intervalSec": 60, "executionMode": mode,
            }),
        )
        .unwrap();
        self.rt
            .call(move |r| r.create_agent(input).unwrap().id)
            .await
            .unwrap()
    }

    async fn agent(&self, id: &str) -> mochi_store::rows::Agent {
        let id = id.to_string();
        self.rt
            .call(move |r| r.require_agent(&id).unwrap())
            .await
            .unwrap()
    }

    async fn can_run(&self, id: &str) -> Result<(), ApiError> {
        let id = id.to_string();
        self.rt
            .call(move |r| {
                let agent = r.require_agent(&id)?;
                r.assert_can_run(&agent)
            })
            .await
            .unwrap()
    }

    async fn cycle(&self, id: &str, trigger: CycleTrigger) -> Value {
        self.rt.run_cycle(id, trigger).await.unwrap().unwrap()
    }

    async fn can_execute(&self, record: &Value) -> Result<(), ApiError> {
        let record = record.clone();
        self.rt
            .call(move |r| r.assert_can_execute_signal(&record))
            .await
            .unwrap()
    }

    async fn pending_signals(&self) -> usize {
        self.rt
            .call(|r| {
                mochi_store::rows::list_pending_signals(r.connection())
                    .unwrap()
                    .len()
            })
            .await
            .unwrap()
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        exchange_harness::send(&self.state, method, path, body).await
    }

    /// The owner's grace period for failed syncs, in seconds.
    async fn set_grace(&self, seconds: u32) {
        self.rt
            .call(move |r| r.set_sync_grace(seconds))
            .await
            .unwrap()
            .unwrap();
    }

    fn placed(&self) -> usize {
        self.okx.state().placed.len()
    }
}

/// The fake's key, for an account on `environment`.
fn connect_input(environment: &str, remember: bool) -> OkxConnectInput {
    validate::parse_body(
        Schema::OkxConnect,
        &json!({
            "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
            "name": "OKX", "environment": environment, "remember": remember,
        }),
    )
    .unwrap()
}

/// One request through the app, as `World::send` sends it, from a task of its own.
async fn send_to(state: AppState, method: &str, path: &str) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token))
        .body(Body::empty())
        .unwrap();
    let response = app(state).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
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

fn contains(error: &ApiError, text: &str) -> bool {
    error.message().contains(text)
}

// ---- connecting -------------------------------------------------------------------------------

/// A change to the fake's knobs.
type Patch = fn(&mut mochi_okx::fake::FakeState);

#[tokio::test]
async fn refuses_each_unsafe_key_and_creates_no_account() {
    let cases: [(&str, Patch, &str); 4] = [
        (
            "a key that can withdraw",
            |s| s.perm = "read_only,withdraw,trade".into(),
            "This API key has withdrawal permission. Create a key without it.",
        ),
        (
            "a read-only key",
            |s| s.perm = "read_only".into(),
            "This API key has no trade permission.",
        ),
        (
            "hedge mode",
            |s| s.pos_mode = "long_short_mode".into(),
            "Set OKX position mode to one-way (net) first. MochiPrep does not support hedge mode.",
        ),
        (
            "a spot-mode account",
            |s| s.acct_lv = "1".into(),
            "This OKX account is in Spot mode, which cannot trade perpetuals. Switch it to Futures mode.",
        ),
    ];
    for (label, patch, message) in cases {
        let w = World::new().await;
        patch(&mut w.okx.state());
        let error = w.connect_with("OKX_LIVE", false).await.unwrap_err();
        assert_eq!(error.status().as_u16(), 400, "{label}");
        assert_eq!(error.message(), message, "{label}");
        assert_eq!(w.account_count().await, 0, "{label}");
        w.rt.shutdown().await;
    }
}

#[tokio::test]
async fn refuses_to_size_orders_if_okx_contract_specs_changed() {
    let w = World::new().await;
    w.okx.state().ct_val_override = Some("0.001".into());
    let error = w.connect_with("OKX_LIVE", false).await.unwrap_err();
    assert_eq!(
        error.message(),
        "OKX contract specs for BTCUSDT changed. Refusing to size orders from stale values."
    );
    assert_eq!(w.account_count().await, 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn refuses_to_connect_if_a_saved_pair_changed_on_okx() {
    let w = World::new().await;
    let pepe = mochi_okx::instrument_parse::parse_okx_instrument(&json!({
        "instId": "PEPE-USDT-SWAP", "settleCcy": "USDT", "ctType": "linear", "state": "live",
        "ruleType": "normal", "instCategory": "1", "ctValCcy": "PEPE", "ctVal": "10000000",
        "lotSz": "0.1", "minSz": "0.1", "tickSz": "0.0000000001", "lever": "50",
    }))
    .unwrap()
    .unwrap();
    w.rt.call(move |r| r.add_instrument(pepe).unwrap())
        .await
        .unwrap();
    w.okx.state().pepe_ct_val_override = Some("20000000".into());
    let error = w.connect_with("OKX_LIVE", false).await.unwrap_err();
    assert!(contains(&error, "contract specs for PEPEUSDT"), "{error:?}");
    w.rt.shutdown().await;
}

/// The account is disarmed after the owner was asked and before they agreed: nothing is sent, and
/// the suggestion is still there to accept once it is armed again.
#[tokio::test]
async fn a_suggestion_agreed_to_after_a_disarm_is_kept() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    w.can_execute(&record).await.unwrap();
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    let id = record["id"].as_str().unwrap();
    let refused = w.rt.execute_signal(id).await;
    assert_eq!(w.placed(), 0);
    assert_eq!(
        refused.unwrap_err().message(),
        "OKX is not armed. Arm it in Settings first."
    );
    assert_eq!(w.pending_signals().await, 1);
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let done = w.rt.execute_signal(id).await.unwrap();
    assert_eq!(done["outcome"], "EXECUTED", "{done}");
    w.rt.shutdown().await;
}

/// Node's `removeInstrument` reads `positionsOf`, so a pair held on OKX cannot be removed.
#[tokio::test]
async fn a_pair_held_on_okx_cannot_be_removed() {
    let w = World::new().await;
    let pepe = mochi_okx::instrument_parse::parse_okx_instrument(&json!({
        "instId": "PEPE-USDT-SWAP", "settleCcy": "USDT", "ctType": "linear", "state": "live",
        "ruleType": "normal", "instCategory": "1", "ctValCcy": "PEPE", "ctVal": "10000000",
        "lotSz": "0.1", "minSz": "0.1", "tickSz": "0.0000000001", "lever": "50",
    }))
    .unwrap()
    .unwrap();
    w.rt.call(move |r| r.add_instrument(pepe).unwrap())
        .await
        .unwrap();
    w.connect("OKX_LIVE").await;
    w.okx.state().position = Some(
        json!({
            "instId": "PEPE-USDT-SWAP", "pos": "1", "avgPx": "0.000001", "markPx": "0.000001",
            "upl": "0", "lever": "3", "liqPx": "0.0000005", "margin": "10", "mgnMode": "isolated",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    w.rt.sync_exchanges().await.unwrap();
    let (status, body) = w.send("DELETE", "/api/instruments/PEPEUSDT", None).await;
    assert_eq!(
        (status, body),
        (400, json!({"error": "OKX has an open PEPEUSDT position"}))
    );
    w.okx.state().position = None;
    w.rt.sync_exchanges().await.unwrap();
    let (status, _) = w.send("DELETE", "/api/instruments/PEPEUSDT", None).await;
    assert_eq!(status, 200);
    w.rt.shutdown().await;
}

/// A position opened in OKX's own app on a pair the owner removed here: the pair comes back by
/// itself, so its quotes, exits and protection work. Its exit is never refused meanwhile.
#[tokio::test]
async fn a_removed_pair_held_on_okx_comes_back() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let (status, _) = w.send("DELETE", "/api/instruments/ETHUSDT", None).await;
    assert_eq!(status, 200);
    let offered = |r: &mut mochi_server::runtime::Runtime| r.offers("ETHUSDT");
    assert!(!w.rt.call(offered).await.unwrap());
    let held = account.clone();
    let (entry, exit) =
        w.rt.call(move |r| {
            (
                r.assert_tradable_on(&held, "ETHUSDT"),
                r.assert_exit_on(&held, "ETHUSDT"),
            )
        })
        .await
        .unwrap();
    assert!(contains(&entry.unwrap_err(), "ETHUSDT was removed"));
    exit.unwrap();

    let mut events = w.rt.subscribe();
    w.okx.state().position = Some(
        json!({
            "instId": "ETH-USDT-SWAP", "pos": "1", "avgPx": "3000", "markPx": "3000",
            "upl": "0", "lever": "3", "liqPx": "2000", "margin": "100", "mgnMode": "isolated",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    w.rt.sync_exchanges().await.unwrap();
    for _ in 0..100 {
        if w.rt.call(offered).await.unwrap() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(w.rt.call(offered).await.unwrap());
    assert!(toasts(&mut events)
        .iter()
        .any(|(_, text)| text.starts_with("ETHUSDT is back in the pair list")));
    w.rt.shutdown().await;
}

/// The pair is removed after an order passed the route's check and before it was recorded: the
/// entry is refused and nothing is sent, on OKX and on paper. An exit is not refused for it.
#[tokio::test]
async fn an_entry_on_its_way_when_its_pair_is_removed_is_not_sent() {
    let w = World::new().await;
    let okx = w.connect("OKX_LIVE").await;
    let paper = json!({ "name": "P", "source": "LIVE", "initialBalance": "10000" });
    let (_, paper) = w.send("POST", "/api/accounts", Some(paper)).await;
    w.arm(&okx.id, "TRADE REAL MONEY").await.unwrap();
    let request = |account: &str, reduce: bool| -> mochi_domain::OrderRequest {
        serde_json::from_value(json!({
            "accountId": account, "clientOrderId": format!("{account}-{reduce}"),
            "symbol": "ETHUSDT", "side": "BUY", "type": "MARKET", "quantity": "0.001",
            "leverage": 2, "reduceOnly": reduce,
            "stopLoss": if reduce { None } else { Some("74000") },
        }))
        .unwrap()
    };
    let (status, _) = w.send("DELETE", "/api/instruments/ETHUSDT", None).await;
    assert_eq!(status, 200);
    for account in [okx.id.as_str(), paper["id"].as_str().unwrap()] {
        let engine = w.rt.execution(account).await.unwrap();
        let entry = engine.place_order(request(account, false)).await;
        assert!(contains(&entry.unwrap_err(), "ETHUSDT was removed"));
        if let Err(error) = engine.place_order(request(account, true)).await {
            assert!(!contains(&error, "was removed"), "{error:?}");
        }
        let id = account.to_string();
        let open =
            w.rt.call(move |r| r.engine().store().list_open_orders(&id).unwrap())
                .await
                .unwrap();
        assert!(open.is_empty());
    }
    assert!(w.okx.state().orders.is_empty());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn signs_every_request_and_marks_only_demo_requests_as_simulated() {
    let w = World::new().await;
    w.connect("OKX_LIVE").await;
    assert!(w.okx.state().simulated_headers.iter().all(Option::is_none));
    w.okx.state().simulated_headers.clear();
    w.connect("OKX_DEMO").await;
    let headers = w.okx.state().simulated_headers.clone();
    assert!(!headers.is_empty());
    assert!(headers.iter().all(|h| h.as_deref() == Some("1")));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn never_exposes_credentials_through_status() {
    let w = World::new().await;
    w.connect("OKX_LIVE").await;
    let accounts =
        w.rt.call(|r| serde_json::to_string(&r.engine().store().list_accounts().unwrap()).unwrap())
            .await
            .unwrap();
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    let text = format!("{}{accounts}{status}", json!(w.statuses().await));
    for value in CREDS {
        assert!(!text.contains(value));
    }
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_connect_writes_the_account_and_its_status_in_node_order() {
    let w = World::new().await;
    let (status, view) = w
        .send(
            "POST",
            "/api/exchange/okx/connect",
            Some(json!({
                "apiKey": format!(" {API_KEY} "), "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
                "name": " Main ", "environment": "OKX_LIVE",
            })),
        )
        .await;
    assert_eq!(status, 200, "{view}");
    let keys: Vec<&String> = view.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "id",
            "name",
            "source",
            "venue",
            "exchangeUid",
            "liveLimits",
            "isDemo",
            "initialBalance",
            "walletBalance",
            "usedMargin",
            "realizedPnl",
            "feesPaid",
            "fundingPaid",
            "config",
            "createdAt",
            "balance"
        ]
    );
    assert_eq!(view["name"], "Main");
    assert_eq!(view["source"], "LIVE");
    assert_eq!(view["venue"], "OKX_LIVE");
    assert_eq!(view["exchangeUid"], "42");
    // The first balance OKX reports becomes the initial balance.
    assert_eq!(view["initialBalance"], "1000");
    assert_eq!(
        view["liveLimits"],
        json!({"maxLeverage":3,"maxRiskPerTradePct":0.5,"maxDailyLossPct":2,"maxOpenPositions":2,
               "requireStopLoss":true,"maxQuoteAgeSec":10,"maxNotional":100})
    );
    let id = view["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("acct_"));
    let statuses = w.statuses().await;
    let keys: Vec<&String> = statuses[0].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "accountId",
            "name",
            "venue",
            "connected",
            "saved",
            "armed",
            "healthy",
            "lastSyncAt",
            "error",
            "limits",
            // After Node's keys: Node had no plugins, and armed whichever session there was.
            "plugin",
            "sessionId"
        ]
    );
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["armed"], false);
    assert_eq!(statuses[0]["healthy"], true);
    assert_eq!(statuses[0]["saved"], false);
    assert!(statuses[0]["lastSyncAt"].is_i64());

    // A reconnect of the same OKX account keeps its row and name, and takes the new limits.
    let (status, again) = w
        .send(
            "POST",
            "/api/exchange/okx/connect",
            Some(json!({
                "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
                "name": "Other", "environment": "OKX_LIVE",
                "limits": {"maxLeverage":2.5,"maxRiskPerTradePct":1e-7,"maxDailyLossPct":0.30000000000000004,
                           "maxOpenPositions":1,"requireStopLoss":false,"maxQuoteAgeSec":10,"maxNotional":50},
            })),
        )
        .await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["id"], id.as_str());
    assert_eq!(again["name"], "Main");
    let stored: String =
        w.rt.call(move |r| {
            r.connection()
                .query_row("SELECT live_limits FROM accounts WHERE id=?", [id], |row| {
                    row.get(0)
                })
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(
        stored,
        r#"{"maxLeverage":2.5,"maxRiskPerTradePct":1e-7,"maxDailyLossPct":0.30000000000000004,"maxOpenPositions":1,"requireStopLoss":false,"maxQuoteAgeSec":10,"maxNotional":50}"#
    );
    w.rt.shutdown().await;
}

/// Ceilings no test account has, so a write of them shows.
fn loose_limits() -> Value {
    json!({"maxLeverage":20,"maxRiskPerTradePct":5,"maxDailyLossPct":50,"maxOpenPositions":9,
           "requireStopLoss":true,"maxQuoteAgeSec":10,"maxNotional":90000})
}

/// The two bodies `/api/exchange/okx/connect` takes for a reconnect of `account_id` with the
/// fake's key (uid 42): Node's own, and the generic one with `fields`.
fn reconnect_bodies(account_id: &str) -> [Value; 2] {
    let common = json!({
        "accountId": account_id, "name": "OKX", "environment": "OKX_LIVE",
        "limits": loose_limits(), "remember": false,
    });
    let with = |extra: Value| {
        let mut body = common.clone();
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    [
        with(json!({ "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE })),
        with(json!({ "fields": {
            "api_key": API_KEY, "secret_key": SECRET_KEY, "passphrase": PASSPHRASE,
        } })),
    ]
}

/// The owner picked one account and entered another one's key: neither account's ceilings,
/// session, arming or saved key change, on OKX's own body and the generic one.
#[tokio::test]
async fn a_reconnect_with_another_accounts_key_changes_nothing() {
    let w = World::new().await;
    enable(&w).await;
    let keys_own = w.connect_with("OKX_LIVE", true).await.unwrap();
    w.arm(&keys_own.id, ARM_PHRASE).await.unwrap();
    let mut picked_limits = default_live_limits();
    picked_limits.max_notional = 25.0;
    let picked = PaperAccount {
        id: "acct_picked".into(),
        name: "Picked".into(),
        exchange_uid: Some("41".into()),
        live_limits: Some(picked_limits),
        ..keys_own.clone()
    };
    let row = picked.clone();
    w.rt.call(move |r| r.engine().store().insert_account(&row).unwrap())
        .await
        .unwrap();
    // A sync may move these on its own.
    let settled = |mut statuses: Vec<Value>| {
        for status in &mut statuses {
            status["lastSyncAt"] = Value::Null;
        }
        statuses
    };
    let before = settled(w.statuses().await);
    let saved = w.rt.open_saved_key_for_test(&keys_own.id).await.unwrap();

    for body in reconnect_bodies(&picked.id) {
        let (status, answer) = w
            .send("POST", "/api/exchange/okx/connect", Some(body))
            .await;
        assert_eq!(
            (status, answer),
            (
                400,
                json!({"error": "This API key belongs to a different OKX account than Picked, so nothing was changed. Enter a key made on Picked, or connect the other account separately."})
            )
        );
        assert_eq!(settled(w.statuses().await), before);
        assert_eq!(
            w.rt.open_saved_key_for_test(&keys_own.id).await.unwrap(),
            saved
        );
    }
    // A key for an account MochiPrep does not have yet is no reason to add one either.
    w.rt.call(|r| {
        r.connection()
            .execute(
                "UPDATE accounts SET exchange_uid='43' WHERE exchange_uid='42'",
                [],
            )
            .unwrap()
    })
    .await
    .unwrap();
    for body in reconnect_bodies(&picked.id) {
        let (status, answer) = w
            .send("POST", "/api/exchange/okx/connect", Some(body))
            .await;
        assert_eq!(status, 400, "{answer}");
        assert_eq!(w.account_count().await, 2);
    }
    w.rt.shutdown().await;
}

/// An account that is gone, or on the other environment, is not connected and no other is made
/// for the key, which is never sent to OKX.
#[tokio::test]
async fn a_reconnect_of_an_account_that_is_not_there_sends_nothing() {
    let w = World::new().await;
    let demo = w.connect("OKX_DEMO").await;
    let accounts = w.account_count().await;
    w.okx.state().calls.clear();
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    for id in ["acct_gone", &demo.id] {
        for body in reconnect_bodies(id) {
            let (status, answer) = w
                .send("POST", "/api/exchange/okx/connect", Some(body))
                .await;
            assert_eq!(
                (status, answer),
                (404, json!({"error": "Unknown account"})),
                "{id}"
            );
        }
    }
    assert_eq!(w.account_count().await, accounts);
    assert!(
        !w.okx
            .state()
            .calls
            .iter()
            .any(|call| call.ends_with("/account/config")),
        "the key was never tried"
    );
    w.rt.shutdown().await;
}

/// A reconnect by hand is not an unlock's: it replaces a session that is already open, takes the
/// ceilings it brought, and starts disarmed.
#[tokio::test]
async fn a_reconnect_by_hand_with_the_accounts_own_key_replaces_its_session() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    for body in reconnect_bodies(&account.id) {
        w.arm(&account.id, ARM_PHRASE).await.unwrap();
        let (status, answer) = w
            .send("POST", "/api/exchange/okx/connect", Some(body))
            .await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["id"], account.id.as_str());
        let status = &w.statuses().await[0];
        assert_eq!(status["connected"], true);
        assert_eq!(status["armed"], false);
        assert_eq!(status["limits"], loose_limits());
    }
    assert_eq!(w.account_count().await, 1);
    w.rt.shutdown().await;
}

const ANOTHER_SESSION: &str = "This account was connected again, or its ceilings were changed, after they were shown to you. Check the ceilings it has now, then type the phrase again.";

/// Arming names the session whose ceilings the owner read. Connected again meanwhile, with other
/// ceilings or the same ones, the account stays disarmed until the owner reads them anew.
#[tokio::test]
async fn arming_is_refused_for_a_session_the_owner_was_not_shown() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let path = format!("/api/exchange/okx/{}/arm", account.id);
    let arm = |status: &Value| {
        Some(json!({ "confirmation": ARM_PHRASE, "sessionId": status["sessionId"] }))
    };
    for body in reconnect_bodies(&account.id) {
        let shown = w.statuses().await[0].clone();
        assert!(shown["sessionId"].is_string(), "{shown}");
        let (status, answer) = w
            .send("POST", "/api/exchange/okx/connect", Some(body))
            .await;
        assert_eq!(status, 200, "{answer}");
        let (status, answer) = w.send("POST", &path, arm(&shown)).await;
        assert_eq!((status, answer), (409, json!({ "error": ANOTHER_SESSION })));
        let now = w.statuses().await[0].clone();
        assert_eq!(now["armed"], false);
        let (status, answer) = w.send("POST", &path, arm(&now)).await;
        assert_eq!((status, answer), (200, json!({"ok": true})));
        assert_eq!(w.statuses().await[0]["armed"], true);
    }
    w.rt.shutdown().await;
}

/// Saves `change` over the ceilings the account shows now, as the web app's dialog does.
async fn save_ceilings(w: &World, id: &str, change: Value, phrase: Option<&str>) -> (u16, Value) {
    let statuses = w.statuses().await;
    let shown = &statuses.iter().find(|s| s["accountId"] == id).unwrap()["limits"];
    let mut limits = shown.clone();
    limits
        .as_object_mut()
        .unwrap()
        .extend(change.as_object().unwrap().clone());
    let mut body = json!({ "limits": limits, "shown": shown });
    if let Some(phrase) = phrase {
        body["confirmation"] = json!(phrase);
    }
    w.send("PUT", &format!("/api/accounts/{id}/limits"), Some(body))
        .await
}

/// The owner sets the ceilings of a connected account without its key: the session stays, and
/// the next order meets the new ones.
#[tokio::test]
async fn the_owner_changes_an_accounts_ceilings_while_it_stays_connected() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    // `place` orders 75 USDT.
    let (status, answer) = save_ceilings(&w, &account.id, json!({ "maxNotional": 50 }), None).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["liveLimits"]["maxNotional"], 50);
    let refused = w.place(&account.id).await;
    assert!(
        refused["order"]["rejectReason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("LIMIT_NOTIONAL")),
        "{refused}"
    );
    // Demo funds need no phrase, whichever way a ceiling moves.
    let (status, answer) =
        save_ceilings(&w, &account.id, json!({ "maxNotional": 5000 }), None).await;
    assert_eq!(status, 200, "{answer}");
    let placed = w.place(&account.id).await;
    assert_eq!(placed["order"]["status"], "FILLED", "{placed}");
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true);
    assert_eq!(status["armed"], true);
    assert_eq!(status["limits"]["maxNotional"], 5000);
    // The rest stay as they were.
    assert_eq!(status["limits"]["maxLeverage"], 3);
    w.rt.shutdown().await;
}

/// The phrase was typed for the ceilings shown with it, so a higher one takes it again; a lower
/// one does not. The account stays armed throughout, and its agents keep running.
#[tokio::test]
async fn raising_a_ceiling_of_an_armed_account_takes_the_phrase() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    // Disarmed, it takes none: the phrase that arms is typed under the new ceilings.
    let (status, answer) =
        save_ceilings(&w, &account.id, json!({ "maxNotional": 200 }), None).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(w.statuses().await[0]["armed"], false);
    w.arm(&account.id, ARM_PHRASE).await.unwrap();

    for phrase in [None, Some("trade real money")] {
        let (status, answer) =
            save_ceilings(&w, &account.id, json!({ "maxNotional": 300 }), phrase).await;
        assert_eq!(
            (status, answer),
            (
                400,
                json!({"error": "This account is armed, so raising a ceiling takes the phrase. Type exactly: TRADE REAL MONEY"})
            )
        );
        assert_eq!(w.statuses().await[0]["limits"]["maxNotional"], 200);
    }
    let (status, answer) = save_ceilings(
        &w,
        &account.id,
        json!({ "maxNotional": 300 }),
        Some(ARM_PHRASE),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    let (status, answer) =
        save_ceilings(&w, &account.id, json!({ "maxNotional": 150 }), None).await;
    assert_eq!(status, 200, "{answer}");
    // One raised is enough, whatever the others do.
    let (status, _) = save_ceilings(
        &w,
        &account.id,
        json!({ "maxNotional": 100, "maxLeverage": 5 }),
        None,
    )
    .await;
    assert_eq!(status, 400);
    let status = &w.statuses().await[0];
    assert_eq!(status["armed"], true);
    assert_eq!(status["limits"]["maxNotional"], 150);
    w.rt.shutdown().await;
}

/// An arm dialog left open shows the old ceilings, so its phrase arms nothing once they changed.
#[tokio::test]
async fn arming_is_refused_for_ceilings_changed_after_they_were_shown() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let path = format!("/api/exchange/okx/{}/arm", account.id);
    let arm = |status: &Value| {
        Some(json!({ "confirmation": ARM_PHRASE, "sessionId": status["sessionId"] }))
    };
    let shown = w.statuses().await[0].clone();
    // Saved as they were: what was shown still holds.
    let (status, answer) = save_ceilings(&w, &account.id, json!({}), None).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(w.statuses().await[0]["sessionId"], shown["sessionId"]);
    let (status, answer) = save_ceilings(&w, &account.id, json!({ "maxLeverage": 9 }), None).await;
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = w.send("POST", &path, arm(&shown)).await;
    assert_eq!((status, answer), (409, json!({ "error": ANOTHER_SESSION })));
    let now = w.statuses().await[0].clone();
    assert_eq!(now["armed"], false);
    let (status, answer) = w.send("POST", &path, arm(&now)).await;
    assert_eq!((status, answer), (200, json!({ "ok": true })));
    w.rt.shutdown().await;
}

/// A save from a page that shows older ceilings would undo the newer ones unseen.
#[tokio::test]
async fn ceilings_changed_after_they_were_shown_are_not_overwritten() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    let path = format!("/api/accounts/{}/limits", account.id);
    let shown = w.statuses().await[0]["limits"].clone();
    let (status, _) = save_ceilings(&w, &account.id, json!({ "maxNotional": 20 }), None).await;
    assert_eq!(status, 200);
    let mut limits = shown.clone();
    limits["maxLeverage"] = json!(2);
    let (status, answer) = w
        .send(
            "PUT",
            &path,
            Some(json!({ "limits": limits, "shown": shown })),
        )
        .await;
    assert_eq!(
        (status, answer),
        (
            409,
            json!({"error": "This account's ceilings were changed after they were shown to you. Check the ceilings it has now, then make your change again."})
        )
    );
    let now = &w.statuses().await[0]["limits"];
    assert_eq!(now["maxNotional"], 20);
    assert_eq!(now["maxLeverage"], 3);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn the_ceilings_route_checks_the_account_and_the_values() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    let shown = w.statuses().await[0]["limits"].clone();
    let body = json!({ "limits": shown, "shown": shown });
    let (status, answer) = w
        .send("PUT", "/api/accounts/nope/limits", Some(body.clone()))
        .await;
    assert_eq!(
        (status, answer),
        (404, json!({ "error": "Unknown account" }))
    );
    let (status, paper) = w
        .send(
            "POST",
            "/api/accounts",
            Some(json!({ "name": "Paper", "source": "LIVE", "initialBalance": "10000" })),
        )
        .await;
    assert_eq!(status, 200, "{paper}");
    let path = format!("/api/accounts/{}/limits", paper["id"].as_str().unwrap());
    let (status, answer) = w.send("PUT", &path, Some(body)).await;
    assert_eq!(
        (status, answer),
        (
            400,
            json!({ "error": "Only exchange accounts have ceilings." })
        )
    );
    let (status, answer) =
        save_ceilings(&w, &account.id, json!({ "requireStopLoss": false }), None).await;
    assert_eq!(
        (status, answer),
        (
            400,
            json!({ "error": "New positions on an exchange account always need a stop loss." })
        )
    );
    for change in [
        json!({ "maxNotional": 0 }),
        json!({ "maxLeverage": 101 }),
        json!({ "maxOpenPositions": 1.5 }),
        json!({ "maxDailyLossPct": 101 }),
        json!({ "maxRiskPerTradePct": 0 }),
        json!({ "maxQuoteAgeSec": 0 }),
    ] {
        let (status, answer) = save_ceilings(&w, &account.id, change, None).await;
        assert_eq!(status, 400, "{answer}");
    }
    assert_eq!(w.statuses().await[0]["limits"], shown);
    w.rt.shutdown().await;
}

/// Ceilings changed while the account is disconnected, or while an unlock is reconnecting it,
/// are the ones it reconnects with: a saved key brings none of its own.
#[tokio::test]
async fn an_unlock_reconnects_with_the_ceilings_the_owner_set_meanwhile() {
    let mut w = World::new().await;
    enable(&w).await;
    let account = w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    let (status, answer) = save_ceilings(&w, &account.id, json!({ "maxNotional": 40 }), None).await;
    assert_eq!(status, 200, "{answer}");
    let (reached, release) = w.rt.hold_next_connect_for_test().await.unwrap();
    let unlocking = tokio::spawn({
        let rt = w.rt.clone();
        async move { rt.unlock(PASSWORD.into()).await }
    });
    reached.await.unwrap();
    assert_eq!(w.statuses().await[0]["limits"]["maxNotional"], 40);
    let (status, answer) = save_ceilings(&w, &account.id, json!({ "maxNotional": 30 }), None).await;
    assert_eq!(status, 200, "{answer}");
    release.send(()).unwrap();
    let outcome = unlocking.await.unwrap().unwrap();
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true);
    assert_eq!(status["armed"], false);
    assert_eq!(status["limits"]["maxNotional"], 30);
    w.rt.shutdown().await;
}

/// Ceilings saved while a reconnect by hand is out are newer than the ones it brought.
#[tokio::test]
async fn a_reconnect_keeps_ceilings_the_owner_set_while_it_was_out() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let (reached, release) = w.rt.hold_next_connect_for_test().await.unwrap();
    let connecting = tokio::spawn({
        let rt = w.rt.clone();
        let id = account.id.clone();
        async move {
            rt.connect_okx(connect_input("OKX_LIVE", false), Some(id))
                .await
        }
    });
    reached.await.unwrap();
    let (status, answer) = save_ceilings(&w, &account.id, json!({ "maxNotional": 30 }), None).await;
    assert_eq!(status, 200, "{answer}");
    let shown = w.statuses().await[0]["sessionId"].clone();
    release.send(()).unwrap();
    let connected = connecting.await.unwrap().unwrap();
    assert_eq!(connected.live_limits.unwrap().max_notional, 30.0);
    let status = &w.statuses().await[0];
    assert_ne!(status["sessionId"], shown, "the reconnect registered");
    assert_eq!(status["limits"]["maxNotional"], 30);
    // A later reconnect brings its own again.
    w.connect("OKX_LIVE").await;
    assert_eq!(w.statuses().await[0]["limits"]["maxNotional"], 100);
    w.rt.shutdown().await;
}

/// A client that does not say which session it means arms nothing.
#[tokio::test]
async fn arming_without_naming_the_session_is_refused() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let path = format!("/api/exchange/okx/{}/arm", account.id);
    let (status, answer) = w
        .send("POST", &path, Some(json!({ "confirmation": ARM_PHRASE })))
        .await;
    assert_eq!(
        (status, answer),
        (
            400,
            json!({"error": "This request does not say which connection to arm. Reload the page and try again, or send the account's sessionId from /api/exchange/status."})
        )
    );
    assert_eq!(w.statuses().await[0]["armed"], false);
    w.rt.shutdown().await;
}

/// A page left open over a restart reads the new token by itself, so what it knew of the old
/// session must match nothing.
#[tokio::test]
async fn a_session_from_before_a_restart_arms_nothing() {
    let mut w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let shown = w.statuses().await[0]["sessionId"].clone();
    w.restart().await;
    assert!(w.statuses().await[0].get("sessionId").is_none());
    w.connect("OKX_LIVE").await;
    let (status, answer) = w
        .send(
            "POST",
            &format!("/api/exchange/okx/{}/arm", account.id),
            Some(json!({ "confirmation": ARM_PHRASE, "sessionId": shown })),
        )
        .await;
    assert_eq!((status, answer), (409, json!({ "error": ANOTHER_SESSION })));
    assert_eq!(w.statuses().await[0]["armed"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn the_exchange_routes_check_the_account_and_the_phrase() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let arm = format!("/api/exchange/okx/{}/arm", account.id);
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange/okx/nope/arm",
            Some(json!({"confirmation": ARM_PHRASE})),
        )
        .await;
    assert_eq!((status, body), (404, json!({"error": "Unknown account"})));
    let (status, body) = w
        .send("POST", &arm, Some(json!({"confirmation": "yes"})))
        .await;
    assert_eq!(
        (status, body),
        (400, json!({"error": "Type exactly: TRADE REAL MONEY"}))
    );
    let (status, body) = exchange_harness::arm(&w.state, "okx", &account.id).await;
    assert_eq!((status, body), (200, json!({"ok": true})));
    assert_eq!(w.statuses().await[0]["armed"], true);
    let disarm = format!("/api/exchange/okx/{}/disarm", account.id);
    let (status, body) = w.send("POST", &disarm, None).await;
    assert_eq!((status, body), (200, json!({"ok": true})));
    assert_eq!(w.statuses().await[0]["armed"], false);
    let disconnect = format!("/api/exchange/okx/{}/disconnect", account.id);
    let (status, body) = w.send("POST", &disconnect, None).await;
    assert_eq!((status, body), (200, json!({"ok": true})));
    assert_eq!(w.statuses().await[0]["connected"], false);
    let (status, body) = w
        .send("POST", &arm, Some(json!({"confirmation": ARM_PHRASE})))
        .await;
    assert_eq!(
        (status, body),
        (400, json!({"error": "Connect this account first"}))
    );
    let (status, body) = w
        .send("POST", "/api/exchange/okx/nope/disconnect", None)
        .await;
    assert_eq!((status, body), (404, json!({"error": "Unknown account"})));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn an_exchange_account_without_a_session_says_it_is_not_connected() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.rt.call({
        let id = account.id.clone();
        move |r| r.disconnect_exchange(&id).unwrap()
    })
    .await
    .unwrap();
    let (status, body) = w
        .send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account.id, "clientOrderId": "x", "symbol": "BTCUSDT", "side": "BUY",
                "type": "MARKET", "quantity": "0.001", "leverage": 3, "stopLoss": "74000",
            })),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({"error": "OKX is not connected to OKX. Enter its API key in Settings."})
        )
    );
    // Positions of a disconnected exchange account are empty, as in Node.
    let (status, body) = w
        .send(
            "GET",
            &format!("/api/accounts/{}/positions", account.id),
            None,
        )
        .await;
    assert_eq!((status, body), (200, json!([])));
    w.rt.shutdown().await;
}

const NO_BYBIT: &str = "Needs the Bybit plugin. Install it in Settings > Exchanges.";

/// An account row on an exchange this build has no support for, written straight to the store.
async fn insert_bybit_account(w: &World) -> PaperAccount {
    let account = PaperAccount {
        market_exchange: None,
        id: "acct_bybit".into(),
        name: "Bybit".into(),
        source: DataSource::Live,
        venue: AccountVenue::Exchange {
            exchange: ExchangeId::new("bybit").unwrap(),
            environment: Environment::Live,
        },
        exchange_uid: Some("77".into()),
        master_uid: None,
        group_label: None,
        live_limits: None,
        is_demo: false,
        initial_balance: "0".into(),
        wallet_balance: "0".into(),
        used_margin: "0".into(),
        realized_pnl: "0".into(),
        fees_paid: "0".into(),
        funding_paid: "0".into(),
        config: default_account_config(),
        created_at: 1,
    };
    let row = account.clone();
    w.rt.call(move |r| r.engine().store().insert_account(&row).unwrap())
        .await
        .unwrap();
    account
}

#[tokio::test]
async fn unknown_exchange_lists_but_refuses_connect() {
    let w = World::new().await;
    let account = insert_bybit_account(&w).await;

    let (status, body) = w.send("GET", "/api/accounts", None).await;
    assert_eq!(status, 200);
    let listed = body
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "acct_bybit")
        .expect("the Bybit account is listed")
        .clone();
    assert_eq!(listed["venue"], "BYBIT_LIVE");

    // A trade, through the route and the runtime.
    let (status, body) = w
        .send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account.id, "clientOrderId": "x", "symbol": "BTCUSDT", "side": "BUY",
                "type": "MARKET", "quantity": "0.001", "leverage": 3, "stopLoss": "74000",
            })),
        )
        .await;
    assert_eq!((status, body), (400, json!({ "error": NO_BYBIT })));
    let error =
        w.rt.call(|r| r.execution_target("acct_bybit").err().unwrap())
            .await
            .unwrap();
    assert_eq!(error.message(), NO_BYBIT);

    // A connect aimed at it, as a reconnect would.
    let input = OkxConnectInput {
        api_key: API_KEY.into(),
        secret_key: SECRET_KEY.into(),
        passphrase: PASSPHRASE.into(),
        name: "Bybit".into(),
        environment: account.venue.clone(),
        limits: default_live_limits(),
        remember: false,
        account_id: None,
    };
    let error =
        w.rt.connect_okx(input, Some(account.id.clone()))
            .await
            .unwrap_err();
    assert_eq!((error.status().as_u16(), error.message()), (400, NO_BYBIT));
    assert!(w.okx.state().calls.is_empty(), "nothing was sent to OKX");

    // The rest of the runtime reads it without falling over.
    let (status, body) = w
        .send("GET", "/api/accounts/acct_bybit/positions", None)
        .await;
    assert_eq!((status, body), (200, json!([])));
    w.rt.sync_exchanges().await.unwrap();
    let statuses = w.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0]["venue"], "BYBIT_LIVE");
    assert_eq!(statuses[0]["connected"], false);
    assert_eq!(statuses[0]["armed"], false);
    let (status, _) = w.send("GET", "/api/accounts", None).await;
    assert_eq!(status, 200);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn unlock_skips_a_saved_key_whose_account_is_on_an_unknown_exchange() {
    let mut w = World::new().await;
    enable(&w).await;
    let account = w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    let id = account.id.clone();
    w.rt.call(move |r| {
        r.connection()
            .execute(
                "UPDATE accounts SET venue='BYBIT_LIVE' WHERE id=?",
                [id.as_str()],
            )
            .unwrap()
    })
    .await
    .unwrap();
    let calls = w.okx.state().calls.len();
    let mut events = w.rt.subscribe();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.status, VaultStatus::Unlocked);
    assert_eq!(outcome.failed, vec!["OKX".to_string()]);
    assert_eq!(w.okx.state().calls.len(), calls, "nothing was sent to OKX");
    assert!(toasts(&mut events).contains(&(
        ToastLevel::Error,
        format!("OKX: could not reconnect to Bybit. {NO_BYBIT}")
    )));
    assert_eq!(w.statuses().await[0]["connected"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn deleting_an_exchange_account_disconnects_it_first() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let (status, body) = w
        .send("DELETE", &format!("/api/accounts/{}", account.id), None)
        .await;
    assert_eq!((status, body), (200, json!({"ok": true})));
    assert_eq!(w.account_count().await, 0);
    assert!(w.statuses().await.is_empty());
    let connected =
        w.rt.call(move |r| r.execution_target(&account.id).is_ok())
            .await
            .unwrap();
    assert!(!connected);
    w.rt.shutdown().await;
}

// ---- real-money safety ------------------------------------------------------------------------

#[tokio::test]
async fn sends_nothing_until_armed_and_only_the_exact_phrase_arms() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let refused = w.place(&account.id).await;
    assert_eq!(refused["order"]["status"], "REJECTED");
    assert!(refused["order"]["rejectReason"]
        .as_str()
        .unwrap()
        .contains("NOT_ARMED"));
    assert_eq!(w.placed(), 0);
    let error = w.arm(&account.id, "yes").await.unwrap_err();
    assert_eq!(error.message(), "Type exactly: TRADE REAL MONEY");
    w.arm(&account.id, &format!("{ARM_PHRASE} "))
        .await
        .unwrap_err();
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    assert_eq!(w.place(&account.id).await["order"]["status"], "FILLED");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn cannot_arm_until_sync_succeeds() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    let error = w.arm(&account.id, ARM_PHRASE).await.unwrap_err();
    assert_eq!(error.message(), "Cannot arm until sync with OKX succeeds");
    let error = w.arm("nope", ARM_PHRASE).await.unwrap_err();
    assert_eq!(error.message(), "Connect this account first");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn demo_accounts_start_armed_and_disarm_leaves_them_armed() {
    let w = World::new().await;
    let demo = w.connect("OKX_DEMO").await;
    assert_eq!(w.statuses().await[0]["armed"], true);
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    assert_eq!(w.statuses().await[0]["armed"], true);
    assert_eq!(w.place(&demo.id).await["order"]["status"], "FILLED");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn api_protection_route_on_an_okx_account_goes_through_the_armed_gate() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await; // long, stop at 74000
    w.okx.state().calls.clear();
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    let path = format!("/api/positions/{}/BTCUSDT/protection", account.id);
    let (status, refused) = w
        .send(
            "PUT",
            &path,
            Some(json!({"stopLoss": "73000", "takeProfit": null})),
        )
        .await;
    assert_eq!(status, 400);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("NOT_ARMED: this change increases risk"));
    assert!(!w.okx.state().calls.iter().any(|c| c.starts_with("POST")));
    let (status, tightened) = w
        .send(
            "PUT",
            &path,
            Some(json!({"stopLoss": "74500", "takeProfit": null})),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(tightened["ok"], true);
    assert_eq!(tightened["pending"], false);
    assert_eq!(
        tightened["after"],
        json!({"stopLoss": "74500", "takeProfit": null, "trailingStop": null})
    );
    assert_eq!(w.okx.state().algo_placed.len(), 1);
    w.rt.shutdown().await;
}

/// Node's error handler answers a `ProtectionChangeError` as any other thrown error: 400 with
/// its message, secrets removed.
#[tokio::test]
async fn a_part_way_protection_refusal_through_the_route_is_a_400_with_its_reason() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    w.okx.state().reject_algo_if = Some(Box::new(|body| body["ordType"] == "move_order_stop"));
    let (status, body) = w
        .send(
            "PUT",
            &format!("/api/positions/{}/BTCUSDT/protection", account.id),
            Some(json!({"stopLoss": "74500", "takeProfit": null,
                        "trailingStop": {"kind": "RATIO", "callback": "0.01", "activationPrice": null}})),
        )
        .await;
    assert_eq!(
        (status, body),
        (400, json!({"error": "OKX 51000: Parameter error"}))
    );
    w.rt.shutdown().await;
}

/// Legs OKX already accepted change what clients should show, even though the call failed.
#[tokio::test]
async fn a_part_way_protection_refusal_still_invalidates_orders_and_positions() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    w.okx.state().reject_algo_if = Some(Box::new(|body| body["ordType"] == "move_order_stop"));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut events = w.rt.subscribe();
    let (status, _) = w
        .send(
            "PUT",
            &format!("/api/positions/{}/BTCUSDT/protection", account.id),
            Some(json!({"stopLoss": "74500", "takeProfit": null,
                        "trailingStop": {"kind": "RATIO", "callback": "0.01", "activationPrice": null}})),
        )
        .await;
    assert_eq!(status, 400);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut topics = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ServerEvent::Invalidate { topics: t } = event {
            topics.extend(t);
        }
    }
    assert!(topics.contains(&Topic::Orders), "{topics:?}");
    assert!(topics.contains(&Topic::Positions), "{topics:?}");
    w.rt.shutdown().await;
}

// ---- AI agents --------------------------------------------------------------------------------

#[tokio::test]
async fn trades_automatically_on_okx_demo_without_arming() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    w.can_run(&agent).await.unwrap();
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let record = w.cycle(&agent, CycleTrigger::Schedule).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    assert_eq!(record["venue"], "OKX_DEMO");
    assert_eq!(w.placed(), 1);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn trades_automatically_with_real_money_once_armed_sized_inside_the_account_ceiling() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let record = w.cycle(&agent, CycleTrigger::Schedule).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    assert_eq!(record["venue"], "OKX_LIVE");
    let notional: f64 = record["risk"]["sized"]["notional"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(notional <= 100.0);
    assert_eq!(
        w.okx.state().placed[0]["attachAlgoOrds"][0]["slTriggerPx"],
        "74250"
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn an_unarmed_auto_agent_run_once_is_refused_by_the_engine_and_can_still_exit() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "ORDER_REJECTED", "{record}");
    assert!(record["outcomeDetail"]
        .as_str()
        .unwrap()
        .contains("NOT_ARMED"));
    assert_eq!(w.placed(), 0);
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    {
        let mut okx = w.okx.state();
        let position = okx.position.as_mut().unwrap();
        position.insert("pos".into(), json!("0.4"));
        let mut cross = position.clone();
        cross.insert("pos".into(), json!("0.2"));
        cross.insert("mgnMode".into(), json!("cross"));
        okx.other_positions.push(cross);
    }
    w.rt.sync_exchanges().await.unwrap();
    // An exit needs no arming.
    *w.answer.lock().unwrap() = decision("CLOSE", 74_000.0, None);
    let placed = w.placed();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    assert_eq!(w.placed(), placed + 1);
    {
        let okx = w.okx.state();
        assert_eq!(okx.placed.last().unwrap()["sz"], "0.4");
        assert_eq!(okx.placed.last().unwrap()["tdMode"], "isolated");
        assert_eq!(okx.other_positions[0]["pos"], "0.2");
    }
    w.rt.shutdown().await;
}

#[tokio::test]
async fn still_trades_automatically_on_a_paper_account() {
    let w = World::new().await;
    let account =
        w.rt.call(|r| {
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
        })
        .await
        .unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let record = w.cycle(&agent, CycleTrigger::Schedule).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    assert_eq!(record["venue"], "PAPER");
    assert_eq!(w.placed(), 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_suggestion_can_run_unarmed_because_it_places_nothing() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    w.can_run(&agent).await.unwrap();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "SIGNAL", "{record}");
    assert_eq!(w.placed(), 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn live_signal_is_notified() {
    let w = World::new().await;
    w.send(
        "PUT",
        "/api/settings/notifications/discord",
        Some(json!({ "url": DISCORD_URL })),
    )
    .await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    w.can_run(&agent).await.unwrap();
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "SIGNAL", "{record}");
    let texts: Vec<String> = sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("New suggestion\n"), "{texts:?}");
    assert!(
        texts[0].contains(record["symbol"].as_str().unwrap()),
        "{texts:?}"
    );
    // `agent_on` names every agent "auto".
    assert!(texts[0].contains("\nAgent: auto\n"), "{texts:?}");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn an_old_close_suggestion_expires_after_the_position_flips() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    *w.answer.lock().unwrap() = decision("CLOSE", 74000.0, None);
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "SIGNAL", "{record}");
    {
        let mut okx = w.okx.state();
        let position = okx.position.as_mut().unwrap();
        position.insert("pos".into(), json!("-0.1"));
        position.insert("tradeId".into(), json!("10"));
    }
    w.rt.sync_exchanges().await.unwrap();
    let placed = w.placed();
    let done =
        w.rt.execute_signal(record["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "SIGNAL_EXPIRED", "{done}");
    assert_eq!(w.placed(), placed);
    assert_eq!(w.okx.state().position.as_ref().unwrap()["pos"], "-0.1");

    let current = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(current["outcome"], "SIGNAL", "{current}");
    let done =
        w.rt.execute_signal(current["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "EXECUTED", "{done}");
    assert!(w.okx.state().position.is_none());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_protect_suggestion_expires_for_a_replacement_with_the_same_stop() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    *w.answer.lock().unwrap() = decision("PROTECT", 74_500.0, None);
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let suggestion = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(suggestion["outcome"], "SIGNAL", "{suggestion}");
    assert_eq!(suggestion["protectionBefore"]["stopLoss"], "74000");

    w.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("tradeId".into(), json!("10"));
    w.rt.sync_exchanges().await.unwrap();
    let engine = w.rt.execution(&account.id).await.unwrap();
    let protection = engine
        .protection_of(account.id.clone(), "BTCUSDT".into())
        .await
        .unwrap();
    assert_eq!(protection.stop_loss.as_deref(), Some("74000"));
    let placed = w.okx.state().algo_placed.len();
    let done =
        w.rt.execute_signal(suggestion["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "SIGNAL_EXPIRED", "{done}");
    assert_eq!(w.okx.state().algo_placed.len(), placed);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_close_suggestion_cannot_close_a_remote_replacement_hidden_by_the_cache() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    *w.answer.lock().unwrap() = decision("CLOSE", 74000.0, None);
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "SIGNAL", "{record}");
    w.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("tradeId".into(), json!("10"));
    let placed = w.placed();
    let done =
        w.rt.execute_signal(record["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "ORDER_REJECTED", "{done}");
    assert_eq!(w.placed(), placed);
    assert!(w.okx.state().position.is_some());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn refuses_to_accept_while_unarmed_and_keeps_the_suggestion_for_later() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    let error = w.can_execute(&record).await.unwrap_err();
    assert_eq!(
        error.message(),
        "OKX is not armed. Arm it in Settings first."
    );
    assert_eq!(w.pending_signals().await, 1);
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.can_execute(&record).await.unwrap();
    let done =
        w.rt.execute_signal(record["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "EXECUTED", "{done}");
    assert_eq!(w.placed(), 1);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn the_api_refuses_to_accept_while_unarmed_without_using_up_the_suggestion() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    let path = format!("/api/signals/{}/execute", record["id"].as_str().unwrap());
    let (status, refused) = w.send("POST", &path, None).await;
    assert_eq!(status, 400);
    assert!(refused["error"].as_str().unwrap().contains("not armed"));
    let id = record["id"].as_str().unwrap().to_string();
    let outcome =
        w.rt.call(move |r| {
            mochi_store::rows::get_decision(r.connection(), &id)
                .unwrap()
                .unwrap()["outcome"]
                .clone()
        })
        .await
        .unwrap();
    assert_eq!(outcome, "SIGNAL");
    assert_eq!(w.placed(), 0);
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let (status, accepted) = w.send("POST", &path, None).await;
    assert_eq!(status, 200);
    assert_eq!(accepted["outcome"], "EXECUTED", "{accepted}");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn agent_protection_risks_use_the_isolated_position_even_when_cross_is_first() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    {
        let mut okx = w.okx.state();
        let isolated = okx.position.as_mut().unwrap();
        isolated.insert("pos".into(), json!("10"));
        let mut cross = isolated.clone();
        cross.insert("pos".into(), json!("0.01"));
        cross.insert("mgnMode".into(), json!("cross"));
        okx.other_positions.push(cross);
    }
    w.rt.sync_exchanges().await.unwrap();
    *w.answer.lock().unwrap() = decision("PROTECT", 73_500.0, None);
    let before = w.okx.state().algo_placed.len();
    let result = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(result["outcome"], "RISK_REJECTED", "{result}");
    assert!(
        result["risk"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["id"] == "protect-risk" && check["passed"] == false),
        "{result}"
    );
    assert_eq!(w.okx.state().algo_placed.len(), before);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn agent_close_risk_records_the_isolated_position_even_when_cross_is_first() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    w.place(&account.id).await;
    {
        let mut okx = w.okx.state();
        let mut cross = okx.position.as_ref().unwrap().clone();
        cross.insert("pos".into(), json!("0.01"));
        cross.insert("mgnMode".into(), json!("cross"));
        okx.other_positions.push(cross);
    }
    w.rt.sync_exchanges().await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    *w.answer.lock().unwrap() = decision("CLOSE", 74_000.0, None);

    let result = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(result["outcome"], "EXECUTED", "{result}");
    assert!(w.okx.state().position.is_none());
    let close_check = result["risk"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "has-position")
        .unwrap();
    assert_eq!(close_check["detail"], "LONG 0.001");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn agent_protect_can_remove_an_unsent_take_profit_with_an_unchanged_stop() {
    let w = World::new().await;
    let account = w.connect("OKX_DEMO").await;
    w.okx.state().rest_limit_orders = true;
    let request = serde_json::from_value(json!({
        "accountId": account.id, "clientOrderId": "agent-remove-unsent-target",
        "symbol": "BTCUSDT", "side": "BUY", "type": "LIMIT", "quantity": "0.001",
        "price": "74500", "leverage": 3, "stopLoss": "74000", "takeProfit": "78000",
    }))
    .unwrap();
    let engine = w.rt.execution(&account.id).await.unwrap();
    let entry = engine.place_order(request).await.unwrap().order;
    {
        let mut okx = w.okx.state();
        okx.fill_resting();
        // The entry lookup can report a fill ahead of the position's trade watermark.
        okx.orders
            .get_mut(&mochi_okx::to_cl_ord_id(&entry.client_order_id))
            .unwrap()
            .insert("tradeId".into(), json!("2"));
    }
    w.rt.sync_exchanges().await.unwrap();
    let target_id = format!("{}:deferred:tp", entry.id);
    let target_before = target_id.clone();
    let target =
        w.rt.call(move |r| {
            r.engine()
                .store()
                .get_order(&target_before)
                .unwrap()
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(target.status, mochi_domain::OrderStatus::Open);
    assert!(target.exchange_order_id.is_none());
    let agent = w.agent_on(&account.id, "AUTO").await;
    *w.answer.lock().unwrap() = decision("PROTECT", 74_000.0, None);

    let result = w.cycle(&agent, CycleTrigger::RunOnce).await;
    let target =
        w.rt.call(move |r| r.engine().store().get_order(&target_id).unwrap().unwrap())
            .await
            .unwrap();
    assert_eq!(
        target.status,
        mochi_domain::OrderStatus::Canceled,
        "{result}"
    );
    assert_eq!(target.reject_reason.as_deref(), Some("Removed"));
    assert_eq!(result["outcome"], "EXECUTED", "{result}");
    assert_eq!(result["protectionBefore"]["stopLoss"], "74000");
    assert_eq!(result["protectionBefore"], result["protectionAfter"]);
    assert_eq!(
        w.cycle(&agent, CycleTrigger::RunOnce).await["outcome"],
        "HOLD"
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn accepts_a_protect_while_unarmed_leaving_the_arming_rule_to_the_protection_gate() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await; // long, stop at 74000
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    let agent = w.agent_on(&account.id, "SIGNAL").await;

    // Tighter: lowers risk, so it needs no arming, like an exit.
    *w.answer.lock().unwrap() = decision("PROTECT", 74_500.0, None);
    let tighter = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(tighter["outcome"], "SIGNAL", "{tighter}");
    w.can_execute(&tighter).await.unwrap();
    let placed = w.okx.state().algo_placed.len();
    let done =
        w.rt.execute_signal(tighter["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(done["outcome"], "EXECUTED", "{done}");
    assert_eq!(done["protectionAfter"]["stopLoss"], "74500");
    assert_eq!(w.okx.state().algo_placed.len(), placed + 1);
    let engine = w.rt.execution(&account.id).await.unwrap();
    let protection = engine
        .protection_of(account.id.clone(), "BTCUSDT".into())
        .await
        .unwrap();
    assert_eq!(protection.stop_loss.as_deref(), Some("74500"));

    // Looser: accepted here, refused by the gate, nothing sent.
    *w.answer.lock().unwrap() = decision("PROTECT", 73_500.0, None);
    let looser = w.cycle(&agent, CycleTrigger::RunOnce).await;
    w.can_execute(&looser).await.unwrap();
    let refused =
        w.rt.execute_signal(looser["id"].as_str().unwrap())
            .await
            .unwrap();
    assert_eq!(refused["outcome"], "ORDER_REJECTED", "{refused}");
    assert!(refused["outcomeDetail"]
        .as_str()
        .unwrap()
        .contains("NOT_ARMED"));
    assert_eq!(w.okx.state().algo_placed.len(), placed + 1);
    let protection = engine
        .protection_of(account.id.clone(), "BTCUSDT".into())
        .await
        .unwrap();
    assert_eq!(protection.stop_loss.as_deref(), Some("74500"));
    w.rt.shutdown().await;
}

/// Node's runner records `error.after` on a part-way refusal, so History shows what is in force.
#[tokio::test]
async fn a_part_way_agent_protection_refusal_records_what_is_in_force() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    w.okx.state().reject_algo_if = Some(Box::new(|body| body["ordType"] == "move_order_stop"));
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.connection()
            .execute("UPDATE agents SET allow_trailing_stop=1 WHERE id=?", [id])
            .unwrap();
    })
    .await
    .unwrap();
    *w.answer.lock().unwrap() = json!({
        "symbol": "BTCUSDT", "action": "PROTECT", "orderType": "MARKET", "entryPrice": null,
        "stopLoss": 74_500, "takeProfit": null, "reason": "test", "confidence": 0.7,
        "expiresAt": null, "trailingStop": {"kind": "RATIO", "callback": 0.01, "activationPrice": null},
    })
    .to_string();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "ORDER_REJECTED", "{record}");
    assert_eq!(record["outcomeDetail"], "OKX 51000: Parameter error");
    assert_eq!(
        record["protectionAfter"],
        json!({"stopLoss": "74500", "takeProfit": null, "trailingStop": null})
    );
    // OKX trails by a spread too, so its trailing agent is never told RATIO only.
    let shown = w.seen.lock().unwrap().last().unwrap().clone();
    assert!(shown.contains("kind SPREAD means"), "{shown}");
    assert!(!shown.contains("Only kind RATIO"), "{shown}");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_suggestion_accepted_on_a_real_account_still_passes_account_ceilings() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    let result =
        w.rt.execute_signal(record["id"].as_str().unwrap())
            .await
            .unwrap();
    let notional: f64 = result["risk"]["sized"]["notional"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(notional <= 100.0);
    w.rt.shutdown().await;
}

/// An agent's entry is sized by the risk per trade. Lowered while the entry is on its way, that
/// size is too large, so it is not sent; the agent judges the market anew in its next cycle.
#[tokio::test]
async fn an_agents_entry_is_not_sent_once_the_risk_per_trade_it_was_sized_for_is_lowered() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let hold = w.okx.hold_next("POST", "/account/set-leverage");
    let (record, ()) = tokio::join!(w.cycle(&agent, CycleTrigger::RunOnce), async {
        tokio::time::timeout(Duration::from_secs(10), hold.reached())
            .await
            .expect("the entry is on its way");
        let lower = json!({ "maxRiskPerTradePct": 0.01 });
        let (status, answer) = save_ceilings(&w, &account.id, lower, None).await;
        assert_eq!(status, 200, "{answer}");
        hold.release();
    });
    assert_eq!(record["outcome"], "ORDER_REJECTED", "{record}");
    let detail = record["outcomeDetail"].as_str().unwrap();
    assert!(detail.starts_with("LIMIT_RISK: "), "{detail}");
    assert!(w.okx.state().placed.is_empty());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn will_not_schedule_an_agent_on_an_unarmed_real_account() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    let error = w.can_run(&agent).await.unwrap_err();
    assert_eq!(
        error.message(),
        "OKX is not armed. Arm it in Settings first."
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn refuses_to_start_an_agent_on_an_unarmed_real_account_through_the_api() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    let (status, _) = w
        .send("POST", &format!("/api/agents/{agent}/start"), None)
        .await;
    assert_eq!(status, 400);
    assert!(!w.agent(&agent).await.running);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn never_shows_the_exchange_credentials_to_the_model() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    w.cycle(&agent, CycleTrigger::RunOnce).await;
    let seen = w.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    for value in CREDS {
        assert!(!seen[0].contains(value));
    }
    w.rt.shutdown().await;
}

#[tokio::test]
async fn exchange_secrets_are_redacted_from_errors() {
    let w = World::new().await;
    w.connect("OKX_LIVE").await;
    let text = format!("refused {API_KEY} / {SECRET_KEY} / {PASSPHRASE}");
    let redacted = w.rt.call(move |r| r.redact(&text)).await.unwrap();
    for value in CREDS {
        assert!(!redacted.contains(value), "{redacted}");
    }
    w.rt.shutdown().await;
}

#[tokio::test]
async fn pauses_agents_and_refuses_orders_when_sync_with_okx_is_lost() {
    let w = World::new().await;
    // Pauses at the first failed sync, as before the grace period existed.
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    let a = w.agent(&agent).await;
    assert!(!a.running);
    assert_eq!(a.status, "PAUSED");
    assert_eq!(a.status_detail.as_deref(), Some("Lost sync with OKX"));
    assert_eq!(
        toasts(&mut events),
        [(
            ToastLevel::Error,
            "OKX: lost sync with OKX. Agents paused. No answer from OKX: fetch failed".to_string()
        )]
    );
    // Only the transition to unhealthy pauses and says so.
    w.rt.sync_exchanges().await.unwrap();
    assert!(toasts(&mut events).is_empty());
    w.okx.state().down = false;
    let result = w.place(&account.id).await;
    assert!(result["order"]["rejectReason"]
        .as_str()
        .unwrap()
        .contains("EXCHANGE_NOT_SYNCED"));
    assert_eq!(w.placed(), 0);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_disarmed_real_account_can_still_exit_while_sync_with_okx_is_lost() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    assert_eq!(w.place(&account.id).await["order"]["status"], "FILLED");
    w.rt.sync_exchanges().await.unwrap();
    w.rt.call(|r| r.disarm(None)).await.unwrap();
    // Only the sync's reads fail: OKX is back before the exit, but the engine stays unhealthy
    // until the next sync succeeds.
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    assert_eq!(w.statuses().await[0]["healthy"], false);
    assert_eq!(w.statuses().await[0]["armed"], false);
    let placed = w.placed();
    let engine = w.rt.execution(&account.id).await.unwrap();
    let position_id = engine.positions(account.id.clone()).await.unwrap()[0]
        .position
        .id
        .clone();
    let result = engine
        .close_position(
            account.id.clone(),
            "BTCUSDT".into(),
            1.0,
            "exit-1".into(),
            Some(ClosePosition {
                id: position_id,
                agreed: None,
            }),
        )
        .await
        .unwrap();
    let result = serde_json::to_value(result).unwrap();
    assert_eq!(w.placed(), placed + 1, "{result}");
    assert_eq!(result["order"]["status"], "FILLED", "{result}");
    assert!(!result["order"]["rejectReason"]
        .as_str()
        .unwrap_or_default()
        .contains("EXCHANGE_NOT_SYNCED"));
    w.rt.shutdown().await;
}

/// The live tick syncs every 5 s: a lost sync pauses agents without anyone calling it.
#[tokio::test(start_paused = true)]
async fn the_live_tick_syncs_every_five_seconds() {
    let w = World::new().await;
    // Pauses at the first failed sync, as before the grace period existed.
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        // Far in the future, so the tick does not run a cycle.
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.agent(&agent).await.status, "PAUSED");
    assert_eq!(toasts(&mut events).len(), 1);
    assert_eq!(w.statuses().await[0]["healthy"], false);
    w.okx.state().down = false;
    // The next sync is 5 s after the last one, not on the next tick.
    tokio::time::sleep(Duration::from_millis(3000)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], false);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    // Agents are never un-paused by a sync.
    assert_eq!(w.agent(&agent).await.status, "PAUSED");
    w.rt.shutdown().await;
}

/// A private stream's update brings the next sync forward to the next tick, at least 1 s after
/// the last one, instead of 5 s.
#[tokio::test(start_paused = true)]
async fn an_account_update_syncs_on_the_next_tick() {
    let w = World::new().await;
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.okx.state().down = true;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], false);
    w.okx.state().down = false;
    w.rt.request_sync_for_test().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    // Once served, the request is gone: the cadence is back to 5 s.
    w.okx.state().down = true;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    w.rt.shutdown().await;
}

/// Starts an agent on `account_id` whose schedule is never due, so only the test runs cycles.
async fn idle_agent(w: &World, account_id: &str) -> String {
    let agent = w.agent_on(account_id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    agent
}

/// A dropped connection that comes back inside the grace period pauses nothing and says nothing,
/// while new positions are still refused until a sync succeeds.
#[tokio::test]
async fn a_failed_sync_inside_the_grace_period_pauses_no_agent() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = idle_agent(&w, &account.id).await;
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    assert!(w.agent(&agent).await.running);
    assert!(toasts(&mut events).is_empty());
    assert_eq!(w.statuses().await[0]["healthy"], false);
    let result = w.place(&account.id).await;
    assert!(result["order"]["rejectReason"]
        .as_str()
        .unwrap()
        .contains("EXCHANGE_NOT_SYNCED"));
    assert_eq!(w.placed(), 0);
    w.rt.sync_exchanges().await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    assert!(w.agent(&agent).await.running);
    assert!(toasts(&mut events).is_empty());
    w.rt.shutdown().await;
}

/// Syncs that keep failing past the grace period pause the agents, and say so, once.
#[tokio::test(start_paused = true)]
async fn syncs_failing_past_the_grace_period_pause_agents_once() {
    let w = World::new().await;
    w.set_grace(30).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = idle_agent(&w, &account.id).await;
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    tokio::time::sleep(Duration::from_secs(25)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert!(w.agent(&agent).await.running);
    assert!(toasts(&mut events).is_empty());
    tokio::time::sleep(Duration::from_secs(15)).await;
    w.rt.call(|_| ()).await.unwrap();
    let a = w.agent(&agent).await;
    assert!(!a.running);
    assert_eq!(a.status_detail.as_deref(), Some("Lost sync with OKX"));
    assert_eq!(toasts(&mut events).len(), 1);
    tokio::time::sleep(Duration::from_secs(20)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert!(toasts(&mut events).is_empty());
    w.rt.shutdown().await;
}

/// A sync pass that is still out when the grace period ends does not hold back the pause, and
/// its success afterwards does not undo it.
#[tokio::test(start_paused = true)]
async fn a_slow_sync_pass_does_not_hold_back_a_due_pause() {
    let w = World::new().await;
    w.set_grace(10).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = idle_agent(&w, &account.id).await;
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    // The live tick's next pass stalls on its balance read, past the grace period.
    let hold = w.okx.hold_next("GET", "/account/balance");
    hold.reached().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert!(w.agent(&agent).await.running);
    tokio::time::sleep(Duration::from_secs(8)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert!(!w.agent(&agent).await.running);
    assert_eq!(toasts(&mut events).len(), 1);
    hold.release();
    tokio::time::sleep(Duration::from_secs(6)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    assert!(!w.agent(&agent).await.running);
    assert!(toasts(&mut events).is_empty());
    w.rt.shutdown().await;
}

/// While sync is failing inside the grace period, a due agent waits instead of asking the model,
/// and runs once sync is back.
#[tokio::test(start_paused = true)]
async fn a_due_agent_waits_while_sync_is_failing() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = idle_agent(&w, &account.id).await;
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    let id = agent.clone();
    w.rt.call(move |r| {
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=0 WHERE id=?",
                rusqlite::params![id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert!(w.seen.lock().unwrap().is_empty());
    w.okx.state().down = false;
    tokio::time::sleep(Duration::from_secs(10)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    assert!(w.agent(&agent).await.running);
    assert!(!w.seen.lock().unwrap().is_empty());
    w.rt.shutdown().await;
}

/// The operation log names each failure's cause, the pause and the recovery, never the
/// upstream message.
#[tokio::test]
async fn sync_failures_are_written_to_the_operation_log() {
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(mochi_server::operation_log::OperationLog::open(logs.path(), -1).unwrap());
    let opened = log.clone();
    let w = World::with_boot(move |path, seen, answer, okx| {
        let okx = okx.clone();
        let plugin = okx_plugin::source(move || okx_plugin::trading_options(&okx));
        boot_with_options(path, seen, answer, Some(plugin), |options| {
            options.operation_logs = Some(opened);
        })
    })
    .await;
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    idle_agent(&w, &account.id).await;
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    w.rt.sync_exchanges().await.unwrap();
    log.flush().await;
    let text = std::fs::read_to_string(logs.path().join("logs").join("latest.log")).unwrap();
    assert_eq!(
        text.matches("exchange sync failed (okx): network error")
            .count(),
        1,
        "{text}"
    );
    assert!(text.contains("exchange sync lost (okx) for 0 s"), "{text}");
    assert!(
        text.contains("agents paused after a lost exchange sync"),
        "{text}"
    );
    assert!(
        text.contains("exchange sync recovered (okx) after "),
        "{text}"
    );
    assert!(
        !text.contains("fetch failed") && !text.contains("No answer"),
        "{text}"
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn the_sync_grace_period_is_set_through_the_api() {
    let w = World::new().await;
    let (status, body) = w.send("GET", "/api/settings/exchange-sync", None).await;
    assert_eq!((status, body), (200, json!({ "graceSeconds": 60 })));
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/exchange-sync",
            Some(json!({ "graceSeconds": 0 })),
        )
        .await;
    assert_eq!(status, 200);
    for refused in [
        json!({ "graceSeconds": 3601 }),
        json!({ "graceSeconds": -1 }),
        json!({}),
    ] {
        let (status, _) = w
            .send("PUT", "/api/settings/exchange-sync", Some(refused))
            .await;
        assert_eq!(status, 400);
    }
    let (_, body) = w.send("GET", "/api/settings/exchange-sync", None).await;
    assert_eq!(body, json!({ "graceSeconds": 0 }));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn stop_all_disarms_real_accounts_through_the_api() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let (status, _) = w.send("POST", "/api/agents/stop-all", None).await;
    assert_eq!(status, 200);
    assert_eq!(w.statuses().await[0]["armed"], false);
    w.rt.shutdown().await;
}

/// Makes every account read fail with a store error, then undoes it.
async fn accounts_unreadable(w: &World, unreadable: bool) {
    let sql = if unreadable {
        "ALTER TABLE accounts RENAME TO accounts_unreadable"
    } else {
        "ALTER TABLE accounts_unreadable RENAME TO accounts"
    };
    w.rt.call(move |r| r.connection().execute_batch(sql).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn disarm_needs_no_account_read_so_a_store_error_cannot_leave_real_money_armed() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    for wanted in [Some(account.id.clone()), None] {
        w.arm(&account.id, ARM_PHRASE).await.unwrap();
        accounts_unreadable(&w, true).await;
        let probe = account.id.clone();
        let read =
            w.rt.call(move |r| r.engine().store().get_account(&probe).is_err())
                .await
                .unwrap();
        assert!(
            read,
            "the account read must fail for this test to mean anything"
        );
        w.rt.call(move |r| r.disarm(wanted.as_deref()))
            .await
            .unwrap();
        accounts_unreadable(&w, false).await;
        assert_eq!(w.statuses().await[0]["armed"], false);
    }
    w.rt.shutdown().await;
}

#[tokio::test]
async fn stop_all_disarms_real_accounts_even_when_the_account_read_fails() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    accounts_unreadable(&w, true).await;
    let (status, body) = w.send("POST", "/api/agents/stop-all", None).await;
    accounts_unreadable(&w, false).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.statuses().await[0]["armed"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn disarm_route_clears_arming_even_when_the_account_read_fails_and_unknown_ids_stay_404() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    accounts_unreadable(&w, true).await;
    let (status, _) = w
        .send(
            "POST",
            &format!("/api/exchange/okx/{}/disarm", account.id),
            None,
        )
        .await;
    accounts_unreadable(&w, false).await;
    assert_ne!(status, 200);
    assert_eq!(w.statuses().await[0]["armed"], false);
    let (status, body) = w.send("POST", "/api/exchange/okx/nope/disarm", None).await;
    assert_eq!((status, body), (404, json!({"error": "Unknown account"})));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn stop_all_disarms_even_when_stopping_agents_fails() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        r.connection()
            .execute_batch(
                "CREATE TRIGGER refuse_agent_update BEFORE UPDATE ON agents                  BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
    })
    .await
    .unwrap();
    w.rt.call(|r| r.set_playing(true)).await.unwrap();
    let (status, _) = w.send("POST", "/api/agents/stop-all", None).await;
    assert_ne!(status, 200);
    assert_eq!(w.statuses().await[0]["armed"], false);
    // The replay stops too.
    assert!(!w.rt.call(|r| r.replay_state().playing).await.unwrap());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn lost_sync_pauses_every_agent_and_retries_a_failed_pause_without_new_toasts() {
    let w = World::new().await;
    // Pauses at the first failed sync, as before the grace period existed.
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let agent = w.agent_on(&account.id, "AUTO").await;
        let id = agent.clone();
        w.rt.call(move |r| r.start_agent(&id).unwrap())
            .await
            .unwrap();
        ids.push(agent);
    }
    // Only the first agent's update is refused; the others must still be paused.
    let first = ids[0].clone();
    w.rt.call(move |r| {
        r.connection()
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_one BEFORE UPDATE ON agents WHEN OLD.id='{first}'                  BEGIN SELECT RAISE(ABORT, 'refused'); END"
            ))
            .unwrap();
    })
    .await
    .unwrap();
    let mut events = w.rt.subscribe();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    assert!(w.agent(&ids[0]).await.running);
    assert!(!w.agent(&ids[1]).await.running);
    assert!(!w.agent(&ids[2]).await.running);
    assert_eq!(toasts(&mut events).len(), 1);
    // The store recovers; a later failed sync finishes the pause, quietly.
    w.rt.call(|r| {
        r.connection()
            .execute_batch("DROP TRIGGER refuse_one")
            .unwrap()
    })
    .await
    .unwrap();
    w.rt.sync_exchanges().await.unwrap();
    assert!(!w.agent(&ids[0]).await.running);
    assert_eq!(w.agent(&ids[0]).await.status, "PAUSED");
    assert!(toasts(&mut events).is_empty());
    w.rt.shutdown().await;
}

/// A lost-sync pause that keeps failing to write leaves the agent stored as running. Once sync is
/// back, the live tick must still not run its scheduled cycle, which would trade on an account the
/// owner was told had its agents paused.
#[tokio::test(start_paused = true)]
async fn an_agent_whose_lost_sync_pause_is_still_owed_is_not_scheduled() {
    let w = World::new().await;
    // Pauses at the first failed sync, as before the grace period existed.
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
        // Only the pause is refused; the cycle's own status writes still go through.
        r.connection()
            .execute_batch(
                "CREATE TRIGGER refuse_pause BEFORE UPDATE ON agents WHEN NEW.running=0
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
    })
    .await
    .unwrap();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    w.rt.sync_exchanges().await.unwrap();
    assert_eq!(w.statuses().await[0]["healthy"], true);
    assert!(w.agent(&agent).await.running);

    let placed = w.placed();
    let id = agent.clone();
    w.rt.call(move |r| {
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=0 WHERE id=?",
                rusqlite::params![id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.placed(), placed);
    w.rt.shutdown().await;
}

/// The owed pause belongs to the account, not the session: connecting the account anew and
/// arming it again does not let the agent that was never paused trade.
#[tokio::test(start_paused = true)]
async fn an_owed_lost_sync_pause_survives_connecting_the_account_anew() {
    let w = World::new().await;
    // Pauses at the first failed sync, as before the grace period existed.
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
        r.connection()
            .execute_batch(
                "CREATE TRIGGER refuse_pause BEFORE UPDATE ON agents WHEN NEW.running=0
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
    })
    .await
    .unwrap();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    assert!(w.agent(&agent).await.running);

    let placed = w.placed();
    let id = agent.clone();
    w.rt.call(move |r| {
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=0 WHERE id=?",
                rusqlite::params![id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(w.placed(), placed);
    w.rt.shutdown().await;
}

// ---- restart ----------------------------------------------------------------------------------

#[tokio::test]
async fn forgets_exchange_credentials_and_arming_on_restart_and_never_writes_them_to_disk() {
    let mut w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    w.place(&account.id).await;
    for value in CREDS {
        assert!(!w.file_holds(value), "{value} on disk");
    }

    w.restart().await;
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], false);
    assert_eq!(status["armed"], false);
    let id = account.id.clone();
    let error =
        w.rt.call(move |r| r.execution_target(&id).map(|_| ()))
            .await
            .unwrap()
            .unwrap_err();
    assert!(contains(&error, "not connected"));
    let a = w.agent(&agent).await;
    assert!(!a.running);
    assert_eq!(a.status, "PAUSED");
    let error = w.can_run(&agent).await.unwrap_err();
    assert_eq!(error.message(), "OKX is not connected to OKX");

    let reconnected = w.connect("OKX_LIVE").await;
    assert_eq!(reconnected.id, account.id);
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true);
    assert_eq!(status["armed"], false);
    w.rt.shutdown().await;
}

// ---- master password --------------------------------------------------------------------------

async fn enable(w: &World) {
    w.rt.enable_vault(PASSWORD.into()).await.unwrap();
}

async fn scrub(w: &World) {
    w.rt.call(|r| mochi_store::scrub(r.connection()).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn saves_okx_keys_only_on_request_sealed_and_reconnects_them_on_unlock_without_arming() {
    let mut w = World::new().await;
    let error = w.connect_with("OKX_LIVE", true).await.unwrap_err();
    assert_eq!(
        error.message(),
        "Set a master password and unlock it to save OKX keys"
    );
    assert!(w.okx.state().calls.is_empty());
    assert_eq!(w.placed(), 0);

    enable(&w).await;
    let account = w.connect_with("OKX_LIVE", true).await.unwrap();
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["saved"].clone(), status["armed"].clone()),
        (json!(true), json!(true))
    );
    scrub(&w).await;
    for value in CREDS {
        assert!(!w.file_holds(value), "{value} on disk");
    }

    w.restart().await;
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(false), json!(true))
    );
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.status, VaultStatus::Unlocked);
    assert!(outcome.failed.is_empty());
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true);
    assert_eq!(status["armed"], false);
    assert_eq!(status["saved"], true);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn still_refuses_a_saved_key_that_gained_withdrawal_permission() {
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    w.okx.state().perm = "read_only,withdraw,trade".into();
    let mut events = w.rt.subscribe();
    let (status, body) = w
        .send(
            "POST",
            "/api/vault/unlock",
            Some(json!({"password": PASSWORD})),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"status": "UNLOCKED", "failed": ["OKX"]}));
    assert_eq!(w.statuses().await[0]["connected"], false);
    assert!(toasts(&mut events).contains(&(
        ToastLevel::Error,
        "OKX: could not reconnect to OKX. This API key has withdrawal permission. Create a key without it."
            .to_string()
    )));
    w.rt.shutdown().await;
}

/// A reconnect the exchange refuses logs the refusal's code, which tells a key bound to another
/// IP from a deleted one, and never the exchange's message. The owner's toast keeps the message.
#[tokio::test]
async fn a_refused_reconnect_logs_its_code_and_not_its_message() {
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(mochi_server::operation_log::OperationLog::open(logs.path(), -1).unwrap());
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    // Restarted by hand, not by `World::restart`, to give the new runtime the log.
    w.rt.shutdown().await;
    let okx = w.okx.clone();
    let plugin = okx_plugin::source(move || okx_plugin::trading_options(&okx));
    let opened = log.clone();
    w.rt = boot_with_options(&w.path, &w.seen, &w.answer, Some(plugin), |options| {
        options.operation_logs = Some(opened);
    });
    w.okx.state().refuse_all = Some(mochi_okx::fake::Refusal::new(
        "50110",
        "IP 203.0.113.7 is not whitelisted",
    ));
    let mut events = w.rt.subscribe();
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.failed, ["OKX"]);
    log.flush().await;
    let text = std::fs::read_to_string(logs.path().join("logs").join("latest.log")).unwrap();
    assert!(
        text.contains("exchange reconnect failed (okx): refused by the exchange, code 50110"),
        "{text}"
    );
    assert!(!text.contains("203.0.113.7"), "{text}");
    assert!(toasts(&mut events).contains(&(
        ToastLevel::Error,
        "OKX: could not reconnect to OKX. OKX 50110: IP 203.0.113.7 is not whitelisted".to_string()
    )));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn ip_refused_on_reconnect() {
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    w.okx.state().refuse_all = Some(mochi_okx::fake::Refusal::new(
        "50110",
        "Your IP 198.51.100.4 is not included in your API key's IP whitelist.",
    ));
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(outcome.failed, ["OKX"]);
    let notes = w.rt.call(|r| r.desktop_notes(0)).await.unwrap();
    let titles: Vec<&str> = notes.iter().map(|n| n.title.as_str()).collect();
    let refused: Vec<_> = notes
        .iter()
        .filter(|n| n.title == "OKX refused the key's IP address")
        .collect();
    assert_eq!(refused.len(), 1, "{titles:?}");
    assert!(
        refused[0].body.contains("198.51.100.4"),
        "{:?}",
        refused[0].body
    );
    assert!(
        notes.iter().any(|n| n.title.contains("reconnect")),
        "{titles:?}"
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn unlock_skips_saved_keys_of_accounts_already_connected() {
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    // Connected by hand while locked, then unlocked: no second connect.
    w.connect("OKX_LIVE").await;
    let configs = |w: &World| {
        w.okx
            .state()
            .calls
            .iter()
            .filter(|c| c.ends_with("/account/config"))
            .count()
    };
    let before = configs(&w);
    let outcome = w.rt.unlock(PASSWORD.into()).await.unwrap();
    assert!(outcome.failed.is_empty());
    assert_eq!(configs(&w), before);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn forgets_saved_okx_keys_on_disconnect_or_when_reconnected_without_saving() {
    let w = World::new().await;
    enable(&w).await;
    let account = w.connect_with("OKX_DEMO", true).await.unwrap();
    w.connect("OKX_DEMO").await;
    assert_eq!(w.statuses().await[0]["saved"], false);
    w.connect_with("OKX_DEMO", true).await.unwrap();
    assert_eq!(w.statuses().await[0]["saved"], true);
    w.rt.call(move |r| r.disconnect_exchange(&account.id).unwrap())
        .await
        .unwrap();
    assert_eq!(w.statuses().await[0]["saved"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn keeps_saved_okx_keys_when_reconnected_by_hand_while_locked() {
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    w.restart().await;
    assert_eq!(
        w.rt.call(|r| r.vault_status().unwrap()).await.unwrap(),
        VaultStatus::Locked
    );
    w.connect("OKX_LIVE").await;
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(true), json!(true))
    );

    w.restart().await;
    w.rt.unlock(PASSWORD.into()).await.unwrap();
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true);
    assert_eq!(status["saved"], true);
    assert_eq!(status["armed"], false);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn turning_it_off_deletes_saved_okx_keys() {
    let mut w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_DEMO", true).await.unwrap();
    w.rt.disable_vault(PASSWORD.into()).await.unwrap();
    assert_eq!(w.statuses().await[0]["saved"], false);
    w.restart().await;
    assert_eq!(
        w.rt.call(|r| r.vault_status().unwrap()).await.unwrap(),
        VaultStatus::Off
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn a_connect_still_out_on_okx_when_the_account_is_disconnected_leaves_it_disconnected() {
    let w = World::new().await;
    enable(&w).await;
    let account = w.connect_with("OKX_DEMO", true).await.unwrap();
    let hold = w.okx.hold_next("GET", "/account/config");
    let (again, ()) = tokio::join!(w.connect_with("OKX_DEMO", true), async {
        hold.reached().await;
        let id = account.id.clone();
        w.rt.call(move |r| r.disconnect_exchange(&id).unwrap())
            .await
            .unwrap();
        hold.release();
    });
    assert!(again
        .unwrap_err()
        .message()
        .contains("disconnected or had its saved key changed while connecting to OKX"));
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(false), json!(false))
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn accounts_disconnected_during_the_unlock_reconnect_stay_disconnected_and_forgotten() {
    let mut w = World::new().await;
    enable(&w).await;
    let live = w.connect_with("OKX_LIVE", true).await.unwrap();
    let demo = w.connect_with("OKX_DEMO", true).await.unwrap();
    w.restart().await;
    let mut events = w.rt.subscribe();
    // The first reconnect is held on OKX while the owner disconnects both accounts: the one in
    // flight, and the one still waiting its turn.
    let hold = w.okx.hold_next("GET", "/account/config");
    let (outcome, ()) = tokio::join!(w.rt.unlock(PASSWORD.into()), async {
        hold.reached().await;
        for id in [live.id.clone(), demo.id.clone()] {
            w.rt.call(move |r| r.disconnect_exchange(&id).unwrap())
                .await
                .unwrap();
        }
        hold.release();
    });
    let outcome = outcome.unwrap();
    assert_eq!(outcome.status, VaultStatus::Unlocked);
    assert!(outcome.failed.is_empty());
    for status in w.statuses().await {
        assert_eq!(
            (status["connected"].clone(), status["saved"].clone()),
            (json!(false), json!(false)),
            "{}",
            status["venue"]
        );
    }
    assert!(toasts(&mut events)
        .iter()
        .all(|(_, message)| !message.contains("could not reconnect")));
    w.rt.shutdown().await;
}

/// The owner connects by hand and arms while the unlock reconnect of the same account is held on
/// OKX. The reconnect then finishes, but never replaces the owner's session (which would reset
/// the arming) or brings back the saved key the owner chose to forget.
#[tokio::test]
async fn a_manual_connect_and_arm_during_the_unlock_reconnect_keep_the_owners_session_and_key() {
    for remember in [false, true] {
        let mut w = World::new().await;
        enable(&w).await;
        let live = w.connect_with("OKX_LIVE", true).await.unwrap();
        w.restart().await;
        let mut events = w.rt.subscribe();
        let hold = w.okx.hold_next("GET", "/account/config");
        let (outcome, ()) = tokio::join!(w.rt.unlock(PASSWORD.into()), async {
            hold.reached().await;
            w.connect_with("OKX_LIVE", remember).await.unwrap();
            w.arm(&live.id, ARM_PHRASE).await.unwrap();
            hold.release();
        });
        let outcome = outcome.unwrap();
        assert!(outcome.failed.is_empty(), "remember {remember}");
        let status = &w.statuses().await[0];
        assert_eq!(status["connected"], true, "remember {remember}");
        assert_eq!(status["armed"], true, "remember {remember}");
        assert_eq!(status["saved"], remember, "remember {remember}");
        assert!(toasts(&mut events)
            .iter()
            .all(|(_, message)| !message.contains("could not reconnect")));
        w.rt.shutdown().await;
    }
}

/// A connect refused at registration, because the owner disconnected the account during its
/// first sync, leaves the account's limits as they were.
#[tokio::test]
async fn a_connect_refused_at_registration_leaves_the_accounts_limits_as_they_were() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let id = account.id.clone();
    w.rt.call(move |r| r.disconnect_exchange(&id).unwrap())
        .await
        .unwrap();
    let limits = |rt: RuntimeHandle| {
        let id = account.id.clone();
        async move {
            rt.call(move |r| {
                r.engine()
                    .store()
                    .get_account(&id)
                    .unwrap()
                    .unwrap()
                    .live_limits
                    .unwrap()
            })
            .await
            .unwrap()
        }
    };
    let before = limits(w.rt.clone()).await;
    let mut input: OkxConnectInput = validate::parse_body(
        Schema::OkxConnect,
        &json!({
            "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
            "name": "OKX", "environment": "OKX_LIVE", "remember": false,
        }),
    )
    .unwrap();
    input.limits.max_quote_age_sec = before.max_quote_age_sec + 1.0;
    let hold = w.okx.hold_next("GET", "/account/balance");
    let (again, ()) = tokio::join!(w.rt.connect_okx(input, None), async {
        hold.reached().await;
        let id = account.id.clone();
        w.rt.call(move |r| r.disconnect_exchange(&id).unwrap())
            .await
            .unwrap();
        hold.release();
    });
    assert!(again
        .unwrap_err()
        .message()
        .contains("while connecting to OKX"));
    assert_eq!(limits(w.rt.clone()).await, before);
    assert_eq!(w.statuses().await[0]["connected"], false);
    w.rt.shutdown().await;
}

/// A connect asked to save its key under one master password, still out on OKX while the owner
/// resets the vault and sets a new password, saves nothing: the key is never sealed under a vault
/// the box was not ticked for. It still connects.
#[tokio::test]
async fn a_connect_out_on_okx_across_a_vault_reset_and_new_password_saves_no_key() {
    let w = World::new().await;
    enable(&w).await;
    let hold = w.okx.hold_next("GET", "/account/config");
    let (connected, ()) = tokio::join!(w.connect_with("OKX_DEMO", true), async {
        hold.reached().await;
        w.rt.reset_vault(mochi_server::runtime::VAULT_RESET_PHRASE.into())
            .await
            .unwrap();
        w.rt.enable_vault("another password".into()).await.unwrap();
        hold.release();
    });
    assert!(connected
        .unwrap_err()
        .message()
        .contains("the key was not saved"));
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(true), json!(false))
    );
    w.rt.shutdown().await;
}

#[tokio::test]
async fn manual_reconnect_restores_a_deferred_exit_that_had_not_reached_dispatch() {
    reconnect_restores_deferred_exit(false).await;
}

#[tokio::test]
async fn manual_reconnect_retries_restoring_an_unsent_exit_after_a_store_failure() {
    reconnect_restores_deferred_exit(true).await;
}

async fn reconnect_restores_deferred_exit(fail_first: bool) {
    let w = World::new().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.okx.state().rest_limit_orders = true;
    let (status, entry) = w
        .send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account.id, "clientOrderId": "reconnect-staged-exit",
                "symbol": "BTCUSDT", "side": "BUY", "type": "LIMIT", "price": "74500",
                "quantity": "0.001", "leverage": 3, "stopLoss": "74000", "takeProfit": "78000",
            })),
        )
        .await;
    assert_eq!(status, 200, "{entry}");
    let id = format!("{}:deferred:tp", entry["order"]["id"].as_str().unwrap());
    w.okx.state().fill_resting();
    let early_reads: Vec<_> = (0..3)
        .map(|_| w.okx.hold_next("GET", "/account/positions"))
        .collect();
    let before_dispatch = w.okx.hold_next("GET", "/account/positions");
    let (old_sync, ()) = tokio::join!(w.rt.sync_exchanges(), async {
        let timeout = Duration::from_secs(2);
        for hold in early_reads {
            tokio::time::timeout(timeout, hold.reached()).await.unwrap();
            hold.release();
        }
        tokio::time::timeout(timeout, before_dispatch.reached())
            .await
            .unwrap();
        let staged_id = id.clone();
        let reason =
            w.rt.call(move |r| {
                r.engine()
                    .store()
                    .get_order(&staged_id)
                    .unwrap()
                    .unwrap()
                    .reject_reason
            })
            .await
            .unwrap()
            .unwrap();
        assert!(reason.contains("submission started"));
        if fail_first {
            let trigger = format!(
                "CREATE TRIGGER refuse_exit_restore BEFORE UPDATE ON orders
                 WHEN OLD.id = '{id}' BEGIN SELECT RAISE(ABORT, 'exit restore refused'); END"
            );
            w.rt.call(move |r| r.connection().execute_batch(&trigger).unwrap())
                .await
                .unwrap();
            // Let the entry's pending invalidation flush before observing this reconnect.
            tokio::time::sleep(Duration::from_millis(400)).await;
            let mut events = w.rt.subscribe();
            let error = w.connect_with("OKX_LIVE", false).await.unwrap_err();
            assert!(
                error.message().contains("exit restore refused"),
                "{error:?}"
            );
            assert!(w.okx.state().algo_placed.is_empty());
            assert_eq!(w.statuses().await[0]["connected"], false);
            tokio::time::timeout(timeout, async {
                loop {
                    if let ServerEvent::Invalidate { topics } = events.recv().await.unwrap() {
                        if topics.contains(&Topic::Exchange) {
                            break;
                        }
                    }
                }
            })
            .await
            .expect("reconnect failure should publish the disconnected state");
            w.rt.call(|r| {
                r.connection()
                    .execute_batch("DROP TRIGGER refuse_exit_restore")
                    .unwrap()
            })
            .await
            .unwrap();
        }
        assert_eq!(w.connect("OKX_LIVE").await.id, account.id);
        assert!(w.okx.state().algo_placed.is_empty());
        w.rt.sync_exchanges().await.unwrap();
        assert_eq!(w.okx.state().algo_placed.len(), 1);
        // The old read now sees a mismatch and attempts to restore its former intent.
        w.okx
            .state()
            .position
            .as_mut()
            .unwrap()
            .insert("tradeId".into(), json!("2"));
        before_dispatch.release();
    });
    old_sync.unwrap();
    assert_eq!(w.okx.state().algo_placed.len(), 1);
    let confirmed =
        w.rt.call(move |r| {
            r.engine()
                .store()
                .get_order(&id)
                .unwrap()
                .unwrap()
                .exchange_order_id
        })
        .await
        .unwrap();
    assert!(confirmed.is_some());
    w.rt.shutdown().await;
}

#[tokio::test]
async fn manual_reconnect_waits_until_registration_to_send_deferred_protection() {
    let w = World::new().await;
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.okx.state().rest_limit_orders = true;
    let (status, result) = w
        .send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account.id, "clientOrderId": "reconnect-deferred",
                "symbol": "BTCUSDT", "side": "BUY", "type": "LIMIT", "price": "74500",
                "quantity": "0.001", "leverage": 3, "stopLoss": "74000", "takeProfit": "78000",
            })),
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["order"]["status"], "OPEN");
    w.okx.state().fill_resting();
    let old_history = w.okx.hold_next("GET", "/trade/fills");
    let (old_sync, ()) = tokio::join!(w.rt.sync_exchanges(), async {
        tokio::time::timeout(Duration::from_secs(2), old_history.reached())
            .await
            .unwrap();
        let reconnected = w.connect("OKX_LIVE").await;
        assert_eq!(reconnected.id, account.id);
        assert!(w.okx.state().algo_placed.is_empty());
        old_history.release();
    });
    old_sync.unwrap();
    assert!(w.okx.state().algo_placed.is_empty());
    w.rt.sync_exchanges().await.unwrap();
    assert_eq!(w.okx.state().algo_placed.len(), 1);
    w.rt.shutdown().await;
}

/// A sync still out on OKX when the owner connects the account anew must not write what it read
/// over the new session's rows: here its late answer says the entry is still resting, after the
/// new session has recorded it filled.
#[tokio::test]
async fn a_sync_of_a_replaced_session_never_writes_over_the_new_sessions_orders() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.okx.state().rest_limit_orders = true;
    let request: OrderRequest = serde_json::from_value(json!({
        "accountId": account.id, "clientOrderId": uuid::Uuid::new_v4().to_string(),
        "symbol": "BTCUSDT", "side": "BUY", "type": "LIMIT", "price": "74500",
        "quantity": "0.001", "leverage": 3, "stopLoss": "74000",
    }))
    .unwrap();
    let engine = w.rt.execution(&account.id).await.unwrap();
    let placed = engine.place_order(request).await.unwrap();
    assert_eq!(placed.order.status, mochi_domain::OrderStatus::Open);
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let resting = {
        let state = w.okx.state();
        let (key, row) = state.orders.iter().last().unwrap();
        (key.clone(), row.clone())
    };

    let hold = w.okx.hold_next("GET", "/trade/order");
    let mut events = w.rt.subscribe();
    let (synced, ()) = tokio::join!(w.rt.sync_exchanges(), async {
        hold.reached().await;
        w.okx.state().fill_resting();
        w.connect("OKX_LIVE").await;
        // The old session's lookup was answered before the fill, and arrives only now.
        w.okx
            .state()
            .orders
            .insert(resting.0.clone(), resting.1.clone());
        hold.release();
    });
    synced.unwrap();
    let id = placed.order.id.clone();
    let row =
        w.rt.call(move |r| r.engine().store().get_order(&id).unwrap().unwrap())
            .await
            .unwrap();
    assert_eq!(row.status, mochi_domain::OrderStatus::Filled);
    // The old session's refused sync is not the new session's: its agents keep running, and
    // nothing says sync was lost.
    assert!(w.agent(&agent).await.running);
    assert_eq!(w.statuses().await[0]["healthy"], true);
    assert!(toasts(&mut events)
        .iter()
        .all(|(_, message)| !message.contains("lost sync")));
    w.rt.shutdown().await;
}

#[tokio::test]
async fn reconnect_keeps_reduce_only_exit_available_when_okx_protection_reads_fail() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    assert!(w.agent(&agent).await.running);
    {
        let mut okx = w.okx.state();
        okx.algo_lookup_down = true;
        okx.position = Some(
            json!({
                "instId": "BTC-USDT-SWAP", "pos": "0.1", "avgPx": "75000", "markPx": "75000",
                "upl": "0", "lever": "3", "liqPx": "50000", "margin": "10", "mgnMode": "isolated",
                "posSide": "net", "tradeId": "1",
            })
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    let again = w.connect("OKX_LIVE").await;
    assert_eq!(again.id, account.id);
    let statuses = w.statuses().await;
    assert_eq!(statuses[0]["connected"], true);
    assert_eq!(statuses[0]["healthy"], false);
    assert_eq!(statuses[0]["armed"], false);
    assert!(!w.agent(&agent).await.running);
    for action in ["start", "resume"] {
        let (status, result) = w
            .send("POST", &format!("/api/agents/{agent}/{action}"), None)
            .await;
        assert_eq!(status, 400, "{result}");
        assert!(!w.agent(&agent).await.running);
    }
    w.rt.sync_exchanges().await.unwrap();
    assert!(!w.agent(&agent).await.running);
    let (_, positions) = w
        .send(
            "GET",
            &format!("/api/accounts/{}/positions", account.id),
            None,
        )
        .await;
    assert_eq!(positions[0]["symbol"], "BTCUSDT");
    assert_eq!(positions[0]["side"], "LONG");
    assert!(positions[0]["id"].as_str().is_some_and(|id| !id.is_empty()));
    let placed = w.placed();
    let (status, result) = w
        .send(
            "POST",
            &format!("/api/positions/{}/BTCUSDT/close", account.id),
            Some(json!({ "fraction": 1, "clientOrderId": "degraded-close", "positionId": positions[0]["id"] })),
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["order"]["status"], "FILLED");
    assert_eq!(result["order"]["reduceOnly"], true);
    assert_eq!(w.placed(), placed + 1);
    assert!(w.okx.state().position.is_none());
    w.okx.state().algo_lookup_down = false;
    w.rt.sync_exchanges().await.unwrap();
    let (status, result) = w
        .send("POST", &format!("/api/agents/{agent}/resume"), None)
        .await;
    assert_eq!(status, 200, "{result}");
    assert!(w.agent(&agent).await.running);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn reconnect_keeps_an_unanswered_market_target_and_allows_manual_exit() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let result = w.place(&account.id).await;
    let mut target: mochi_domain::Order = serde_json::from_value(result["order"].clone()).unwrap();
    target.id = format!("{}:deferred:tp", target.id);
    target.client_order_id = target.id.clone();
    target.side = mochi_domain::OrderSide::Sell;
    target.reduce_only = true;
    target.close_position = false;
    target.order_type = mochi_domain::OrderType::Market;
    target.trigger_price = Some("78000".into());
    target.status = mochi_domain::OrderStatus::Open;
    target.filled_quantity = "0".into();
    target.avg_fill_price = None;
    target.exchange_order_id = None;
    target.reject_reason = Some("Awaiting confirmation: OKX 50004".into());
    let target_id = target.id.clone();
    w.rt.call(move |r| r.engine().store().insert_order(&target).unwrap())
        .await
        .unwrap();
    w.okx.state().lookup_error_code = Some("50001".into());

    assert_eq!(w.connect("OKX_LIVE").await.id, account.id);
    assert_eq!(w.statuses().await[0]["healthy"], false);
    let (_, positions) = w
        .send(
            "GET",
            &format!("/api/accounts/{}/positions", account.id),
            None,
        )
        .await;
    assert_eq!(positions[0]["side"], "LONG");
    let placed = w.placed();
    let (status, result) = w.send("POST", &format!("/api/positions/{}/BTCUSDT/close", account.id), Some(json!({
        "fraction": 1, "clientOrderId": "manual-after-unknown-target", "positionId": positions[0]["id"]
    }))).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(w.placed(), placed + 1);
    assert!(w.okx.state().position.is_none());
    let target =
        w.rt.call(move |r| r.engine().store().get_order(&target_id).unwrap().unwrap())
            .await
            .unwrap();
    assert_eq!(target.status, mochi_domain::OrderStatus::Open);
    w.rt.shutdown().await;
}

/// A reconnect whose new limits cannot be saved changes nothing: the old session stays
/// connected with its agents and limits, so its positions can still be closed through it.
#[tokio::test]
async fn a_reconnect_that_cannot_save_its_limits_keeps_the_current_session() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| r.start_agent(&id).unwrap())
        .await
        .unwrap();
    let id = account.id.clone();
    let limits = move |w: &World| {
        let id = id.clone();
        let rt = w.rt.clone();
        async move {
            rt.call(move |r| {
                r.engine()
                    .store()
                    .get_account(&id)
                    .unwrap()
                    .unwrap()
                    .live_limits
                    .unwrap()
            })
            .await
            .unwrap()
        }
    };
    let before = limits(&w).await;
    let mut input: OkxConnectInput = validate::parse_body(
        Schema::OkxConnect,
        &json!({
            "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
            "name": "OKX", "environment": "OKX_LIVE", "remember": false,
        }),
    )
    .unwrap();
    input.limits.max_quote_age_sec = before.max_quote_age_sec + 1.0;
    let hold = w.okx.hold_next("GET", "/account/balance");
    let (again, ()) = tokio::join!(w.rt.connect_okx(input, None), async {
        tokio::time::timeout(std::time::Duration::from_secs(2), hold.reached())
            .await
            .unwrap();
        w.rt.call(|r| {
            r.connection()
                .execute_batch(
                    "CREATE TRIGGER refuse_profile BEFORE UPDATE OF live_limits ON accounts
                     BEGIN SELECT RAISE(ABORT, 'profile refused'); END",
                )
                .unwrap()
        })
        .await
        .unwrap();
        hold.release();
    });
    assert!(again.is_err());
    assert_eq!(w.statuses().await[0]["connected"], true);
    assert_eq!(w.statuses().await[0]["armed"], true);
    assert_eq!(limits(&w).await, before);
    assert!(w.agent(&agent).await.running);

    let (_, positions) = w
        .send(
            "GET",
            &format!("/api/accounts/{}/positions", account.id),
            None,
        )
        .await;
    let placed = w.placed();
    let (status, result) = w
        .send(
            "POST",
            &format!("/api/positions/{}/BTCUSDT/close", account.id),
            Some(json!({ "fraction": 1, "clientOrderId": "close-after-failed-reconnect", "positionId": positions[0]["id"] })),
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(w.placed(), placed + 1);
    assert!(w.okx.state().position.is_none());
    w.rt.shutdown().await;
}

/// An OKX position is only read back on sync: the agent's own order shows there one sync later
/// and does not wake it, while a stop that fills on OKX does, on the sync that sees it.
#[tokio::test(start_paused = true)]
async fn a_position_closed_on_okx_runs_the_agent_on_the_sync_that_sees_it() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = w.agent_on(&account.id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        // Far in the future, so only a position change runs it.
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    let calls = || w.seen.lock().unwrap().len();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    assert!(w.okx.state().position.is_some());
    *w.answer.lock().unwrap() = decision("HOLD", 74_250.0, None);
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(5500)).await;
        w.rt.call(|_| ()).await.unwrap();
    }
    assert_eq!(calls(), 1, "its own order");

    // The stop filled on OKX: the position is gone on the next sync.
    w.okx.state().position = None;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    w.rt.call(|_| ()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(calls(), 2);
    let last =
        w.rt.call(move |r| {
            let records =
                mochi_store::rows::list_decisions(r.connection(), Some(&agent), 1).unwrap();
            serde_json::from_str::<Value>(records[0].get()).unwrap()
        })
        .await
        .unwrap();
    assert_eq!(last["trigger"], "POSITION_CHANGE");
    assert_eq!(last["outcome"], "HOLD", "{last}");
    tokio::time::sleep(Duration::from_millis(11_000)).await;
    w.rt.call(|_| ()).await.unwrap();
    assert_eq!(calls(), 2, "one run per change");
    w.rt.shutdown().await;
}

/// A running OKX agent whose next scheduled run is far away, so only a position change runs it.
async fn waiting_okx_agent(w: &World, account_id: &str) -> String {
    let agent = w.agent_on(account_id, "AUTO").await;
    let id = agent.clone();
    w.rt.call(move |r| {
        r.start_agent(&id).unwrap();
        r.connection()
            .execute(
                "UPDATE agents SET next_run_at=? WHERE id=?",
                rusqlite::params![i64::MAX, id],
            )
            .unwrap();
    })
    .await
    .unwrap();
    agent
}

/// One live tick with its sync, and the cycle it may start.
async fn sync_tick(w: &World) {
    tokio::time::sleep(Duration::from_millis(5500)).await;
    w.rt.call(|_| ()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    w.rt.call(|_| ()).await.unwrap();
}

async fn last_trigger(w: &World, agent: &str) -> Value {
    let agent = agent.to_string();
    w.rt.call(move |r| {
        let records = mochi_store::rows::list_decisions(r.connection(), Some(&agent), 1).unwrap();
        serde_json::from_str::<Value>(records[0].get()).unwrap()["trigger"].clone()
    })
    .await
    .unwrap()
}

/// An entry that fills and is stopped out on OKX before any sync sees it is flat both times, yet
/// it changed: the agent still runs.
#[tokio::test(start_paused = true)]
async fn an_okx_entry_stopped_out_before_the_next_sync_still_runs_the_agent() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    let agent = waiting_okx_agent(&w, &account.id).await;
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "EXECUTED", "{record}");
    w.okx.state().position = None;
    *w.answer.lock().unwrap() = decision("HOLD", 74_250.0, None);
    sync_tick(&w).await;
    assert_eq!(w.seen.lock().unwrap().len(), 2);
    assert_eq!(last_trigger(&w, &agent).await, "POSITION_CHANGE");
    sync_tick(&w).await;
    assert_eq!(w.seen.lock().unwrap().len(), 2);
    w.rt.shutdown().await;
}

/// A refused order moved nothing, so a close by the owner right after it still runs the agent.
#[tokio::test(start_paused = true)]
async fn a_refused_okx_order_does_not_hide_the_owners_close() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.place(&account.id).await;
    w.rt.sync_exchanges().await.unwrap();
    let agent = waiting_okx_agent(&w, &account.id).await;
    sync_tick(&w).await;
    assert_eq!(
        w.seen.lock().unwrap().len(),
        0,
        "a position it finds on start is no change"
    );
    *w.answer.lock().unwrap() = decision("CLOSE", 74_250.0, None);
    w.okx.state().reject_next = Some(mochi_okx::fake::Refusal::new("51008", "Refused"));
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["outcome"], "ORDER_REJECTED", "{record}");
    *w.answer.lock().unwrap() = decision("HOLD", 74_250.0, None);
    w.okx.state().position = None;
    sync_tick(&w).await;
    assert_eq!(w.seen.lock().unwrap().len(), 2);
    assert_eq!(last_trigger(&w, &agent).await, "POSITION_CHANGE");
    w.rt.shutdown().await;
}

// ---- the OKX plugin ---------------------------------------------------------------------------

/// The plugin's output, which drops every line once OKX holds more than `placed` orders.
struct DropAfterPlacement {
    inner: tokio::io::DuplexStream,
    okx: Arc<FakeOkx>,
    placed: usize,
}

impl tokio::io::AsyncWrite for DropAfterPlacement {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.okx.state().placed.len() > self.placed {
            return std::task::Poll::Ready(Ok(buf.len()));
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The OKX plugin, whose first run panics as soon as OKX has applied an order, before its answer
/// leaves the plugin. Every later run is the plain plugin.
fn dies_on_first_order(okx: &Arc<FakeOkx>) -> PluginSource {
    let okx = okx.clone();
    let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    PluginSource::InProcess(Arc::new(move |input, output| {
        let options = okx_plugin::trading_options(&okx);
        let input = tokio::io::BufReader::new(input);
        if starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            return Box::pin(mochi_exchange_okx::serve(input, output, options));
        }
        let okx = okx.clone();
        Box::pin(async move {
            let placed = okx.state().placed.len();
            let output = DropAfterPlacement {
                inner: output,
                okx: okx.clone(),
                placed,
            };
            let applied = async {
                while okx.state().placed.len() == placed {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                () = mochi_exchange_okx::serve(input, output, options) => {}
                () = applied => panic!("the OKX plugin crashed with an order in flight"),
            }
        })
    }))
}

/// What the engine is told when the plugin dies with an order OKX applied: `Unknown`, never
/// `Invalid` or a rejection, which is what makes it look the order up instead of resending it.
#[tokio::test]
async fn an_order_lost_in_a_plugin_crash_is_unknown() {
    use mochi_exchange::venue::{
        VenueAdapter, VenueError, VenueMarginMode, VenueOrderType, VenuePlaceOrder,
    };
    use mochi_plugin_host::{PluginVenue, RestartPolicy, Supervisor};

    let okx = FakeOkx::new();
    let supervisor = Arc::new(Supervisor::new(
        dies_on_first_order(&okx),
        Arc::new(|text: &str| text.to_string()),
        RestartPolicy::default(),
    ));
    let credentials = [
        ("api_key", API_KEY),
        ("secret_key", SECRET_KEY),
        ("passphrase", PASSPHRASE),
    ]
    .map(|(name, value)| (name.to_string(), zeroize::Zeroizing::new(value.to_string())))
    .into();
    let venue = PluginVenue::open(
        supervisor,
        mochi_exchange_okx::manifest(),
        mochi_domain::Environment::Demo,
        credentials,
    )
    .await
    .unwrap();
    let order = VenuePlaceOrder {
        symbol: "BTCUSDT".into(),
        margin_mode: VenueMarginMode::Isolated,
        side: mochi_domain::OrderSide::Buy,
        order_type: VenueOrderType::Market,
        size: "1".into(),
        client_order_id: venue.client_order_id("ord_1"),
        price: None,
        reduce_only: None,
        attached_algos: None,
    };
    assert_eq!(
        venue.place_order(order).await,
        Err(VenueError::Unknown("The OKX plugin stopped".into()))
    );
    assert_eq!(okx.state().placed.len(), 1);
}

#[tokio::test]
async fn plugin_restart_resolves_unknown_order_by_lookup() {
    let w = World::with_plugin(|okx| Some(dies_on_first_order(okx))).await;
    let account = w.connect("OKX_DEMO").await;
    // OKX applies the order and its answer is lost; the plugin then dies before it replies.
    w.okx.state().lose_next_response = true;
    let result = w.place(&account.id).await;

    // The restarted plugin found the order by its client id; nothing was sent twice.
    assert_eq!(w.placed(), 1);
    let calls = w.okx.state().calls.clone();
    let placements: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| *call == "POST /api/v5/trade/order")
        .collect();
    assert_eq!(placements.len(), 1, "{calls:?}");
    let placed_at = placements[0].0;
    assert!(
        calls[placed_at + 1..]
            .iter()
            .any(|call| call == "GET /api/v5/trade/order"),
        "looked up after the restart: {calls:?}"
    );
    assert_eq!(result["order"]["status"], "FILLED", "{result}");
    assert!(result["order"]["exchangeOrderId"].is_string(), "{result}");
    assert_eq!(result["duplicate"], false, "{result}");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn okx_accounts_list_without_plugin() {
    let w = World::with_plugin(|_| None).await;
    // An OKX account an upgrade left behind, with an order in its history.
    let account = PaperAccount {
        id: "acct_okx".into(),
        name: "Main".into(),
        source: DataSource::Live,
        venue: AccountVenue::okx_live(),
        market_exchange: None,
        exchange_uid: Some("42".into()),
        master_uid: None,
        group_label: None,
        live_limits: None,
        is_demo: false,
        initial_balance: "100".into(),
        wallet_balance: "0".into(),
        used_margin: "0".into(),
        realized_pnl: "0".into(),
        fees_paid: "0".into(),
        funding_paid: "0".into(),
        config: default_account_config(),
        created_at: 1,
    };
    let row = account.clone();
    w.rt.call(move |r| {
        r.engine().store().insert_account(&row).unwrap();
        r.connection()
            .execute_batch(
                "INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,
                   leverage,reduce_only,close_position,status,filled_quantity,reserved_margin,
                   created_at,updated_at) VALUES
                   ('o_1','acct_okx','c1','BTCUSDT','BUY','MARKET','1',1,0,0,'FILLED','1','0',
                   8,8)",
            )
            .unwrap();
    })
    .await
    .unwrap();

    let (status, body) = w.send("GET", "/api/accounts", None).await;
    assert_eq!(status, 200);
    let listed = body
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "acct_okx")
        .expect("the OKX account is listed")
        .clone();
    assert_eq!(listed["venue"], "OKX_LIVE");
    let (status, orders) = w.send("GET", "/api/accounts/acct_okx/orders", None).await;
    assert_eq!(status, 200);
    assert_eq!(orders[0]["id"], "o_1", "{orders}");
    let (status, _) = w
        .send("GET", "/api/accounts/acct_okx/closed-positions", None)
        .await;
    assert_eq!(status, 200);
    let (status, _) = w.send("GET", "/api/arena", None).await;
    assert_eq!(status, 200);

    let error = w.connect_with("OKX_LIVE", false).await.unwrap_err();
    assert_eq!(
        (error.status().as_u16(), error.message()),
        (
            400,
            "Needs the OKX plugin. Install it in Settings > Exchanges."
        )
    );
    assert!(w.okx.state().calls.is_empty(), "nothing was sent to OKX");
    assert_eq!(
        w.rt.call(|r| r.plugins().state(&ExchangeId::okx()))
            .await
            .unwrap(),
        mochi_server::runtime::PluginStatus::NotInstalled
    );

    // The replay still plays.
    let before = w.rt.replay_state().await.unwrap().now.unwrap();
    w.rt.step_replay(1).await.unwrap();
    let after = w.rt.replay_state().await.unwrap().now.unwrap();
    assert_eq!(after - before, 60_000);
    w.rt.shutdown().await;
}

/// Installed plugins load by the owner's record: an approved one is ready (not started), an
/// unapproved one is not installed, and one whose files fail the check under the record's key is
/// invalid, with the reason.
#[tokio::test]
async fn installed_plugins_load_by_their_record() {
    use mochi_plugin_host::package::{Package, Trust, TARGET};
    use mochi_plugin_host::test_signer::{package_bytes, TestKey};
    use mochi_plugin_host::Installer;
    use mochi_server::runtime::{ExchangePlugins, PluginStatus};
    use mochi_store::PluginRecord;

    let dir = tempfile::tempdir().unwrap();
    let installer = Arc::new(Installer::new(dir.path()));
    let key = TestKey::generate();
    let manifest = serde_json::to_string(&mochi_exchange_okx::manifest()).unwrap();
    let bytes = package_bytes(&key, &manifest, b"standing in for the plugin", TARGET);
    let package = Package::parse(&bytes).unwrap();
    let verified = installer
        .verify(&package, Trust::Publisher(&key.public_key_text()))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let approved = PluginRecord {
        id: "okx".into(),
        version: installed.version.clone(),
        publisher_key: key.public_key_text(),
        official: false,
        enabled: true,
        approved_at: Some(1),
    };
    let okx = ExchangeId::okx();
    let load = |record: &PluginRecord| {
        ExchangePlugins::new(Some(installer.clone()), std::slice::from_ref(record), &[])
    };

    let plugins = load(&approved);
    assert_eq!(plugins.state(&okx), PluginStatus::Stopped);
    assert_eq!(plugins.manifest(&okx).unwrap().name, "OKX");

    let unapproved = PluginRecord {
        approved_at: None,
        ..approved.clone()
    };
    assert_eq!(load(&unapproved).state(&okx), PluginStatus::NotInstalled);
    let disabled = PluginRecord {
        enabled: false,
        ..approved.clone()
    };
    assert_eq!(load(&disabled).state(&okx), PluginStatus::NotInstalled);
    // The record's key decides, not the one saved beside the files.
    let official = PluginRecord {
        official: true,
        ..approved.clone()
    };
    assert!(matches!(
        load(&official).state(&okx),
        PluginStatus::Invalid { .. }
    ));

    let exe = installed.dir.join(if cfg!(windows) {
        "plugin.exe"
    } else {
        "plugin"
    });
    // Another version on disk than the one approved.
    let other_version = PluginRecord {
        version: "9.9.9".into(),
        ..approved.clone()
    };
    let plugins = load(&other_version);
    let problem = format!(
        "Version {} is installed, but 9.9.9 was approved",
        installed.version
    );
    assert_eq!(
        plugins.state(&okx),
        PluginStatus::Invalid {
            problem: problem.clone()
        }
    );
    assert_eq!(
        plugins.venue(&okx).err().unwrap().message(),
        format!("The OKX plugin cannot start: {problem}")
    );
    // Through a runtime started on that record and folder: the feed says why it is down.
    let db = mochi_store::open_in_memory().unwrap();
    mochi_store::upsert_plugin(&db, &other_version).unwrap();
    let mut options = RuntimeOptions::with_live_feed(db);
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.plugins_dir = Some(dir.path().to_path_buf());
    let rt = RuntimeHandle::start(options).unwrap();
    let feeds = rt.call(|r| r.feeds()).await.unwrap();
    assert_eq!(
        feeds[1].detail.as_deref(),
        Some(format!("The OKX plugin cannot start: {problem}").as_str())
    );
    rt.shutdown().await;

    // The executable is hashed before each start, not while loading: a changed one loads, and
    // its start is refused with the reason.
    std::fs::write(&exe, b"something else").unwrap();
    let plugins = load(&approved);
    assert_eq!(plugins.state(&okx), PluginStatus::Stopped);
    let (supervisor, _) = plugins.venue(&okx).unwrap();
    assert!(supervisor.link().await.is_err());
    assert_eq!(
        plugins.state(&okx),
        PluginStatus::Invalid {
            problem: "The plugin file does not match its signature".into()
        }
    );
}

/// The sealed saved key is Node's `SavedOkxCredentials`, byte for byte.
#[tokio::test]
async fn the_saved_okx_key_keeps_its_format() {
    let w = World::new().await;
    enable(&w).await;
    let account = w.connect_with("OKX_LIVE", true).await.unwrap();
    let saved = w.rt.open_saved_key_for_test(&account.id).await.unwrap();
    assert_eq!(
        saved,
        format!(
            r#"{{"apiKey":"{API_KEY}","secretKey":"{SECRET_KEY}","passphrase":"{PASSPHRASE}","environment":"OKX_LIVE"}}"#
        )
    );
    w.rt.shutdown().await;
}

/// A connect without every field the plugin asks for is refused before anything is sent.
#[tokio::test]
async fn a_connect_missing_a_credential_field_is_refused() {
    let w = World::new().await;
    let fields = [("api_key", API_KEY), ("secret_key", SECRET_KEY)]
        .into_iter()
        .map(|(name, value)| (name.to_string(), zeroize::Zeroizing::new(value.to_string())))
        .collect();
    let input = mochi_server::runtime::ExchangeConnect {
        name: "OKX".into(),
        environment: AccountVenue::okx_live(),
        fields,
        limits: default_live_limits(),
        remember: false,
    };
    let error = w.rt.connect_exchange(input, None).await.unwrap_err();
    assert_eq!(error.message(), "Passphrase is missing");
    assert!(w.okx.state().calls.is_empty(), "nothing was sent to OKX");
    w.rt.shutdown().await;
}

// ---- removing the plugin while trading -------------------------------------------------------

/// Applies the first order it is armed for on the fake, then never answers it: the order is on
/// OKX, and its answer is still out when the plugin goes away.
struct HangAfterOrder {
    okx: Arc<dyn mochi_okx::Transport>,
    armed: std::sync::atomic::AtomicBool,
    applied: Arc<tokio::sync::Notify>,
}

impl mochi_okx::Transport for HangAfterOrder {
    fn send(
        &self,
        request: mochi_okx::HttpRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<mochi_okx::HttpReply, String>> {
        let order = request.method == "POST" && request.url.ends_with("/trade/order");
        let reply = self.okx.send(request);
        if !(order && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst)) {
            return reply;
        }
        let applied = self.applied.clone();
        Box::pin(async move {
            let _ = reply.await;
            applied.notify_one();
            std::future::pending().await
        })
    }
}

/// The order `client_id` on `account`, as the store holds it.
async fn stored_order(w: &World, account: &str, client_id: &'static str) -> Option<Value> {
    let account = account.to_string();
    w.rt.call(move |r| {
        r.engine()
            .store()
            .get_order_by_client_id(&account, client_id)
            .unwrap()
            .map(|order| serde_json::to_value(order).unwrap())
    })
    .await
    .unwrap()
}

/// An order already on OKX when the owner removes the plugin is neither lost nor sent again:
/// once the plugin is back and the account reconnects, it is found by its client id.
#[tokio::test]
async fn an_order_out_when_the_plugin_is_removed_resolves_by_lookup() {
    let applied = Arc::new(tokio::sync::Notify::new());
    let mut hang = None;
    let w = World::with_plugin(|okx| {
        let transport = Arc::new(HangAfterOrder {
            okx: okx.transport(),
            armed: false.into(),
            applied: applied.clone(),
        });
        hang = Some(transport.clone());
        Some(okx_plugin::source(move || {
            mochi_exchange_okx::OkxPluginOptions {
                trade_base: Some(okx_plugin::TRADE_BASE.into()),
                trade_transport: Some(transport.clone()),
                ..Default::default()
            }
        }))
    })
    .await;
    let hang = hang.unwrap();
    let account = w.connect("OKX_DEMO").await;
    hang.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let request: OrderRequest = serde_json::from_value(json!({
        "accountId": account.id, "clientOrderId": "out-when-removed",
        "symbol": "BTCUSDT", "side": "BUY", "type": "MARKET", "quantity": "0.001",
        "leverage": 3, "stopLoss": "74000",
    }))
    .unwrap();
    let engine = w.rt.execution(&account.id).await.unwrap();
    let placing = tokio::spawn(async move { engine.place_order(request).await });
    applied.notified().await;
    assert_eq!(w.placed(), 1);

    let (status, body) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!((status, body), (200, json!({ "ok": true })));
    // The call in flight ends without its answer; nothing is resent for it.
    let outcome = tokio::time::timeout(Duration::from_secs(10), placing)
        .await
        .expect("the order call ends once the plugin is gone")
        .unwrap();
    assert!(outcome.is_err(), "no outcome is invented: {outcome:?}");
    assert_eq!(w.statuses().await[0]["connected"], false);
    assert!(
        stored_order(&w, &account.id, "out-when-removed")
            .await
            .is_some(),
        "the order that was sent is kept"
    );

    // Back, and reconnected: the order is resolved by lookup.
    let okx = w.okx.clone();
    w.rt.set_plugin_for_test(
        "okx",
        okx_plugin::source(move || okx_plugin::trading_options(&okx)),
        mochi_exchange_okx::manifest(),
    )
    .await
    .unwrap();
    let again = w.connect("OKX_DEMO").await;
    assert_eq!(again.id, account.id);
    let order = stored_order(&w, &account.id, "out-when-removed")
        .await
        .expect("the order is still there");
    assert_eq!(order["status"], "FILLED", "{order}");
    assert!(order["exchangeOrderId"].is_string(), "{order}");
    assert_eq!(w.placed(), 1, "placed on OKX exactly once");
    let calls = w.okx.state().calls.clone();
    let placements = calls
        .iter()
        .filter(|call| *call == "POST /api/v5/trade/order")
        .count();
    assert_eq!(placements, 1, "{calls:?}");
    w.rt.shutdown().await;
}

/// A connect still out on the old plugin when it is removed is refused when it comes back, and
/// registers no session.
#[tokio::test]
async fn a_connect_out_when_its_plugin_is_removed_is_refused() {
    let w = World::new().await;
    // The connect is held once its checks on OKX are done, before it writes the account, so
    // the removal runs entirely between the two, and stopping the plugin cuts no call short.
    let (reached, release) = w.rt.hold_next_connect_for_test().await.unwrap();
    let connecting = tokio::spawn({
        let rt = w.rt.clone();
        async move { rt.connect_okx(connect_input("OKX_LIVE", false), None).await }
    });
    reached.await.unwrap();
    let removed = send_to(w.state.clone(), "DELETE", "/api/exchange-plugins/okx").await;
    assert_eq!(removed, (200, json!({ "ok": true })));
    release.send(()).unwrap();
    let refused = connecting.await.unwrap().unwrap_err();
    assert!(
        refused
            .message()
            .contains("the OKX plugin was changed while connecting"),
        "{}",
        refused.message()
    );
    assert!(w
        .statuses()
        .await
        .iter()
        .all(|status| status["connected"] == false));
    w.rt.shutdown().await;
}

/// Removing the plugin ends the session but keeps the key the owner saved.
#[tokio::test]
async fn removing_the_plugin_keeps_the_saved_key() {
    let w = World::new().await;
    enable(&w).await;
    w.connect_with("OKX_LIVE", true).await.unwrap();
    assert_eq!(w.statuses().await[0]["saved"], true);
    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(false), json!(true))
    );
    w.rt.shutdown().await;
}

/// Installing the plugin while unlocked reconnects the accounts whose keys the owner saved,
/// through every connect check, and never arms a real one: arming takes the typed phrase.
#[tokio::test]
async fn installing_the_plugin_while_unlocked_reconnects_saved_keys_without_arming() {
    use mochi_plugin_host::package::TARGET;
    use mochi_plugin_host::test_signer::{package_bytes, TestKey};

    let official = TestKey::generate();
    let w = World::with_boot(|path, seen, answer, okx| {
        let okx = okx.clone();
        let official = official.public_key_text();
        // No plugin yet. Once one is installed, it runs here, trading on the fake OKX.
        boot_with_options(path, seen, answer, None, move |options| {
            options.official_key = Some(official);
            options.installed_sources.insert(
                "okx".into(),
                okx_plugin::source(move || okx_plugin::trading_options(&okx)),
            );
        })
    })
    .await;
    let package = package_bytes(
        &official,
        &serde_json::to_string(&mochi_exchange_okx::manifest()).unwrap(),
        b"standing in for the OKX plugin",
        TARGET,
    );
    let upload = |bytes: Vec<u8>| {
        let state = w.state.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/api/exchange-plugins/upload")
                .header("host", HOST)
                .header("authorization", format!("Bearer {}", state.token))
                .header("content-type", "application/octet-stream")
                .body(Body::from(bytes))
                .unwrap();
            app(state).oneshot(request).await.unwrap().status().as_u16()
        }
    };

    assert_eq!(upload(package.clone()).await, 200);
    enable(&w).await;
    let account = w.connect_with("OKX_LIVE", true).await.unwrap();
    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    let status = &w.statuses().await[0];
    assert_eq!(
        (status["connected"].clone(), status["saved"].clone()),
        (json!(false), json!(true))
    );

    let mut events = w.rt.subscribe();
    assert_eq!(upload(package.clone()).await, 200);
    let status = &w.statuses().await[0];
    assert_eq!(status["accountId"], account.id.as_str());
    assert_eq!(status["connected"], true, "{status}");
    assert_eq!(status["armed"], false, "{status}");
    assert_eq!(status["saved"], true, "{status}");
    assert!(toasts(&mut events)
        .iter()
        .all(|(_, message)| !message.contains("could not reconnect")));

    // An install that fails puts the earlier plugin back, and its accounts with it.
    w.rt.call(|r| {
        r.connection()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON exchange_plugins
                 BEGIN SELECT RAISE(FAIL, 'refused'); END",
            )
            .unwrap();
    })
    .await
    .unwrap();
    assert_ne!(upload(package).await, 200);
    let status = &w.statuses().await[0];
    assert_eq!(status["connected"], true, "{status}");
    assert_eq!(status["armed"], false, "{status}");
    w.rt.shutdown().await;
}

fn btc_position(pos: &str) -> serde_json::Map<String, Value> {
    json!({
        "instId": "BTC-USDT-SWAP", "pos": pos, "avgPx": "60000", "markPx": "60000",
        "upl": "0", "lever": "3", "liqPx": "40000", "margin": "10", "mgnMode": "isolated",
    })
    .as_object()
    .unwrap()
    .clone()
}

fn wording(locale: &str, open_long: &str, close_long: &str, only_if_unset: bool) -> Value {
    json!({
        "wording": {
            "locale": locale, "long": "L", "short": "S",
            "openLong": open_long, "openShort": "OS", "closeLong": close_long, "closeShort": "CS",
            "rise": "#6fd6ae", "fall": "#f58a9e",
        },
        "onlyIfUnset": only_if_unset,
    })
}

const DISCORD_URL: &str = "https://discord.com/api/webhooks/1/secret-webhook-token";

#[tokio::test]
async fn position_changes_and_lost_syncs_are_sent_to_notification_channels() {
    let w = World::new().await;
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/discord",
            Some(json!({ "url": DISCORD_URL })),
        )
        .await;
    assert_eq!(status, 200);
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    w.set_grace(0).await;
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    idle_agent(&w, &account.id).await;
    // The first sync only records what is open.
    w.okx.state().position = Some(btc_position("1"));
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().position = Some(btc_position("3"));
    w.rt.sync_exchanges().await.unwrap();
    // The owner picks Chinese in the app: later messages follow it. A page that only opens in
    // another language does not change it back.
    for (locale, open_long, close_long, only_if_unset) in [
        ("zh-Hant", "開多", "平多", false),
        ("en", "OPEN LONG", "CLOSE LONG", true),
    ] {
        let (status, _) = w
            .send(
                "PUT",
                "/api/settings/notifications/wording",
                Some(wording(locale, open_long, close_long, only_if_unset)),
            )
            .await;
        assert_eq!(status, 204);
    }
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/wording",
            Some(wording("zh-Hant", "", "平多", false)),
        )
        .await;
    assert_eq!(status, 400);
    w.okx.state().position = None;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    let texts: Vec<String> = sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    assert!(sent.lock().unwrap().iter().all(|(c, _)| c == "discord"));
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert!(
        texts[0].starts_with("BTCUSDT position changed\n"),
        "{texts:?}"
    );
    assert!(texts[0].contains("\nSide: LONG\nSize: "), "{texts:?}");
    assert!(texts[1].starts_with("平多 BTCUSDT\n帳戶: "), "{texts:?}");
    assert!(texts[2].starts_with("與 OKX 失去同步\n"), "{texts:?}");
    assert!(texts.iter().all(|t| !t.contains("secret-webhook-token")));
    w.rt.shutdown().await;
}

/// A BTC long as OKX names one: its id, when it was opened and when it last changed.
fn named_position(pos_id: &str, opened_at: i64) -> serde_json::Map<String, Value> {
    let mut position = btc_position("3");
    position.insert("posId".into(), json!(pos_id));
    position.insert("cTime".into(), json!(opened_at.to_string()));
    position.insert("uTime".into(), json!(opened_at.to_string()));
    position
}

/// OKX's record of that long, closed 2 h 15 min later.
fn closed_record(pos_id: &str, opened_at: i64, realized: &str) -> serde_json::Map<String, Value> {
    json!({
        "instId": "BTC-USDT-SWAP", "posId": pos_id, "cTime": opened_at.to_string(),
        "uTime": (opened_at + 8_100_000).to_string(), "realizedPnl": realized, "type": "2",
        "mgnMode": "isolated", "posSide": "net", "direction": "long", "openMaxPos": "3",
        "openAvgPx": "60000", "closeAvgPx": "60500", "pnl": "15", "fee": "-0.52",
        "fundingFee": "-0.01",
    })
    .as_object()
    .unwrap()
    .clone()
}

/// A connected OKX account whose long `p1` is open, with its Discord messages captured.
async fn watching_a_long(w: &World) -> (PaperAccount, Arc<Mutex<Vec<(String, String)>>>) {
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/discord",
            Some(json!({ "url": DISCORD_URL })),
        )
        .await;
    assert_eq!(status, 200);
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    let account = w.connect("OKX_LIVE").await;
    w.okx.state().position = Some(named_position("p1", 1_000));
    w.rt.sync_exchanges().await.unwrap();
    (account, sent)
}

/// The messages sent, once there is one, or none after 10 s.
async fn first_messages(sent: &Mutex<Vec<(String, String)>>) -> Vec<String> {
    for _ in 0..200 {
        let texts: Vec<_> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, t)| t.clone())
            .collect();
        if !texts.is_empty() {
            return texts;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Vec::new()
}

#[tokio::test]
async fn a_close_alert_carries_what_the_exchange_says_it_made() {
    let w = World::new().await;
    let (account, sent) = watching_a_long(&w).await;
    {
        let mut okx = w.okx.state();
        okx.position = None;
        okx.positions_history = vec![closed_record("p1", 1_000, "12.34")];
    }
    w.rt.sync_exchanges().await.unwrap();
    assert_eq!(
        first_messages(&sent).await,
        [format!(
            "CLOSE LONG BTCUSDT\nRealized PnL (after fees): +12.34 USDT\nAccount: {}\n\
             Exchange: OKX\nSize: 0.03\nEntry price: 60,000\nExit price: 60,500\nLeverage: 3x\n\
             Fees: 0.52 USDT\nFunding: -0.01 USDT\nHeld: 2h 15m",
            account.name
        )]
    );
    // The launcher shows the same, result first.
    let notes = w.rt.call(|r| r.desktop_notes(0)).await.unwrap();
    let note = notes.last().unwrap();
    assert_eq!(note.title, "CLOSE LONG BTCUSDT");
    assert!(
        note.body
            .starts_with("Realized PnL (after fees): +12.34 USDT · "),
        "{}",
        note.body
    );
    w.rt.shutdown().await;
}

/// OKX may write the record a little after the position is gone. The alert waits for it, is sent
/// once, and never takes the record of another position on the pair, or of a partial close.
#[tokio::test]
async fn a_close_alert_waits_for_its_own_record() {
    let w = World::new().await;
    let (_, sent) = watching_a_long(&w).await;
    let mut partly = closed_record("p1", 1_000, "5");
    partly.insert("type".into(), json!("1"));
    {
        let mut okx = w.okx.state();
        okx.position = None;
        okx.positions_history = vec![closed_record("p1", 500, "99"), partly];
    }
    w.rt.sync_exchanges().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(sent.lock().unwrap().is_empty(), "{:?}", sent.lock());
    w.okx.state().positions_history = vec![
        closed_record("p1", 500, "99"),
        closed_record("p1", 1_000, "-7.5"),
    ];
    let texts = first_messages(&sent).await;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        texts[0].contains("\nRealized PnL (after fees): -7.5 USDT\n"),
        "{texts:?}"
    );
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(sent.lock().unwrap().len(), 1, "sent once");
    w.rt.shutdown().await;
}

/// The alert still goes out when OKX never lists the close, and says what is missing.
#[tokio::test]
async fn a_close_alert_is_sent_without_a_result_that_never_comes() {
    let w = World::new().await;
    let (_, sent) = watching_a_long(&w).await;
    w.rt.call(|r| r.set_close_lookups_for_test(vec![Duration::ZERO, Duration::from_millis(20)]))
        .await
        .unwrap();
    w.okx.state().position = None;
    w.rt.sync_exchanges().await.unwrap();
    let texts = first_messages(&sent).await;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(!texts[0].contains("Realized PnL ("), "{texts:?}");
    assert!(texts[0].contains("\nEntry price: 60,000\n"), "{texts:?}");
    assert!(
        texts[0].ends_with("\nCould not get the realized PnL from OKX."),
        "{texts:?}"
    );
    w.rt.shutdown().await;
}

/// A read after a disconnect would open a new session with the owner's key, so the alert stops
/// looking and goes out as it is.
#[tokio::test]
async fn a_disconnected_account_is_not_read_for_its_close_alert() {
    let w = World::new().await;
    let (account, sent) = watching_a_long(&w).await;
    w.rt.call(|r| {
        r.set_close_lookups_for_test(vec![Duration::from_millis(200), Duration::from_millis(50)])
    })
    .await
    .unwrap();
    w.okx.state().position = None;
    w.rt.sync_exchanges().await.unwrap();
    w.rt.call(move |r| r.disconnect_exchange(&account.id).unwrap())
        .await
        .unwrap();
    let calls = w.okx.state().calls.len();
    let texts = first_messages(&sent).await;
    assert!(
        texts[0].ends_with("\nCould not get the realized PnL from OKX."),
        "{texts:?}"
    );
    assert_eq!(w.okx.state().calls.len(), calls, "nothing more was read");
    w.rt.shutdown().await;
}

/// An exit that came with its entry and is given up once the position is open changes nothing the
/// owner sees move, so it is told: once, with those that failed for the same reason together.
#[tokio::test]
async fn an_entrys_exits_that_could_not_be_placed_are_told_once() {
    let w = World::new().await;
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/discord",
            Some(json!({ "url": DISCORD_URL })),
        )
        .await;
    assert_eq!(status, 200);
    w.rt.suspend_periodic_okx_sync_for_test().await.unwrap();
    let account = w.connect("OKX_LIVE").await;
    w.arm(&account.id, ARM_PHRASE).await.unwrap();
    w.rt.sync_exchanges().await.unwrap();
    {
        let mut okx = w.okx.state();
        okx.rest_limit_orders = true;
        okx.reject_algo_if = Some(Box::new(|_| true));
    }
    let (status, entry) = w
        .send(
            "POST",
            "/api/orders",
            Some(json!({
                "accountId": account.id, "clientOrderId": "with-exits", "symbol": "BTCUSDT",
                "side": "BUY", "type": "LIMIT", "price": "74500", "quantity": "0.001",
                "leverage": 3, "stopLoss": "73350", "takeProfit": "78000",
                "trailingStop": {"kind": "RATIO", "callback": "0.01", "activationPrice": null},
            })),
        )
        .await;
    assert_eq!(status, 200, "{entry}");
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    w.okx.state().fill_resting();
    for _ in 0..3 {
        w.rt.sync_exchanges().await.unwrap();
    }
    let texts: Vec<String> = sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, text)| text.clone())
        .filter(|text| !text.starts_with("OPEN LONG"))
        .collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    let expected = format!(
        "BTCUSDT: exit not placed\nExits: Take profit, Trailing stop\nSide: LONG\n\
         Entry price: 75,000\nStop loss: 73,350\nAccount: {}\nExchange: OKX\n",
        account.name
    );
    assert!(texts[0].starts_with(&expected), "{texts:?}");
    w.rt.shutdown().await;
}

#[tokio::test]
async fn notification_events_can_be_turned_off() {
    let w = World::new().await;
    w.send(
        "PUT",
        "/api/settings/notifications/discord",
        Some(json!({ "url": DISCORD_URL })),
    )
    .await;
    let mut routing = all_on_routing();
    routing["positionChanged"]["discord"] = json!("off");
    let (status, body) = w
        .send("PUT", "/api/settings/notifications/routing", Some(routing))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["routing"]["positionChanged"]["discord"], "off");
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    w.connect("OKX_LIVE").await;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().position = Some(btc_position("1"));
    w.rt.sync_exchanges().await.unwrap();
    assert!(sent.lock().unwrap().is_empty());
    w.rt.shutdown().await;
}

/// Every event on, to every destination, unpinged: what an owner with nothing saved gets.
fn all_on_routing() -> Value {
    let on = json!({ "desktop": "on", "discord": "on" });
    json!({
        "agentPaused": on, "syncLost": on, "reconnectFailed": on, "positionChanged": on,
        "signalNew": on, "ipRefused": on,
        "pingDiscord": [], "lookupPublicIp": false,
    })
}

#[tokio::test]
async fn notification_routing_api() {
    let w = World::new().await;
    w.send(
        "PUT",
        "/api/settings/notifications/discord",
        Some(json!({ "url": DISCORD_URL })),
    )
    .await;
    let mut routing = all_on_routing();
    routing["syncLost"]["discord"] = json!("ping");
    routing["pingDiscord"] = json!(["111"]);
    let (status, body) = w
        .send(
            "PUT",
            "/api/settings/notifications/routing",
            Some(routing.clone()),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (_, read) = w.send("GET", "/api/settings/notifications", None).await;
    assert_eq!(read["routing"], routing);
    assert!(read.get("telegram").is_none() && read.get("telegramPrivate").is_none());
    let mut no_ids = routing.clone();
    no_ids["pingDiscord"] = json!([]);
    let (status, _) = w
        .send("PUT", "/api/settings/notifications/routing", Some(no_ids))
        .await;
    assert_eq!(status, 400);
    let (_, read) = w.send("GET", "/api/settings/notifications", None).await;
    assert_eq!(read["routing"], routing);
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/routing",
            Some(json!({ "nope": 1 })),
        )
        .await;
    assert_eq!(status, 400);
    let (status, _) = w
        .send("PUT", "/api/settings/notifications/events", Some(json!({})))
        .await;
    assert_eq!(status, 404);
    let mut quiet = all_on_routing();
    quiet["syncLost"]["discord"] = json!("off");
    w.send("PUT", "/api/settings/notifications/routing", Some(quiet))
        .await;
    let sent = w.rt.call(|r| r.capture_notifications()).await.unwrap();
    // No grace: the failed sync below is lost at once, so the routing is really asked.
    w.set_grace(0).await;
    w.connect("OKX_LIVE").await;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = true;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().down = false;
    // The lost sync reached the desktop and not Discord, whose delivery is off.
    let notes = w.rt.call(|r| r.desktop_notes(0)).await.unwrap();
    assert!(
        notes.iter().any(|n| n.title.starts_with("Lost sync with")),
        "{notes:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "{:?}",
        sent.lock().unwrap()
    );
    w.rt.shutdown().await;
}

/// Telegram is the integration plugin now: the built-in bot can no longer be saved, nor routed to.
#[tokio::test]
async fn the_built_in_telegram_bot_is_gone() {
    let w = World::new().await;
    let token = "123456:ABCdefGHIjklMNOpqrSTUvwxYZ0123456_-";
    let (status, _) = w
        .send(
            "PUT",
            "/api/settings/notifications/telegram",
            Some(json!({ "token": token, "chatId": "123456" })),
        )
        .await;
    assert_eq!(status, 404);
    let mut routing = all_on_routing();
    routing["syncLost"]["telegram"] = json!("on");
    let (status, _) = w
        .send("PUT", "/api/settings/notifications/routing", Some(routing))
        .await;
    assert_eq!(status, 400);
    w.rt.shutdown().await;
}

/// The launcher's notifications need no channel, and follow the same event choices.
#[tokio::test]
async fn desktop_notifications_need_no_channel() {
    let w = World::new().await;
    let read = |after: u64| format!("/api/notifications/desktop?after={after}");
    w.connect("OKX_LIVE").await;
    w.rt.sync_exchanges().await.unwrap();
    w.okx.state().position = Some(btc_position("1"));
    w.rt.sync_exchanges().await.unwrap();
    let (status, body) = w.send("GET", &read(0), None).await;
    assert_eq!(status, 200);
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["seq"], 1);
    assert_eq!(body[0]["title"], "OPEN LONG BTCUSDT");
    let (_, again) = w.send("GET", &read(0), None).await;
    assert_eq!(again, body);
    let (_, none) = w.send("GET", &read(1), None).await;
    assert_eq!(none, json!([]));
    let mut routing = all_on_routing();
    routing["positionChanged"]["desktop"] = json!("off");
    w.send("PUT", "/api/settings/notifications/routing", Some(routing))
        .await;
    w.okx.state().position = None;
    w.rt.sync_exchanges().await.unwrap();
    let (_, none) = w.send("GET", &read(1), None).await;
    assert_eq!(none, json!([]));
    let (_, test) = w.send("GET", "/api/notifications/desktop/test", None).await;
    assert_eq!(test["title"], "Test notification");
    let (_, none) = w.send("GET", &read(1), None).await;
    assert_eq!(none, json!([]));
    let (status, _) = w.send("GET", "/api/notifications/desktop", None).await;
    assert_eq!(status, 400);
    w.rt.shutdown().await;
}

#[tokio::test]
async fn notification_settings_never_show_secrets_and_refuse_other_hosts() {
    let w = World::new().await;
    let (status, body) = w.send("GET", "/api/settings/notifications", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["discord"], false);
    assert_eq!(body["locked"], false);
    for (path, input) in [
        (
            "discord",
            json!({ "url": "https://evil.example/api/webhooks/1/x" }),
        ),
        ("discord", json!({ "url": DISCORD_URL, "extra": 1 })),
    ] {
        let (status, _) = w
            .send(
                "PUT",
                &format!("/api/settings/notifications/{path}"),
                Some(input),
            )
            .await;
        assert_eq!(status, 400);
    }
    let (_, body) = w
        .send(
            "PUT",
            "/api/settings/notifications/discord",
            Some(json!({ "url": DISCORD_URL })),
        )
        .await;
    assert_eq!(body["discord"], true);
    let text = body.to_string();
    assert!(!text.contains("secret-webhook-token"), "{text}");
    // Secrets are redacted from any text the runtime sends out.
    let redacted =
        w.rt.call(move |r| r.redact(&format!("failed at {DISCORD_URL}")))
            .await
            .unwrap();
    assert!(!redacted.contains("secret-webhook-token"), "{redacted}");
    for channel in ["slack", "telegram"] {
        let (status, _) = w
            .send(
                "DELETE",
                &format!("/api/settings/notifications/{channel}"),
                None,
            )
            .await;
        assert_eq!(status, 404, "{channel}");
    }
    w.rt.shutdown().await;
}

/// The agent is shown the closed positions the Arena attributes to it: the one its own order
/// opened, and not the owner's. OKX's result is already after fees.
#[tokio::test]
async fn an_okx_agent_is_shown_the_positions_it_opened() {
    let w = World::new().await;
    let account = w.connect("OKX_LIVE").await;
    let agent = w.agent_on(&account.id, "SIGNAL").await;
    let (id, account_id) = (agent.clone(), account.id.clone());
    w.rt.call(move |r| {
        r.connection()
            .execute_batch(&format!(
                "UPDATE agents SET learn_from_trades=1, created_at=1 WHERE id='{id}';
                 INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,
                   leverage,reduce_only,close_position,status,filled_quantity,reserved_margin,
                   agent_id,created_at,updated_at) VALUES
                   ('o1','{account_id}','c1','BTCUSDT','SELL','MARKET','1',1,0,0,'FILLED','1','0',
                     '{id}',1000,1000);
                 INSERT INTO exchange_order_executions (order_id,trade_id,executed_at)
                   VALUES ('o1','1',1000);
                 INSERT INTO exchange_position_history
                   (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type,
                    opening_side) VALUES
                   ('{account_id}','p',1000,'BTC-USDT-SWAP',301000,'-0.0257','2','SELL'),
                   ('{account_id}','p',900000,'BTC-USDT-SWAP',960000,'5','2','BUY');"
            ))
            .unwrap();
    })
    .await
    .unwrap();
    let record = w.cycle(&agent, CycleTrigger::RunOnce).await;
    assert_eq!(record["pastTrades"]["closedTrades"], 1, "{record}");
    assert_eq!(
        record["pastTrades"]["recent"],
        json!([{"side": "SHORT", "minutesHeld": 5.0, "netPnl": "-0.0257"}])
    );
    let shown = w.seen.lock().unwrap().last().unwrap().clone();
    assert!(
        shown.contains(r#""recent":[{"minutesHeld":5,"netPnl":"-0.0257","side":"SHORT"}]"#)
            || shown.contains(r#""recent":[{"side":"SHORT","minutesHeld":5,"netPnl":"-0.0257"}]"#),
        "{shown}"
    );
    w.rt.shutdown().await;
}
