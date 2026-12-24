//! Lifecycle and provider ownership. Slow work is owned by the actor, never by a self-handle.
use super::{LiveFeed, Runtime, RuntimeHandle};
use crate::error::ApiError;
use futures_util::{future::BoxFuture, stream::FuturesUnordered};
use mochi_ai::{
    AiProvider, ProviderConfig, ProviderError, ProviderErrorCode, ProviderKind, RemoteProvider,
};
use mochi_core::paper::PaperStore;
use mochi_domain::registry::Instruments;
use mochi_domain::{DataSource, ExchangeId, PaperAccount, Topic, VaultStatus};
use mochi_store::rows;
use mochi_vault::{provider_context, seal};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap, sync::Arc};
use tokio::sync::oneshot;

pub type ProviderFactory =
    Arc<dyn Fn(&ProviderConfig, &str) -> Result<Arc<dyn AiProvider>, ProviderError> + Send + Sync>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CycleTrigger {
    Analyze,
    RunOnce,
    Schedule,
    /// A position on one of its pairs changed while the agent waited.
    PositionChange,
    /// The owner told the agent something. Recorded as a run by hand, as it always was; unlike
    /// one, it never starts a scan, since the message is about the pairs the agent has.
    #[serde(rename = "RUN_ONCE", skip_deserializing)]
    Message,
}
pub(super) type CycleReply = oneshot::Sender<Result<Option<Value>, ApiError>>;
#[derive(Default)]
pub(super) struct Agents {
    pub keys: HashMap<String, String>,
    pub factory: Option<ProviderFactory>,
    pub active: HashMap<String, String>,
    pub generations: HashMap<String, u64>,
    pub pending: FuturesUnordered<BoxFuture<'static, super::agent_cycle::Completion>>,
    /// Messages from the user per agent, oldest first, waiting for that agent's next model call,
    /// each with the number it was handed in under. In memory only: a message is about the
    /// market right now, and a restart makes it stale.
    pub messages: HashMap<String, Vec<(u64, String)>>,
    pub next_message: u64,
    /// The message the agent's current cycle was begun with, by agent: no other cycle sees it.
    pub told: HashMap<String, ToldCycle>,
    pub(super) watch: super::position_watch::PositionWatch,
}

/// Characters of messages that may wait for one agent's next call, all of them together, and
/// how many messages. Both bound what one prompt can grow by while a cycle is busy.
const WAITING_MESSAGES_MAX: usize = 4000;
const WAITING_MESSAGES_COUNT: usize = 10;

/// A message handed in with its own cycle, see [`RuntimeHandle::tell_agent`].
pub(super) struct ToldCycle {
    /// Taken by the cycle's model call.
    pub text: Option<String>,
    /// Whether the owner agreed that this cycle may place orders on an exchange.
    pub confirmed: bool,
    pub done: oneshot::Sender<Result<ToldEnd, ApiError>>,
}

/// How a cycle begun with a message ended.
#[derive(Debug)]
pub(super) struct ToldEnd {
    /// Whether the model was asked, with the message.
    pub read: bool,
    /// The cycle's decisions, one per pair.
    pub records: Vec<Value>,
}

/// On what an agent trades, for an owner's agreement to be about.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Terms {
    pub account: String,
    pub symbols: Vec<String>,
    pub armed: bool,
}

/// What [`RuntimeHandle::tell_agent`] came to.
pub(super) enum Told {
    /// The agent would trade by itself, and the owner has not agreed to that, or to other terms.
    NeedsConfirmation,
    /// The cycle runs; its end is sent here.
    Started(oneshot::Receiver<Result<ToldEnd, ApiError>>),
}

impl Agents {
    /// Every message waiting for `agent`, oldest first, as the one text its next prompt gets.
    pub(super) fn take_messages(&mut self, agent: &str) -> Option<String> {
        let mut texts: Vec<String> = self
            .messages
            .remove(agent)
            .into_iter()
            .flatten()
            .map(|(_, text)| text)
            .collect();
        texts.extend(self.told.get_mut(agent).and_then(|told| told.text.take()));
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }
}
impl RuntimeHandle {
    pub async fn run_cycle(
        &self,
        id: impl Into<String>,
        trigger: CycleTrigger,
    ) -> Result<Option<Value>, ApiError> {
        let id = id.into();
        let (reply, done) = oneshot::channel();
        self.call(move |r| r.begin_cycle(&id, trigger, Some(reply)))
            .await??;
        done.await.map_err(|_| self.reply_error())?
    }

    /// Hands the agent a message for its next model call, and starts that cycle now. When a
    /// cycle is already running, or this one ends before asking the model, the message waits
    /// for the next one; a cycle that cannot start at all drops it, so it never surprises later.
    pub async fn message_agent(
        &self,
        id: impl Into<String>,
        text: String,
    ) -> Result<Option<Value>, ApiError> {
        let id = id.into();
        let key = id.clone();
        // A second message while the first still waits joins it, rather than replacing it.
        let number = self
            .call(move |r| {
                r.api_agent(&key)?;
                let number = r.agents.next_message;
                let waiting = r.agents.messages.entry(key).or_default();
                let used: usize = waiting.iter().map(|(_, t)| t.chars().count()).sum();
                if waiting.len() >= WAITING_MESSAGES_COUNT
                    || used + text.chars().count() > WAITING_MESSAGES_MAX
                {
                    return Err(ApiError::conflict(
                        "Too many messages are waiting for this agent's next cycle",
                    ));
                }
                waiting.push((number, text));
                r.agents.next_message += 1;
                Ok(number)
            })
            .await??;
        let result = self.run_cycle(id.clone(), CycleTrigger::Message).await;
        if result.is_err() {
            // Only this request's message: another may have arrived meanwhile and still waits.
            self.call(move |r| {
                if let Some(waiting) = r.agents.messages.get_mut(&id) {
                    waiting.retain(|(n, _)| *n != number);
                    if waiting.is_empty() {
                        r.agents.messages.remove(&id);
                    }
                }
            })
            .await?;
        }
        result
    }

    /// Runs one cycle with `text` in its prompt, which no other cycle ever sees. `agreed` are the
    /// terms on which the owner lets the agent trade at once. Refused while the agent is busy.
    pub(super) async fn tell_agent(
        &self,
        id: String,
        text: String,
        agreed: Option<Terms>,
    ) -> Result<Told, ApiError> {
        // One step on the task, so the account is not armed, nor another cycle begun, between
        // the check and this cycle.
        self.call(move |r| {
            let agent = r.api_agent(&id)?;
            if r.is_agent_busy(&id) {
                return Err(ApiError::conflict(
                    "This agent is busy. Try again in a moment.",
                ));
            }
            let confirmed = match agreed {
                Some(agreed) if agreed == r.terms(&agent) => true,
                Some(_) => return Ok(Told::NeedsConfirmation),
                None if r.trades_by_itself(&agent)? => return Ok(Told::NeedsConfirmation),
                None => false,
            };
            let (done, end) = oneshot::channel();
            let text = Some(text);
            let told = ToldCycle {
                text,
                confirmed,
                done,
            };
            r.agents.told.insert(id.clone(), told);
            if let Err(error) = r.begin_cycle(&id, CycleTrigger::Message, None) {
                r.agents.told.remove(&id);
                return Err(error);
            }
            Ok(Told::Started(end))
        })
        .await?
    }
}
impl Runtime {
    pub(super) fn terms(&self, agent: &rows::Agent) -> Terms {
        Terms {
            account: agent.account_id.clone(),
            symbols: agent.symbols.clone(),
            armed: self.is_armed(&agent.account_id),
        }
    }
    /// Frees an agent whose cycle ended in a panic, and whoever waits for it.
    pub(super) fn abandon_cycle(&mut self, id: &str) {
        self.agents.active.remove(id);
        self.agents.told.remove(id);
        let Ok(mut agent) = self.require_agent(id) else {
            return;
        };
        if agent.status == "ANALYZING" || agent.status == "EXECUTING" {
            agent.status = if agent.running { "WAITING" } else { "IDLE" }.into();
            if let Err(error) = self.save_agent(&agent) {
                tracing::warn!(error = %error.message(), "could not settle an agent's status");
            }
        }
    }
    /// Whether a cycle of `agent` can place orders on an exchange without asking the owner.
    pub(super) fn trades_by_itself(&self, agent: &rows::Agent) -> Result<bool, ApiError> {
        let account = self.require_account(&agent.account_id)?;
        Ok(agent.execution_mode == "AUTO"
            && account.venue != mochi_domain::AccountVenue::Paper
            && self.is_armed(&account.id))
    }
    pub fn require_agent(&self, id: &str) -> Result<rows::Agent, ApiError> {
        rows::get_agent(self.connection(), id)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::bad_request(format!("Unknown agent {id}")))
    }
    pub(super) fn save_agent(&mut self, agent: &rows::Agent) -> Result<(), ApiError> {
        rows::save_agent(self.connection(), agent).map_err(|e| self.api_error(e))?;
        self.invalidate(&[Topic::Agents]);
        Ok(())
    }
    pub fn is_agent_busy(&self, id: &str) -> bool {
        self.agents.active.contains_key(id)
    }
    pub fn start_agent(&mut self, id: &str) -> Result<(), ApiError> {
        let mut a = self.require_agent(id)?;
        self.assert_can_run(&a)?;
        let source = self.require_account(&a.account_id)?.source;
        if source == DataSource::Replay {
            self.assert_replay_loaded()?;
        }
        a.running = true;
        a.status = "WAITING".into();
        a.next_run_at = Some(self.market_now(source));
        a.status_detail = None;
        a.consecutive_errors = 0;
        self.save_agent(&a)?;
        // A scan goes on: it only chooses the pairs the agent now starts with.
        if self.is_agent_busy(id) && !self.is_scanning(id) {
            *self.agents.generations.entry(id.into()).or_default() += 1;
        }
        Ok(())
    }
    pub fn resume_agent(&mut self, id: &str) -> Result<(), ApiError> {
        self.start_agent(id)
    }
    fn halt_agent(
        &mut self,
        id: &str,
        status: &str,
        detail: Option<String>,
    ) -> Result<(), ApiError> {
        let mut a = self.require_agent(id)?;
        *self.agents.generations.entry(id.into()).or_default() += 1;
        a.running = false;
        a.status = status.into();
        a.next_run_at = None;
        a.status_detail = detail;
        self.save_agent(&a)
    }
    pub fn pause_agent(&mut self, id: &str, detail: Option<String>) -> Result<(), ApiError> {
        self.halt_agent(id, "PAUSED", detail)
    }
    pub fn stop_agent(&mut self, id: &str) -> Result<(), ApiError> {
        self.halt_agent(id, "IDLE", None)
    }
    pub fn stop_all_agents(&mut self) -> Result<usize, ApiError> {
        let agents = rows::list_agents(self.connection()).map_err(|e| self.api_error(e))?;
        let mut count = 0;
        for a in agents {
            if a.running || a.status != "IDLE" {
                self.halt_agent(&a.id, "IDLE", Some("Stopped by Stop All".into()))?;
                count += 1;
            }
        }
        self.retire_all_signals()?;
        Ok(count)
    }
    /// Stop All: must leave nothing able to trade real money by accident. Returns how many agents
    /// it stopped.
    pub fn stop_everything(&mut self) -> Result<usize, ApiError> {
        // Done first so a storage failure while stopping agents cannot leave an account armed,
        // and the replay is stopped whether or not stopping the agents failed.
        self.disarm(None);
        let stopped = self.stop_all_agents();
        self.set_playing(false);
        stopped
    }
    pub fn pause_account_agents(&mut self, account: &str, detail: &str) -> Result<(), ApiError> {
        let mut first_error = None;
        for a in rows::list_agents(self.connection()).map_err(|e| self.api_error(e))? {
            if a.account_id == account && a.running {
                // One agent failing to pause must not leave the others trading: try them all.
                if let Err(error) = self.pause_agent(&a.id, Some(detail.into())) {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    /// Node's `setKey`: sealed while unlocked, refused while locked, plaintext while OFF.
    pub fn set_key(&mut self, id: &str, key: &str) -> Result<(), ApiError> {
        let now = super::unix_ms();
        let saved = match (self.vault_status()?, self.data_key()) {
            (VaultStatus::Locked, _) => {
                return Err(ApiError::bad_request(
                    "Unlock MochiPrep with your master password first",
                ))
            }
            (VaultStatus::Unlocked, Some(data_key)) => {
                let sealed = seal(data_key, key, &provider_context(id));
                mochi_store::save_sealed_provider_key(self.connection(), id, &sealed, now)
            }
            _ => rows::save_provider_key(self.connection(), id, key, now),
        };
        saved.map_err(|e| self.api_error(e))?;
        self.agents.keys.insert(id.into(), key.into());
        self.invalidate(&[Topic::Providers]);
        Ok(())
    }
    pub fn delete_key(&mut self, id: &str) -> Result<(), ApiError> {
        rows::delete_provider_key(self.connection(), id).map_err(|e| self.api_error(e))?;
        self.agents.keys.remove(id);
        self.invalidate(&[Topic::Providers]);
        Ok(())
    }
    pub fn delete_provider(&mut self, id: &str) -> Result<(), ApiError> {
        // SQLite cascades both durable key formats within this DELETE.
        rows::delete_provider(self.connection(), id).map_err(|e| self.api_error(e))?;
        self.agents.keys.remove(id);
        self.invalidate(&[Topic::Providers]);
        Ok(())
    }
    /// Node's `providerViews()`: a provider has a key when its key is loaded. While unlocked
    /// that includes sealed keys, which the plaintext table no longer holds.
    pub fn provider_views(&self) -> Result<Vec<rows::ProviderView>, ApiError> {
        let status = self.vault_status()?;
        let mut views = rows::list_provider_views(self.connection(), status != VaultStatus::Off)
            .map_err(|e| self.api_error(e))?;
        if status == VaultStatus::Unlocked {
            for view in &mut views {
                view.has_key = !view.requires_key || self.agents.keys.contains_key(&view.id);
            }
        }
        Ok(views)
    }
    pub(super) fn resolve_provider(
        &self,
        agent: &rows::Agent,
    ) -> Result<(Arc<dyn AiProvider>, ProviderConfig), ProviderError> {
        let fail = |s: String| ProviderError::new(ProviderErrorCode::BadResponse, self.redact(&s));
        let c = rows::get_provider(self.connection(), &agent.provider_id)
            .map_err(|e| fail(e.to_string()))?
            .ok_or_else(|| {
                ProviderError::new(
                    ProviderErrorCode::NoKey,
                    "The AI provider for this agent was removed",
                )
            })?;
        let provider = self.provider_for(&c)?;
        Ok((provider, c))
    }
    pub fn provider_for(&self, c: &ProviderConfig) -> Result<Arc<dyn AiProvider>, ProviderError> {
        let fail = |s: String| ProviderError::new(ProviderErrorCode::BadResponse, self.redact(&s));
        let key = self
            .agents
            .keys
            .get(&c.id)
            .map(String::as_str)
            .unwrap_or("");
        if c.kind == ProviderKind::Mock {
            return Err(ProviderError::new(
                ProviderErrorCode::BadResponse,
                "Mock AI was removed. Pick another AI provider for this agent.",
            ));
        }
        if key.is_empty() {
            return Err(ProviderError::new(
                ProviderErrorCode::NoKey,
                if self
                    .vault_status()
                    .map_err(|e| fail(e.message().to_string()))?
                    == VaultStatus::Locked
                {
                    format!(
                        "Unlock MochiPrep with your master password to load the key for \"{}\".",
                        c.name
                    )
                } else {
                    format!("No API key saved for \"{}\". Enter it in Settings.", c.name)
                },
            ));
        }
        Ok(match &self.agents.factory {
            Some(f) => f(c, key)?,
            None => Arc::new(RemoteProvider::new(c.clone(), key.into())?),
        })
    }
    pub(super) fn market_now(&self, source: DataSource) -> i64 {
        match source {
            DataSource::Replay => super::lock(&self.replay).now(),
            DataSource::Live => super::unix_ms(),
        }
    }
    /// The exchange whose market data an account's agents read on live data: the one it trades
    /// on, or the one a paper account was made on, whose quotes its engine fills against.
    pub(super) fn market_exchange(account: &PaperAccount) -> ExchangeId {
        account.market()
    }

    /// [`Self::market_exchange`] by account id; OKX for an account that cannot be read.
    pub(super) fn account_market(&self, account_id: &str) -> ExchangeId {
        self.require_account(account_id)
            .map_or_else(|_| ExchangeId::okx(), |account| account.market())
    }

    /// The live feed an account's agents read quotes and candles from: its exchange's, never
    /// another's. `None` while that exchange's feed does not run.
    pub(super) fn market_feed(&self, account: &PaperAccount) -> Option<Arc<dyn LiveFeed>> {
        self.feeds.get(&Self::market_exchange(account))
    }

    /// The quote an account's agent decides and is risk-checked on: the replay's, or the live
    /// one of the account's own exchange.
    pub(super) fn market_quote(
        &self,
        account: &PaperAccount,
        symbol: &str,
    ) -> Option<mochi_domain::Quote> {
        match account.source {
            DataSource::Replay => super::lock(&self.replay).get_quote_on(&account.market(), symbol),
            DataSource::Live => self.market_feed(account)?.get_quote(symbol),
        }
    }

    /// Why an agent on `account` skips `symbol`: its exchange does not list it (ruling 7), or
    /// lists it with a spec still waiting for its brackets, which is not tradable yet (ruling 2).
    /// A pending pair the account holds a position on is not skipped, so the agent can still
    /// exit or protect it; its entries are refused in [`Self::assess`].
    /// OKX's pairs and paper accounts are as before: every registered pair is OKX's own.
    pub(super) fn unlisted(&self, account: &PaperAccount, symbol: &str) -> Option<String> {
        let exchange = Self::market_exchange(account);
        if exchange == ExchangeId::okx() {
            return None;
        }
        if account.source == DataSource::Replay {
            let replayed = super::lock(&self.replay).has_on(&exchange, symbol);
            let name = super::plugins::display_name(&exchange);
            return (!replayed).then(|| {
                format!("The loaded replay has no {name} {symbol}, so this agent skips it")
            });
        }
        let waits = self.awaits_brackets_for(account, symbol);
        // A pair only the other environment's read completed is not listed for this account.
        let listed = !waits
            && self
                .contract_registry(&exchange)
                .is_some_and(|registry| registry.get(symbol).is_some());
        let name = super::plugins::display_name(&exchange);
        // A paper position is closed by its own specs, whatever the exchange lists now.
        if !listed && ((waits && self.holds(account, symbol)) || self.holds_paper(account, symbol))
        {
            return None;
        }
        (!listed).then(|| {
            if waits {
                format!(
                    "{name} has not reported {symbol}'s leverage brackets yet, so this agent skips it"
                )
            } else {
                format!("{name} does not list {symbol}, so this agent skips it")
            }
        })
    }

    /// Whether the paper account `account` has an open position on `symbol`.
    pub(super) fn holds_paper(&self, account: &PaperAccount, symbol: &str) -> bool {
        account.venue == mochi_domain::AccountVenue::Paper
            && matches!(
                self.engine.store().get_open_position(&account.id, symbol),
                Ok(Some(_))
            )
    }

    /// Whether `account`'s exchange session holds a position on `symbol`.
    fn holds(&self, account: &PaperAccount, symbol: &str) -> bool {
        self.exchange_session(&account.id).is_some_and(|session| {
            session
                .engine
                .positions()
                .iter()
                .any(|view| view.position.symbol == symbol)
        })
    }

    /// The contract specs an agent on `account` is risk-checked and sized by: its exchange's own,
    /// with the pairs waiting for their brackets, which only a held position's exit or
    /// protection reaches (entries on them are refused before sizing, see [`Self::assess`]).
    /// Paper accounts are sized by the paper engine's registry of their market, OKX accounts by
    /// its OKX one.
    pub(super) fn risk_instruments(&self, account: &PaperAccount) -> Cow<'_, Instruments> {
        let exchange = Self::market_exchange(account);
        if exchange == ExchangeId::okx() {
            return Cow::Borrowed(self.engine.instruments());
        }
        if account.venue == mochi_domain::AccountVenue::Paper {
            return match self.engine.market_instruments(&exchange) {
                Some(registry) => Cow::Borrowed(registry),
                None => Cow::Owned(Instruments::empty()),
            };
        }
        let Some(tradable) = self.contract_registry(&exchange) else {
            return Cow::Owned(Instruments::empty());
        };
        // Every cycle asks, so the registry is copied only when pending pairs must join it.
        if !self.has_pending_pairs(&exchange) {
            return Cow::Borrowed(tradable);
        }
        let mut registry = Instruments::empty();
        for spec in self.exchange_specs(&exchange).iter() {
            registry.register(spec.clone());
        }
        Cow::Owned(registry)
    }
    pub(super) fn tick_agents(&mut self, source: DataSource) -> Result<(), ApiError> {
        self.expire_signals(source)?;
        let now = self.market_now(source);
        for a in rows::list_agents(self.connection()).map_err(|e| self.api_error(e))? {
            // An agent whose lost-sync pause is still owed stays unscheduled until the pause
            // lands: it was reported paused, so it must not trade meanwhile.
            let pause_owed = self.pause_owed.contains(&a.account_id);
            if !a.running {
                self.forget_positions(&a.id);
                continue;
            }
            // While its account's sync is failing, an agent waits instead of asking the model:
            // its orders would be refused as unsynced, and a cycle that is due runs as soon as
            // sync is back. Inside the grace period it is still running; past it, it has been
            // paused, and Resume is refused until a sync succeeds (`assert_can_run`).
            if pause_owed
                || self.sync_failing(&a.account_id)
                || self.is_agent_busy(&a.id)
                || self.require_account(&a.account_id)?.source != source
            {
                continue;
            }
            // Read every tick, so a change is reported once even when the schedule is due too.
            let changed = self.positions_changed(&a);
            if a.next_run_at.is_some_and(|at| at <= now) {
                self.begin_cycle(&a.id, CycleTrigger::Schedule, None)?;
            } else if changed {
                self.begin_cycle(&a.id, CycleTrigger::PositionChange, None)?;
            }
        }
        Ok(())
    }
}
