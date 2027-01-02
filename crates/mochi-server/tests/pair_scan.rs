//! Agents that choose their own pairs (AUTO).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use mochi_ai::{
    AiProvider, AiRequest, AiResponse, CompletionFuture, ProviderError, ProviderErrorCode,
    ProviderKind,
};
use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{
    default_instrument, default_risk_settings, AssetKind, Candle, DataSource, ExchangeId,
    FeedStatus, InstrumentSpecification, MarketSummary, Quote, ServerEvent, Timeframe, Topic,
};
use mochi_plugin_host::PluginSource;
use mochi_server::config::config_from;
use mochi_server::runtime::agents::CycleTrigger;
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::LiveFeed;
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::rows::{self, AutoPairs};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt;

#[path = "support/exchange_harness.rs"]
mod exchange_harness;

use exchange_harness::{add_agent, decision, send, wall_clock, OkxFeed};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// The agent's saved key, as `add_agent` saves it.
const KEY: &str = "agent-provider-key";

/// The requests a scan sends, in order.
const STEPS: [&str; 3] = ["market", "candles", "model"];

/// Holds or breaks one of [`STEPS`].
#[derive(Default)]
struct Gate {
    held: Mutex<&'static str>,
    panics: Mutex<&'static str>,
    waiting: AtomicUsize,
    go: Notify,
}

impl Gate {
    async fn pass(&self, step: &str) {
        // Read first: a panic that holds the lock would break every later request too.
        let panics = *self.panics.lock().unwrap();
        assert_ne!(panics, step, "told to panic");
        if *self.held.lock().unwrap() == step {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            self.go.notified().await;
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn hold(&self, step: &'static str) {
        *self.held.lock().unwrap() = step;
    }

    /// Waits until `n` requests are held.
    async fn reached(&self, n: usize) {
        until("a request to be held", async || {
            self.waiting.load(Ordering::SeqCst) == n
        })
        .await;
    }

    /// Lets the held requests go, and every later one.
    fn open(&self) {
        self.hold("");
        self.go.notify_waiters();
    }
}

async fn until(what: &str, ready: impl AsyncFn() -> bool) {
    for _ in 0..1_000 {
        if ready().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("waited too long for {what}");
}

type Told<T> = Mutex<Result<Vec<T>, String>>;

/// OKX's live data, which can be asked for the whole market. Every pair has [`OkxFeed`]'s price.
struct Market {
    gate: Arc<Gate>,
    whole: AtomicBool,
    rows: Told<MarketSummary>,
    contracts: Told<InstrumentSpecification>,
    /// How many closed candles a pair has, or why it has none. 60 when not here.
    candles: Mutex<HashMap<String, Result<usize, String>>>,
}

/// The pairs the market has, the most traded first. None of them is built in.
const PAIRS: [&str; 4] = ["SUIUSDT", "TONUSDT", "NEARUSDT", "APTUSDT"];

/// A row that passes the filter.
fn row(symbol: &str) -> MarketSummary {
    MarketSummary {
        symbol: symbol.into(),
        last: "70000".into(),
        bid: "69999".into(),
        ask: "70001".into(),
        open_24h: "68000".into(),
        high_24h: "71000".into(),
        low_24h: "67000".into(),
        turnover_24h: "50000000".into(),
        listed_at: Some(wall_clock() - 400 * DAY),
    }
}

impl Market {
    fn new(gate: Arc<Gate>) -> Market {
        let pairs = || PAIRS.into_iter().chain(["BTCUSDT"]);
        Market {
            gate,
            whole: AtomicBool::new(true),
            rows: Mutex::new(Ok(pairs().map(row).collect())),
            contracts: Mutex::new(Ok(pairs().map(spec).collect())),
            candles: Mutex::default(),
        }
    }

    /// Only these pairs pass the filter.
    fn only(&self, pairs: &[&str]) {
        *self.rows.lock().unwrap() = Ok(PAIRS
            .iter()
            .chain(&["BTCUSDT"])
            .map(|symbol| {
                let mut row = row(symbol);
                if !pairs.contains(symbol) {
                    row.turnover_24h = "1".into();
                }
                row
            })
            .collect());
    }
}

impl LiveFeed for Market {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        OkxFeed.get_quote(symbol)
    }
    fn status(&self) -> FeedStatus {
        OkxFeed.status()
    }
    fn candles<'a>(
        &'a self,
        symbol: &'a str,
        timeframe: Timeframe,
        limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async move {
            self.gate.pass("candles").await;
            let told = self.candles.lock().unwrap().get(symbol).cloned();
            let count = told.unwrap_or(Ok(60))?;
            let mut candles = OkxFeed.candles(symbol, timeframe, limit).await?;
            // The newest one is still open.
            let mut open = candles[59].clone();
            open.time += 15 * 60_000;
            open.closed = false;
            candles.drain(..60 - count);
            candles.push(open);
            Ok(candles)
        })
    }
    fn list_instruments(&self, _: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(async { self.contracts.lock().unwrap().clone() })
    }
    fn has_market_summary(&self) -> bool {
        self.whole.load(Ordering::SeqCst)
    }
    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        Box::pin(async {
            self.gate.pass("market").await;
            self.rows.lock().unwrap().clone()
        })
    }
}

/// The agents' model: `picks` to a scan, and HOLD to a cycle on every pair it is asked about.
struct Model {
    gate: Arc<Gate>,
    picks: Mutex<Result<String, ProviderError>>,
    /// Decisions other than HOLD, by pair.
    decisions: Mutex<HashMap<String, Value>>,
    scans: Mutex<Vec<AiRequest>>,
    cycles: Mutex<Vec<AiRequest>>,
}

impl Model {
    fn new(gate: Arc<Gate>) -> Model {
        Model {
            gate,
            picks: Mutex::new(Ok(picks(&["SUIUSDT", "TONUSDT", "NEARUSDT", "APTUSDT"]))),
            decisions: Mutex::default(),
            scans: Mutex::default(),
            cycles: Mutex::default(),
        }
    }

    fn picks(&self, symbols: &[&str]) {
        *self.picks.lock().unwrap() = Ok(picks(symbols));
    }

    /// How many scans and how many cycles asked it.
    fn asked(&self) -> (usize, usize) {
        let count = |list: &Mutex<Vec<AiRequest>>| list.lock().unwrap().len();
        (count(&self.scans), count(&self.cycles))
    }
}

/// An answer to a scan, best first.
fn picks(symbols: &[&str]) -> String {
    let picks: Vec<Value> = symbols
        .iter()
        .map(|symbol| json!({"symbol": symbol, "reason": format!("{symbol} suits")}))
        .collect();
    json!({ "picks": picks }).to_string()
}

impl AiProvider for Model {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            let text = if request.system.contains("\"picks\"") {
                self.scans.lock().unwrap().push(request.clone());
                self.gate.pass("model").await;
                self.picks.lock().unwrap().clone()?
            } else {
                self.cycles.lock().unwrap().push(request.clone());
                let decisions = self.decisions.lock().unwrap().clone();
                let hold = |symbol: &str| decision(symbol, "HOLD", None, None);
                let answers: Vec<Value> = asked_about(&request.user)
                    .into_iter()
                    .map(|s| decisions.get(&s).cloned().unwrap_or_else(|| hold(&s)))
                    .collect();
                if request.system.contains("\"decisions\"") {
                    json!({ "decisions": answers }).to_string()
                } else {
                    answers[0].to_string()
                }
            };
            Ok(AiResponse {
                text,
                input_tokens: Some(1_000.),
                output_tokens: Some(100.),
            })
        })
    }
}

/// The pairs a cycle's prompt has market data of.
fn asked_about(prompt: &str) -> Vec<String> {
    // A second try quotes the refused reply after the market data.
    let data = prompt.split("Your previous reply was refused").next();
    let entries = data.unwrap().split("{\"symbol\":\"").skip(1);
    entries
        .map(|entry| entry.split('"').next().unwrap().to_string())
        .collect()
}

/// A contract with SOLUSDT's rules.
fn spec(symbol: &str) -> InstrumentSpecification {
    let mut spec = default_instrument("SOLUSDT").unwrap();
    spec.symbol = symbol.into();
    spec
}

struct World {
    state: AppState,
    account: String,
    gate: Arc<Gate>,
    market: Arc<Market>,
    model: Arc<Model>,
}

fn auto() -> AutoPairs {
    AutoPairs {
        max_pairs: 3,
        scan_hours: 4,
        exclude: vec![],
        next_scan_at: None,
        failures: 0,
        leaving: vec![],
        problem: None,
    }
}

impl World {
    /// A runtime with live OKX data and agent `agent` on a paper account, choosing its pairs and
    /// having none yet.
    async fn new() -> World {
        World::with(|_| {}).await
    }

    async fn with(tweak: impl FnOnce(&mut RuntimeOptions)) -> World {
        let gate = Arc::new(Gate::default());
        let model = Arc::new(Model::new(gate.clone()));
        let market = Arc::new(Market::new(gate.clone()));
        let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
        options.live = market.clone();
        let provider = model.clone();
        options.provider_factory = Some(Arc::new(move |_, _| Ok(provider.clone())));
        tweak(&mut options);
        let rt = RuntimeHandle::start(options).unwrap();
        let mut config = config_from(|_| None);
        config.data_dir = std::path::PathBuf::from(".");
        let mut w = World {
            state: AppState::new(Arc::new(config), rt),
            account: String::new(),
            gate,
            market,
            model,
        };
        w.account = w.new_account("Main", DataSource::Live, None).await;
        add_agent(w.rt(), &w.account, &["BTCUSDT"], "AUTO").await;
        w.edit(|agent| {
            agent.auto_pairs = Some(auto());
            agent.set_pairs(vec![]);
        })
        .await;
        w
    }

    fn rt(&self) -> &RuntimeHandle {
        &self.state.runtime
    }

    async fn new_account(
        &self,
        name: &str,
        source: DataSource,
        exchange: Option<&'static str>,
    ) -> String {
        let name = name.to_string();
        self.rt()
            .call(move |r| {
                let args = CreateAccountArgs {
                    name,
                    source,
                    market_exchange: exchange.map(|id| ExchangeId::new(id).unwrap()),
                    initial_balance: None,
                    is_demo: None,
                    config: None,
                };
                r.engine_mut().create_account(args).unwrap().id
            })
            .await
            .unwrap()
    }

    async fn agent(&self) -> rows::Agent {
        let agent = self.rt().call(|r| r.require_agent("agent").unwrap());
        agent.await.unwrap()
    }

    async fn auto(&self) -> AutoPairs {
        self.agent().await.auto_pairs.unwrap()
    }

    /// Changes the stored agent.
    async fn edit(&self, change: impl FnOnce(&mut rows::Agent) + Send + 'static) {
        self.rt()
            .call(|r| {
                let mut agent = r.require_agent("agent").unwrap();
                change(&mut agent);
                rows::save_agent(r.connection(), &agent).unwrap();
            })
            .await
            .unwrap();
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = send(&self.state, method, path, body).await;
        assert_eq!(status, 200, "{method} {path}: {answer}");
        answer
    }

    /// The agent's pairs.
    async fn pairs(&self) -> Vec<String> {
        self.agent().await.symbols
    }

    /// A second agent, on `account`, that also chooses its own pairs and has `pairs`.
    async fn second_agent(&self, account: &str, pairs: &[&str]) {
        let account = account.to_string();
        let pairs: Vec<String> = pairs.iter().map(|s| s.to_string()).collect();
        self.rt()
            .call(move |r| {
                let mut agent = r.require_agent("agent").unwrap();
                agent.id = "second".into();
                agent.name = "Second".into();
                agent.account_id = account;
                agent.set_pairs(pairs);
                rows::insert_agent(r.connection(), &agent).unwrap();
            })
            .await
            .unwrap();
    }

    /// Runs the agent once by hand: its first decision, or why there is none.
    async fn run(&self) -> Result<Value, String> {
        self.trigger(CycleTrigger::RunOnce).await
    }

    async fn trigger(&self, trigger: CycleTrigger) -> Result<Value, String> {
        let ran = self.rt().run_cycle("agent", trigger).await;
        ran.map(|record| record.unwrap())
            .map_err(|e| e.message().to_string())
    }

    /// Starts the agent, whose first cycle comes with the next tick, and waits for its end.
    async fn start(&self) {
        self.rt()
            .call(|r| r.start_agent("agent"))
            .await
            .unwrap()
            .unwrap();
        until("the agent's first cycle", async || {
            let due = self.agent().await.next_run_at.unwrap();
            due > wall_clock() && !self.busy().await
        })
        .await;
    }

    async fn busy(&self) -> bool {
        self.rt().call(|r| r.is_agent_busy("agent")).await.unwrap()
    }

    /// The agent's scans, newest first.
    async fn scans(&self) -> Vec<Value> {
        self.rt()
            .call(|r| rows::list_pair_scans(r.connection(), "agent", 50).unwrap())
            .await
            .unwrap()
            .into_iter()
            .map(|body| serde_json::from_str(body.get()).unwrap())
            .collect()
    }

    /// OKX's pairs that an agent added, and whether each is on the list.
    async fn added(&self) -> Vec<String> {
        self.rt()
            .call(|r| {
                let okx = ExchangeId::okx();
                let added = r.agent_added(&okx).to_vec();
                assert!(added.iter().all(|symbol| r.offers_on(&okx, symbol)));
                added
            })
            .await
            .unwrap()
    }

    /// An order of the owner's, or of `agent`: at the market, or resting at `price`.
    async fn order(&self, symbol: &str, price: Option<&str>, agent: Option<&'static str>) {
        let body = json!({
            "accountId": self.account, "clientOrderId": format!("{symbol}-{price:?}"),
            "symbol": symbol, "side": "BUY",
            "type": if price.is_some() { "LIMIT" } else { "MARKET" },
            "quantity": "0.01", "price": price, "leverage": 2,
        });
        let placed = self.ok("POST", "/api/orders", Some(body)).await;
        if let Some(agent) = agent {
            let id = placed["order"]["id"].as_str().unwrap().to_string();
            self.rt()
                .call(move |r| {
                    let sql = "UPDATE orders SET agent_id=? WHERE id=?";
                    r.connection().execute(sql, [agent, id.as_str()]).unwrap();
                })
                .await
                .unwrap();
        }
    }

    /// Gives the agent `pairs`, each on OKX's list as the agent's own addition.
    async fn has(&self, pairs: &'static [&'static str]) {
        self.rt()
            .call(move |r| {
                let mut agent = r.require_agent("agent").unwrap();
                agent.set_pairs(pairs.iter().map(|s| s.to_string()).collect());
                rows::save_agent(r.connection(), &agent).unwrap();
                for symbol in pairs {
                    r.take_pair(&ExchangeId::okx(), &spec(symbol)).unwrap();
                }
            })
            .await
            .unwrap();
    }

    /// The agent form's body for an agent on `account` that chooses its own pairs.
    fn form(&self, account: &str) -> Value {
        json!({
            "name": "agent", "providerId": "provider", "model": "test", "timeframe": "15m",
            "strategy": "test", "accountId": account, "risk": default_risk_settings(),
            "intervalSec": 900, "executionMode": "AUTO",
            "autoPairs": {"maxPairs": 3, "scanHours": 4, "exclude": []},
        })
    }

    async fn save(&self, body: &Value) -> Value {
        self.ok("PUT", "/api/agents/agent", Some(body.clone()))
            .await
    }
}

#[tokio::test]
async fn an_agent_with_no_pairs_is_shown_everywhere() {
    let w = World::new().await;
    w.rt()
        .call(|r| {
            let scan = json!({"id":"scan_1","agentId":"agent","ts":1,"estimatedCost":"0.25"});
            rows::insert_pair_scan(r.connection(), &scan).unwrap();
        })
        .await
        .unwrap();
    let agent = w.ok("GET", "/api/agents", None).await[0].clone();
    assert_eq!(
        (&agent["symbols"], &agent["symbol"]),
        (&json!([]), &json!(""))
    );
    let row = w.ok("GET", "/api/arena", None).await[0].clone();
    assert_eq!(row["symbols"], json!([]));
    // A scan's model call is part of what the agent costs, and is not a decision.
    assert_eq!(row["estimatedAiCost"], "0.25");
    assert_eq!(row["decisionCount"], 0);
    w.rt().shutdown().await;
}

// ---- the pair lists ------------------------------------------------------------------------------

/// The owner finds a pair an agent added among those to add, and adding it makes it theirs.
#[tokio::test]
async fn a_pair_an_agent_added_can_still_be_added() {
    let w = World::new().await;
    w.rt()
        .call(|r| {
            r.take_pair(&ExchangeId::okx(), &spec("SUIUSDT")).unwrap();
            let mut agent = r.require_agent("agent").unwrap();
            agent.set_pairs(vec!["SUIUSDT".into()]);
            rows::save_agent(r.connection(), &agent).unwrap();
        })
        .await
        .unwrap();
    let lists = w.ok("GET", "/api/instruments/lists", None).await;
    assert_eq!(lists[0]["agentAdded"], json!(["SUIUSDT"]));
    let there = "/api/instruments/available";
    let left = w.ok("GET", there, None).await.to_string();
    assert!(left.contains("SUIUSDT"), "{left}");

    let add = || Some(json!({"symbol": "SUIUSDT"}));
    let added = w.ok("POST", "/api/instruments", add()).await;
    assert_eq!(added, serde_json::to_value(spec("SUIUSDT")).unwrap());
    let lists = w.ok("GET", "/api/instruments/lists", None).await;
    assert!(lists[0].get("agentAdded").is_none(), "{lists}");
    let left = w.ok("GET", there, None).await.to_string();
    assert!(!left.contains("SUIUSDT"), "{left}");
    assert_eq!(
        send(&w.state, "POST", "/api/instruments", add()).await,
        (400, json!({"error": "SUIUSDT is already added"}))
    );
    w.rt().shutdown().await;
}

// ---- saving -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_new_auto_agent_starts_without_pairs_and_due() {
    let w = World::new().await;
    let mut body = w.form(&w.account);
    // The picker's last choice is not used.
    body["symbols"] = json!(["BTCUSDT"]);
    let made = w.ok("POST", "/api/agents", Some(body)).await;
    assert_eq!(
        (&made["symbols"], &made["symbol"]),
        (&json!([]), &json!(""))
    );
    assert_eq!(
        made["autoPairs"],
        json!({"maxPairs":3,"scanHours":4,"exclude":[],"nextScanAt":null,"failures":0,
               "leaving":[],"problem":null})
    );
    w.rt().shutdown().await;
}

#[tokio::test]
async fn switching_to_auto_keeps_the_pairs_until_the_scan() {
    let w = World::new().await;
    let mut body = w.form(&w.account);
    body.as_object_mut().unwrap().remove("autoPairs");
    body["symbols"] = json!(["BTCUSDT"]);
    let picked = w.save(&body).await;
    assert!(picked.get("autoPairs").is_none(), "{picked}");
    assert_eq!(picked["symbols"], json!(["BTCUSDT"]));

    let auto = w.save(&w.form(&w.account)).await;
    assert_eq!(auto["symbols"], json!(["BTCUSDT"]));
    assert_eq!(auto["autoPairs"]["nextScanAt"], Value::Null);

    body["symbols"] = json!(["ETHUSDT", "SOLUSDT"]);
    let back = w.save(&body).await;
    assert!(back.get("autoPairs").is_none(), "{back}");
    assert_eq!(back["symbols"], json!(["ETHUSDT", "SOLUSDT"]));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn an_edit_makes_a_scan_due_only_when_it_matters() {
    let w = World::new().await;
    let later = wall_clock() + 20 * HOUR;
    let settled = move |agent: &mut rows::Agent| {
        agent.set_pairs(vec!["BTCUSDT".into(), "ETHUSDT".into()]);
        let auto = agent.auto_pairs.as_mut().unwrap();
        auto.scan_hours = 24;
        auto.next_scan_at = Some(later);
        auto.failures = 1;
        auto.leaving = vec!["ETHUSDT".into()];
        auto.problem = Some("No answer".into());
    };
    w.edit(settled).await;
    let mut form = w.form(&w.account);
    form["autoPairs"]["scanHours"] = json!(24);

    let mut renamed = form.clone();
    renamed["name"] = json!("Another name");
    renamed["risk"]["maxLeverage"] = json!(2);
    w.save(&renamed).await;
    let auto = w.auto().await;
    assert_eq!(auto.next_scan_at, Some(later));
    assert_eq!(
        (auto.failures, auto.problem.as_deref()),
        (1, Some("No answer"))
    );
    assert_eq!(auto.leaving, ["ETHUSDT"]);
    assert_eq!(w.agent().await.symbols, ["BTCUSDT", "ETHUSDT"]);

    for (key, value) in [
        ("strategy", json!("Buy breakouts")),
        ("timeframe", json!("1h")),
        (
            "autoPairs",
            json!({"maxPairs": 2, "scanHours": 24, "exclude": []}),
        ),
        (
            "autoPairs",
            json!({"maxPairs": 3, "scanHours": 24, "exclude": ["DOGEUSDT"]}),
        ),
    ] {
        w.save(&form).await;
        w.edit(settled).await;
        let mut body = form.clone();
        body[key] = value;
        w.save(&body).await;
        let auto = w.auto().await;
        assert_eq!(auto.next_scan_at, None, "{key}");
        assert_eq!(auto.leaving, ["ETHUSDT"], "{key}");
        assert_eq!(w.agent().await.symbols, ["BTCUSDT", "ETHUSDT"], "{key}");
    }

    // Looking more often brings the next scan forward; less often leaves it.
    w.save(&form).await;
    w.edit(settled).await;
    let mut body = form.clone();
    body["autoPairs"]["scanHours"] = json!(1);
    w.save(&body).await;
    let soon = w.auto().await.next_scan_at.unwrap();
    assert!(soon <= wall_clock() + HOUR && soon > wall_clock() + HOUR / 2);
    w.save(&form).await;
    assert_eq!(w.auto().await.next_scan_at, Some(soon));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn moving_an_auto_agent_starts_it_over() {
    let w = World::new().await;
    w.edit(|agent| {
        agent.set_pairs(vec!["BTCUSDT".into()]);
        let auto = agent.auto_pairs.as_mut().unwrap();
        auto.next_scan_at = Some(wall_clock() + HOUR);
        auto.failures = 2;
        auto.leaving = vec!["BTCUSDT".into()];
        auto.problem = Some("No answer".into());
    })
    .await;
    let other = w.new_account("Other", DataSource::Live, None).await;
    let moved = w.save(&w.form(&other)).await;
    assert_eq!(
        (&moved["symbols"], &moved["symbol"]),
        (&json!([]), &json!(""))
    );
    assert_eq!(w.auto().await, auto());
    w.rt().shutdown().await;
}

/// A plugin that answers nothing: enough where only its manifest is read.
fn silent() -> PluginSource {
    PluginSource::InProcess(Arc::new(|_, _| Box::pin(async {})))
}

#[tokio::test]
async fn auto_is_refused_where_it_cannot_work() {
    const DEMO: &str = "AUTO pairs work only on live paper accounts for now";
    const REPLAY: &str =
        "AUTO pairs do not work in the replay, which holds only the pairs you chose";
    const OFFLINE: &str =
        "AUTO pairs need live market data, which is turned off (MOCHIPREP_OFFLINE=1)";
    const OLD: &str = "Update the OKX plugin: this version cannot list the whole market";
    /// `gap`: what the pair lists say about the account's exchange, when that is the reason.
    async fn refused(w: &World, account: &str, text: &str, gap: Option<(usize, &str)>) {
        // One already on AUTO may stay so on its own account.
        w.edit(|agent| {
            agent.auto_pairs = None;
            agent.set_pairs(vec!["BTCUSDT".into()]);
        })
        .await;
        if let Some((row, gap)) = gap {
            let lists = w.ok("GET", "/api/instruments/lists", None).await;
            assert_eq!(lists[row]["noAutoPairs"], gap, "{lists}");
        }
        let body = w.form(account);
        for (method, path) in [("POST", "/api/agents"), ("PUT", "/api/agents/agent")] {
            let (status, answer) = send(&w.state, method, path, Some(body.clone())).await;
            assert_eq!((status, &answer["error"]), (400, &json!(text)), "{method}");
        }
    }

    let w = World::new().await;
    let replay = w.new_account("Replay", DataSource::Replay, None).await;
    refused(&w, &replay, REPLAY, None).await;
    for venue in ["OKX_DEMO", "OKX_LIVE"] {
        let account = w.new_account(venue, DataSource::Live, None).await;
        let id = account.clone();
        w.rt()
            .call(move |r| {
                let sql = "UPDATE accounts SET venue=? WHERE id=?";
                r.connection().execute(sql, [venue, &id]).unwrap();
            })
            .await
            .unwrap();
        refused(&w, &account, DEMO, None).await;
    }
    w.rt().shutdown().await;

    let w = World::with(|o| o.live = Arc::new(mochi_server::runtime::OfflineFeed)).await;
    refused(&w, &w.account, OFFLINE, Some((0, "OFFLINE"))).await;
    w.rt().shutdown().await;

    let missing = "Needs the OKX plugin. Install it in Settings > Exchanges.";
    let w = World::with(|o| o.plugin_feed = true).await;
    refused(&w, &w.account, missing, Some((0, "PLUGIN"))).await;
    let bybit = w
        .new_account("Bybit", DataSource::Live, Some("bybit"))
        .await;
    // Not installed, so it has no list.
    refused(&w, &bybit, &missing.replace("OKX", "Bybit"), None).await;
    w.rt().shutdown().await;

    let w = World::with(|o| {
        o.plugin_feed = true;
        let mut okx = mochi_exchange_okx::manifest();
        okx.feed.as_mut().unwrap().market_summary = false;
        let mut bybit = mochi_exchange_bybit::manifest();
        bybit.feed.as_mut().unwrap().market_summary = false;
        o.plugin_sources.insert("okx".into(), (silent(), okx));
        o.plugin_sources.insert("bybit".into(), (silent(), bybit));
    })
    .await;
    refused(&w, &w.account, OLD, Some((0, "OLD_PLUGIN"))).await;
    let bybit = w
        .new_account("Bybit", DataSource::Live, Some("bybit"))
        .await;
    let old = Some((1, "OLD_PLUGIN"));
    refused(&w, &bybit, &OLD.replace("OKX", "Bybit"), old).await;
    w.rt().shutdown().await;

    // Another exchange's feed runs only while something needs it: its manifest is enough.
    let w = World::with(|o| {
        o.plugin_feed = true;
        let bybit = mochi_exchange_bybit::manifest();
        o.plugin_sources.insert("bybit".into(), (silent(), bybit));
    })
    .await;
    let bybit = w
        .new_account("Bybit", DataSource::Live, Some("bybit"))
        .await;
    w.ok("POST", "/api/agents", Some(w.form(&bybit))).await;
    let lists = w.ok("GET", "/api/instruments/lists", None).await;
    assert_eq!(lists[1]["exchange"], "bybit");
    assert!(lists[1].get("noAutoPairs").is_none(), "{lists}");
    w.rt().shutdown().await;
}

/// Its strategy or limits have nothing to do with why its exchange cannot be scanned just now.
#[tokio::test]
async fn an_auto_agent_can_be_edited_while_its_exchange_cannot_scan() {
    let w = World::with(|o| o.live = Arc::new(mochi_server::runtime::OfflineFeed)).await;
    w.has(&["SUIUSDT", "TONUSDT"]).await;
    let mut body = w.form(&w.account);
    body["name"] = json!("Renamed");
    let saved = w.save(&body).await;
    assert_eq!(saved["name"], "Renamed");
    assert_eq!(saved["symbols"], json!(["SUIUSDT", "TONUSDT"]));
    assert_eq!(saved["autoPairs"]["maxPairs"], 3);

    let other = w.new_account("Other", DataSource::Live, None).await;
    let path = "/api/agents/agent";
    let (status, answer) = send(&w.state, "PUT", path, Some(w.form(&other))).await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(w.agent().await.account_id, w.account);
    w.rt().shutdown().await;
}

// ---- a scan -------------------------------------------------------------------------------------

/// Each change of a scan's record, as `symbol change`.
fn changes(scan: &Value) -> Vec<String> {
    let changes = scan["changes"].as_array().unwrap().iter();
    changes
        .map(|c| {
            assert!(!c["reason"].as_str().unwrap().is_empty(), "{c}");
            format!(
                "{} {}",
                c["symbol"].as_str().unwrap(),
                c["change"].as_str().unwrap()
            )
        })
        .collect()
}

/// `at` is `wait` from now, give or take the test's own time.
fn is_in(at: Option<i64>, wait: i64) -> bool {
    at.is_some_and(|at| (at - wall_clock() - wait).abs() < 20_000)
}

#[tokio::test]
async fn a_due_scan_picks_then_the_cycle_runs() {
    let w = World::new().await;
    w.start().await;
    let wanted = ["SUIUSDT", "TONUSDT", "NEARUSDT"];
    assert_eq!(w.pairs().await, wanted);
    assert_eq!(w.model.asked(), (1, 1));
    let auto = w.auto().await;
    assert!(is_in(auto.next_scan_at, 4 * HOUR), "{auto:?}");
    assert_eq!((auto.failures, auto.problem), (0, None));
    assert_eq!(w.added().await, wanted);

    let scans = w.scans().await;
    assert_eq!(scans.len(), 1);
    let scan = &scans[0];
    let expected = json!({
        "agentId": "agent", "trigger": "SCHEDULE", "outcome": "PICKED", "detail": null,
        "market": 5, "passed": 5, "looked": 5, "maxPairs": 3, "nextScanAt": auto.next_scan_at,
        "providerKind": "OPENAI", "model": "test", "inputTokens": 1000.0, "outputTokens": 100.0,
        "estimatedCost": "0.001200",
    });
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(scan[key], *value, "{key}");
    }
    assert!(scan["id"].as_str().unwrap().starts_with("scan_"));
    assert!(scan["latencyMs"].is_u64() && scan["ts"].is_i64());
    assert_eq!(
        changes(scan),
        ["SUIUSDT ADDED", "TONUSDT ADDED", "NEARUSDT ADDED"]
    );
    assert_eq!(scan["changes"][0]["reason"], "SUIUSDT suits");
    assert!(scan["rawResponse"].as_str().unwrap().contains("\"picks\""));

    // The model saw the market as numbers, the strategy, and how many it may name.
    let asked = w.model.scans.lock().unwrap()[0].clone();
    assert!(asked.system.contains("at most 8 pairs"));
    assert!(asked.user.contains("Free slots: 3.") && asked.user.contains("<strategy>\ntest\n"));
    assert!(asked.user.contains("\"turnover24h\":\"50000000\""));

    // The cycle that followed decided on the new pairs, and only it is a decision.
    let decisions = w.ok("GET", "/api/decisions", None).await;
    let mut decided: Vec<&str> = decisions
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            assert_eq!(d["outcome"], "HOLD", "{d}");
            d["symbol"].as_str().unwrap()
        })
        .collect();
    decided.sort();
    assert_eq!(decided, ["NEARUSDT", "SUIUSDT", "TONUSDT"]);
    let agent = w.agent().await;
    assert_eq!(agent.status, "WAITING");
    assert!(is_in(agent.next_run_at, 900_000));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn only_a_schedule_or_run_once_scans() {
    let w = World::new().await;
    w.has(&["SUIUSDT"]).await;
    for trigger in [CycleTrigger::Analyze, CycleTrigger::PositionChange] {
        let record = w.trigger(trigger).await.unwrap();
        assert_eq!(record["symbol"], "SUIUSDT", "{trigger:?}");
    }
    let said = w.rt().message_agent("agent", "Look again".into()).await;
    let said = said.unwrap().unwrap();
    assert_eq!(said["ownerMessage"], "Look again");
    // Recorded as it was before scans.
    assert_eq!(said["trigger"], "RUN_ONCE");
    assert_eq!(w.model.asked(), (0, 3));
    assert!(w.scans().await.is_empty());
    assert_eq!(w.auto().await.next_scan_at, None);

    let record = w.run().await.unwrap();
    assert_eq!(record["trigger"], "RUN_ONCE");
    assert_eq!(w.model.asked(), (1, 4));
    assert_eq!(w.scans().await[0]["trigger"], "RUN_ONCE");
    // Not due again: only the cycle.
    w.run().await.unwrap();
    assert_eq!(w.model.asked(), (1, 5));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn nothing_suitable_drops_what_is_not_held() {
    // The model names none, then no pair passes the filter and it is not asked.
    for passes in [true, false] {
        let w = World::new().await;
        w.has(&["SUIUSDT", "TONUSDT"]).await;
        w.order("SUIUSDT", None, None).await;
        if passes {
            w.model.picks(&[]);
        } else {
            w.market.only(&[]);
        }
        let record = w.run().await.unwrap();
        assert_eq!(record["symbol"], "SUIUSDT");
        assert_eq!(w.pairs().await, ["SUIUSDT"]);
        assert_eq!(w.auto().await.leaving, ["SUIUSDT"]);
        assert_eq!(w.model.asked(), (usize::from(passes), 1));
        let scan = &w.scans().await[0];
        assert_eq!(scan["outcome"], "NO_PAIRS");
        assert_eq!(changes(scan), ["SUIUSDT LEAVING", "TONUSDT DROPPED"]);
        let why = if passes {
            "Not picked"
        } else {
            "It does not pass the filter"
        };
        assert_eq!(scan["changes"][1]["reason"], why);
        assert!(is_in(w.auto().await.next_scan_at, 4 * HOUR));
        // The dropped one left the pair list too.
        assert_eq!(w.added().await, ["SUIUSDT"]);
        w.rt().shutdown().await;
    }
}

/// Which pairs a scan leaves out before the model sees them.
#[tokio::test]
async fn a_pair_the_agent_cannot_have_is_not_shown() {
    let w = World::new().await;
    w.has(&["SUIUSDT"]).await;
    w.edit(|agent| {
        let auto = agent.auto_pairs.as_mut().unwrap();
        auto.exclude = vec!["TONUSDT".into()];
    })
    .await;
    // Near is a stock here, and BTC is a built-in pair the owner took off the list.
    let mut contracts: Vec<_> = PAIRS.into_iter().chain(["BTCUSDT"]).map(spec).collect();
    contracts[2].asset_kind = AssetKind::Equity;
    *w.market.contracts.lock().unwrap() = Ok(contracts);
    w.ok("DELETE", "/api/instruments/BTCUSDT", None).await;
    w.run().await.unwrap();
    let asked = w.model.scans.lock().unwrap()[0].user.clone();
    assert_eq!(asked_about(&asked), ["APTUSDT", "SUIUSDT"]);
    assert!(asked.contains("\"trading\":true,\"holding\":false"));
    let scan = &w.scans().await[0];
    assert_eq!((&scan["market"], &scan["passed"]), (&json!(5), &json!(2)));
    // The model named the two others all the same.
    assert_eq!(w.pairs().await, ["SUIUSDT", "APTUSDT"]);
    let changes = changes(scan);
    for skipped in ["TONUSDT SKIPPED", "NEARUSDT SKIPPED"] {
        assert!(changes.contains(&skipped.to_string()), "{changes:?}");
    }
    w.rt().shutdown().await;
}

#[tokio::test]
async fn a_pair_taken_during_the_call_gives_way_to_the_next_pick() {
    // Two agents on one account ask at the same time, and are told the same.
    let w = World::new().await;
    let one = |agent: &mut rows::Agent| agent.auto_pairs.as_mut().unwrap().max_pairs = 1;
    w.edit(one).await;
    w.second_agent(&w.account, &[]).await;
    let elsewhere = w.new_account("Elsewhere", DataSource::Live, None).await;
    w.model.picks(&["SUIUSDT", "TONUSDT"]);
    w.gate.hold("model");
    let run = |id: &'static str| w.rt().run_cycle(id, CycleTrigger::RunOnce);
    let (first, second, ()) = tokio::join!(run("agent"), run("second"), async {
        w.gate.reached(2).await;
        w.gate.open();
    });
    let got = |record: Result<Option<Value>, _>| {
        let record: Value = record.map_err(|_| "refused").unwrap().unwrap();
        record["symbol"].as_str().unwrap().to_string()
    };
    let mut got = [got(first), got(second)];
    got.sort();
    assert_eq!(got, ["SUIUSDT", "TONUSDT"]);

    // On another account the same pair is no conflict.
    w.rt()
        .call(move |r| {
            let mut second = r.require_agent("second").unwrap();
            second.account_id = elsewhere;
            second.set_pairs(vec![]);
            second.auto_pairs.as_mut().unwrap().next_scan_at = None;
            rows::save_agent(r.connection(), &second).unwrap();
        })
        .await
        .unwrap();
    let there = run("second").await.unwrap().unwrap();
    assert_eq!(there["symbol"], "SUIUSDT");
    w.rt().shutdown().await;
}

/// Whoever took it, and before the scan or during its call.
#[tokio::test]
async fn a_conflicting_pair_is_passed_over() {
    for during in [false, true] {
        for by_agent in [false, true] {
            let name = format!("during {during}, by an agent {by_agent}");
            let w = World::new().await;
            let take = async || {
                if by_agent {
                    // Stopped, with nothing open.
                    w.second_agent(&w.account, &["SUIUSDT"]).await;
                } else {
                    let list = Some(json!({"symbol": "SUIUSDT"}));
                    w.ok("POST", "/api/instruments", list).await;
                    w.order("SUIUSDT", None, None).await;
                }
            };
            if during {
                w.gate.hold("model");
                let (ran, ()) = tokio::join!(w.run(), async {
                    w.gate.reached(1).await;
                    take().await;
                    w.gate.open();
                });
                ran.unwrap();
            } else {
                take().await;
                w.run().await.unwrap();
            }
            assert_eq!(
                w.pairs().await,
                ["TONUSDT", "NEARUSDT", "APTUSDT"],
                "{name}"
            );
            let scan = &w.scans().await[0];
            let asked = w.model.scans.lock().unwrap()[0].user.clone();
            assert_eq!(asked.contains("SUIUSDT"), during, "{name}");
            if during {
                assert_eq!(changes(scan)[0], "SUIUSDT SKIPPED", "{name}");
                let why = if by_agent {
                    "Second already trades it"
                } else {
                    "This account already has a position or an order on it"
                };
                assert_eq!(scan["changes"][0]["reason"], why);
            }
            w.rt().shutdown().await;
        }
    }
}

/// A position that opens during the call keeps its pair, or nobody would manage it.
#[tokio::test]
async fn a_pair_that_becomes_held_during_the_call_stays() {
    let w = World::new().await;
    w.has(&["SUIUSDT", "TONUSDT"]).await;
    w.model.picks(&["NEARUSDT", "APTUSDT", "BTCUSDT"]);
    w.gate.hold("model");
    let (ran, ()) = tokio::join!(w.run(), async {
        w.gate.reached(1).await;
        w.order("TONUSDT", None, None).await;
        w.gate.open();
    });
    ran.unwrap();
    assert_eq!(w.pairs().await, ["TONUSDT", "NEARUSDT", "APTUSDT"]);
    assert_eq!(w.auto().await.leaving, ["TONUSDT"]);
    w.rt().shutdown().await;
}

/// The owner's own entry order may still fill, so the agent does not let go of its pair.
#[tokio::test]
async fn a_pair_with_an_open_entry_stays() {
    for during in [false, true] {
        let w = World::new().await;
        w.has(&["SUIUSDT", "TONUSDT"]).await;
        w.model.picks(&["NEARUSDT"]);
        w.gate.hold("model");
        let entry = || w.order("TONUSDT", Some("60000"), None);
        if !during {
            entry().await;
        }
        let (ran, ()) = tokio::join!(w.run(), async {
            w.gate.reached(1).await;
            if during {
                entry().await;
            }
            w.gate.open();
        });
        ran.unwrap();
        assert_eq!(w.pairs().await, ["TONUSDT", "NEARUSDT"], "{during}");
        assert_eq!(w.auto().await.leaving, ["TONUSDT"]);
        w.rt().shutdown().await;
    }
}

#[tokio::test]
async fn entries_are_cancelled_first() {
    let w = World::new().await;
    w.has(&["SUIUSDT", "TONUSDT"]).await;
    w.order("SUIUSDT", Some("60000"), Some("agent")).await;
    w.model.picks(&["NEARUSDT"]);
    w.run().await.unwrap();
    assert_eq!(w.pairs().await, ["NEARUSDT"]);
    let path = format!("/api/accounts/{}/orders", w.account);
    let orders = w.ok("GET", &path, None).await;
    assert_eq!(orders[0]["status"], "CANCELED", "{orders}");
    w.rt().shutdown().await;
}

#[tokio::test]
async fn full_slots_need_no_model() {
    let w = World::new().await;
    w.has(&["SUIUSDT", "TONUSDT", "NEARUSDT"]).await;
    w.edit(|agent| {
        let auto = agent.auto_pairs.as_mut().unwrap();
        auto.max_pairs = 2;
        auto.leaving = vec!["TONUSDT".into()];
        auto.failures = 2;
        auto.problem = Some("Old".into());
    })
    .await;
    w.order("SUIUSDT", None, None).await;
    w.order("TONUSDT", None, None).await;
    w.run().await.unwrap();
    assert_eq!(w.model.asked(), (0, 1));
    assert_eq!(w.pairs().await, ["SUIUSDT", "TONUSDT"]);
    let auto = w.auto().await;
    // Held is not dropped: only the one that was leaving still is.
    assert_eq!(auto.leaving, ["TONUSDT"]);
    assert!(is_in(auto.next_scan_at, 4 * HOUR));
    assert_eq!((auto.failures, auto.problem), (0, None));
    let scan = &w.scans().await[0];
    assert_eq!(scan["outcome"], "NO_SLOTS");
    assert_eq!(
        changes(scan),
        ["SUIUSDT KEPT", "TONUSDT LEAVING", "NEARUSDT DROPPED"]
    );
    w.rt().shutdown().await;
}

#[tokio::test]
async fn a_scan_is_as_busy_as_a_cycle() {
    let w = World::new().await;
    w.gate.hold("model");
    let (ran, ()) = tokio::join!(w.run(), async {
        w.gate.reached(1).await;
        assert_eq!(w.agent().await.status, "ANALYZING");
        let running = "A cycle is already running for this agent";
        let edited = "A cycle is already running for this agent; try again after it settles";
        for (method, path, body, text) in [
            ("PUT", "/api/agents/agent", Some(w.form(&w.account)), edited),
            ("DELETE", "/api/agents/agent", None, edited),
            ("POST", "/api/agents/agent/run", None, running),
        ] {
            assert_eq!(
                send(&w.state, method, path, body).await,
                (409, json!({ "error": text })),
                "{method} {path}"
            );
        }
        w.gate.open();
    });
    ran.unwrap();
    assert_eq!(w.model.asked(), (1, 1));
    w.rt().shutdown().await;
}

// ---- a scan that fails --------------------------------------------------------------------------

#[tokio::test]
async fn a_failed_scan_keeps_the_pairs_and_the_cycle_runs() {
    type Break = fn(&World);
    let cases: [(&str, Break, &str); 10] = [
        (
            "the market",
            |w| *w.market.rows.lock().unwrap() = Err("timed out".into()),
            "Could not read the market: timed out",
        ),
        (
            "no rows",
            |w| *w.market.rows.lock().unwrap() = Ok(vec![]),
            "OKX answered with no pairs",
        ),
        (
            "the contracts",
            |w| *w.market.contracts.lock().unwrap() = Err("timed out".into()),
            "Could not read the market: timed out",
        ),
        (
            "every candle",
            |w| {
                let mut candles = w.market.candles.lock().unwrap();
                for symbol in PAIRS.into_iter().chain(["BTCUSDT"]) {
                    candles.insert(symbol.into(), Err("timed out".into()));
                }
            },
            "Could not load candles: timed out",
        ),
        (
            // It would be dropped, or left, without the model having seen it.
            "a pair of its own",
            |w| {
                let mut candles = w.market.candles.lock().unwrap();
                candles.insert("TONUSDT".into(), Err("timed out".into()));
            },
            "Could not load candles: timed out",
        ),
        (
            "three candles in a row",
            |w| {
                let mut candles = w.market.candles.lock().unwrap();
                for symbol in ["NEARUSDT", "APTUSDT", "BTCUSDT"] {
                    candles.insert(symbol.into(), Err("timed out".into()));
                }
            },
            "Could not load candles: timed out",
        ),
        (
            "too few candles",
            |w| {
                let mut candles = w.market.candles.lock().unwrap();
                for symbol in PAIRS.into_iter().chain(["BTCUSDT"]) {
                    candles.insert(symbol.into(), Ok(29));
                }
            },
            "No pair has 30 closed candles",
        ),
        (
            "the reply",
            |w| *w.model.picks.lock().unwrap() = Ok("SUIUSDT".into()),
            "Response is not valid JSON",
        ),
        (
            "the model",
            |w| {
                let error = ProviderError::new(ProviderErrorCode::RateLimit, "Slow down");
                *w.model.picks.lock().unwrap() = Err(error);
            },
            "Slow down",
        ),
        (
            "the plugin",
            |w| w.market.whole.store(false, Ordering::SeqCst),
            "AUTO pairs need live market data, which is turned off (MOCHIPREP_OFFLINE=1)",
        ),
    ];
    for (name, break_it, why) in cases {
        let w = World::new().await;
        w.has(&["SUIUSDT", "TONUSDT"]).await;
        break_it(&w);
        w.run().await.unwrap();
        assert_eq!(w.pairs().await, ["SUIUSDT", "TONUSDT"], "{name}");
        let auto = w.auto().await;
        assert_eq!(auto.problem.as_deref(), Some(why), "{name}");
        // Still due: it is tried again with the next cycle, and not before.
        assert_eq!((auto.failures, auto.next_scan_at), (1, None), "{name}");
        let (scans, cycles) = w.model.asked();
        assert!(scans <= 1, "{name}");
        // Without any candles that cycle has nothing to ask about either.
        let nothing = ["every candle", "too few candles"].contains(&name);
        assert_eq!(cycles, usize::from(!nothing), "{name}");
        let scan = &w.scans().await[0];
        assert_eq!(scan["outcome"], "FAILED", "{name}");
        assert_eq!(scan["detail"], why, "{name}");
        assert_eq!(scan["changes"], json!([]), "{name}");
        assert_eq!(w.agent().await.consecutive_errors, 0, "{name}");
        w.rt().shutdown().await;
    }
}

#[tokio::test]
async fn a_pair_without_candles_is_left_out() {
    let w = World::new().await;
    w.has(&["SUIUSDT", "TONUSDT"]).await;
    {
        let mut candles = w.market.candles.lock().unwrap();
        candles.insert("TONUSDT".into(), Ok(29));
        candles.insert("NEARUSDT".into(), Ok(30));
        candles.insert("APTUSDT".into(), Err("timed out".into()));
    }
    w.run().await.unwrap();
    assert_eq!(w.pairs().await, ["SUIUSDT", "NEARUSDT"]);
    let scan = &w.scans().await[0];
    assert_eq!((&scan["passed"], &scan["looked"]), (&json!(5), &json!(3)));
    let why = |symbol: &str| {
        let changes = scan["changes"].as_array().unwrap().iter();
        let of = changes.filter(|c| c["symbol"] == symbol && c["change"] == "DROPPED");
        of.map(|c| c["reason"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(why("TONUSDT"), ["Only 29 closed candles, need 30"]);
    w.rt().shutdown().await;
}

/// Nothing could be read, which is not that nothing suits.
#[tokio::test]
async fn the_only_pair_without_candles_fails_the_scan() {
    let w = World::new().await;
    w.market.only(&["NEARUSDT"]);
    let unread = ("NEARUSDT".into(), Err("timed out".into()));
    *w.market.candles.lock().unwrap() = HashMap::from([unread]);
    let scan = w.ok("POST", SCAN, None).await;
    assert_eq!(scan["outcome"], "FAILED");
    assert_eq!(scan["detail"], "Could not load candles: timed out");
    w.rt().shutdown().await;
}

#[tokio::test]
async fn three_failures_wait_an_interval() {
    let w = World::new().await;
    w.has(&["SUIUSDT"]).await;
    *w.model.picks.lock().unwrap() = Ok("no".into());
    for failures in 1..=4 {
        w.run().await.unwrap();
        let auto = w.auto().await;
        assert_eq!(auto.failures, failures);
        if failures < 3 {
            assert_eq!(auto.next_scan_at, None);
        } else {
            assert!(is_in(auto.next_scan_at, 4 * HOUR), "{failures}");
            assert_eq!(w.scans().await[0]["nextScanAt"], json!(auto.next_scan_at));
            // The time comes.
            let due = |agent: &mut rows::Agent| {
                agent.auto_pairs.as_mut().unwrap().next_scan_at = Some(1);
            };
            w.edit(due).await;
        }
    }
    w.model.picks(&["TONUSDT"]);
    w.run().await.unwrap();
    let auto = w.auto().await;
    assert_eq!((auto.failures, auto.problem), (0, None));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn a_missing_key_pauses_the_agent() {
    let w = World::new().await;
    w.has(&["SUIUSDT"]).await;
    w.rt()
        .call(|r| r.delete_key("provider"))
        .await
        .unwrap()
        .unwrap();
    let why = "No API key saved for \"test\". Enter it in Settings.";
    assert_eq!(w.run().await.unwrap_err(), why);
    let agent = w.agent().await;
    assert_eq!((agent.status.as_str(), agent.running), ("PAUSED", false));
    assert_eq!(agent.status_detail, Some(format!("Auto-paused: {why}")));
    assert_eq!(agent.symbols, ["SUIUSDT"]);
    assert_eq!(w.model.asked(), (0, 0));
    assert_eq!(w.scans().await[0]["outcome"], "FAILED");
    assert!(!w.busy().await);

    // Refused by the provider: the same.
    let w = World::new().await;
    let error = ProviderError::new(ProviderErrorCode::Auth, "Key refused");
    *w.model.picks.lock().unwrap() = Err(error);
    assert_eq!(w.run().await.unwrap_err(), "Key refused");
    assert_eq!(w.agent().await.status, "PAUSED");
    w.rt().shutdown().await;
}

#[tokio::test]
async fn a_stopped_scan_changes_nothing() {
    for step in STEPS {
        for started_again in [false, true] {
            let name = format!("{step}, started again: {started_again}");
            let w = World::new().await;
            w.has(&["TONUSDT"]).await;
            w.gate.hold(step);
            let (ran, ()) = tokio::join!(w.run(), async {
                w.gate.reached(1).await;
                w.rt()
                    .call(move |r| {
                        r.stop_agent("agent").unwrap();
                        if started_again {
                            r.start_agent("agent").unwrap();
                            // Not now: this test is about the scan that was stopped.
                            let mut agent = r.require_agent("agent").unwrap();
                            agent.next_run_at = Some(wall_clock() + HOUR);
                            rows::save_agent(r.connection(), &agent).unwrap();
                        }
                    })
                    .await
                    .unwrap();
                w.gate.open();
            });
            let why = "The agent was stopped while it chose its pairs";
            assert_eq!(ran.unwrap_err(), why, "{name}");
            let agent = w.agent().await;
            assert_eq!(agent.symbols, ["TONUSDT"], "{name}");
            assert_eq!(agent.auto_pairs, Some(auto()), "{name}");
            assert_eq!(agent.running, started_again, "{name}");
            let status = if started_again { "WAITING" } else { "IDLE" };
            assert_eq!(agent.status, status, "{name}");
            assert_eq!(w.added().await, ["TONUSDT"], "{name}");
            assert_eq!(w.model.asked().1, 0, "{name}");
            assert!(!w.busy().await, "{name}");
            let scan = &w.scans().await[0];
            assert_eq!(scan["outcome"], "STOPPED", "{name}");
            // What the model call cost is not forgotten.
            let cost = if step == "model" {
                json!("0.001200")
            } else {
                Value::Null
            };
            assert_eq!(scan["estimatedCost"], cost, "{name}");
            w.rt().shutdown().await;
        }
    }
}

#[tokio::test]
async fn a_panicking_provider_frees_the_agent() {
    for step in STEPS {
        let w = World::new().await;
        w.has(&["SUIUSDT"]).await;
        *w.gate.panics.lock().unwrap() = step;
        w.run().await.unwrap();
        assert!(!w.busy().await, "{step}");
        assert_eq!(w.scans().await[0]["outcome"], "FAILED", "{step}");
        assert_eq!(w.pairs().await, ["SUIUSDT"], "{step}");
        w.rt().shutdown().await;
    }
}

#[tokio::test]
async fn no_secret_reaches_a_scan_record() {
    let w = World::new().await;
    // Cut at 200 characters, the reason would end in half a key.
    let long = format!("{}{KEY}", "x".repeat(190));
    let reply = json!({"picks": [
        {"symbol": "SUIUSDT", "reason": format!("Uses {KEY}")},
        {"symbol": "TONUSDT", "reason": long},
        {"symbol": KEY, "reason": "x"},
        {"symbol": "Y".repeat(500), "reason": "x"},
    ]});
    *w.model.picks.lock().unwrap() = Ok(reply.to_string());
    w.run().await.unwrap();
    let scan = w.scans().await[0].clone();
    assert_eq!(scan["outcome"], "PICKED");
    let text = scan.to_string();
    assert!(!text.contains(&KEY[..9]), "{text}");
    for change in scan["changes"].as_array().unwrap() {
        for key in ["symbol", "reason"] {
            assert!(change[key].as_str().unwrap().chars().count() <= 200);
        }
    }

    let error = ProviderError::new(ProviderErrorCode::BadResponse, format!("Bad key {KEY}"));
    *w.model.picks.lock().unwrap() = Err(error);
    w.edit(|agent| agent.auto_pairs.as_mut().unwrap().next_scan_at = None)
        .await;
    w.run().await.unwrap();
    let (scan, auto) = (w.scans().await[0].to_string(), w.auto().await);
    assert!(scan.contains("Bad key") && !scan.contains(KEY), "{scan}");
    assert!(!auto.problem.unwrap().contains(KEY));
    w.rt().shutdown().await;
}

// ---- no pairs -----------------------------------------------------------------------------------

#[tokio::test]
async fn without_pairs_it_waits_for_the_next_scan() {
    let w = World::new().await;
    w.model.picks(&[]);
    w.edit(|agent| agent.consecutive_errors = 2).await;
    w.start().await;
    let agent = w.agent().await;
    let auto = agent.auto_pairs.clone().unwrap();
    assert!(is_in(auto.next_scan_at, 4 * HOUR));
    assert_eq!(agent.next_run_at, auto.next_scan_at);
    assert_eq!((agent.status.as_str(), agent.running), ("WAITING", true));
    assert_eq!(agent.consecutive_errors, 0);
    assert_eq!(w.model.asked(), (1, 0));

    // Started again before the next scan: it asks nothing and waits on.
    w.start().await;
    assert_eq!(w.agent().await.next_run_at, auto.next_scan_at);
    assert_eq!(w.model.asked(), (1, 0));

    // A scan that failed is tried again after the usual wait, since it is still due.
    *w.model.picks.lock().unwrap() = Ok("no".into());
    w.edit(|agent| agent.auto_pairs.as_mut().unwrap().next_scan_at = None)
        .await;
    w.start().await;
    let agent = w.agent().await;
    assert!(is_in(agent.next_run_at, 900_000), "{agent:?}");
    assert_eq!(agent.auto_pairs.unwrap().failures, 1);
    w.rt().shutdown().await;
}

#[tokio::test]
async fn asking_an_agent_without_pairs_says_so() {
    let w = World::new().await;
    let none = "This agent has no pairs now. It looks for some at its next scan.";
    let refused = (409, json!({ "error": none }));
    let later = |agent: &mut rows::Agent| {
        agent.auto_pairs.as_mut().unwrap().next_scan_at = Some(wall_clock() + HOUR);
    };
    w.edit(later).await;
    for (action, body) in [
        ("run", None),
        ("analyze", None),
        ("message", Some(json!({"text": "Buy"}))),
    ] {
        let path = format!("/api/agents/agent/{action}");
        assert_eq!(
            send(&w.state, "POST", &path, body).await,
            refused,
            "{action}"
        );
        assert_eq!(w.agent().await.status, "IDLE");
    }
    assert_eq!(w.model.asked(), (0, 0));

    // A scan that finds nothing says the same, and drops a message that came meanwhile.
    w.edit(|agent| agent.auto_pairs.as_mut().unwrap().next_scan_at = None)
        .await;
    w.model.picks(&[]);
    w.gate.hold("model");
    let (ran, ()) = tokio::join!(w.run(), async {
        w.gate.reached(1).await;
        let waits = w.rt().message_agent("agent", "Stale".into()).await;
        assert_eq!(waits.unwrap(), None);
        w.gate.open();
    });
    assert_eq!(ran.unwrap_err(), none);
    assert_eq!(w.agent().await.status, "IDLE");

    // Neither message reaches the next cycle.
    w.has(&["SUIUSDT"]).await;
    let record = w.run().await.unwrap();
    assert_eq!(record["ownerMessage"], Value::Null);
    w.rt().shutdown().await;
}

// ---- leaving pairs ------------------------------------------------------------------------------

impl World {
    /// Gives the agent `pairs`, of which it is leaving `leaving`, and no scan due.
    async fn leaves(&self, pairs: &'static [&'static str], leaving: &'static [&'static str]) {
        self.has(pairs).await;
        self.edit(|agent| {
            let auto = agent.auto_pairs.as_mut().unwrap();
            auto.leaving = leaving.iter().map(|s| s.to_string()).collect();
            auto.next_scan_at = Some(wall_clock() + HOUR);
        })
        .await;
    }

    /// The owner closes the position on `symbol`.
    async fn close(&self, symbol: &'static str) {
        // All of what `order` opened.
        let order = json!({
            "accountId": self.account, "clientOrderId": format!("close-{symbol}"),
            "symbol": symbol, "side": "SELL", "type": "MARKET", "quantity": "0.01",
            "leverage": 2, "reduceOnly": true,
        });
        let closed = self.ok("POST", "/api/orders", Some(order)).await;
        assert_eq!(closed["order"]["status"], "FILLED", "{closed}");
    }

    /// What the model answers a cycle about `symbol`.
    fn decide(&self, symbol: &str, action: &str, stop: Option<f64>, take: Option<f64>) {
        let decision = decision(symbol, action, stop, take);
        self.model
            .decisions
            .lock()
            .unwrap()
            .insert(symbol.into(), decision);
    }

    /// The suggestions that wait for the owner, as `symbol action`.
    async fn waiting(&self) -> Vec<String> {
        let mut waiting: Vec<String> = self
            .rt()
            .call(|r| rows::list_pending_signals(r.connection()).unwrap())
            .await
            .unwrap()
            .into_iter()
            .map(|row| {
                let row: Value = serde_json::from_str(row.get()).unwrap();
                let text = |v: &Value| v.as_str().unwrap().to_string();
                format!(
                    "{} {}",
                    text(&row["symbol"]),
                    text(&row["decision"]["action"])
                )
            })
            .collect();
        waiting.sort();
        waiting
    }
}

const LEAVING: &str = "The agent is leaving this pair, so it may only hold, protect or close";

#[tokio::test]
async fn a_leaving_pair_only_closes() {
    // One pair and several are asked about in two ways.
    for pairs in [&["SUIUSDT"][..], &["SUIUSDT", "TONUSDT"]] {
        let w = World::new().await;
        w.leaves(pairs, &["SUIUSDT"]).await;
        w.order("SUIUSDT", None, None).await;
        let quantity = async || {
            let path = format!("/api/accounts/{}/positions", w.account);
            let positions = w.ok("GET", &path, None).await;
            let open = positions.as_array().unwrap().iter();
            let of = open.filter(|p| p["symbol"] == "SUIUSDT");
            of.map(|p| p["quantity"].clone()).collect::<Vec<_>>()
        };
        for (action, stop, take) in [("LONG", 69000., 72000.), ("SHORT", 71000., 68000.)] {
            w.decide("SUIUSDT", action, Some(stop), Some(take));
            let record = w.run().await.unwrap();
            assert_eq!(record["outcome"], "RISK_REJECTED", "{action}: {record}");
            let why = json!([format!("Pair kept: {LEAVING}")]);
            assert_eq!(record["risk"]["rejectionReasons"], why);
            assert_eq!(record["risk"]["checks"][0]["id"], "leaving");
            assert_eq!(quantity().await, ["0.01"], "{action}");
        }
        let request = w.model.cycles.lock().unwrap()[0].clone();
        let told = "The agent is leaving these pairs: SUIUSDT.";
        assert!(request.system.contains(told), "{}", request.system);
        for (action, stop, outcome) in [
            ("HOLD", None, "HOLD"),
            ("PROTECT", Some(69000.), "EXECUTED"),
            ("CLOSE", None, "EXECUTED"),
        ] {
            w.decide("SUIUSDT", action, stop, None);
            let record = w.run().await.unwrap();
            assert_eq!(record["outcome"], outcome, "{action}: {record}");
        }
        assert!(quantity().await.is_empty());
        w.rt().shutdown().await;
    }

    // An agent that leaves nothing reads what it always read.
    let w = World::new().await;
    w.leaves(&["SUIUSDT"], &[]).await;
    w.run().await.unwrap();
    let request = w.model.cycles.lock().unwrap()[0].clone();
    assert!(!request.system.contains("leaving"), "{}", request.system);
    w.rt().shutdown().await;
}

/// One that waited since before the pair was left, and was not retired.
#[tokio::test]
async fn an_older_suggestion_on_a_leaving_pair_is_refused() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT"], &[]).await;
    w.edit(|agent| agent.execution_mode = "SIGNAL".into()).await;
    w.decide("SUIUSDT", "LONG", Some(69000.), Some(72000.));
    let suggestion = w.run().await.unwrap();
    assert_eq!(suggestion["outcome"], "SIGNAL");
    w.edit(|agent| agent.auto_pairs.as_mut().unwrap().leaving = agent.symbols.clone())
        .await;
    let id = suggestion["id"].as_str().unwrap();
    let done = w.rt().execute_signal(id).await.unwrap();
    assert_eq!(done["outcome"], "RISK_REJECTED", "{done}");
    assert!(done["outcomeDetail"].as_str().unwrap().contains(LEAVING));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn a_leaving_pair_goes_once_flat() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT", "TONUSDT"], &["SUIUSDT"]).await;
    w.edit(|agent| agent.execution_mode = "SIGNAL".into()).await;
    w.order("SUIUSDT", None, None).await;
    w.decide("SUIUSDT", "CLOSE", None, None);
    w.run().await.unwrap();
    assert_eq!(w.pairs().await, ["SUIUSDT", "TONUSDT"]);
    assert_eq!(w.waiting().await, ["SUIUSDT CLOSE"]);

    w.close("SUIUSDT").await;
    // Any cycle, not only one that may scan.
    let record = w.trigger(CycleTrigger::Analyze).await.unwrap();
    assert_eq!(record["symbol"], "TONUSDT");
    assert_eq!(w.pairs().await, ["TONUSDT"]);
    assert!(w.auto().await.leaving.is_empty());
    assert!(w.waiting().await.is_empty());
    let asked = w.model.cycles.lock().unwrap().last().unwrap().clone();
    assert_eq!(asked_about(&asked.user), ["TONUSDT"]);
    w.rt().shutdown().await;
}

#[tokio::test]
async fn it_stays_while_an_entry_is_open() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT", "TONUSDT"], &["SUIUSDT"]).await;
    w.order("SUIUSDT", Some("60000"), None).await;
    w.run().await.unwrap();
    assert_eq!(w.pairs().await, ["SUIUSDT", "TONUSDT"]);
    assert_eq!(w.auto().await.leaving, ["SUIUSDT"]);
    // An order that can only close does not bring a position back.
    w.rt()
        .call(|r| {
            let sql = "UPDATE orders SET reduce_only=1";
            r.connection().execute(sql, []).unwrap();
        })
        .await
        .unwrap();
    w.run().await.unwrap();
    assert_eq!(w.pairs().await, ["TONUSDT"]);
    w.rt().shutdown().await;
}

#[tokio::test]
async fn picked_again_it_is_a_normal_pair() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT"], &["SUIUSDT"]).await;
    w.order("SUIUSDT", None, None).await;
    w.edit(|agent| agent.auto_pairs.as_mut().unwrap().next_scan_at = None)
        .await;
    w.model.picks(&["SUIUSDT"]);
    w.decide("SUIUSDT", "LONG", Some(69000.), Some(72000.));
    let record = w.run().await.unwrap();
    assert!(w.auto().await.leaving.is_empty());
    assert_ne!(record["risk"]["checks"][0]["id"], "leaving", "{record}");
    w.rt().shutdown().await;
}

#[tokio::test]
async fn suggestions_on_dropped_pairs_are_retired() {
    for (held, stays) in [("LONG", false), ("CLOSE", true)] {
        let w = World::new().await;
        w.leaves(&["SUIUSDT", "TONUSDT", "NEARUSDT"], &[]).await;
        w.edit(|agent| agent.execution_mode = "SIGNAL".into()).await;
        if held == "CLOSE" {
            w.order("SUIUSDT", None, None).await;
        }
        for (symbol, action) in [
            ("SUIUSDT", held),
            ("TONUSDT", "LONG"),
            ("NEARUSDT", "SHORT"),
        ] {
            let (stop, take) = match action {
                "LONG" => (Some(69000.), Some(72000.)),
                "SHORT" => (Some(71000.), Some(68000.)),
                _ => (None, None),
            };
            w.decide(symbol, action, stop, take);
        }
        w.run().await.unwrap();
        assert_eq!(w.waiting().await.len(), 3, "{held}");
        if held == "LONG" {
            // The owner goes in without the suggestion, which waits on.
            w.order("SUIUSDT", None, None).await;
        }

        // SUI is held but not picked, TON is gone, NEAR stays.
        w.model.decisions.lock().unwrap().clear();
        w.model.picks(&["NEARUSDT"]);
        w.edit(|agent| agent.auto_pairs.as_mut().unwrap().next_scan_at = None)
            .await;
        w.run().await.unwrap();
        assert_eq!(w.pairs().await, ["SUIUSDT", "NEARUSDT"]);
        let mut left = vec!["NEARUSDT SHORT"];
        if stays {
            left.push("SUIUSDT CLOSE");
        }
        assert_eq!(w.waiting().await, left);
        let decisions = w.ok("GET", "/api/decisions", None).await;
        let all = decisions.as_array().unwrap();
        let retired = all.iter().find(|d| d["outcome"] == "SIGNAL_EXPIRED");
        let why = "The agent no longer trades this pair";
        assert_eq!(retired.unwrap()["outcomeDetail"], why);
        w.rt().shutdown().await;
    }
}

#[tokio::test]
async fn the_last_pair_leaves() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT"], &["SUIUSDT"]).await;
    w.order("SUIUSDT", None, None).await;
    w.start().await;
    assert_eq!(w.model.asked(), (0, 1));
    // The position the agent watches changes, which begins a cycle long before the next is due.
    w.close("SUIUSDT").await;
    until("the pair to leave", async || w.pairs().await.is_empty()).await;
    until("the cycle to end", async || !w.busy().await).await;
    let agent = w.agent().await;
    let auto = agent.auto_pairs.unwrap();
    assert!(auto.leaving.is_empty());
    assert_eq!((agent.status.as_str(), agent.running), ("WAITING", true));
    assert_eq!(agent.next_run_at, auto.next_scan_at);
    assert_eq!(w.model.asked(), (0, 1));
    w.rt().shutdown().await;
}

// ---- Scan now, and the list of scans ------------------------------------------------------------

const SCAN: &str = "/api/agents/agent/scan";
const SCANS: &str = "/api/agents/agent/scans";

#[tokio::test]
async fn scan_now_only_scans() {
    let w = World::new().await;
    w.leaves(&["SUIUSDT", "TONUSDT"], &[]).await;
    w.order("SUIUSDT", None, None).await;
    w.model.picks(&["NEARUSDT"]);
    let mut events = w.rt().subscribe();
    let scan = w.ok("POST", SCAN, None).await;
    assert_eq!(scan["trigger"], "SCAN_NOW");
    assert_eq!(scan["outcome"], "PICKED");
    assert_eq!(w.scans().await, vec![scan]);
    assert_eq!(w.pairs().await, ["SUIUSDT", "NEARUSDT"]);
    let agent = w.agent().await;
    let auto = agent.auto_pairs.unwrap();
    // Counted from now, though none was due.
    assert!(is_in(auto.next_scan_at, 4 * HOUR));
    assert_eq!((agent.status.as_str(), agent.running), ("IDLE", false));
    assert_eq!((agent.next_run_at, agent.last_run_at), (None, None));
    assert_eq!(w.model.asked(), (1, 0));
    assert_eq!(w.ok("GET", "/api/decisions", None).await, json!([]));
    // The web app is told to read again what changed.
    let mut left = vec![Topic::Agents, Topic::Decisions, Topic::Arena];
    let told = async {
        while !left.is_empty() {
            if let Ok(ServerEvent::Invalidate { topics }) = events.recv().await {
                left.retain(|topic| !topics.contains(topic));
            }
        }
    };
    let told = tokio::time::timeout(Duration::from_secs(5), told).await;
    assert!(told.is_ok(), "not told about {left:?}");
    w.rt().shutdown().await;
}

/// Starting it does not stop the scan it is in.
#[tokio::test]
async fn an_agent_can_be_started_while_it_scans() {
    let w = World::new().await;
    w.has(&["TONUSDT"]).await;
    w.model.picks(&["SUIUSDT"]);
    w.gate.hold("model");
    let (scan, ()) = tokio::join!(w.ok("POST", SCAN, None), async {
        w.gate.reached(1).await;
        w.ok("POST", "/api/agents/agent/start", None).await;
        w.gate.open();
    });
    assert_eq!(scan["outcome"], "PICKED");
    assert_eq!(w.pairs().await, ["SUIUSDT"]);
    until("its first cycle", async || w.model.asked() == (1, 1)).await;
    assert!(w.agent().await.running);
    w.rt().shutdown().await;
}

/// It waited for its next scan, which came early.
#[tokio::test]
async fn scan_now_wakes_an_agent_that_had_no_pairs() {
    for finds in [true, false] {
        let w = World::new().await;
        w.model.picks(&[]);
        w.start().await;
        assert!(is_in(w.agent().await.next_run_at, 4 * HOUR));
        if finds {
            w.model.picks(&["SUIUSDT"]);
        }
        w.ok("POST", SCAN, None).await;
        if finds {
            until("a cycle on the new pair", async || {
                w.model.asked() == (2, 1)
            })
            .await;
        } else {
            let agent = w.agent().await;
            assert_eq!((agent.status.as_str(), agent.running), ("WAITING", true));
            assert_eq!(agent.next_run_at, agent.auto_pairs.unwrap().next_scan_at);
        }
        w.rt().shutdown().await;
    }

    // One that has pairs keeps its next cycle.
    let w = World::new().await;
    w.start().await;
    let due = w.agent().await.next_run_at;
    w.ok("POST", SCAN, None).await;
    let agent = w.agent().await;
    assert_eq!((agent.next_run_at, agent.status.as_str()), (due, "WAITING"));
    w.rt().shutdown().await;
}

#[tokio::test]
async fn scan_now_is_refused() {
    let w = World::new().await;
    let post = |path: &'static str| send(&w.state, "POST", path, None);
    let error = |status: u16, text: &str| (status, json!({ "error": text }));
    let unknown = error(404, "Unknown agent");
    assert_eq!(post("/api/agents/nobody/scan").await, unknown);
    w.gate.hold("model");
    let (ran, ()) = tokio::join!(w.run(), async {
        w.gate.reached(1).await;
        let busy = error(409, "A cycle is already running for this agent");
        assert_eq!(post(SCAN).await, busy);
        w.gate.open();
    });
    ran.unwrap();
    w.edit(|agent| agent.auto_pairs = None).await;
    let chosen = error(400, "This agent's pairs are chosen by you");
    assert_eq!(post(SCAN).await, chosen);
    assert_eq!(w.model.asked().0, 1);
    w.rt().shutdown().await;
}

/// Its answer is the scan's record too, which says what went wrong.
#[tokio::test]
async fn scan_now_answers_when_it_fails_or_is_stopped() {
    let w = World::new().await;
    w.has(&["SUIUSDT"]).await;
    *w.model.picks.lock().unwrap() = Ok("no".into());
    let scan = w.ok("POST", SCAN, None).await;
    assert_eq!(scan["outcome"], "FAILED");
    assert_eq!(scan["detail"], "Response is not valid JSON");
    assert_eq!(w.agent().await.status, "IDLE");

    w.gate.hold("model");
    let (scan, ()) = tokio::join!(w.ok("POST", SCAN, None), async {
        w.gate.reached(1).await;
        w.rt()
            .call(|r| r.stop_agent("agent").unwrap())
            .await
            .unwrap();
        w.gate.open();
    });
    assert_eq!(scan["outcome"], "STOPPED");
    assert!(!w.busy().await);

    // The key, which a provider may repeat, reaches neither the record nor the refusal.
    let error = ProviderError::new(ProviderErrorCode::Auth, format!("Bad key {KEY}"));
    *w.model.picks.lock().unwrap() = Err(error);
    let scan = w.ok("POST", SCAN, None).await;
    assert_eq!(scan["outcome"], "FAILED");
    let agent = w.agent().await;
    assert_eq!(agent.status, "PAUSED");
    let refused = w.run().await.unwrap_err();
    for text in [scan.to_string(), agent.status_detail.unwrap(), refused] {
        assert!(text.contains("Bad key") && !text.contains(KEY), "{text}");
    }
    w.rt().shutdown().await;
}

#[tokio::test]
async fn scans_are_listed_newest_first() {
    let w = World::new().await;
    assert_eq!(w.ok("GET", SCANS, None).await, json!([]));
    let first = w.ok("POST", SCAN, None).await;
    // Two in the same millisecond would have no order.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = w.ok("POST", SCAN, None).await;
    assert_eq!(w.ok("GET", SCANS, None).await, json!([second, first]));
    let unknown = (404, json!({ "error": "Unknown agent" }));
    let nobody = "/api/agents/nobody/scans";
    assert_eq!(send(&w.state, "GET", nobody, None).await, unknown);
    w.rt().shutdown().await;
}

#[tokio::test]
async fn both_need_the_session() {
    let w = World::new().await;
    for (method, path) in [("POST", SCAN), ("GET", SCANS)] {
        let request = Request::builder().method(method).uri(path);
        let request = request.header("host", exchange_harness::HOST);
        let request = request.body(Body::empty()).unwrap();
        let answer = app(w.state.clone()).oneshot(request).await.unwrap();
        assert_eq!(answer.status(), 401, "{method}");
    }
    assert_eq!(w.model.asked(), (0, 0));
    w.rt().shutdown().await;
}
