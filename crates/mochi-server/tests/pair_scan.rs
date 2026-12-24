//! Agents that choose their own pairs (AUTO).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{
    default_risk_settings, Candle, DataSource, ExchangeId, FeedStatus, Quote, Timeframe,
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
    fn has_market_summary(&self) -> bool {
        self.whole.load(Ordering::SeqCst)
    }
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

