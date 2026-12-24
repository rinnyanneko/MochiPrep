//! The only AI-to-order path: validated decisions and a current-state risk verdict.
//!
//! The runner trades through the account's engine, as Node's runner does through
//! `execution(accountId)`. Reads come from the task: a paper account's engine, or an OKX session's
//! last sync. A paper order is placed on the task, in the same turn as its risk check. An OKX
//! order or protection change goes out through the `ExecutionEngine` trait, off the task, and its
//! result comes back to be recorded.
use super::execution::{ExecutionEngine, ExecutionTarget, ProtectionFailure, ProtectionMeta};
use super::plugins::display_name;
use super::{internal_error, Runtime, RuntimeHandle};
use crate::error::ApiError;
use futures_util::FutureExt;
use mochi_core::{
    paper::{DailyRisk, PaperStore, ProtectionResult},
    risk::{evaluate_risk, RiskInput},
};
use mochi_decimal::Dec;
use mochi_domain::{
    AccountBalance, AiAction, AiDecisionData, AiTrailingStop, DataSource, EntryOrderType,
    ExchangeId, Order, OrderRequest, OrderResult, OrderSide, OrderStatus, PaperAccount, Position,
    PositionSide, PositionView, Protection, Quote, RiskResult, RiskSettings, StagedExit,
    TrailingStopSpec,
};
use mochi_store::rows;
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) fn settle(r: &mut Value, outcome: &str, detail: Option<String>) {
    r["outcome"] = json!(outcome);
    r["outcomeDetail"] = json!(detail);
}

pub(super) fn position_binding_field(action: AiAction) -> Option<&'static str> {
    match action {
        AiAction::Close => Some("closePositionId"),
        AiAction::Protect => Some("protectPositionId"),
        _ => None,
    }
}

pub(super) struct RiskPosition<'a> {
    pub bound_id: Option<&'a str>,
    pub protection: Option<&'a Protection>,
}

fn plain(n: Option<f64>) -> Option<String> {
    n.map(|n| Dec::from_js_number(n).to_fixed())
}
fn trailing(t: &AiTrailingStop) -> TrailingStopSpec {
    TrailingStopSpec {
        kind: t.kind,
        callback: plain(Some(t.callback)).unwrap(),
        activation_price: plain(t.activation_price),
    }
}
/// The protection a PROTECT decision asks for. A staged agent moves the stop and nothing else, so
/// the nulls it writes for the other legs keep them. Any other agent leaves stages alone, which
/// only the owner can have set there, unless it sets a trailing stop of its own.
pub(super) fn target_protection(
    d: &AiDecisionData,
    current: &Protection,
    staged: bool,
) -> Protection {
    if staged {
        return Protection {
            stop_loss: plain(d.stop_loss),
            ..current.clone()
        };
    }
    Protection {
        trailing_stages: match &d.trailing_stop {
            Some(Some(_)) => Vec::new(),
            _ => current.trailing_stages.clone(),
        },
        stop_loss: plain(d.stop_loss),
        take_profit: plain(d.take_profit),
        trailing_stop: match &d.trailing_stop {
            None => current.trailing_stop.clone(),
            Some(t) => t.as_ref().map(trailing),
        },
    }
}
fn same_leg(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => match (Dec::parse(a), Dec::parse(b)) {
            (Ok(a), Ok(b)) => a.eq_value(&b),
            _ => false,
        },
        _ => false,
    }
}
pub(super) fn same_protection(a: &Protection, b: &Protection) -> bool {
    same_leg(&a.stop_loss, &b.stop_loss)
        && same_leg(&a.take_profit, &b.take_profit)
        && match (&a.trailing_stop, &b.trailing_stop) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.kind == b.kind
                    && same_leg(&Some(a.callback.clone()), &Some(b.callback.clone()))
                    && same_leg(&a.activation_price, &b.activation_price)
            }
            _ => false,
        }
        && a.trailing_stages == b.trailing_stages
}
pub fn effective_risk(a: &RiskSettings, c: Option<&RiskSettings>) -> RiskSettings {
    match c {
        None => a.clone(),
        Some(c) => RiskSettings {
            max_leverage: a.max_leverage.min(c.max_leverage),
            max_risk_per_trade_pct: a.max_risk_per_trade_pct.min(c.max_risk_per_trade_pct),
            max_daily_loss_pct: a.max_daily_loss_pct.min(c.max_daily_loss_pct),
            max_open_positions: a.max_open_positions.min(c.max_open_positions),
            require_stop_loss: a.require_stop_loss || c.require_stop_loss,
            max_quote_age_sec: a.max_quote_age_sec.min(c.max_quote_age_sec),
            max_notional: a.max_notional.min(c.max_notional),
            // The stricter floor: an account's own floor holds for every agent on it.
            min_confidence: a.min_confidence.max(c.min_confidence),
            // Stages are a trailing exit already, so an account's rule for one does not refuse them.
            trail_instead_of_take_profit: a.staged_trailing_exit.is_none()
                && (a.trail_instead_of_take_profit || c.trail_instead_of_take_profit),
            // How the agent exits, not a limit: the account's own value is never read.
            staged_trailing_exit: a.staged_trailing_exit,
        },
    }
}

/// Whether an account's `new` ceilings let through anything its `old` ones held back: whether the
/// old ones still tighten the new. The staged exit is left out, since it is no ceiling and hides
/// the trailing rule.
pub(super) fn loosens(old: &RiskSettings, new: &RiskSettings) -> bool {
    let new = RiskSettings {
        staged_trailing_exit: None,
        ..new.clone()
    };
    effective_risk(&new, Some(old)) != new
}

/// What an approved decision sends to its engine.
pub(super) enum Act {
    /// An entry, or a paper account's exit.
    Place {
        request: OrderRequest,
        /// The risk per trade, in percent of the equity, that an entry was sized under.
        risk_pct: Option<f64>,
    },
    CloseOkx {
        request: OrderRequest,
        position_id: String,
    },
    Protect {
        account_id: String,
        symbol: String,
        target: Protection,
        meta: ProtectionMeta,
    },
}

/// What the engine answered.
pub(super) enum Acted {
    Placed(Result<Box<OrderResult>, ApiError>),
    Protected(Result<ProtectionResult, ProtectionFailure>),
}

impl Act {
    /// Sends the act through the trait, as Node's runner awaits its engine. The future runs in
    /// the agents' pending stream, outside the actor's panic guard, so a panic here would end
    /// the runtime task: it is caught and answered as an error instead. An order may have
    /// reached the exchange before the panic, so the error says the next sync settles it, and the
    /// position watch treats it as a possibly lost answer.
    pub(super) async fn run(self, engine: Arc<dyn ExecutionEngine>) -> Acted {
        let protect = matches!(self, Act::Protect { .. });
        std::panic::AssertUnwindSafe(self.send(engine))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                let error = ApiError::bad_request(
                    "The order step failed unexpectedly; the next account sync shows whether it went through",
                );
                if protect {
                    Acted::Protected(Err(ProtectionFailure { error, after: None }))
                } else {
                    Acted::Placed(Err(error))
                }
            })
    }

    async fn send(self, engine: Arc<dyn ExecutionEngine>) -> Acted {
        match self {
            Act::Place { request, risk_pct } => {
                let placed = match risk_pct {
                    Some(risk_pct) => engine.place_sized_order(request, risk_pct).await,
                    None => engine.place_order(request).await,
                };
                Acted::Placed(placed.map(Box::new))
            }
            Act::CloseOkx {
                request,
                position_id,
            } => Acted::Placed(
                engine
                    .close_agent_position(request, position_id)
                    .await
                    .map(Box::new),
            ),
            Act::Protect {
                account_id,
                symbol,
                target,
                meta,
            } => Acted::Protected(
                engine
                    .set_protection(account_id, symbol, target, meta)
                    .await,
            ),
        }
    }
}

/// An act for an exchange: the engine to send it to, then the record to settle with the answer.
pub(super) type Outgoing = (Arc<dyn ExecutionEngine>, Act);

/// The display name of the exchange a decision record's account trades on, by the record's
/// `venue`. Only exchange accounts reach the texts that use it; OKX is what they said before.
fn record_exchange_name(r: &Value) -> String {
    serde_json::from_value::<mochi_domain::AccountVenue>(r["venue"].clone())
        .ok()
        .and_then(|venue| super::execution::exchange_of(&venue))
        .map_or_else(
            || "OKX".to_string(),
            |(exchange, _)| display_name(&exchange),
        )
}

/// Node's `execute` and `protect` after the engine answers.
pub(super) fn settle_acted(r: &mut Value, acted: Acted) {
    match acted {
        Acted::Placed(Err(e)) => settle(r, "ORDER_REJECTED", Some(e.message().to_string())),
        Acted::Placed(Ok(result)) => {
            r["orderId"] = json!(result.order.id);
            r["fillIds"] = json!(result.fills.iter().map(|f| &f.id).collect::<Vec<_>>());
            match result.order.status {
                OrderStatus::Filled => settle(
                    r,
                    "EXECUTED",
                    Some(format!(
                        "Filled {} @ {}",
                        result.order.quantity,
                        result.order.avg_fill_price.unwrap_or_default()
                    )),
                ),
                OrderStatus::Open => settle(
                    r,
                    "ORDER_PLACED",
                    Some(format!(
                        "Resting {} limit @ {}",
                        if result.order.side == OrderSide::Buy {
                            "BUY"
                        } else {
                            "SELL"
                        },
                        result.order.price.unwrap_or_default()
                    )),
                ),
                _ => settle(r, "ORDER_REJECTED", result.order.reject_reason),
            }
        }
        Acted::Protected(Err(failure)) => {
            // Refused part-way: legs already placed stay, so History shows what is in force now.
            if let Some(after) = failure.after {
                r["protectionAfter"] = json!(after);
            }
            settle(
                r,
                "ORDER_REJECTED",
                Some(failure.error.message().to_string()),
            );
        }
        Acted::Protected(Ok(result)) => {
            r["protectionBefore"] = json!(result.before);
            r["protectionAfter"] = json!(result.after);
            if result.pending {
                settle(
                    r,
                    "ORDER_PLACED",
                    Some(format!(
                        "Protection change sent to {}, awaiting confirmation",
                        record_exchange_name(r)
                    )),
                );
            } else if result.retired_deferred || !same_protection(&result.before, &result.after) {
                settle(r, "EXECUTED", Some("Protection updated".into()));
            } else {
                // The engine aligns prices to the tick, so a target that differed only off the
                // tick changes nothing.
                settle(r, "HOLD", Some("Protection already as requested".into()));
            }
        }
    }
}

/// Where a suggestion stands after the checks on the task.
pub(super) enum SignalStep {
    /// Settled and saved.
    Done(Value),
    /// Approved for an exchange: send it, then record the answer. The agent is busy meanwhile.
    Send {
        record: Value,
        agent_id: String,
        token: String,
        outgoing: Box<Outgoing>,
    },
}

impl RuntimeHandle {
    /// Node's `executeSignal`. Runs as its own task, so an order sent to OKX is always recorded,
    /// even if the client goes away while OKX answers.
    pub async fn execute_signal(&self, id: impl Into<String>) -> Result<Value, ApiError> {
        let id = id.into();
        let handle = self.clone();
        tokio::spawn(async move {
            match handle.call(move |r| r.begin_signal(&id)).await?? {
                SignalStep::Done(record) => Ok(record),
                SignalStep::Send {
                    record,
                    agent_id,
                    token,
                    outgoing,
                } => {
                    let (engine, act) = *outgoing;
                    let acted = act.run(engine).await;
                    handle
                        .call(move |r| r.finish_signal(record, &agent_id, &token, acted))
                        .await?
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err(internal_error()))
    }
}

impl Runtime {
    // ---- reads, through the account's engine ---------------------------------------------

    /// Node's `engine.getBalance(accountId)`.
    pub(super) fn venue_balance(
        &self,
        target: &ExecutionTarget,
        account_id: &str,
    ) -> Result<AccountBalance, ApiError> {
        match target {
            ExecutionTarget::Paper => self
                .engine
                .balance_of(account_id)
                .map_err(|e| self.api_error(e)),
            ExecutionTarget::Exchange(engine) => engine.balance().map_err(|e| self.api_error(e)),
        }
    }

    /// Positions the agent can manage. Account risk still sees every open position.
    pub(super) fn venue_positions(
        &self,
        target: &ExecutionTarget,
        account_id: &str,
    ) -> Result<Vec<PositionView>, ApiError> {
        match target {
            ExecutionTarget::Paper => self
                .engine
                .position_views(account_id)
                .map_err(|e| self.api_error(e)),
            ExecutionTarget::Exchange(engine) => Ok(engine
                .positions()
                .into_iter()
                .filter(|view| view.close_supported == Some(true))
                .collect()),
        }
    }

    /// The open positions as the risk engine reads them.
    fn venue_open_positions(
        &self,
        target: &ExecutionTarget,
        account_id: &str,
    ) -> Result<Vec<Position>, ApiError> {
        match target {
            ExecutionTarget::Paper => self
                .engine
                .store()
                .list_open_positions(account_id)
                .map_err(|e| self.api_error(e)),
            ExecutionTarget::Exchange(engine) => {
                Ok(engine.positions().into_iter().map(|v| v.position).collect())
            }
        }
    }

    /// Node's `engine.getOpenOrders(accountId)`: both engines keep their orders in the store.
    pub(super) fn venue_open_orders(
        &self,
        target: &ExecutionTarget,
        account_id: &str,
    ) -> Result<Vec<Order>, ApiError> {
        match target {
            ExecutionTarget::Paper => self
                .engine
                .open_orders(account_id)
                .map_err(|e| self.api_error(e)),
            ExecutionTarget::Exchange(_) => self
                .engine
                .store()
                .list_open_orders(account_id)
                .map_err(|e| self.api_error(e)),
        }
    }

    fn venue_daily_risk(
        &self,
        target: &ExecutionTarget,
        account_id: &str,
    ) -> Result<DailyRisk, ApiError> {
        match target {
            ExecutionTarget::Paper => self
                .engine
                .daily_risk(account_id)
                .map_err(|e| self.api_error(e)),
            ExecutionTarget::Exchange(engine) => {
                let equity = self
                    .engine
                    .store()
                    .list_equity(account_id, 2000)
                    .map_err(|e| self.api_error(e))?;
                engine
                    .daily_risk_from(&equity)
                    .map_err(|e| self.api_error(e))
            }
        }
    }

    /// Node's `currentProtection`: the protection in force, or `None` without an open position.
    pub(super) fn current_protection(
        &self,
        a: &rows::Agent,
        target: &ExecutionTarget,
    ) -> Result<Option<Protection>, ApiError> {
        match target {
            ExecutionTarget::Paper => {
                if self
                    .engine
                    .store()
                    .get_open_position(&a.account_id, &a.symbol)
                    .map_err(|e| self.api_error(e))?
                    .is_none()
                {
                    return Ok(None);
                }
                self.engine
                    .protection_of(&a.account_id, &a.symbol)
                    .map(Some)
                    .map_err(|e| self.api_error(e))
            }
            ExecutionTarget::Exchange(engine) => Ok(engine
                .positions()
                .iter()
                .any(|p| p.position.symbol == a.symbol && p.close_supported == Some(true))
                .then(|| engine.protection_of(&a.symbol))),
        }
    }

    /// Whether the agent exits by trailing stop instead of take profit, by its own limits or its
    /// account's, as `effective_risk` combines them. The prompt says so up front; the risk
    /// engine enforces it on every decision either way.
    /// Never on an exchange that cannot hold a trailing stop: there every entry would need one
    /// and every one would be refused, so the agent could never open a position.
    pub(super) fn trails_instead(&self, a: &rows::Agent) -> bool {
        let Ok(own) = serde_json::from_str::<RiskSettings>(a.risk.get()) else {
            return false;
        };
        if own.staged_trailing_exit.is_some() {
            return false;
        }
        (own.trail_instead_of_take_profit
            || self
                .require_account(&a.account_id)
                .ok()
                .and_then(|account| account.live_limits)
                .is_some_and(|limits| limits.trail_instead_of_take_profit))
            && self.venue_trails(&a.account_id)
    }

    /// How many stages the agent exits in, when it exits in stages.
    pub(super) fn staged_exit_of(a: &rows::Agent) -> Option<StagedExit> {
        serde_json::from_str::<RiskSettings>(a.risk.get())
            .ok()
            .and_then(|r| r.staged_trailing_exit)
    }

    /// Why `account` cannot have several trailing stops on one position, or None. Paper always
    /// can. An exchange can when its plugin's manifest says so
    /// (`native_protection.trailing_stages`), with Demo and real money alike: the owner opened
    /// real money on 2026-12-23, before the Demo checks in docs/EXCHANGES.md were done.
    pub(super) fn stages_refusal(&self, account: &PaperAccount) -> Option<String> {
        let (exchange, _) = super::execution::exchange_of(&account.venue)?;
        let held = self
            .plugins
            .manifest(&exchange)
            .is_some_and(|manifest| manifest.capabilities.native_protection.trailing_stages);
        (!held).then(|| {
            let name = self.exchange_name(account);
            format!(
                "The {name} plugin in use does not support staged trailing stops. Settings > Exchanges shows whether an update is available."
            )
        })
    }

    /// [`Self::stages_refusal`] for the account with this id, for the exchange execution.
    pub(super) fn stages_refusal_of(&self, account_id: &str) -> Result<Option<String>, ApiError> {
        Ok(self.stages_refusal(&self.require_account(account_id)?))
    }

    /// Whether the account's exchange can hold a trailing stop for us, by its plugin's manifest
    /// (`native_protection.trailing`). Paper always can; OKX can even before its plugin is
    /// installed, as it always has. Any other exchange without a readable manifest cannot, which
    /// errs to refusing trailing stops.
    pub(super) fn venue_trails(&self, account_id: &str) -> bool {
        let Ok(account) = self.require_account(account_id) else {
            return true;
        };
        self.account_trails(&account)
    }

    /// Whether `account_id`'s exchange can trail by a price spread, not only a ratio
    /// (`native_protection.trailing_spread`). Paper, and an exchange whose manifest is not known,
    /// keep the spread, as their prompts always offered it.
    pub(super) fn venue_trails_spread(&self, account_id: &str) -> bool {
        let Ok(account) = self.require_account(account_id) else {
            return true;
        };
        match super::execution::exchange_of(&account.venue) {
            None => true,
            Some((exchange, _)) => self
                .plugins
                .manifest(&exchange)
                .is_none_or(|manifest| manifest.capabilities.native_protection.trailing_spread),
        }
    }

    /// The display name of the exchange `account` trades on, or whose
    /// market a paper account uses.
    pub(super) fn exchange_name(&self, account: &PaperAccount) -> String {
        display_name(&Self::market_exchange(account))
    }

    pub(super) fn account_trails(&self, account: &PaperAccount) -> bool {
        match super::execution::exchange_of(&account.venue) {
            None => true,
            Some((exchange, _)) => self
                .plugins
                .manifest(&exchange)
                .map(|manifest| manifest.capabilities.native_protection.trailing)
                .unwrap_or(exchange == ExchangeId::okx()),
        }
    }

    pub(super) fn assess(
        &self,
        a: &rows::Agent,
        account: &PaperAccount,
        d: &AiDecisionData,
        quote: Option<Quote>,
        position_context: RiskPosition<'_>,
        target: &ExecutionTarget,
    ) -> Result<
        (
            RiskResult,
            Option<mochi_exchange::engine::CheckedProtection>,
        ),
        ApiError,
    > {
        // Ruling 2: an entry on a pair waiting for its brackets would be sized on a leverage and
        // margin rate nobody reported. Refused before sizing; exits and protection go on.
        if matches!(d.action, AiAction::Long | AiAction::Short) {
            let refuse = |id: &str, label: &str, detail: String| {
                let result = RiskResult {
                    approved: false,
                    rejection_reasons: vec![format!("{label}: {detail}")],
                    checks: vec![mochi_domain::RiskCheck {
                        id: id.into(),
                        label: label.into(),
                        passed: false,
                        detail,
                    }],
                    sized: None,
                };
                Ok((result, None))
            };
            // Its last scan dropped the pair while a position was open on it. The prompt says so
            // too, but this is what holds.
            let auto = a.auto_pairs.as_ref();
            if auto.is_some_and(|auto| auto.leaving.contains(&a.symbol)) {
                let detail =
                    "The agent is leaving this pair, so it may only hold, protect or close";
                return refuse("leaving", "Pair kept", detail.into());
            }
            let exchange = Self::market_exchange(account);
            let environment =
                super::execution::exchange_of(&account.venue).map(|(_, environment)| environment);
            if self.awaits_brackets_for(account, &a.symbol)
                || self.delisted_paper(account, &a.symbol)
            {
                let detail = self
                    .not_tradable_in(&exchange, environment, &a.symbol)
                    .unwrap_or_default();
                return refuse("tradable", "Pair tradable", detail);
            }
        }
        let risk: RiskSettings =
            serde_json::from_str(a.risk.get()).map_err(|e| self.api_error(e))?;
        let daily = self.venue_daily_risk(target, &a.account_id)?;
        let (open_positions, checked) = if d.action == AiAction::Protect
            && matches!(target, ExecutionTarget::Exchange(_))
        {
            let mut positions = self
                .venue_positions(target, &a.account_id)?
                .into_iter()
                .map(|view| view.position)
                .filter(|position| position.symbol == a.symbol);
            let position = positions.next();
            if positions.next().is_some() {
                return Err(ApiError::bad_request(format!(
                    "Several isolated {} positions match",
                    self.exchange_name(account)
                )));
            }
            let checked = position
                .as_ref()
                .map(|position| {
                    let before = position_context.protection.cloned().ok_or_else(|| {
                        ApiError::bad_request(format!(
                            "The {} position changed while checking protection",
                            self.exchange_name(account)
                        ))
                    })?;
                    Ok::<_, ApiError>(mochi_exchange::engine::CheckedProtection {
                        position_id: position.id.clone(),
                        quantity: position.quantity.clone(),
                        before,
                    })
                })
                .transpose()?;
            (position.into_iter().collect(), checked)
        } else if d.action == AiAction::Close && matches!(target, ExecutionTarget::Exchange(_)) {
            // The model and the close command both bind to the manageable isolated position.
            let position = self.position_target(a, target, position_context.bound_id)?;
            (position.into_iter().collect(), None)
        } else {
            (self.venue_open_positions(target, &a.account_id)?, None)
        };
        let venue_trails = self.account_trails(account);
        let mut settings = effective_risk(&risk, account.live_limits.as_ref());
        // As the prompt said: no trailing exit where the exchange cannot hold a trailing stop.
        settings.trail_instead_of_take_profit &= venue_trails;
        let verdict = evaluate_risk(
            &RiskInput {
                decision: d.clone(),
                symbol: a.symbol.clone(),
                settings,
                quote,
                now: self.market_now(account.source),
                balance: self.venue_balance(target, &a.account_id)?,
                open_positions,
                daily_pnl: daily.daily_pnl,
                day_start_equity: daily.day_start_equity,
                fees: account.config.clone(),
                allow_trailing_stop: a.allow_trailing_stop && venue_trails,
                protection: position_context.protection.cloned(),
                // The exchange, not the agent's switch, is why: the text the engine would give.
                trailing_unavailable: (!venue_trails).then(|| {
                    format!(
                        "{} does not hold trailing stops",
                        self.exchange_name(account)
                    )
                }),
                stages_unavailable: self.stages_refusal(account),
            },
            // The account's own exchange's contracts, never another's.
            &self.risk_instruments(account),
        );
        if let Some(c) = verdict.checks.iter().find(|c| c.id == "input" && !c.passed) {
            return Err(ApiError::bad_request(self.redact(&c.detail)));
        }
        Ok((verdict, checked))
    }

    // ---- acting ---------------------------------------------------------------------------

    pub(super) fn position_target(
        &self,
        a: &rows::Agent,
        target: &ExecutionTarget,
        position_id: Option<&str>,
    ) -> Result<Option<Position>, ApiError> {
        let Some(position_id) = position_id else {
            return Ok(None);
        };
        let mut positions = self
            .venue_positions(target, &a.account_id)?
            .into_iter()
            .map(|view| view.position)
            .filter(|position| position.symbol == a.symbol);
        let position = positions.next().filter(|p| p.id == position_id);
        Ok(position.filter(|_| positions.next().is_none()))
    }

    /// Node's `execute`: what an approved decision sends. A paper account's act runs here and
    /// the record is settled; an exchange's is returned for the caller to send off the task.
    pub(super) fn execute_decision(
        &mut self,
        a: &rows::Agent,
        d: &AiDecisionData,
        r: &mut Value,
        target: &ExecutionTarget,
        checked: Option<mochi_exchange::engine::CheckedProtection>,
    ) -> Result<Option<Outgoing>, ApiError> {
        let act = self.act_for(a, d, r, target, checked)?;
        let before = self.before_own_order(a, target);
        let moves = !matches!(act, Act::Protect { .. });
        match target {
            ExecutionTarget::Paper => {
                let acted = self.act_now(act);
                self.after_own_order(a, target, before, moves);
                settle_acted(r, acted);
                Ok(None)
            }
            ExecutionTarget::Exchange(_) => {
                self.after_own_order(a, target, before, moves);
                Ok(Some((self.engine_for(target.clone()), act)))
            }
        }
    }

    /// Node's `toOrder`, or the protection change of a PROTECT merged onto the snapshot it was
    /// judged against.
    fn act_for(
        &self,
        a: &rows::Agent,
        d: &AiDecisionData,
        r: &Value,
        target: &ExecutionTarget,
        checked: Option<mochi_exchange::engine::CheckedProtection>,
    ) -> Result<Act, ApiError> {
        let decision_id = r["id"].as_str().map(String::from);
        if d.action == AiAction::Protect {
            let before: Protection = serde_json::from_value(r["protectionBefore"].clone())
                .map_err(|e| self.api_error(e))?;
            return Ok(Act::Protect {
                account_id: a.account_id.clone(),
                symbol: a.symbol.clone(),
                target: target_protection(d, &before, Self::staged_exit_of(a).is_some()),
                meta: ProtectionMeta {
                    client_order_id: format!("protect:{}", r["id"].as_str().unwrap_or_default()),
                    agent_id: Some(a.id.clone()),
                    decision_id,
                    keep_trailing: d.trailing_stop.is_none(),
                    stages: None,
                    keep_take_profit: false,
                    checked,
                },
            });
        }
        let mut request = OrderRequest {
            trailing_stages: d
                .trailing_stages
                .as_ref()
                .map(mochi_core::staged::plans_of)
                .unwrap_or_default(),
            account_id: a.account_id.clone(),
            client_order_id: format!("agent:{}:{}", a.id, r["id"].as_str().unwrap()),
            symbol: a.symbol.clone(),
            side: if d.action == AiAction::Long {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            },
            order_type: d.order_type,
            quantity: String::new(),
            price: if d.order_type == EntryOrderType::Limit {
                plain(d.entry_price)
            } else {
                None
            },
            leverage: 0,
            reduce_only: None,
            stop_loss: plain(d.stop_loss),
            take_profit: plain(d.take_profit),
            trailing_stop: d
                .trailing_stop
                .as_ref()
                .and_then(|t| t.as_ref())
                .map(trailing),
            agent_id: Some(a.id.clone()),
            decision_id,
        };
        let mut risk_pct = None;
        if d.action == AiAction::Close {
            let p = self
                .position_target(a, target, r["closePositionId"].as_str())?
                .ok_or_else(|| {
                    ApiError::bad_request("The position changed since it was analyzed")
                })?;
            if let ExecutionTarget::Exchange(_) = target {
                return Ok(Act::CloseOkx {
                    request,
                    position_id: p.id,
                });
            }
            request.side = if p.side == PositionSide::Long {
                OrderSide::Sell
            } else {
                OrderSide::Buy
            };
            request.order_type = EntryOrderType::Market;
            request.quantity = p.quantity;
            request.leverage = p.leverage;
            request.reduce_only = Some(true);
            request.price = None;
            request.stop_loss = None;
            request.take_profit = None;
            request.trailing_stop = None;
            request.trailing_stages = Vec::new();
        } else {
            let risk: RiskResult =
                serde_json::from_value(r["risk"].clone()).map_err(|e| self.api_error(e))?;
            let sized = risk
                .sized
                .ok_or_else(|| ApiError::bad_request("Approved entry has no sizing"))?;
            request.quantity = sized.quantity;
            request.leverage = sized.leverage;
            // The stop behind a staged entry is the risk engine's; the model gives none.
            if sized.stop_loss.is_some() {
                request.stop_loss = sized.stop_loss;
            }
            // The limits the entry was just judged under: both happen in one step of the runtime.
            let own: RiskSettings =
                serde_json::from_str(a.risk.get()).map_err(|e| self.api_error(e))?;
            let account = self.require_account(&a.account_id)?;
            let limits = effective_risk(&own, account.live_limits.as_ref());
            risk_pct = Some(limits.max_risk_per_trade_pct);
        }
        Ok(Act::Place { request, risk_pct })
    }

    /// A paper act, on the task.
    fn act_now(&mut self, act: Act) -> Acted {
        match act {
            // Only an exchange account's decision closes by position, and those never act here.
            Act::CloseOkx { request, .. } => {
                let name = self.require_account(&request.account_id).map_or_else(
                    |_| "OKX".to_string(),
                    |account| self.exchange_name(&account),
                );
                Acted::Placed(Err(ApiError::bad_request(format!(
                    "{} {name} position is required",
                    super::plugins::article(&name)
                ))))
            }
            Act::Place { request, .. } => {
                let result = self.engine.place_order(request);
                Acted::Placed(result.map(Box::new).map_err(|e| self.api_error(e)))
            }
            Act::Protect {
                account_id,
                symbol,
                target,
                ..
            } => {
                let result = self.engine.set_protection(&account_id, &symbol, &target);
                // A paper change is one transaction: it is never refused part-way.
                Acted::Protected(result.map_err(|e| ProtectionFailure {
                    error: self.api_error(e),
                    after: None,
                }))
            }
        }
    }

    // ---- suggestions ----------------------------------------------------------------------

    pub fn dismiss_signal(&mut self, id: &str) -> Result<Value, ApiError> {
        let mut r = self.pending_signal(id)?;
        // Its order is out already, and how that ends is what its record must say.
        let agent = r["agentId"].as_str().unwrap_or_default();
        if self.agents.active.get(agent) == Some(&executing(id)) {
            return Err(ApiError::conflict("This suggestion is being executed"));
        }
        settle(&mut r, "SIGNAL_DISMISSED", Some("Dismissed by user".into()));
        rows::save_decision(self.connection(), &r).map_err(|e| self.api_error(e))?;
        self.invalidate(&[mochi_domain::Topic::Decisions]);
        Ok(r)
    }
    fn pending_signal(&self, id: &str) -> Result<Value, ApiError> {
        let r = rows::get_decision(self.connection(), id)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::bad_request("Unknown suggestion"))?;
        if r["outcome"] != "SIGNAL" {
            return Err(ApiError::bad_request(
                "This suggestion is no longer pending",
            ));
        }
        Ok(r)
    }

    /// Node's `executeSignal` up to its engine call. Nothing from the original analysis is
    /// trusted except the idea itself: the risk engine runs again on current prices and balances.
    pub(super) fn begin_signal(&mut self, id: &str) -> Result<SignalStep, ApiError> {
        let mut r = self.pending_signal(id)?;
        let mut a = self.require_agent(r["agentId"].as_str().unwrap_or_default())?;
        if self.is_agent_busy(&a.id) {
            return Err(ApiError::bad_request(
                "This agent is busy. Try again in a moment.",
            ));
        }
        let account = self.require_account(&a.account_id)?;
        // A suggestion is for one of the agent's pairs; everything below trades that pair.
        let pair = r["symbol"].as_str().unwrap_or_default().to_string();
        let traded = a.symbols.contains(&pair);
        if traded {
            a.symbol = pair;
        }
        let expired = if r["accountId"] != account.id || r["source"] != json!(account.source) {
            Some("Account or market source changed since this suggestion")
        } else if !traded {
            Some(PAIR_GONE)
        } else {
            (r["signalExpiresAt"].as_i64().unwrap_or(0) <= self.market_now(account.source))
                .then_some("Expired before it was acted on")
        };
        if let Some(detail) = expired {
            settle(&mut r, "SIGNAL_EXPIRED", Some(detail.into()));
            return self.save_signal(r).map(SignalStep::Done);
        }
        // Again after the caller's check, in this step: the owner can disarm the account in between.
        // The engine would refuse the order then, but the suggestion would be used up.
        self.assert_can_execute_signal(&r)?;
        // Node's `execution(accountId)`: a disconnected exchange account throws here.
        let target = self.execution(&account)?;
        let d: AiDecisionData =
            serde_json::from_value(r["decision"].clone()).map_err(|e| self.api_error(e))?;
        let binding = position_binding_field(d.action);
        let position_id = binding.and_then(|field| r[field].as_str());
        if binding.is_some() && self.position_target(&a, &target, position_id)?.is_none() {
            settle(
                &mut r,
                "SIGNAL_EXPIRED",
                Some("The position changed since it was analyzed".into()),
            );
            return self.save_signal(r).map(SignalStep::Done);
        }
        let protection = self.current_protection(&a, &target)?;
        let before = serde_json::from_value::<Protection>(r["protectionBefore"].clone()).ok();
        // A PROTECT was judged against the stops it saw; applied over newer ones it could undo
        // them.
        if d.action == AiAction::Protect
            && !matches!((&protection, &before), (Some(x), Some(y)) if same_protection(x, y))
        {
            settle(
                &mut r,
                "SIGNAL_EXPIRED",
                Some("Protection changed since this suggestion".into()),
            );
            return self.save_signal(r).map(SignalStep::Done);
        }
        let (risk, checked) = self.assess(
            &a,
            &account,
            &d,
            self.market_quote(&account, &a.symbol),
            RiskPosition {
                bound_id: position_id,
                protection: protection.as_ref(),
            },
            &target,
        )?;
        // OKX sync can publish another snapshot while risk is being evaluated.
        if checked
            .as_ref()
            .is_some_and(|checked| Some(checked.position_id.as_str()) != position_id)
        {
            settle(
                &mut r,
                "SIGNAL_EXPIRED",
                Some("The position changed since it was analyzed".into()),
            );
            return self.save_signal(r).map(SignalStep::Done);
        }
        r["risk"] = json!(risk);
        if !risk.approved {
            settle(
                &mut r,
                "RISK_REJECTED",
                Some(risk.rejection_reasons.join(" | ")),
            );
            return self.save_signal(r).map(SignalStep::Done);
        }
        match self.execute_decision(&a, &d, &mut r, &target, checked)? {
            None => self.save_signal(r).map(SignalStep::Done),
            Some(outgoing) => {
                let token = executing(id);
                self.agents.active.insert(a.id.clone(), token.clone());
                Ok(SignalStep::Send {
                    record: r,
                    agent_id: a.id,
                    token,
                    outgoing: Box::new(outgoing),
                })
            }
        }
    }

    /// Records the engine's answer to an accepted suggestion and frees the agent.
    pub(super) fn finish_signal(
        &mut self,
        mut record: Value,
        agent_id: &str,
        token: &str,
        acted: Acted,
    ) -> Result<Value, ApiError> {
        if self.agents.active.get(agent_id).map(String::as_str) == Some(token) {
            self.agents.active.remove(agent_id);
        }
        if let Some(symbol) = record["symbol"].as_str().map(String::from) {
            self.own_order_answered(agent_id, &symbol, &acted);
        }
        settle_acted(&mut record, acted);
        self.save_signal(record)
    }

    fn save_signal(&mut self, mut r: Value) -> Result<Value, ApiError> {
        r["signalExpiresAt"] = Value::Null;
        rows::save_decision(self.connection(), &r).map_err(|e| self.api_error(e))?;
        self.invalidate_cycle();
        Ok(r)
    }

    pub(super) fn retire_signals(
        &mut self,
        predicate: impl Fn(&Value) -> bool,
        detail: &str,
    ) -> Result<(), ApiError> {
        self.retire_signal_rows(predicate, detail)?;
        self.invalidate(&[mochi_domain::Topic::Decisions]);
        Ok(())
    }
    /// The store half of [`Self::retire_signals`], for a caller that holds a transaction and
    /// invalidates once it commits.
    pub(super) fn retire_signal_rows(
        &self,
        predicate: impl Fn(&Value) -> bool,
        detail: &str,
    ) -> Result<(), ApiError> {
        for raw in rows::list_pending_signals(self.connection()).map_err(|e| self.api_error(e))? {
            let mut r: Value = serde_json::from_str(raw.get()).map_err(|e| self.api_error(e))?;
            if predicate(&r) {
                settle(&mut r, "SIGNAL_EXPIRED", Some(detail.into()));
                rows::save_decision(self.connection(), &r).map_err(|e| self.api_error(e))?;
            }
        }
        Ok(())
    }
    pub fn retire_all_signals(&mut self) -> Result<(), ApiError> {
        self.retire_signals(|_| true, "Cleared by Stop All")
    }
    pub fn expire_signals(&mut self, source: DataSource) -> Result<(), ApiError> {
        let now = self.market_now(source);
        let src = json!(source);
        let pending =
            rows::list_pending_signals(self.connection()).map_err(|e| self.api_error(e))?;
        let due = pending
            .iter()
            .filter_map(|r| serde_json::from_str::<Value>(r.get()).ok())
            .any(|r| r["source"] == src && r["signalExpiresAt"].as_i64().unwrap_or(0) <= now);
        if !due {
            return Ok(());
        }
        self.retire_signals(
            |r| r["source"] == src && r["signalExpiresAt"].as_i64().unwrap_or(0) <= now,
            "Expired before it was acted on",
        )
    }
    pub(super) fn invalidate_cycle(&mut self) {
        self.invalidate(&[
            mochi_domain::Topic::Decisions,
            mochi_domain::Topic::Accounts,
            mochi_domain::Topic::Orders,
            mochi_domain::Topic::Positions,
            mochi_domain::Topic::Arena,
        ]);
    }
}

/// Why a suggestion is over once its agent has dropped, or is leaving, its pair.
pub(super) const PAIR_GONE: &str = "The agent no longer trades this pair";

/// What [`Agents::active`](super::agents::Agents) holds while the suggestion `id` is executed.
fn executing(id: &str) -> String {
    format!("signal_{id}")
}

#[cfg(test)]
mod tests {
    use super::super::execution::ClosePosition;
    use super::*;
    use futures_util::future::BoxFuture;
    use mochi_domain::default_live_limits;

    /// Each way a ceiling can let more through counts, and no tightening does.
    #[test]
    fn a_ceiling_loosens_whichever_field_lets_more_through() {
        let old = RiskSettings {
            min_confidence: 0.5,
            trail_instead_of_take_profit: true,
            ..default_live_limits()
        };
        assert!(!loosens(&old, &old));
        let with = |change: fn(&mut RiskSettings)| {
            let mut new = old.clone();
            change(&mut new);
            loosens(&old, &new)
        };
        let looser: [fn(&mut RiskSettings); 9] = [
            |r| r.max_leverage += 1.0,
            |r| r.max_risk_per_trade_pct += 0.1,
            |r| r.max_daily_loss_pct += 0.1,
            |r| r.max_open_positions += 1.0,
            |r| r.max_quote_age_sec += 1.0,
            |r| r.max_notional += 1.0,
            |r| r.require_stop_loss = false,
            |r| r.min_confidence = 0.4,
            |r| r.trail_instead_of_take_profit = false,
        ];
        for (index, change) in looser.into_iter().enumerate() {
            assert!(with(change), "field {index}");
        }
        assert!(!with(|r| {
            r.max_leverage = 1.0;
            r.max_risk_per_trade_pct = 0.1;
            r.max_daily_loss_pct = 1.0;
            r.max_open_positions = 1.0;
            r.max_quote_age_sec = 5.0;
            r.max_notional = 10.0;
            r.min_confidence = 0.9;
        }));
        // How an agent exits is no ceiling, and must not hide that a rule was dropped.
        assert!(with(|r| {
            r.trail_instead_of_take_profit = false;
            r.staged_trailing_exit = Some(StagedExit {
                count: 2,
                exact: true,
            });
        }));
    }

    #[test]
    fn an_account_trailing_rule_yields_to_stages() {
        let base = mochi_domain::default_risk_settings();
        let stages = mochi_domain::StagedExit {
            count: 3,
            exact: true,
        };
        let agent = RiskSettings {
            staged_trailing_exit: Some(stages),
            ..base.clone()
        };
        let account = RiskSettings {
            trail_instead_of_take_profit: true,
            ..base.clone()
        };
        let both = effective_risk(&agent, Some(&account));
        assert_eq!(both.staged_trailing_exit, Some(stages));
        assert!(!both.trail_instead_of_take_profit);
        // Limits never turn stages on for an agent that did not choose them.
        let plain = effective_risk(&base, Some(&agent));
        assert_eq!(plain.staged_trailing_exit, None);
        assert!(effective_risk(&base, Some(&account)).trail_instead_of_take_profit);
    }

    /// Panics in every call, as a bug in an engine would.
    struct Panics;
    impl ExecutionEngine for Panics {
        fn place_order(&self, _: OrderRequest) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
            Box::pin(async { panic!("place_order") })
        }
        fn place_sized_order(
            &self,
            _: OrderRequest,
            _: f64,
        ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
            Box::pin(async { panic!("place_sized_order") })
        }
        fn cancel_order(&self, _: String) -> BoxFuture<'_, Result<(), ApiError>> {
            Box::pin(async { panic!("cancel_order") })
        }
        fn close_position(
            &self,
            _: String,
            _: String,
            _: f64,
            _: String,
            _: Option<ClosePosition>,
        ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
            Box::pin(async { panic!("close_position") })
        }
        fn positions(&self, _: String) -> BoxFuture<'_, Result<Vec<PositionView>, ApiError>> {
            Box::pin(async { panic!("positions") })
        }
        fn open_orders(&self, _: String) -> BoxFuture<'_, Result<Vec<Order>, ApiError>> {
            Box::pin(async { panic!("open_orders") })
        }
        fn balance(&self, _: String) -> BoxFuture<'_, Result<AccountBalance, ApiError>> {
            Box::pin(async { panic!("balance") })
        }
        fn daily_risk(&self, _: String) -> BoxFuture<'_, Result<DailyRisk, ApiError>> {
            Box::pin(async { panic!("daily_risk") })
        }
        fn set_protection(
            &self,
            _: String,
            _: String,
            _: Protection,
            _: ProtectionMeta,
        ) -> BoxFuture<'_, Result<ProtectionResult, ProtectionFailure>> {
            Box::pin(async { panic!("set_protection") })
        }
        fn protection_of(
            &self,
            _: String,
            _: String,
        ) -> BoxFuture<'_, Result<Protection, ApiError>> {
            Box::pin(async { panic!("protection_of") })
        }
    }

    /// The agent's act runs off the actor's panic guard, so a panic must come back as an answer
    /// (an order whose outcome the next sync settles) rather than unwind through the actor.
    #[tokio::test]
    async fn a_panicking_engine_is_an_unknown_outcome() {
        let request: OrderRequest = serde_json::from_value(json!({
            "accountId": "a", "clientOrderId": "c", "symbol": "BTCUSDT", "side": "BUY",
            "type": "MARKET", "quantity": "0.01", "leverage": 1
        }))
        .unwrap();
        let mut record = json!({});
        let act = Act::Place {
            request,
            risk_pct: Some(0.5),
        };
        settle_acted(&mut record, act.run(Arc::new(Panics)).await);
        assert_eq!(record["outcome"], "ORDER_REJECTED");
        assert!(record["outcomeDetail"]
            .as_str()
            .unwrap()
            .contains("the next account sync"));
    }
}
