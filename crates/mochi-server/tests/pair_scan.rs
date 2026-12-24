//! Agents that choose their own pairs (AUTO).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{
    default_instrument, default_risk_settings, Candle, DataSource, ExchangeId, FeedStatus,
    InstrumentSpecification, Quote, Timeframe,
};
use mochi_plugin_host::PluginSource;
use mochi_server::config::config_from;
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::LiveFeed;
use mochi_server::{AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::rows::{self, AutoPairs};
use serde_json::{json, Value};

#[path = "support/exchange_harness.rs"]
mod exchange_harness;

use exchange_harness::{add_agent, decision, send, wall_clock, Model, OkxFeed};

const HOUR: i64 = 3_600_000;

/// OKX's live data, which can be asked for the whole market.
struct Market {
    whole: AtomicBool,
}

impl Market {
    fn new() -> Market {
        Market {
            whole: AtomicBool::new(true),
        }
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
        OkxFeed.candles(symbol, timeframe, limit)
    }
    fn list_instruments(&self, _: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(async { Ok(vec![spec("BTCUSDT"), spec("SUIUSDT")]) })
    }
    fn has_market_summary(&self) -> bool {
        self.whole.load(Ordering::SeqCst)
    }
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
        let model = Arc::new(Model::answering(
            decision("BTCUSDT", "HOLD", None, None).to_string(),
        ));
        let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
        options.live = Arc::new(Market::new());
        options.provider_factory = Some(Arc::new(move |_, _| Ok(model.clone())));
        tweak(&mut options);
        let rt = RuntimeHandle::start(options).unwrap();
        let mut config = config_from(|_| None);
        config.data_dir = std::path::PathBuf::from(".");
        let mut w = World {
            state: AppState::new(Arc::new(config), rt),
            account: String::new(),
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
    let left = w.ok("GET", there, None).await;
    assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
    assert_eq!(left[0]["symbol"], "SUIUSDT");

    let add = || Some(json!({"symbol": "SUIUSDT"}));
    let added = w.ok("POST", "/api/instruments", add()).await;
    assert_eq!(added, serde_json::to_value(spec("SUIUSDT")).unwrap());
    let lists = w.ok("GET", "/api/instruments/lists", None).await;
    assert!(lists[0].get("agentAdded").is_none(), "{lists}");
    assert_eq!(w.ok("GET", there, None).await, json!([]));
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
    async fn refused(w: &World, account: &str, text: &str) {
        let body = w.form(account);
        for (method, path) in [("POST", "/api/agents"), ("PUT", "/api/agents/agent")] {
            let (status, answer) = send(&w.state, method, path, Some(body.clone())).await;
            assert_eq!((status, &answer["error"]), (400, &json!(text)), "{method}");
        }
    }

    let w = World::new().await;
    let replay = w.new_account("Replay", DataSource::Replay, None).await;
    refused(&w, &replay, REPLAY).await;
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
        refused(&w, &account, DEMO).await;
    }
    w.rt().shutdown().await;

    let w = World::with(|o| o.live = Arc::new(mochi_server::runtime::OfflineFeed)).await;
    refused(&w, &w.account, OFFLINE).await;
    w.rt().shutdown().await;

    let missing = "Needs the OKX plugin. Install it in Settings > Exchanges.";
    let w = World::with(|o| o.plugin_feed = true).await;
    refused(&w, &w.account, missing).await;
    let bybit = w
        .new_account("Bybit", DataSource::Live, Some("bybit"))
        .await;
    refused(&w, &bybit, &missing.replace("OKX", "Bybit")).await;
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
    refused(&w, &w.account, OLD).await;
    let bybit = w
        .new_account("Bybit", DataSource::Live, Some("bybit"))
        .await;
    refused(&w, &bybit, &OLD.replace("OKX", "Bybit")).await;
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
    w.rt().shutdown().await;
}
