//! API-owned agent configuration, and the removal of old demo data. Analysis stays in the runner.
use super::plugins::display_name;
use super::{unix_ms, Runtime};
use crate::{
    error::ApiError,
    validate::{AgentInput, AutoPairsInput},
};
use mochi_core::paper::PaperStore;
use mochi_domain::{AccountVenue, DataSource, ExchangeId, PaperAccount, Timeframe, Topic};
use mochi_store::{delete_setting, rows};
use serde_json::{value::to_raw_value, Value};

pub(super) const HOUR_MS: i64 = 3_600_000;

/// Why an agent on an exchange cannot choose its own pairs just now.
pub(super) enum NoAutoPairs {
    Offline,
    /// Its plugin is missing or cannot start, with the plugin's own text.
    Plugin(String),
    OldPlugin,
}

impl Runtime {
    /// Why an agent on `account` cannot choose its own pairs. A replay holds only pairs the owner
    /// picked beforehand, so a choice among them would look better than it is; and a Demo or real
    /// account waits until its results cover every pair an agent has traded.
    pub fn auto_pairs_refusal(&self, account: &PaperAccount) -> Option<String> {
        if account.venue != AccountVenue::Paper {
            return Some("AUTO pairs work only on live paper accounts for now".into());
        }
        if account.source == DataSource::Replay {
            return Some(
                "AUTO pairs do not work in the replay, which holds only the pairs you chose".into(),
            );
        }
        let exchange = account.market();
        self.no_auto_pairs(&exchange).map(|why| match why {
            NoAutoPairs::Offline => {
                "AUTO pairs need live market data, which is turned off (MOCHIPREP_OFFLINE=1)".into()
            }
            NoAutoPairs::Plugin(problem) => problem,
            NoAutoPairs::OldPlugin => format!(
                "Update the {} plugin: this version cannot list the whole market",
                display_name(&exchange)
            ),
        })
    }
    /// The part of [`Self::auto_pairs_refusal`] that is the exchange's.
    pub(super) fn no_auto_pairs(&self, exchange: &ExchangeId) -> Option<NoAutoPairs> {
        let is_okx = *exchange == ExchangeId::okx();
        if is_okx && self.feeds.okx.has_market_summary() {
            return None;
        }
        if !self.exchange_feeds_online {
            return Some(NoAutoPairs::Offline);
        }
        // Another exchange's feed may not run yet, so its plugin's manifest says what it can do.
        match self.plugins.venue(exchange) {
            Err(missing) => Some(NoAutoPairs::Plugin(missing.message().to_string())),
            Ok((_, manifest)) => {
                let summary = manifest.feed.is_some_and(|feed| feed.market_summary);
                (is_okx || !summary).then_some(NoAutoPairs::OldPlugin)
            }
        }
    }
    /// `before`: the agent as it is saved now, for an edit.
    fn assert_auto_pairs(
        &self,
        input: &AgentInput,
        before: Option<&rows::Agent>,
    ) -> Result<(), ApiError> {
        // One that stays as it was only keeps its settings. Its next scan says what is wrong, and
        // the owner can still change its strategy or its limits meanwhile.
        let stays = before.is_some_and(|agent| {
            agent.auto_pairs.is_some() && agent.account_id == input.account_id
        });
        if input.auto_pairs.is_none() || stays {
            return Ok(());
        }
        let account = self.require_account(&input.account_id)?;
        self.auto_pairs_refusal(&account)
            .map_or(Ok(()), |text| Err(ApiError::bad_request(text)))
    }
    pub fn assert_agent_refs(
        &self,
        provider: &str,
        account: &str,
        symbols: &[String],
    ) -> Result<(), ApiError> {
        if rows::get_provider(self.connection(), provider)
            .map_err(|e| self.api_error(e))?
            .is_none()
        {
            return Err(ApiError::bad_request("Unknown AI provider"));
        }
        let account = self
            .engine()
            .store()
            .get_account(account)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::bad_request("Unknown paper account"))?;
        for symbol in symbols {
            // Checked against the account's own exchange: a pair Bybit lists can be chosen for a
            // Bybit agent though OKX has no such pair, and one it does not list cannot.
            self.assert_tradable_on(&account, symbol)?;
        }
        Ok(())
    }
    /// Ruling 2: an agent on an exchange that cannot hold a trailing stop may neither send one
    /// nor exit by one. The agent cycle ignores both there anyway; this says so when saving.
    pub fn assert_agent_trailing(&self, input: &AgentInput) -> Result<(), ApiError> {
        if input.risk.staged_trailing_exit.is_some() {
            let account = self.require_account(&input.account_id)?;
            if let Some(refusal) = self.stages_refusal(&account) {
                return Err(ApiError::bad_request(refusal));
            }
        }
        if !(input.allow_trailing_stop || input.risk.trail_instead_of_take_profit) {
            return Ok(());
        }
        let account = self.require_account(&input.account_id)?;
        if self.account_trails(&account) {
            return Ok(());
        }
        let exchange = Self::market_exchange(&account);
        Err(ApiError::bad_request(format!(
            "Trailing stops are not available on {}. Turn them off for this agent.",
            display_name(&exchange)
        )))
    }
    pub fn create_agent(&mut self, input: AgentInput) -> Result<rows::Agent, ApiError> {
        let symbols = input.pairs();
        self.assert_agent_refs(&input.provider_id, &input.account_id, &symbols)?;
        self.assert_agent_trailing(&input)?;
        self.assert_auto_pairs(&input, None)?;
        let agent = rows::Agent {
            id: format!("agent_{}", uuid::Uuid::new_v4()),
            name: input.name,
            provider_id: input.provider_id,
            model: input.model,
            symbol: symbols.first().cloned().unwrap_or_default(),
            symbols,
            timeframe: timeframe_text(input.timeframe),
            strategy: input.strategy,
            account_id: input.account_id,
            risk: to_raw_value(&input.risk).map_err(|e| self.api_error(e))?,
            interval_sec: input.interval_sec,
            execution_mode: input.execution_mode,
            use_news: input.use_news,
            allow_trailing_stop: input.allow_trailing_stop,
            learn_from_trades: input.learn_from_trades,
            auto_pairs: input.auto_pairs.map(first_scan),
            status: "IDLE".into(),
            running: false,
            next_run_at: None,
            last_run_at: None,
            status_detail: None,
            consecutive_errors: 0,
            is_demo: false,
            created_at: unix_ms(),
        };
        rows::insert_agent(self.connection(), &agent).map_err(|e| self.api_error(e))?;
        self.invalidate(&[Topic::Agents, Topic::Arena]);
        Ok(agent)
    }
    pub fn update_agent(&mut self, id: &str, input: AgentInput) -> Result<rows::Agent, ApiError> {
        self.assert_agent_refs(&input.provider_id, &input.account_id, &input.pairs())?;
        self.assert_agent_trailing(&input)?;
        let mut agent = self.api_agent(id)?;
        self.assert_auto_pairs(&input, Some(&agent))?;
        self.assert_agent_editable(id)?;
        let source = self.require_account(&input.account_id)?.source;
        if agent.running && agent.account_id != input.account_id {
            let previous = self
                .engine()
                .store()
                .get_account(&agent.account_id)
                .map_err(|e| self.api_error(e))?;
            if previous.map(|account| account.source) != Some(source) {
                agent.next_run_at = Some(self.market_now(source));
            }
        }
        let moved = agent.account_id != input.account_id;
        let before = agent.symbols.clone();
        apply_input(&mut agent, input)?;
        // With no pairs it was waiting for its next scan, which may have moved or be gone.
        if agent.running && before.is_empty() {
            let scan = agent.auto_pairs.as_ref().and_then(|auto| auto.next_scan_at);
            agent.next_run_at = scan.or_else(|| Some(self.market_now(source)));
        }
        rows::save_agent(self.connection(), &agent).map_err(|e| self.api_error(e))?;
        // What the agent saw, and any OKX order still settling, belong to the old account. On
        // the new one it starts over: pairs seen there for the first time are only recorded.
        if moved {
            self.forget_positions(id);
        } else {
            let removed: Vec<String> = before
                .into_iter()
                .filter(|symbol| !agent.symbols.contains(symbol))
                .collect();
            self.forget_pairs(id, &removed);
        }
        self.invalidate(&[Topic::Agents, Topic::Arena]);
        Ok(agent)
    }
    /// Switches an agent between placing orders by itself and only suggesting, under the same
    /// check as an edit: refused while a cycle runs.
    pub fn set_agent_mode(&mut self, id: &str, auto: bool) -> Result<rows::Agent, ApiError> {
        let mut agent = self.api_agent(id)?;
        self.assert_agent_editable(id)?;
        agent.execution_mode = if auto { "AUTO" } else { "SIGNAL" }.into();
        rows::save_agent(self.connection(), &agent).map_err(|e| self.api_error(e))?;
        self.invalidate(&[Topic::Agents, Topic::Arena]);
        Ok(agent)
    }
    pub fn api_agent(&self, id: &str) -> Result<rows::Agent, ApiError> {
        rows::get_agent(self.connection(), id)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::not_found("Unknown agent"))
    }
    fn assert_agent_editable(&self, id: &str) -> Result<(), ApiError> {
        if self.is_agent_busy(id) {
            return Err(ApiError::conflict(
                "A cycle is already running for this agent; try again after it settles",
            ));
        }
        Ok(())
    }
    pub fn delete_agent(&mut self, id: &str) -> Result<(), ApiError> {
        let agent = self.api_agent(id)?;
        if agent.running {
            return Err(ApiError::bad_request("Stop the agent first"));
        }
        self.assert_agent_editable(id)?;
        rows::delete_agent(self.connection(), id).map_err(|e| self.api_error(e))?;
        // Messages for a deleted agent must not wait for an agent that will never run.
        self.agents.messages.remove(id);
        self.invalidate(&[Topic::Agents, Topic::Decisions, Topic::Arena]);
        Ok(())
    }
    pub fn api_signal(&self, id: &str) -> Result<Value, ApiError> {
        let signal = rows::get_decision(self.connection(), id)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::not_found("Unknown suggestion"))?;
        if signal["outcome"] != "SIGNAL" {
            return Err(ApiError::conflict("This suggestion is no longer pending"));
        }
        Ok(signal)
    }
    /// Deletes what the removed demo mode created: its agents, its accounts with their orders and
    /// ledger, and its setting. Runs at start; a database that never used the demo is unchanged.
    pub(super) fn remove_legacy_demo(&mut self) -> Result<(), ApiError> {
        // Asked in SQL, so a database without demo data is never parsed row by row here.
        if !rows::has_legacy_demo(self.connection()).map_err(|e| self.api_error(e))? {
            return Ok(());
        }
        self.engine()
            .store()
            .transaction(|| -> Result<(), mochi_core::paper::StoreFailure> {
                let failure = |e: mochi_store::StoreError| {
                    mochi_core::paper::StoreFailure::new(
                        mochi_core::paper::StoreFailureKind::Other,
                        e.to_string(),
                    )
                };
                // Accounts the user's own agents trade on stay, demo or not: deleting one would
                // break that agent's row, and with it every start of the app.
                let mut in_use = Vec::new();
                for agent in rows::list_agents(self.connection()).map_err(failure)? {
                    if agent.is_demo {
                        rows::delete_agent(self.connection(), &agent.id).map_err(failure)?;
                    } else {
                        in_use.push(agent.account_id);
                    }
                }
                for account in self.engine().store().list_accounts()? {
                    if !account.is_demo {
                        continue;
                    }
                    if in_use.contains(&account.id) {
                        // Kept as the user's account now, so this cleanup is not asked again.
                        self.connection()
                            .execute("UPDATE accounts SET is_demo=0 WHERE id=?", [&account.id])
                            .map_err(|e| failure(e.into()))?;
                    } else {
                        self.engine()
                            .store()
                            .delete_account_data(&account.id, false)?;
                    }
                }
                delete_setting(self.connection(), "demo.active").map_err(|e| {
                    mochi_core::paper::StoreFailure::new(
                        mochi_core::paper::StoreFailureKind::Other,
                        e.to_string(),
                    )
                })?;
                Ok(())
            })
            .map_err(|e| self.api_error(e))?;
        Ok(())
    }
}
fn timeframe_text(timeframe: Timeframe) -> String {
    serde_json::to_value(timeframe)
        .expect("timeframe")
        .as_str()
        .expect("timeframe string")
        .into()
}
/// AUTO pairs just turned on: the first scan is due.
fn first_scan(settings: AutoPairsInput) -> rows::AutoPairs {
    rows::AutoPairs {
        max_pairs: settings.max_pairs,
        scan_hours: settings.scan_hours,
        exclude: settings.exclude,
        next_scan_at: None,
        failures: 0,
        leaving: Vec::new(),
        problem: None,
    }
}
/// Where the agent's scans stand once `input` is saved. What a scan is asked makes a new one due;
/// another name or risk limit does not cost one, and a shorter wait brings the next one forward.
fn scans_after(agent: &rows::Agent, input: &AgentInput, now: i64) -> Option<rows::AutoPairs> {
    let next = first_scan(input.auto_pairs.clone()?);
    let Some(before) = &agent.auto_pairs else {
        return Some(next);
    };
    // The old pairs were chosen for the other account.
    if agent.account_id != input.account_id {
        return Some(next);
    }
    let sorted = |list: &[String]| {
        let mut list = list.to_vec();
        list.sort();
        list
    };
    let same = before.max_pairs == next.max_pairs
        && sorted(&before.exclude) == sorted(&next.exclude)
        && agent.strategy == input.strategy
        && agent.timeframe == timeframe_text(input.timeframe);
    let soonest = now + i64::from(next.scan_hours) * HOUR_MS;
    Some(rows::AutoPairs {
        next_scan_at: before
            .next_scan_at
            .filter(|_| same)
            .map(|at| at.min(soonest)),
        failures: before.failures,
        leaving: before.leaving.clone(),
        problem: before.problem.clone(),
        ..next
    })
}
fn apply_input(agent: &mut rows::Agent, input: AgentInput) -> Result<(), ApiError> {
    let auto_pairs = scans_after(agent, &input, unix_ms());
    if auto_pairs.is_none() {
        agent.set_pairs(input.pairs());
    } else if agent.account_id != input.account_id {
        agent.set_pairs(Vec::new());
    }
    agent.auto_pairs = auto_pairs;
    agent.name = input.name;
    agent.provider_id = input.provider_id;
    agent.model = input.model;
    agent.timeframe = timeframe_text(input.timeframe);
    agent.strategy = input.strategy;
    agent.account_id = input.account_id;
    agent.risk = to_raw_value(&input.risk).map_err(|e| ApiError::bad_request(e.to_string()))?;
    agent.interval_sec = input.interval_sec;
    agent.execution_mode = input.execution_mode;
    agent.use_news = input.use_news;
    agent.allow_trailing_stop = input.allow_trailing_stop;
    agent.learn_from_trades = input.learn_from_trades;
    Ok(())
}
