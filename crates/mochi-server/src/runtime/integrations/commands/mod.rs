//! What people ask through a chat plugin. The plugin relays a command or a pressed button and
//! shows the answer; everything else is decided here: who may ask (`gate`), what it means
//! (`parse`), and whether it runs at once or asks first (`confirm`). What runs is what the same
//! button in the app runs (`read`, `act`).

use std::sync::Arc;
use std::time::Instant;

use mochi_domain::{AccountVenue, DataSource, PaperAccount};
use mochi_plugin_host::IntegrationSupervisor;
use mochi_plugin_protocol::integration::{Answer, Button, Origin, Scope};
use mochi_store::{rows, IntegrationAccess, IntegrationRecord};
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::manage::is_place_id;
use crate::error::ApiError;
use crate::runtime::execution::WeakRuntimeHandle;
use crate::runtime::notify_message::{truncate, Wording};
use crate::runtime::redact::redact_secrets;
use crate::runtime::{unix_ms, Runtime, RuntimeHandle};
use confirm::Confirmed;
use gate::Entry;
use parse::{Command, Known, Misread, Named};
use reply::Reply;
use words::{words, Words};

mod act;
mod choices;
mod confirm;
mod gate;
mod parse;
mod read;
mod reply;
mod words;

pub(super) use confirm::Prompts;
pub(super) use gate::Gate;

/// Commands of one plugin that may take a while at once. What lowers risk never waits for them.
pub(super) const AT_ONCE: usize = 8;
const INTERACTION_MAX: usize = 128;
const NAME_MAX: usize = 32;
/// The longest message a platform carries.
const ARGS_MAX: usize = 4096;
const VALUE_MAX: usize = 64;
/// What the operation log keeps of a command.
const LOGGED_MAX: usize = 120;

/// What someone asked for.
pub(super) enum Ask {
    Command {
        name: String,
        args: String,
    },
    Press {
        value: String,
    },
    /// Choices for `option` of the command `name`, having typed `typed`.
    Suggest {
        name: String,
        option: String,
        typed: String,
    },
}

/// The longest an option's name, and what was typed in it, may be.
const OPTION_MAX: usize = 32;
const TYPED_MAX: usize = 100;

/// Whether a command only lowers risk, by its text alone.
pub(super) fn only_lowers_risk(name: &str, args: &str) -> bool {
    parse::row(name).is_some_and(|(name, _, scope)| {
        let last = args.split_whitespace().last().unwrap_or_default();
        *scope == Scope::Act || (*name == "mode" && last.eq_ignore_ascii_case("signal"))
    })
}

/// Who asked, and through which start of which plugin.
#[derive(Clone)]
pub(super) struct Caller {
    pub(super) id: String,
    pub(super) supervisor: Arc<IntegrationSupervisor>,
    pub(super) origin: Origin,
}

/// Whether everything is within what a platform and the operation log can hold.
pub(super) fn is_well_formed(origin: &Origin, ask: &Ask) -> bool {
    let printable = |id: &str, max| {
        !id.is_empty() && id.len() <= max && id.bytes().all(|b| b.is_ascii_graphic())
    };
    printable(&origin.interaction, INTERACTION_MAX)
        && is_place_id(&origin.user)
        && is_place_id(&origin.chat)
        && match ask {
            Ask::Command { name, args } => {
                printable(name, NAME_MAX) && args.chars().count() <= ARGS_MAX
            }
            // A choice carries what it chose as typed, spaces included.
            Ask::Press { value } => {
                !value.trim().is_empty()
                    && value.len() <= VALUE_MAX
                    && value.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
            }
            Ask::Suggest {
                name,
                option,
                typed,
            } => {
                printable(name, NAME_MAX)
                    && printable(option, OPTION_MAX)
                    && typed.chars().count() <= TYPED_MAX
            }
        }
}

/// What the runtime knows about a caller.
struct Admitted {
    entry: Entry,
    wording: Wording,
    scopes: Vec<String>,
    /// On the owner's list; else only what `open` names may be used.
    listed: bool,
    open: Vec<String>,
}

/// Everything one command needs.
struct Asked<'a> {
    runtime: &'a RuntimeHandle,
    caller: &'a Caller,
    wording: &'a Wording,
    words: &'static Words,
    scopes: &'a [String],
    /// `None` for someone on the list; else what they may use.
    open: Option<&'a [String]>,
    slots: Arc<Semaphore>,
}

/// What came of it.
struct Done {
    /// As the operation log names it.
    asked: String,
    reply: Reply,
    /// Held until the answer is delivered.
    slot: Option<OwnedSemaphorePermit>,
}

impl Done {
    fn new(asked: impl Into<String>, reply: Reply) -> Done {
        Done {
            asked: asked.into(),
            reply,
            slot: None,
        }
    }
}

/// Checks and runs one thing asked through a plugin. `None`: say nothing at all.
pub(super) async fn answer(
    runtime: WeakRuntimeHandle,
    caller: Caller,
    ask: Ask,
    slots: Arc<Semaphore>,
) -> Option<(Answer, Option<OwnedSemaphorePermit>)> {
    let runtime = runtime.upgrade()?;
    if let Ask::Suggest {
        name,
        option,
        typed,
    } = ask
    {
        return Some((suggest(&runtime, caller, name, option, typed).await, None));
    }
    let who = caller.clone();
    let open = match &ask {
        Ask::Command { name, args } => parse::open_name(name, args),
        Ask::Press { value } => press_open_name(value),
        Ask::Suggest { .. } => None,
    };
    let admitted = runtime.call(move |r| r.admit(&who, open)).await.ok()??;
    let listed = admitted.listed;
    let words = words(admitted.wording.locale);
    let done = match admitted.entry {
        Entry::Silent => return None,
        Entry::Denied => return Some((Answer::Denied, None)),
        Entry::TooOld => Done::new(
            "a command",
            Reply::refused(words.too_old, "refused: sent too long ago"),
        ),
        Entry::SlowDown => Done::new(
            "a command",
            Reply::refused(words.slow_down, "refused: too many in a minute"),
        ),
        Entry::Run | Entry::Open => {
            let asked = Asked {
                runtime: &runtime,
                caller: &caller,
                wording: &admitted.wording,
                words,
                scopes: &admitted.scopes,
                open: (!listed).then_some(admitted.open.as_slice()),
                slots,
            };
            match ask {
                Ask::Command { name, args } => asked.command(&name, &args).await,
                Ask::Press { value } => asked.press(&value).await,
                Ask::Suggest { .. } => unreachable!("answered above"),
            }
        }
    };
    let Done {
        asked,
        mut reply,
        slot,
    } = done;
    if !listed {
        // Only what they may press: never what runs a trade, or reads what is closed to them.
        let open = admitted.open;
        reply.buttons.retain(|button| {
            press_open_name(&button.value).is_some_and(|name| open.iter().any(|o| o == name))
        });
    }
    let answer = runtime
        .call(move |r| {
            // Those not on the list are counted by the gate, never named.
            if listed {
                r.log_command(&caller, &asked, &reply.outcome);
            }
            let secrets = r.secrets();
            let clean = |text: &str| redact_secrets(text, secrets.iter().map(String::as_str));
            reply.answer(clean, words.more, unix_ms())
        })
        .await
        .ok()?;
    Some((answer, slot))
}

/// What `option` of `name` can be. Refused or not, the answer is choices: none says nothing.
async fn suggest(
    runtime: &RuntimeHandle,
    caller: Caller,
    name: String,
    option: String,
    typed: String,
) -> Answer {
    let open = match (name.as_str(), option.as_str()) {
        ("chart", "account") => vec!["chart_account"],
        // Part of either chart.
        ("chart", "symbol") => vec!["chart", "chart_account"],
        _ => parse::open_name(&name, "").into_iter().collect(),
    };
    let choices = runtime
        .call(move |r| {
            let (scopes, stranger) = r.admit_suggest(&caller, &open)?;
            let scope = parse::row(&name).map(|(_, _, scope)| *scope)?;
            let granted = super::scope_names(&[scope].into());
            if !granted.iter().all(|name| scopes.contains(name)) {
                return None;
            }
            choices::choices(r, &option, &typed, stranger.as_deref()).ok()
        })
        .await;
    Answer::Choices {
        choices: choices.ok().flatten().unwrap_or_default(),
    }
}

/// The open name a press needs from someone not on the list: only one that runs a read command.
fn press_open_name(value: &str) -> Option<&'static str> {
    let (kind, rest) = value.split_once(':')?;
    match kind {
        "execute" | "dismiss" | "confirm" | "cancel" => None,
        "agent" | "pause" | "start" | "resume" | "tell" | "mode" | "chart" => {
            parse::open_name(kind, rest).filter(|name| *name != "help")
        }
        _ => None,
    }
}

impl Asked<'_> {
    async fn command(&self, name: &str, args: &str) -> Done {
        let args = args.trim();
        // Telegram sends a bare `start` when someone opens a chat with a bot.
        let help = name.eq_ignore_ascii_case("help")
            || (name.eq_ignore_ascii_case("start") && args.is_empty());
        if help {
            return Done::new("help", self.help(self.words.command_list, "done"));
        }
        let Some((name, usage, scope)) = parse::row(name).copied() else {
            let reply = self.help(self.words.unknown, "refused: no such command");
            return Done::new("an unknown command", reply);
        };
        // Until it is understood, its text may be anything, so the log only gets the name.
        if !self.may(scope) {
            return Done::new(name, self.no_permission());
        }
        // Without what it must name, a command asks which, with a button for each.
        if args.is_empty() && usage.starts_with('<') {
            let (words, stranger) = (self.words, self.open.map(<[String]>::to_vec));
            let picked = self
                .runtime
                .call(move |r| choices::picker(r, name, words, stranger.as_deref()))
                .await;
            match picked {
                Ok(Ok(Some(reply))) => return Done::new(name, reply),
                Ok(Ok(None)) => {}
                Ok(Err(error)) | Err(error) => return Done::new(name, self.failed(&error)),
            }
        }
        // What stops trading must not fail over a list it does not need.
        let known = match name {
            "stop_all" => Ok(Ok(Known::default())),
            _ => {
                let accounts_only = name == "disarm";
                self.runtime.call(move |r| r.known(accounts_only)).await
            }
        };
        let known = match known {
            Ok(Ok(known)) => known,
            Ok(Err(error)) | Err(error) => return Done::new(name, self.failed(&error)),
        };
        // A message to an agent is the owner's own words: never in the log.
        let asked = match name {
            "tell" => format!("tell ({} characters)", args.chars().count()),
            _ => format!("{name} {args}").trim_end().to_string(),
        };
        match parse::parse(name, args, &known) {
            Ok(command) => self.run(asked, command).await,
            // An agent without a mode: which mode, with a button each.
            Err(Misread::Usage) if name == "mode" => match parse::parse("agent", args, &known) {
                Ok(Command::Agent { agent }) => {
                    let mut reply = Reply::new("👉", self.words.which_mode);
                    reply.buttons = ["signal", "auto"]
                        .map(|mode| Button {
                            label: mode.into(),
                            value: format!("mode:{agent} {mode}"),
                        })
                        .into();
                    reply.outcome = "asked which".into();
                    Done::new(asked, reply)
                }
                _ => Done::new(name, self.misread(name, usage, Misread::Usage)),
            },
            Err(misread) => Done::new(name, self.misread(name, usage, misread)),
        }
    }

    async fn press(&self, value: &str) -> Done {
        let gone = |asked: &str| {
            let reply = Reply::refused(self.words.gone, "refused: not a button to press now");
            Done::new(asked, reply)
        };
        let (kind, rest) = value.split_once(':').unwrap_or((value, ""));
        let signal = rest.to_string();
        let command = match kind {
            "execute" => Command::Execute { signal },
            "dismiss" => Command::Dismiss { signal },
            "confirm" | "cancel" => {
                // Before the question is used up: after a busy moment the button still works.
                let slot = match kind {
                    "confirm" => match self.slots.clone().try_acquire_owned() {
                        Ok(slot) => Some(slot),
                        Err(_) => return self.busy(kind),
                    },
                    _ => None,
                };
                let who = self.caller.clone();
                let taken = self.runtime.call(move |r| r.take_prompt(&who, &signal));
                let Ok(Some(open)) = taken.await else {
                    return gone(kind);
                };
                let asked = format!("{kind} {}", open.asked);
                if kind == "cancel" {
                    let mut reply = Reply::new("✖️", self.words.cancelled);
                    reply.outcome = "cancelled".into();
                    return Done::new(asked, reply);
                }
                let (command, plan) = (open.command, Some(open.plan));
                return self.run_in(slot, asked, command, plan).await;
            }
            // A choice from a list or a chart: as if the command had been typed with it.
            "agent" | "pause" | "start" | "resume" | "tell" | "mode" | "chart" => {
                return Box::pin(self.command(kind, rest)).await;
            }
            _ => return gone("an unknown button"),
        };
        self.run(format!("{kind} {rest} (button)"), command).await
    }

    /// Runs `command`, or asks about it first.
    async fn run(&self, asked: String, command: Command) -> Done {
        // What lowers risk never waits for a place.
        let lowers_risk =
            command.scope() == Scope::Act || matches!(command, Command::Mode { auto: false, .. });
        let slot = if lowers_risk {
            None
        } else {
            match self.slots.clone().try_acquire_owned() {
                Ok(slot) => Some(slot),
                Err(_) => return self.busy(asked),
            }
        };
        self.run_in(slot, asked, command, None).await
    }

    /// [`Asked::run`] in a place it has. `confirmed` is what was agreed to.
    async fn run_in(
        &self,
        slot: Option<OwnedSemaphorePermit>,
        asked: String,
        command: Command,
        confirmed: Option<Confirmed>,
    ) -> Done {
        let scope = command.scope();
        // Again for a button: the owner may have taken the permission away since.
        if !self.may(scope) || !self.opened(&command) {
            return Done::new(asked, self.no_permission());
        }
        let reply = match scope {
            Scope::Read => self.read(command).await,
            Scope::Act => self.act(command).await,
            _ => self.confirmable(&asked, command, confirmed).await,
        };
        Done {
            asked,
            reply: reply.unwrap_or_else(|error| self.failed(&error)),
            slot,
        }
    }

    fn busy(&self, asked: impl Into<String>) -> Done {
        let busy = Reply::refused(self.words.busy, "refused: too many at once");
        Done::new(asked, busy)
    }

    fn may(&self, scope: Scope) -> bool {
        let names = super::scope_names(&[scope].into());
        names.iter().all(|name| self.scopes.contains(name))
    }

    /// Whether someone not on the list may use `command`; anyone on it may.
    fn opened(&self, command: &Command) -> bool {
        self.open.is_none_or(|open| {
            let name = command.open_name();
            name.is_some_and(|name| open.iter().any(|o| o == name))
        })
    }

    fn no_permission(&self) -> Reply {
        Reply::refused(self.words.no_permission, "refused: no permission")
    }

    fn failed(&self, error: &ApiError) -> Reply {
        Reply::failed(self.words.failed, error)
    }

    /// The commands this plugin may relay, and that this person may use.
    fn help(&self, title: &str, outcome: &str) -> Reply {
        let has = |name: &str| self.open.is_none_or(|open| open.iter().any(|o| o == name));
        let lines: Vec<String> = parse::TABLE
            .iter()
            .filter(|(_, _, scope)| self.may(*scope))
            .filter_map(|(name, usage, _)| match *name {
                // A chart with an account and one without are opened apart.
                "chart" if !has("chart_account") => {
                    has("chart").then(|| "chart <symbol> [timeframe]".to_string())
                }
                "chart" if !has("chart") => {
                    Some("chart <symbol> [timeframe] <account>".to_string())
                }
                name => has(name).then(|| format!("{name} {usage}").trim_end().to_string()),
            })
            .collect();
        let mut reply = Reply::new("ℹ️", title).note(lines.join("\n"));
        reply.outcome = outcome.into();
        reply
    }

    fn misread(&self, name: &str, usage: &str, misread: Misread) -> Reply {
        let w = self.words;
        match misread {
            Misread::Usage => Reply::refused(w.usage, "refused: misspelled")
                .note(format!("{name} {usage}").trim_end()),
            Misread::NotFound { kind, text } => Reply::refused(
                w.not_found(kind).replace("{}", &truncate(&text, 60)),
                "refused: nothing is called that",
            ),
            Misread::Ambiguous { choices, .. } => {
                Reply::refused(w.choose, "refused: more than one fits").note(choices.join("\n"))
            }
        }
    }
}

impl Runtime {
    /// The plugin `caller` came through, while that start of it is still the one kept running.
    fn relay_record(&self, caller: &Caller) -> Option<IntegrationRecord> {
        let keeper = self.integrations.keepers.get(&caller.id)?;
        if !Arc::ptr_eq(&keeper.supervisor, &caller.supervisor) {
            return None;
        }
        let record = self.integration_record(&caller.id).ok()??;
        record.enabled.then_some(record)
    }

    /// Decides about `caller` by the owner's records as they are now. `None`: the plugin was
    /// stopped or replaced.
    /// Whether `caller` may be offered choices, and if so the plugin's scopes and, for someone
    /// not on the list, what they may use. `None`: offer nothing.
    fn admit_suggest(
        &mut self,
        caller: &Caller,
        open: &[&str],
    ) -> Option<(Vec<String>, Option<Vec<String>>)> {
        let record = self.relay_record(caller)?;
        let access: IntegrationAccess =
            mochi_store::integration_access(self.connection(), &caller.id)
                .unwrap_or_else(|_| IntegrationAccess::closed());
        let started = self.integrations.started;
        let gate = self
            .integrations
            .gates
            .entry(caller.id.clone())
            .or_insert_with(|| Gate::new(started));
        if !gate.suggest(&access, &caller.origin, open, Instant::now()) {
            return None;
        }
        let listed = gate::is_listed(&access, &caller.origin);
        Some((record.scopes, (!listed).then_some(access.open)))
    }

    fn admit(&mut self, caller: &Caller, open: Option<&str>) -> Option<Admitted> {
        let record = self.relay_record(caller)?;
        // A list that cannot be read allows no one, and opens nothing.
        let access: IntegrationAccess =
            mochi_store::integration_access(self.connection(), &caller.id)
                .unwrap_or_else(|_| IntegrationAccess::closed());
        let (wording, at) = (self.notify_wording(), Instant::now());
        let started = self.integrations.started;
        let gate = self
            .integrations
            .gates
            .entry(caller.id.clone())
            .or_insert_with(|| Gate::new(started));
        let entry = gate.enter(&access, &caller.origin, open, unix_ms(), at);
        let strangers = gate.strangers_to_log(at);
        let opened = gate.open_to_log(at);
        if let (Some(count), Some(log)) = (strangers, &self.operation_logs) {
            log.record(format_args!(
                "chat {}: {count} commands from people not on the list",
                caller.id
            ));
        }
        if let (Some(count), Some(log)) = (opened, &self.operation_logs) {
            log.record(format_args!(
                "chat {}: {count} open commands from people not on the list",
                caller.id
            ));
        }
        Some(Admitted {
            entry,
            wording,
            scopes: record.scopes,
            listed: gate::is_listed(&access, &caller.origin),
            open: access.open,
        })
    }

    /// One line for the operation log: which plugin, who, where, what, and how it ended.
    fn log_command(&self, caller: &Caller, asked: &str, outcome: &str) {
        let Some(log) = &self.operation_logs else {
            return;
        };
        // Redacted before it is cut, so no secret's beginning stays.
        let asked = self.redact(&asked.replace(char::is_control, " "));
        let outcome = self.redact(outcome);
        let (user, chat) = (&caller.origin.user, &caller.origin.chat);
        log.record(format_args!(
            "chat {} user {user} in {chat}: {} -> {outcome}",
            caller.id,
            truncate(&asked, LOGGED_MAX),
        ));
    }

    /// Everything a command can name, or only the accounts.
    fn known(&self, accounts_only: bool) -> Result<Known, ApiError> {
        let words = words(self.notify_wording().locale);
        let accounts = self.chat_accounts()?;
        let named_accounts = accounts
            .iter()
            .map(|a| Named {
                id: a.id.clone(),
                name: a.name.clone(),
                detail: money_kind(words, a).to_string(),
            })
            .collect();
        if accounts_only {
            return Ok(Known {
                accounts: named_accounts,
                ..Known::default()
            });
        }
        let agents = rows::list_agents(self.connection()).map_err(|e| self.api_error(e))?;
        let named = |id: &str, name: String, detail: String| Named {
            id: id.to_string(),
            name,
            detail,
        };
        let account_name = |id: &str| {
            let account = accounts.iter().find(|account| account.id == id);
            account.map_or_else(String::new, |account| account.name.clone())
        };
        Ok(Known {
            agents: agents
                .iter()
                .map(|a| named(&a.id, a.name.clone(), account_name(&a.account_id)))
                .collect(),
            signals: self
                .waiting_signals()?
                .iter()
                .map(|signal| {
                    let action = text(&signal["decision"]["action"]);
                    let name = format!("{action} {}", text(&signal["symbol"]));
                    named(&text(&signal["id"]), name, text(&signal["agentName"]))
                })
                .collect(),
            accounts: named_accounts,
        })
    }

    fn chat_accounts(&self) -> Result<Vec<PaperAccount>, ApiError> {
        use mochi_core::paper::PaperStore;
        let accounts = self.engine().store().list_accounts();
        accounts.map_err(|e| self.api_error(e))
    }

    fn waiting_signals(&self) -> Result<Vec<Value>, ApiError> {
        let rows = rows::list_pending_signals(self.connection()).map_err(|e| self.api_error(e))?;
        Ok(rows
            .iter()
            .filter_map(|row| serde_json::from_str(row.get()).ok())
            .collect())
    }
}

/// Whose money an account holds: said wherever an answer names one.
fn money_kind(words: &Words, account: &PaperAccount) -> &'static str {
    if account.venue.is_live() {
        words.live
    } else if account.venue != AccountVenue::Paper {
        words.demo
    } else if account.source == DataSource::Replay {
        words.replay
    } else {
        words.paper
    }
}

fn account_label(words: &Words, account: &PaperAccount) -> String {
    format!("{} ({})", account.name, money_kind(words, account))
}

/// The agent's pairs. One that chooses its own says so, and may have none yet: a chat platform
/// refuses an answer with an empty field.
fn pairs_text(agent: &rows::Agent) -> String {
    let pairs = agent.symbols.join(", ");
    match (&agent.auto_pairs, pairs.is_empty()) {
        (None, _) => pairs,
        (Some(_), true) => "AUTO".to_string(),
        (Some(_), false) => format!("AUTO: {pairs}"),
    }
}

/// A JSON string's text, and nothing for anything else.
fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}
