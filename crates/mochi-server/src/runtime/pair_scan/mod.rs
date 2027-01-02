//! An agent that chooses its own pairs looks over its exchange here.
//!
//! A scan is the agent's one piece of work, as a cycle is, and holds the same slot. It reads the
//! market, the candles and the model's answer off the actor, and comes back to the actor for every
//! decision. It only changes which pairs the agent has: it places no order, and entries still come
//! from the cycle alone.
mod shortlist;

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use mochi_ai::{
    build_scan_system_prompt, build_scan_user_prompt, indicator_snapshot, redact_secrets,
    AiProvider, AiRequest, AiResponse, ProviderConfig, ProviderError, ScanPair,
};
use mochi_core::paper::PaperStore;
use mochi_domain::{
    Candle, ExchangeId, InstrumentSpecification, MarketSummary, PaperAccount, Timeframe, Topic,
};
use mochi_store::rows;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::agent_cycle::{
    add_usage, ask, is_stale_entry, truncate_utf16, Completion, SaveFailure, NO_FEED,
};
use super::agent_execution::PAIR_GONE;
use super::agents::{CycleReply, CycleTrigger};
use super::ai_api::HOUR_MS;
use super::execution::ExecutionTarget;
use super::live_feed::LiveFeed;
use super::plugins::display_name;
use super::{complete_spec, incomplete, unix_ms, Runtime, RuntimeHandle};
use crate::agent_parse::{parse_picks, Pick};
use crate::error::ApiError;
use shortlist::{settle, shortlist, Candidate, Change, PairChange, Settled, NOT_PICKED};

/// Pairs the model may name beyond the agent's maximum, for when one before them is taken.
const SPARES: usize = 5;
/// As many bars as a cycle reads, and as few closed ones as it accepts.
const BARS: usize = 200;
const MIN_CLOSED: usize = 30;
/// After this many pairs in a row without candles a scan gives up: with the network down, every
/// further request would only wait for its timeout.
const UNREAD_BEFORE_FAILURE: usize = 3;
/// After this many failed scans in a row, the next waits as long as after one that worked.
const FAILURES_BEFORE_WAIT: u32 = 3;
/// What a scan's id starts with. While it runs, that id holds the agent's busy slot.
const SCAN_ID: &str = "scan_";
const REASON_MAX: usize = 200;
const REPLY_MAX: usize = 8000;

/// What follows a scan.
pub(super) enum Then {
    /// The cycle that found the scan due.
    Cycle(CycleTrigger, Option<CycleReply>),
    /// Nothing: the owner asked for a scan alone, and gets its record.
    Answer(oneshot::Sender<Result<Value, ApiError>>),
}

pub(super) struct Scan {
    agent: rows::Agent,
    record: Value,
    exchange: ExchangeId,
    timeframe: Timeframe,
    generation: u64,
    secrets: Vec<String>,
    /// The pairs the model may pick, each with its exchange's own contract.
    offered: Vec<InstrumentSpecification>,
    /// Why a pair the agent has was not among them.
    unfit: HashMap<String, String>,
    then: Then,
}

/// The market in one answer: a row per pair, and the contracts.
type Market = (Vec<MarketSummary>, Vec<InstrumentSpecification>);

/// What came back from outside the actor.
pub(super) enum ScanStep {
    Market(Result<Market, String>),
    Candles(Result<Vec<(Candidate, Vec<Candle>)>, String>),
    Model(Result<AiResponse, ProviderError>),
}

/// What a scan does next.
enum Next {
    Market(Arc<dyn LiveFeed>),
    Candles(Arc<dyn LiveFeed>, Vec<Candidate>),
    Model(Arc<dyn AiProvider>, ProviderConfig, Box<AiRequest>),
    End(End),
}

enum End {
    /// The agent has these pairs now, and why.
    Settled(&'static str, Settled),
    /// The agent keeps the pairs it had.
    Failed(String),
    /// As a failure, and every later model call would fail the same way: the agent is paused.
    Critical(String),
    /// The agent was stopped meanwhile. Nothing changes.
    Stopped,
}

fn failed(why: impl Into<String>) -> Next {
    Next::End(End::Failed(why.into()))
}

impl Scan {
    pub(super) fn identity(&self) -> (String, String) {
        let token = self.record["id"].as_str().unwrap_or_default();
        (self.agent.id.clone(), token.to_string())
    }

    fn clean(&self, text: &str) -> String {
        redact_secrets(text, self.secrets.iter().map(String::as_str))
    }

    /// Text the model wrote, safe to keep. Cleaned before it is cut, so a cut cannot leave the
    /// first half of a key.
    fn quote(&self, text: &str) -> String {
        self.clean(text).chars().take(REASON_MAX).collect()
    }

    fn settings(&self) -> &rows::AutoPairs {
        let settings = self.agent.auto_pairs.as_ref();
        settings.expect("only an agent that chooses its own pairs scans")
    }

    fn max(&self) -> usize {
        self.settings().max_pairs as usize
    }
}

impl RuntimeHandle {
    /// Has an agent look for pairs now, and answers with the record of that.
    pub async fn scan_pairs(&self, id: String) -> Result<Value, ApiError> {
        let (reply, done) = oneshot::channel();
        self.call(move |r| {
            let agent = r.api_agent(&id)?;
            if agent.auto_pairs.is_none() {
                return Err(ApiError::bad_request(
                    "This agent's pairs are chosen by you",
                ));
            }
            if r.is_agent_busy(&id) {
                return Err(ApiError::conflict(
                    "A cycle is already running for this agent",
                ));
            }
            r.or_abandon(&id, |r| r.begin_scan(agent, Then::Answer(reply)))
        })
        .await??;
        done.await.map_err(|_| self.reply_error())?
    }
}

impl Runtime {
    /// Whether `agent`'s next cycle starts with a scan.
    pub(super) fn scan_is_due(agent: &rows::Agent) -> bool {
        let settings = agent.auto_pairs.as_ref();
        settings.is_some_and(|auto| auto.next_scan_at.is_none_or(|at| at <= unix_ms()))
    }

    /// Whether what keeps `id` busy is a scan.
    pub(super) fn is_scanning(&self, id: &str) -> bool {
        let token = self.agents.active.get(id);
        token.is_some_and(|token| token.starts_with(SCAN_ID))
    }

    pub(super) fn begin_scan(
        &mut self,
        mut agent: rows::Agent,
        then: Then,
    ) -> Result<(), ApiError> {
        let account = self.require_account(&agent.account_id)?;
        let timeframe: Timeframe =
            serde_json::from_value(json!(agent.timeframe)).map_err(|e| self.api_error(e))?;
        let trigger = match &then {
            Then::Cycle(trigger, _) => json!(trigger),
            Then::Answer(_) => json!("SCAN_NOW"),
        };
        agent.status = "ANALYZING".into();
        agent.status_detail = None;
        self.save_agent(&agent)?;
        let id = format!("{SCAN_ID}{}", uuid::Uuid::new_v4());
        let mut scan = Scan {
            record: json!({
                "id": id, "agentId": agent.id, "ts": unix_ms(), "trigger": trigger,
                "outcome": "FAILED", "detail": null, "market": 0, "passed": 0, "looked": 0,
                "maxPairs": agent.auto_pairs.as_ref().map(|auto| auto.max_pairs),
                "changes": [], "nextScanAt": null, "providerKind": null, "model": agent.model,
                "rawResponse": null, "latencyMs": null, "inputTokens": null,
                "outputTokens": null, "estimatedCost": null,
            }),
            exchange: account.market(),
            timeframe,
            generation: *self.agents.generations.get(&agent.id).unwrap_or(&0),
            secrets: self.secrets(),
            offered: Vec::new(),
            unfit: HashMap::new(),
            then,
            agent,
        };
        self.agents.active.insert(scan.agent.id.clone(), id);
        let next = self.ask_the_market(&mut scan, &account);
        self.handle_engine_events();
        self.go_on(scan, next);
        Ok(())
    }

    pub(super) fn complete_scan(&mut self, mut scan: Scan, step: ScanStep) {
        let next = match self.scan_is_current(&scan) {
            Err(e) => Err(e),
            Ok(false) => Ok(Next::End(End::Stopped)),
            Ok(true) => match step {
                ScanStep::Market(answer) => self.look_at_the_market(&mut scan, answer),
                ScanStep::Candles(read) => self.ask_the_model(&mut scan, read),
                ScanStep::Model(answer) => self.use_the_picks(&mut scan, answer),
            },
        };
        self.go_on(scan, next);
    }

    /// Whether the agent is still the one that began to scan, on the same account and provider,
    /// and was not stopped or started since.
    fn scan_is_current(&self, scan: &Scan) -> Result<bool, ApiError> {
        let (was, id) = (&scan.agent, &scan.agent.id);
        let now = rows::get_agent(self.connection(), id).map_err(|e| self.api_error(e))?;
        let generation = *self.agents.generations.get(id).unwrap_or(&0);
        Ok(generation == scan.generation
            && now.is_some_and(|now| {
                now.created_at == was.created_at
                    && now.account_id == was.account_id
                    && now.provider_id == was.provider_id
            }))
    }

    fn go_on(&mut self, mut scan: Scan, next: Result<Next, ApiError>) {
        let next = next.unwrap_or_else(|e| failed(e.message()));
        let work: BoxFuture<'static, Completion> = match next {
            Next::End(end) => return self.finish_scan(scan, end),
            Next::Market(feed) => Box::pin(async move {
                let both = async {
                    let asked = (feed.market_summary(), feed.list_instruments(false));
                    let (rows, contracts) = futures_util::join!(asked.0, asked.1);
                    Ok((rows?, contracts?))
                };
                let answer = guarded(both).await;
                Completion::Scan(Box::new(scan), ScanStep::Market(answer))
            }),
            Next::Candles(feed, pairs) => Box::pin(async move {
                let read = read_candles(&*feed, &scan, pairs).await;
                Completion::Scan(Box::new(scan), ScanStep::Candles(read))
            }),
            Next::Model(provider, config, request) => Box::pin(async move {
                let (response, latency) = ask(provider, &request).await;
                add_usage(&mut scan.record, &config, &response, latency, true);
                Completion::Scan(Box::new(scan), ScanStep::Model(response))
            }),
        };
        self.agents.pending.push(work);
    }

    // ---- the steps on the actor ----------------------------------------------------------------

    /// Clears the agent's unfilled entries, as every cycle does, then asks for the whole market.
    fn ask_the_market(
        &mut self,
        scan: &mut Scan,
        account: &PaperAccount,
    ) -> Result<Next, ApiError> {
        // Saved when this was possible: the plugin or its feed may have changed since.
        if let Some(why) = self.auto_pairs_refusal(account) {
            return Ok(failed(why));
        }
        for order in self.venue_open_orders(&ExecutionTarget::Paper, &account.id)? {
            if !is_stale_entry(&order, &scan.agent.id) {
                continue;
            }
            if let Err(error) = self.engine.cancel_order(&order.id) {
                // Still open, so its pair counts as held.
                tracing::warn!("could not cancel an entry before a scan: {error}");
            }
        }
        if self.held_pairs(&scan.agent)?.len() >= scan.max() {
            return Ok(Next::End(self.drop_the_rest(scan, "NO_SLOTS")?));
        }
        Ok(match self.market_feed(account) {
            Some(feed) => Next::Market(feed),
            None => failed(NO_FEED),
        })
    }

    /// Leaves the pairs worth showing the model, and asks for their candles.
    fn look_at_the_market(
        &mut self,
        scan: &mut Scan,
        answer: Result<Market, String>,
    ) -> Result<Next, ApiError> {
        let name = display_name(&scan.exchange);
        let (rows, contracts) = match answer {
            Ok(answer) => answer,
            Err(error) => return Ok(failed(format!("Could not read the market: {error}"))),
        };
        // An exchange always has pairs, so this is an answer to doubt, not a market without any.
        if rows.is_empty() || contracts.is_empty() {
            return Ok(failed(format!("{name} answered with no pairs")));
        }
        let Some(tradable) = self.tradable_now(&scan.exchange, &contracts) else {
            return Ok(failed(NO_FEED));
        };
        if tradable.is_empty() {
            return Ok(failed(format!(
                "{name} has not reported any leverage limits yet. Connect a {name} account once to read them."
            )));
        }
        let conflicts = self.conflicts(&scan.agent)?;
        let okx = scan.exchange == ExchangeId::okx();
        let why_not = |symbol: &str| {
            if scan.settings().exclude.iter().any(|s| s == symbol) {
                Some("On this agent's list of pairs never to choose".to_string())
            } else if okx && self.is_removed(symbol) {
                Some("Removed from the pair list in Settings".into())
            } else if !tradable.contains(symbol) {
                Some(format!(
                    "Not a crypto pair that can be traded on {name} now"
                ))
            } else {
                conflicts.get(symbol).cloned()
            }
        };
        let list = shortlist(&rows, &scan.agent.symbols, unix_ms(), |symbol| {
            why_not(symbol).is_none()
        });
        let shown: HashSet<&str> = list.pairs.iter().map(|p| p.symbol.as_str()).collect();
        let left_out = scan.agent.symbols.iter();
        let unfit = left_out
            .filter(|symbol| !shown.contains(symbol.as_str()))
            .map(|symbol| {
                let why = why_not(symbol).unwrap_or_else(|| "It does not pass the filter".into());
                (symbol.clone(), why)
            })
            .collect();
        scan.unfit = unfit;
        scan.offered = contracts;
        scan.offered
            .retain(|spec| shown.contains(spec.symbol.as_str()));
        scan.record["market"] = json!(list.market);
        scan.record["passed"] = json!(list.passed);
        if list.pairs.is_empty() {
            return Ok(Next::End(self.drop_the_rest(scan, "NO_PAIRS")?));
        }
        let account = self.require_account(&scan.agent.account_id)?;
        Ok(match self.market_feed(&account) {
            Some(feed) => Next::Candles(feed, list.pairs),
            None => failed(NO_FEED),
        })
    }

    /// Asks the agent's own model which of the pairs with enough candles suit its strategy.
    fn ask_the_model(
        &mut self,
        scan: &mut Scan,
        read: Result<Vec<(Candidate, Vec<Candle>)>, String>,
    ) -> Result<Next, ApiError> {
        let read = match read {
            Ok(read) => read,
            Err(error) => return Ok(failed(format!("Could not load candles: {error}"))),
        };
        let held = self.held_pairs(&scan.agent)?;
        let mut pairs = Vec::new();
        for (pair, candles) in read {
            let closed: Vec<Candle> = candles.into_iter().filter(|c| c.closed).collect();
            if closed.len() < MIN_CLOSED {
                let why = format!("Only {} closed candles, need {MIN_CLOSED}", closed.len());
                scan.unfit.insert(pair.symbol, why);
                continue;
            }
            pairs.push(ScanPair {
                trading: scan.agent.symbols.contains(&pair.symbol),
                holding: held.contains(&pair.symbol),
                indicators: indicator_snapshot(&closed),
                symbol: pair.symbol,
                last: pair.last,
                spread_pct: pair.spread_pct,
                change_24h_pct: pair.change_24h_pct,
                range_24h_pct: pair.range_24h_pct,
                turnover_24h: pair.turnover_24h,
                listed_days: pair.listed_days,
            });
        }
        scan.record["looked"] = json!(pairs.len());
        if pairs.is_empty() {
            // Not that nothing suits: nothing could be looked at.
            return Ok(failed(format!("No pair has {MIN_CLOSED} closed candles")));
        }
        scan.offered
            .retain(|spec| pairs.iter().any(|pair| pair.symbol == spec.symbol));
        let (provider, config) = match self.resolve_provider(&scan.agent) {
            Ok(found) => found,
            Err(error) => return Ok(provider_failed(error)),
        };
        // The key may have changed since the scan began.
        scan.secrets.extend(self.secrets());
        scan.record["providerKind"] = json!(config.kind);
        let request = AiRequest {
            model: scan.agent.model.clone(),
            system: build_scan_system_prompt(scan.max() + SPARES),
            user: build_scan_user_prompt(
                &pairs,
                scan.timeframe,
                scan.max().saturating_sub(held.len()),
                &scan.agent.strategy,
            ),
            context: None,
        };
        Ok(Next::Model(provider, config, Box::new(request)))
    }

    /// Gives the agent the picks it can have. Everything here is one step of the actor, up to the
    /// save, so no other scan takes a pair between the check and the save.
    fn use_the_picks(
        &mut self,
        scan: &mut Scan,
        answer: Result<AiResponse, ProviderError>,
    ) -> Result<Next, ApiError> {
        let reply = match answer {
            Ok(reply) => reply.text,
            Err(error) => return Ok(provider_failed(error)),
        };
        scan.secrets.extend(self.secrets());
        scan.record["rawResponse"] = json!(truncate_utf16(&scan.clean(&reply), REPLY_MAX));
        let offered: Vec<String> = scan.offered.iter().map(|s| s.symbol.clone()).collect();
        let picks = match parse_picks(&reply, &offered, scan.max() + SPARES) {
            Ok(picks) => picks,
            Err(why) => return Ok(failed(why)),
        };
        let ranked: Vec<Pick> = picks
            .ranked
            .into_iter()
            .map(|pick| Pick {
                reason: scan.quote(&pick.reason),
                symbol: pick.symbol,
            })
            .collect();
        // Both again: a position may have opened, or another agent taken a pair, during the call.
        let held = self.held_pairs(&scan.agent)?;
        let conflicts = self.conflicts(&scan.agent)?;
        let current = scan.agent.symbols.clone();
        let mut settled = settle(&current, &held, &ranked, scan.max(), |symbol| {
            if let Some(why) = conflicts.get(symbol) {
                return Err(why.clone());
            }
            let spec = scan.offered.iter().find(|spec| spec.symbol == symbol);
            let spec = spec.ok_or("not on the list")?;
            self.take_pair(&scan.exchange, spec)
                .map_err(|e| e.message().to_string())
        });
        for (symbol, why) in picks.ignored {
            settled.changes.push(PairChange {
                symbol: scan.quote(&symbol),
                change: Change::Skipped,
                reason: why.into(),
            });
        }
        let used = |c: &PairChange| matches!(c.change, Change::Added | Change::Kept);
        let outcome = if settled.changes.iter().any(used) {
            "PICKED"
        } else {
            "NO_PAIRS"
        };
        Ok(Next::End(End::Settled(outcome, settled)))
    }

    /// The end of a scan with nothing to pick from: only what the agent holds stays.
    fn drop_the_rest(&self, scan: &Scan, outcome: &'static str) -> Result<End, ApiError> {
        let held = self.held_pairs(&scan.agent)?;
        let mut settled = settle(&scan.agent.symbols, &held, &[], 0, |_| Ok(()));
        if outcome == "NO_SLOTS" {
            // Nothing was looked at, so nothing speaks against a pair it holds.
            let leaving = &scan.settings().leaving;
            settled.leaving.retain(|symbol| leaving.contains(symbol));
            for change in &mut settled.changes {
                if change.change == Change::Leaving && !settled.leaving.contains(&change.symbol) {
                    change.change = Change::Kept;
                }
                change.reason = "Open positions fill the maximum".into();
            }
        }
        Ok(End::Settled(outcome, settled))
    }

    // ---- what a pair may be --------------------------------------------------------------------

    /// The pairs of `agent` it must keep managing: those with a position, or with an entry that may
    /// still fill, whoever placed it.
    fn held_pairs(&self, agent: &rows::Agent) -> Result<Vec<String>, ApiError> {
        let open = self.open_pairs(&agent.account_id)?;
        let mut held = agent.symbols.clone();
        held.retain(|symbol| open.contains(symbol));
        Ok(held)
    }

    /// The pairs `account` has a position on, or an order that could open one.
    fn open_pairs(&self, account: &str) -> Result<HashSet<String>, ApiError> {
        let store = self.engine.store();
        let positions = store.list_open_positions(account);
        let positions = positions.map_err(|e| self.api_error(e))?;
        let orders = store.list_open_orders(account);
        let orders = orders.map_err(|e| self.api_error(e))?;
        let entries = orders.into_iter().filter(|order| !order.reduce_only);
        let open = positions.into_iter().map(|p| p.symbol);
        Ok(open.chain(entries.map(|order| order.symbol)).collect())
    }

    /// The pairs this agent cannot have on its account, each with why: another agent has it,
    /// running or not, or the account already has something on it that is not this agent's.
    fn conflicts(&self, agent: &rows::Agent) -> Result<HashMap<String, String>, ApiError> {
        let store = self.engine.store();
        let positions = store.list_open_positions(&agent.account_id);
        let positions = positions.map_err(|e| self.api_error(e))?;
        let orders = store.list_open_orders(&agent.account_id);
        let orders = orders.map_err(|e| self.api_error(e))?;
        let used = positions.into_iter().map(|p| p.symbol);
        let mut taken: HashMap<String, String> = used
            .chain(orders.into_iter().map(|o| o.symbol))
            .filter(|symbol| !agent.symbols.contains(symbol))
            .map(|symbol| {
                let why = "This account already has a position or an order on it";
                (symbol, why.to_string())
            })
            .collect();
        for other in rows::list_agents(self.connection()).map_err(|e| self.api_error(e))? {
            if other.id != agent.id && other.account_id == agent.account_id {
                let why = format!("{} already trades it", other.name);
                taken.extend(
                    other
                        .symbols
                        .into_iter()
                        .map(|symbol| (symbol, why.clone())),
                );
            }
        }
        Ok(taken)
    }

    /// The crypto pairs of `contracts` that could be traded now. Where the exchange tells the
    /// leverage limits only to an account (Binance), those a connect has read. `None` before the
    /// exchange has listed its contracts for the paper engine.
    fn tradable_now(
        &self,
        exchange: &ExchangeId,
        contracts: &[InstrumentSpecification],
    ) -> Option<HashSet<String>> {
        let crypto = contracts.iter().filter(|spec| spec.asset_kind.is_crypto());
        if *exchange == ExchangeId::okx() {
            return Some(crypto.map(|spec| spec.symbol.clone()).collect());
        }
        let listed: HashMap<&str, &InstrumentSpecification> = self
            .exchange_listings
            .get(exchange)?
            .iter()
            .map(|spec| (spec.symbol.as_str(), spec))
            .collect();
        let partial = self.partial_listings.contains(exchange);
        let brackets = self.merged_brackets(exchange);
        let ready = |spec: &&InstrumentSpecification| {
            let Some(listed) = listed.get(spec.symbol.as_str()) else {
                return false;
            };
            let mut spec = (*listed).clone();
            if let Some(bracket) = brackets.get(&spec.symbol) {
                complete_spec(&mut spec, bracket);
            }
            !partial || !incomplete(&spec)
        };
        Some(crypto.filter(ready).map(|s| s.symbol.clone()).collect())
    }

    // ---- the end -------------------------------------------------------------------------------

    fn finish_scan(&mut self, mut scan: Scan, end: End) {
        let id = scan.agent.id.clone();
        // Before it goes anywhere: a provider may repeat the key in its error.
        let end = match end {
            End::Failed(why) => End::Failed(scan.clean(&why)),
            End::Critical(why) => End::Critical(scan.clean(&why)),
            end => end,
        };
        let saved = self.save_scan(&mut scan, &end);
        self.agents.active.remove(&id);
        if saved.is_err() {
            self.abandon_cycle(&id);
        }
        self.drop_unused_agent_pairs();
        if let Some(log) = &self.operation_logs {
            let outcome = scan.record["outcome"].as_str().unwrap_or("UNKNOWN");
            log.record(format_args!("agent scan -> {outcome}"));
        }
        match scan.then {
            Then::Cycle(trigger, mut reply) => {
                // Not `start_cycle`: a scan that failed is still due, and would start again.
                let ran = saved.and_then(|()| match end {
                    End::Settled(..) | End::Failed(_) => {
                        self.run_pairs(&id, trigger, &mut reply).inspect_err(|_| {
                            // Nothing runs, so the agent is not analyzing any more.
                            if let Err(error) = self.rest_agent(&id) {
                                tracing::warn!("could not settle an agent: {}", error.message());
                            }
                        })
                    }
                    End::Critical(why) => Err(ApiError::conflict(why)),
                    End::Stopped => Err(ApiError::conflict(
                        "The agent was stopped while it chose its pairs",
                    )),
                });
                match (ran, reply) {
                    (Err(error), Some(reply)) => drop(reply.send(Err(error))),
                    (Err(error), None) => {
                        tracing::info!("no cycle after a scan: {}", error.message());
                    }
                    (Ok(()), _) => {}
                }
            }
            Then::Answer(reply) => {
                // A paused agent and a stopped one have the status they should.
                let rested = saved.and_then(|()| match end {
                    End::Settled(..) | End::Failed(_) => self.rest_agent(&id),
                    End::Critical(_) | End::Stopped => Ok(()),
                });
                let _ = reply.send(rested.map(|()| scan.record));
            }
        }
        self.invalidate(&[Topic::Agents]);
        self.invalidate_cycle();
    }

    /// Saves the agent and the scan's record together. A stopped scan changes nothing of the
    /// agent, and is kept because its model call may have cost money.
    fn save_scan(&mut self, scan: &mut Scan, end: &End) -> Result<(), ApiError> {
        let mut agent = self.require_agent(&scan.agent.id)?;
        let had_none = agent.symbols.is_empty();
        let now = unix_ms();
        if let Some(auto) = &mut agent.auto_pairs {
            let next = now + i64::from(auto.scan_hours) * HOUR_MS;
            match end {
                End::Settled(_, settled) => {
                    auto.next_scan_at = Some(next);
                    auto.failures = 0;
                    auto.problem = None;
                    auto.leaving = settled.leaving.clone();
                }
                End::Failed(why) | End::Critical(why) => {
                    auto.failures = auto.failures.saturating_add(1);
                    auto.problem = Some(why.clone());
                    if auto.failures >= FAILURES_BEFORE_WAIT {
                        auto.next_scan_at = Some(next);
                    }
                }
                End::Stopped => {}
            }
            scan.record["nextScanAt"] = json!(auto.next_scan_at);
        }
        let (outcome, detail) = match end {
            End::Settled(outcome, settled) => {
                agent.set_pairs(settled.symbols.clone());
                // It was waiting for this.
                if agent.running && had_none && !agent.symbols.is_empty() {
                    agent.next_run_at = Some(now);
                }
                let mut changes = settled.changes.clone();
                for change in changes.iter_mut().filter(|c| c.reason == NOT_PICKED) {
                    if let Some(why) = scan.unfit.get(&change.symbol) {
                        change.reason = why.clone();
                    }
                }
                scan.record["changes"] = json!(changes);
                (*outcome, None)
            }
            End::Failed(why) | End::Critical(why) => ("FAILED", Some(why.clone())),
            End::Stopped => ("STOPPED", None),
        };
        scan.record["outcome"] = json!(outcome);
        scan.record["detail"] = json!(detail);
        if let (End::Critical(_), Some(detail)) = (end, &detail) {
            self.auto_pause(&mut agent, detail);
        }
        if matches!(end, End::Stopped) {
            return rows::insert_pair_scan(self.connection(), &scan.record)
                .map_err(|e| self.api_error(e));
        }
        self.save_pairs(&agent, &scan.agent.symbols, Some(&scan.record))
    }

    /// Lets go of the pairs `id` is leaving on which nothing is open any more: no position, and no
    /// order that could open one.
    pub(super) fn drop_left_pairs(&mut self, id: &str) -> Result<(), ApiError> {
        let mut agent = self.require_agent(id)?;
        let Some(auto) = agent.auto_pairs.as_mut().filter(|a| !a.leaving.is_empty()) else {
            return Ok(());
        };
        let open = self.open_pairs(&agent.account_id)?;
        let (stay, gone): (Vec<_>, Vec<_>) = auto
            .leaving
            .drain(..)
            .partition(|symbol| open.contains(symbol));
        auto.leaving = stay;
        if gone.is_empty() {
            return Ok(());
        }
        let before = agent.symbols.clone();
        let mut left = before.clone();
        left.retain(|symbol| !gone.contains(symbol));
        agent.set_pairs(left);
        self.save_pairs(&agent, &before, None)
    }

    /// Saves `agent`, which had the pairs `before`, and with it the `scan` that changed them. What
    /// the agent knew of a pair it has no more is forgotten, and the suggestions it may not follow
    /// any more are over.
    fn save_pairs(
        &mut self,
        agent: &rows::Agent,
        before: &[String],
        scan: Option<&Value>,
    ) -> Result<(), ApiError> {
        let mut dropped = before.to_vec();
        dropped.retain(|symbol| !agent.symbols.contains(symbol));
        let leaving = agent.auto_pairs.as_ref().map_or(&[][..], |a| &a.leaving);
        let is_over = |suggestion: &Value| {
            let of = |symbols: &[String]| symbols.iter().any(|s| suggestion["symbol"] == **s);
            let action = &suggestion["decision"]["action"];
            let enters = *action == "LONG" || *action == "SHORT";
            suggestion["agentId"] == *agent.id && (of(&dropped) || enters && of(leaving))
        };
        self.engine
            .store()
            .transaction(|| -> Result<(), SaveFailure> {
                let api = |e| SaveFailure::Api(self.api_error(e));
                rows::save_agent(self.connection(), agent).map_err(api)?;
                self.retire_signal_rows(is_over, PAIR_GONE)
                    .map_err(SaveFailure::Api)?;
                match scan {
                    Some(scan) => rows::insert_pair_scan(self.connection(), scan).map_err(api),
                    None => Ok(()),
                }
            })
            .map_err(|e| e.text(self))?;
        self.forget_pairs(&agent.id, &dropped);
        self.invalidate(&[Topic::Agents, Topic::Decisions]);
        Ok(())
    }

    /// Settles an agent for which no cycle follows. Without pairs it asks the model nothing, and
    /// waits for its next scan; a message meant for its next cycle would be stale by then.
    pub(super) fn rest_agent(&mut self, id: &str) -> Result<(), ApiError> {
        let mut agent = self.require_agent(id)?;
        agent.status = if agent.running { "WAITING" } else { "IDLE" }.into();
        agent.status_detail = None;
        if agent.symbols.is_empty() {
            self.agents.messages.remove(id);
            agent.consecutive_errors = 0;
            if agent.running {
                let now = unix_ms();
                let scan = agent.auto_pairs.as_ref().and_then(|auto| auto.next_scan_at);
                let retry = now.saturating_add(agent.interval_sec.saturating_mul(1000));
                agent.next_run_at = Some(scan.filter(|at| *at > now).unwrap_or(retry));
            }
        }
        self.save_agent(&agent)
    }
}

fn provider_failed(error: ProviderError) -> Next {
    Next::End(if error.critical() {
        End::Critical(error.message)
    } else {
        End::Failed(error.message)
    })
}

/// The candles of `pairs`, one request after another. A pair whose candles cannot be read is left
/// out, unless the agent has it: it would be dropped without the model having seen it.
async fn read_candles(
    feed: &dyn LiveFeed,
    scan: &Scan,
    pairs: Vec<Candidate>,
) -> Result<Vec<(Candidate, Vec<Candle>)>, String> {
    let mut read = Vec::new();
    let mut unread = 0;
    let mut last = None;
    for pair in pairs {
        let candles = async { feed.candles(&pair.symbol, scan.timeframe, BARS).await };
        match guarded(candles).await {
            Ok(candles) => {
                unread = 0;
                read.push((pair, candles));
            }
            Err(error) => {
                unread += 1;
                if unread == UNREAD_BEFORE_FAILURE || scan.agent.symbols.contains(&pair.symbol) {
                    return Err(error);
                }
                last = Some(error);
            }
        }
    }
    match last {
        Some(error) if read.is_empty() => Err(error),
        _ => Ok(read),
    }
}

/// Market data that panics is an answer that failed, not a crash.
async fn guarded<T>(
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let answer = AssertUnwindSafe(work).catch_unwind().await;
    answer.unwrap_or_else(|_| Err("Market data provider panicked".into()))
}
