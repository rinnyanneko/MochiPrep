//! Commands that move a position or add risk. The answer is a question with a button; pressing it
//! works out again what would happen, and does nothing if that is not what was asked about.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mochi_domain::{OrderStatus, PaperAccount, PositionSide, PositionView, Topic};
use mochi_plugin_protocol::integration::{Button, Origin};
use mochi_store::rows::Agent;
use serde_json::{json, Value};

use super::parse::Command;
use super::reply::{Reply, ORANGE, RED};
use super::{account_label, pairs_text, text, Asked, Caller};
use crate::error::ApiError;
use crate::runtime::agents::{Terms, Told, ToldEnd};
use crate::runtime::notify_message::{grouped, truncate};
use crate::runtime::{ClosePosition, Runtime};
use crate::validate::{parse_body, Schema};

const VALID_FOR: Duration = Duration::from_secs(60);
/// How long an answer waits for an agent's cycle, which goes on after it.
const TELL_WAIT: Duration = Duration::from_secs(300);
/// The most of one reason an answer shows.
const REASON_MAX: usize = 450;

/// What a confirmed command does, resolved: equal means that nothing the question said changed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Confirmed {
    Run {
        agent: String,
        resume: bool,
        auto: bool,
        terms: Terms,
    },
    Close {
        account: String,
        symbol: String,
        position: String,
        side: PositionSide,
        quantity: String,
    },
    Execute {
        signal: String,
        decision: Value,
    },
    Auto {
        agent: String,
        terms: Terms,
    },
    Tell {
        agent: String,
        text: String,
        terms: Terms,
    },
}

/// A question someone was asked.
pub(super) struct Open {
    user: String,
    chat: String,
    until: Instant,
    /// As the operation log names the command.
    pub(super) asked: String,
    pub(super) command: Command,
    pub(super) plan: Confirmed,
}

/// The open questions of one start of a plugin, by code.
#[derive(Default)]
pub(in crate::runtime::integrations) struct Prompts(HashMap<String, Open>);

impl Prompts {
    fn open(
        &mut self,
        origin: &Origin,
        asked: String,
        command: Command,
        plan: Confirmed,
        at: Instant,
    ) -> String {
        self.0.retain(|_, open| at < open.until);
        let code = uuid::Uuid::new_v4().simple().to_string();
        let open = Open {
            user: origin.user.clone(),
            chat: origin.chat.clone(),
            until: at + VALID_FOR,
            asked,
            command,
            plan,
        };
        self.0.insert(code.clone(), open);
        code
    }

    /// Takes the question away, whatever is done with it. `None`: it was answered, has expired,
    /// or was put to someone else, whose it stays.
    fn take(&mut self, origin: &Origin, code: &str, at: Instant) -> Option<Open> {
        let open = self.0.get(code)?;
        if open.user != origin.user || open.chat != origin.chat {
            return None;
        }
        self.0.remove(code).filter(|open| at < open.until)
    }
}

impl Runtime {
    fn open_prompt(
        &mut self,
        caller: &Caller,
        asked: String,
        command: Command,
        plan: Confirmed,
    ) -> Option<String> {
        self.relay_record(caller)?;
        let keeper = self.integrations.keepers.get_mut(&caller.id)?;
        let (prompts, at) = (&mut keeper.prompts, Instant::now());
        Some(prompts.open(&caller.origin, asked, command, plan, at))
    }

    pub(super) fn take_prompt(&mut self, caller: &Caller, code: &str) -> Option<Open> {
        self.relay_record(caller)?;
        let keeper = self.integrations.keepers.get_mut(&caller.id)?;
        keeper.prompts.take(&caller.origin, code, Instant::now())
    }

    /// An agent with its account, and on what it would trade now.
    fn agent_and_account(&self, id: &str) -> Result<(Agent, PaperAccount, Terms), ApiError> {
        let agent = self.api_agent(id)?;
        let account = self.require_account(&agent.account_id)?;
        let terms = self.terms(&agent);
        Ok((agent, account, terms))
    }

    /// What starting or resuming an agent would do now.
    fn run_plan(
        &self,
        id: &str,
        resume: bool,
    ) -> Result<(Confirmed, Agent, PaperAccount), ApiError> {
        let (agent, account, terms) = self.agent_and_account(id)?;
        self.assert_can_run(&agent)?;
        let plan = Confirmed::Run {
            agent: agent.id.clone(),
            resume,
            auto: agent.execution_mode == "AUTO",
            terms,
        };
        Ok((plan, agent, account))
    }
}

impl Asked<'_> {
    pub(super) async fn confirmable(
        &self,
        asked: &str,
        command: Command,
        confirmed: Option<Confirmed>,
    ) -> Result<Reply, ApiError> {
        match &command {
            Command::Mode { agent, auto: false } => {
                let id = agent.clone();
                let saved = self.runtime.call(move |r| r.set_agent_mode(&id, false));
                let title = self.words.signal_mode.replace("{}", &saved.await??.name);
                return Ok(Reply::new("💡", title));
            }
            Command::Tell { agent, text } if confirmed.is_none() => {
                let told = self.tell(agent.clone(), text.clone(), None).await?;
                if let Some(reply) = told {
                    return Ok(reply);
                }
            }
            _ => {}
        }
        let (plan, mut question) = self.plan(&command).await?;
        if let Some(agreed) = confirmed {
            if agreed != plan {
                return Ok(self.changed());
            }
            return self.carry_out(plan).await;
        }
        let (who, named) = (self.caller.clone(), asked.to_string());
        let opened = self
            .runtime
            .call(move |r| r.open_prompt(&who, named, command, plan));
        let Some(code) = opened.await? else {
            let outcome = "refused: the plugin stopped";
            return Ok(Reply::refused(self.words.gone, outcome));
        };
        let button = |label: &str, kind: &str| Button {
            label: label.into(),
            value: format!("{kind}:{code}"),
        };
        question.color = ORANGE;
        question.buttons = vec![
            button(self.words.confirm, "confirm"),
            button(self.words.cancel, "cancel"),
        ];
        question.outcome = "asked for confirmation".into();
        let note = question.note.take().unwrap_or_default();
        Ok(question.note(format!("{note}\n\n{}", self.words.confirm_note)))
    }

    fn changed(&self) -> Reply {
        Reply::refused(self.words.changed, "refused: it changed")
    }

    /// What `command` would do now, and the question that says so. Fails when it cannot be done.
    async fn plan(&self, command: &Command) -> Result<(Confirmed, Reply), ApiError> {
        let w = self.words;
        match command.clone() {
            Command::Start { agent } => self.plan_run(agent, false).await,
            Command::Resume { agent } => self.plan_run(agent, true).await,
            Command::Close {
                account,
                symbol,
                side,
            } => self.plan_close(account, symbol, side).await,
            Command::Execute { signal } => self.plan_execute(signal).await,
            Command::Mode { agent, .. } => {
                let found = self.runtime.call(move |r| r.agent_and_account(&agent));
                let (agent, account, terms) = found.await??;
                let question = Reply::new("❓", w.auto_q.replace("{}", &agent.name))
                    .field(w.account, self.account_line(&account, terms.armed))
                    .field(w.pair, pairs_text(&agent));
                let plan = Confirmed::Auto {
                    agent: agent.id,
                    terms,
                };
                Ok((plan, question))
            }
            Command::Tell { agent, text } => {
                let found = self.runtime.call(move |r| r.agent_and_account(&agent));
                let (agent, account, terms) = found.await??;
                let question = Reply::new("❓", w.tell_q.replace("{}", &agent.name))
                    .field(w.account, self.account_line(&account, terms.armed))
                    .field(w.pair, pairs_text(&agent))
                    .note(text.clone());
                let plan = Confirmed::Tell {
                    agent: agent.id,
                    text,
                    terms,
                };
                Ok((plan, question))
            }
            _ => unreachable!("not a command that is confirmed"),
        }
    }

    async fn plan_run(&self, agent: String, resume: bool) -> Result<(Confirmed, Reply), ApiError> {
        let w = self.words;
        let found = self.runtime.call(move |r| {
            let (plan, agent, account) = r.run_plan(&agent, resume)?;
            let armed = r.is_armed(&account.id);
            Ok::<_, ApiError>((plan, agent, account, armed))
        });
        let (plan, agent, account, armed) = found.await??;
        let title = if resume { w.resume_q } else { w.start_q };
        let question = Reply::new("❓", title.replace("{}", &agent.name))
            .field(w.account, self.account_line(&account, armed))
            .field(w.mode, agent.execution_mode.clone())
            .field(w.pair, pairs_text(&agent));
        Ok((plan, question))
    }

    async fn plan_execute(&self, signal: String) -> Result<(Confirmed, Reply), ApiError> {
        let w = self.words;
        let found = self.runtime.call(move |r| {
            let record = r.api_signal(&signal)?;
            // One past its time that no cycle swept up yet is not asked about.
            if let Ok(source) = serde_json::from_value(record["source"].clone()) {
                r.expire_signals(source)?;
            }
            let record = r.api_signal(text(&record["id"]).as_str())?;
            // Before asking, as before accepting it: a refusal does not use it up.
            r.assert_can_execute_signal(&record)?;
            let account = r.require_account(&text(&record["accountId"]))?;
            let armed = r.is_armed(&account.id);
            Ok::<_, ApiError>((record, account, armed))
        });
        let (record, account, armed) = found.await??;
        let decision = &record["decision"];
        let mut question = Reply::new("❓", w.execute_q)
            .field(w.account, self.account_line(&account, armed))
            .field(w.agent, text(&record["agentName"]))
            .field(w.pair, text(&record["symbol"]))
            .field(w.action, text(&decision["action"]))
            .note(text(&decision["reason"]));
        for (name, key) in [
            (w.entry, "entryPrice"),
            (w.stop, "stopLoss"),
            (w.target, "takeProfit"),
        ] {
            if let Some(price) = decision[key].as_number() {
                question = question.field(name, grouped(&price.to_string()));
            }
        }
        let plan = Confirmed::Execute {
            signal: text(&record["id"]),
            decision: decision.clone(),
        };
        Ok((plan, question))
    }

    async fn plan_close(
        &self,
        account: String,
        symbol: String,
        side: Option<PositionSide>,
    ) -> Result<(Confirmed, Reply), ApiError> {
        let w = self.words;
        let found = self.runtime.call(move |r| r.require_account(&account));
        let account = found.await??;
        let engine = self.runtime.execution(&account.id).await?;
        let views = engine.positions(account.id.clone()).await?;
        let view = match pick(&views, &symbol, side) {
            Picked::One(view) => view,
            Picked::None => return Err(ApiError::not_found(w.no_position)),
            Picked::BothSides => return Err(ApiError::bad_request(w.which_side)),
        };
        let position = &view.position;
        let side = self.wording.side(position.side);
        let mut question = Reply::new("❓", w.close_q)
            .field(w.account, account_label(w, &account))
            .field(w.pair, format!("{side} {}", position.symbol))
            .field(w.size, grouped(&position.quantity))
            .field(w.entry, grouped(&position.entry_price));
        if let Some(price) = &view.mark_price {
            question = question.field(w.mark, grouped(price));
        }
        question = question.field(w.open_pnl, super::read::signed(&view.unrealized_pnl));
        let plan = Confirmed::Close {
            account: account.id,
            symbol: position.symbol.clone(),
            position: position.id.clone(),
            side: position.side,
            quantity: position.quantity.clone(),
        };
        Ok((plan, question))
    }

    /// Does what was agreed to, unless it changed: whatever applies it checks that once more, in
    /// the same step.
    async fn carry_out(&self, plan: Confirmed) -> Result<Reply, ApiError> {
        let w = self.words;
        match plan {
            Confirmed::Run {
                ref agent, resume, ..
            } => {
                let id = agent.clone();
                let started = self.runtime.call(move |r| {
                    let (now, agent, _) = r.run_plan(&id, resume)?;
                    if now != plan {
                        return Ok(None);
                    }
                    if resume {
                        r.resume_agent(&id)?;
                    } else {
                        r.start_agent(&id)?;
                    }
                    Ok::<_, ApiError>(Some(agent.name))
                });
                let Some(name) = started.await?? else {
                    return Ok(self.changed());
                };
                let title = if resume { w.resumed } else { w.started };
                Ok(Reply::new("▶️", title.replace("{}", &name)))
            }
            Confirmed::Auto { agent, terms } => {
                let saved = self.runtime.call(move |r| {
                    if r.terms(&r.api_agent(&agent)?) != terms {
                        return Ok(None);
                    }
                    r.set_agent_mode(&agent, true).map(Some)
                });
                let Some(agent) = saved.await?? else {
                    return Ok(self.changed());
                };
                let title = w.auto_mode.replace("{}", &agent.name);
                Ok(Reply::new("🤖", title))
            }
            Confirmed::Close {
                account,
                symbol,
                position: id,
                quantity,
                ..
            } => {
                let agreed = Some(quantity);
                let position = ClosePosition { id, agreed };
                self.close(account, symbol, position).await
            }
            Confirmed::Execute { signal, .. } => {
                let record = self.runtime.execute_signal(signal).await?;
                let outcome = text(&record["outcome"]);
                let mut reply = Reply::new("📨", w.executed)
                    .field(w.outcome, outcome.clone())
                    .note(text(&record["outcomeDetail"]));
                reply.outcome = outcome;
                Ok(reply)
            }
            Confirmed::Tell { agent, text, terms } => {
                let told = self.tell(agent, text, Some(terms)).await?;
                Ok(told.unwrap_or_else(|| self.changed()))
            }
        }
    }

    async fn close(
        &self,
        account: String,
        symbol: String,
        position: ClosePosition,
    ) -> Result<Reply, ApiError> {
        let w = self.words;
        let engine = self.runtime.execution(&account).await?;
        let order_id = format!("manual:{}", uuid::Uuid::new_v4());
        // Once, whatever comes back: an order whose answer was lost may have filled.
        let result = engine
            .close_position(account, symbol, 1.0, order_id, Some(position))
            .await;
        let traded = [
            Topic::Accounts,
            Topic::Orders,
            Topic::Positions,
            Topic::Arena,
        ];
        let _ = self.runtime.invalidate(&traded).await;
        let order = result?.order;
        let reply = match order.status {
            OrderStatus::Filled => Reply::new("🏁", w.closed),
            OrderStatus::Open => Reply::new("⏳", w.close_sent),
            OrderStatus::Rejected | OrderStatus::Canceled => Reply {
                color: RED,
                ..Reply::new("❌", w.close_rejected)
            },
        };
        let mut reply = reply
            .field(w.pair, order.symbol)
            .field(w.size, grouped(&order.quantity));
        if let Some(price) = &order.avg_fill_price {
            reply = reply.field(w.fill_price, grouped(price));
        }
        reply.note = order.reject_reason;
        reply.outcome = format!("order {:?}", order.status).to_lowercase();
        Ok(reply)
    }

    /// Runs one cycle of the agent with `message`. `None`: it would trade by itself, and that was
    /// not `agreed` to, or on other terms.
    async fn tell(
        &self,
        agent: String,
        message: String,
        agreed: Option<Terms>,
    ) -> Result<Option<Reply>, ApiError> {
        // The page's own limits on a message.
        parse_body::<Value>(Schema::AgentMessage, &json!({ "text": message }))?;
        let id = agent.clone();
        let named = self.runtime.call(move |r| r.api_agent(&id));
        let name = named.await??.name;
        let end = match self.runtime.tell_agent(agent, message, agreed).await? {
            Told::NeedsConfirmation => return Ok(None),
            Told::Started(end) => end,
        };
        let w = self.words;
        let titled = |mark, title: &str| Reply::new(mark, title.replace("{}", &name));
        let ToldEnd { read, records } = match tokio::time::timeout(TELL_WAIT, end).await {
            Ok(Ok(end)) => end?,
            Ok(Err(_)) => {
                return Err(ApiError::bad_request(
                    "The agent's cycle ended early. Check History in the app.",
                ))
            }
            Err(_) => {
                let mut reply = titled("⏳", w.still_running);
                reply.outcome = "still running".into();
                return Ok(Some(reply));
            }
        };
        // One request is for every pair. Those left out of it, such as one without a price, say
        // nothing about its answer.
        let refused = |r: &Value| r["outcome"] == "AI_ERROR";
        let failed = records.iter().any(refused)
            && records
                .iter()
                .all(|r| refused(r) || r["outcome"] == "DATA_ERROR");
        let mut reply = if read && failed {
            Reply {
                color: RED,
                ..Reply::new("❌", w.failed)
            }
        } else if read {
            titled("💬", w.answered)
        } else {
            Reply {
                color: ORANGE,
                ..titled("⚠️", w.not_read)
            }
        };
        let outcomes: Vec<String> = records.iter().map(|r| text(&r["outcome"])).collect();
        reply.outcome = outcomes.join(" ");
        for record in &records {
            let (name, value) = decision_lines(record);
            reply = reply.field(name, value);
        }
        Ok(Some(reply))
    }

    /// The account, whose money it is, and for real money whether it is armed.
    fn account_line(&self, account: &PaperAccount, armed: bool) -> String {
        let label = account_label(self.words, account);
        if !account.venue.is_live() {
            return label;
        }
        let state = if armed {
            self.words.armed
        } else {
            self.words.not_armed
        };
        format!("{label} · {state}")
    }
}

/// One decision: its pair and action, then how it ended and why.
pub(super) fn decision_lines(record: &Value) -> (String, String) {
    let decision = &record["decision"];
    let name = format!("{} {}", text(&record["symbol"]), text(&decision["action"]));
    let mut lines = vec![text(&record["outcome"])];
    for more in [&record["outcomeDetail"], &decision["reason"]] {
        let more = text(more);
        if !more.trim().is_empty() {
            lines.push(truncate(&more, REASON_MAX));
        }
    }
    (name.trim_end().to_string(), lines.join("\n"))
}

#[derive(Debug, PartialEq)]
enum Picked<'a> {
    None,
    One(&'a PositionView),
    /// Hedge mode holds a long and a short, and no side was given.
    BothSides,
}

/// The position meant by `symbol`, with or without `USDT`.
fn pick<'a>(views: &'a [PositionView], symbol: &str, side: Option<PositionSide>) -> Picked<'a> {
    let on = |symbol: &str| -> Vec<&'a PositionView> {
        views
            .iter()
            .filter(|view| view.position.symbol == symbol)
            .collect()
    };
    let mut found = on(symbol);
    if found.is_empty() {
        found = on(&format!("{symbol}USDT"));
    }
    if let Some(side) = side {
        found.retain(|view| view.position.side == side);
    }
    match found[..] {
        [] => Picked::None,
        [one] => Picked::One(one),
        _ => Picked::BothSides,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> Origin {
        Origin {
            interaction: "i".into(),
            user: "42".into(),
            chat: "-100".into(),
            private: false,
            sent_at_ms: 0,
        }
    }

    fn asked(prompts: &mut Prompts, at: Instant) -> String {
        let plan = Confirmed::Tell {
            agent: "a".into(),
            text: "hi".into(),
            terms: Terms {
                account: "b".into(),
                symbols: vec!["BTCUSDT".into()],
                armed: true,
            },
        };
        prompts.open(&origin(), "stop_all".into(), Command::StopAll, plan, at)
    }

    #[test]
    fn a_code_works_once() {
        let (mut prompts, at) = (Prompts::default(), Instant::now());
        let code = asked(&mut prompts, at);
        assert!(prompts.take(&origin(), &code, at).is_some());
        assert!(prompts.take(&origin(), &code, at).is_none());
    }

    #[test]
    fn a_code_expires_after_60_seconds() {
        let (mut prompts, at) = (Prompts::default(), Instant::now());
        let code = asked(&mut prompts, at);
        let late = at + Duration::from_secs(60);
        assert!(prompts.take(&origin(), &code, late).is_none());
        let code = asked(&mut prompts, at);
        let just = late - Duration::from_millis(1);
        assert!(prompts.take(&origin(), &code, just).is_some());
    }

    #[test]
    fn someone_elses_press_leaves_the_prompt() {
        let (mut prompts, at) = (Prompts::default(), Instant::now());
        let code = asked(&mut prompts, at);
        let other = Origin {
            user: "43".into(),
            ..origin()
        };
        assert!(prompts.take(&other, &code, at).is_none());
        let elsewhere = Origin {
            chat: "42".into(),
            ..origin()
        };
        assert!(prompts.take(&elsewhere, &code, at).is_none());
        assert!(prompts.take(&origin(), &code, at).is_some());
    }

    fn position(id: &str, symbol: &str, side: &str) -> PositionView {
        serde_json::from_value(json!({
            "id": id, "accountId": "a", "symbol": symbol, "side": side, "quantity": "1",
            "entryPrice": "1", "leverage": 1, "margin": "1", "liquidationPrice": "0",
            "status": "OPEN", "realizedPnl": "0", "feesPaid": "0", "fundingPaid": "0",
            "maxQuantity": "1", "exitPrice": null, "lastFundingTime": 0, "openedAt": 0,
            "closedAt": null, "markPrice": null, "unrealizedPnl": "0", "stopLoss": null,
            "takeProfit": null, "trailingStop": null, "externalProtection": []
        }))
        .unwrap()
    }

    #[test]
    fn a_hedged_pair_needs_a_side() {
        let views = [
            position("1", "BTCUSDT", "LONG"),
            position("2", "BTCUSDT", "SHORT"),
            position("3", "ETHUSDT", "SHORT"),
        ];
        assert_eq!(pick(&views, "BTC", None), Picked::BothSides);
        let short = pick(&views, "BTC", Some(PositionSide::Short));
        assert_eq!(short, Picked::One(&views[1]));
        assert_eq!(pick(&views, "ETHUSDT", None), Picked::One(&views[2]));
        let long = pick(&views, "ETH", Some(PositionSide::Long));
        assert_eq!(long, Picked::None);
        assert_eq!(pick(&views, "SOL", None), Picked::None);
    }
}
