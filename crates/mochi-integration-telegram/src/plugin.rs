//! The plugin: the owner's settings, the places it posts to, notifications, and what comes from
//! Telegram.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_plugin_protocol::integration::{
    Card, CardDelivery, ConnectionState, Destination, IntegrationError, IntegrationManifest,
};
use mochi_plugin_sdk::feed::backoff;
use mochi_plugin_sdk::integration::{EventSender, Integration, Settings};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval_at, sleep, Instant, MissedTickBehavior};
use zeroize::Zeroizing;

use crate::api::{chat_id, Api, Base, Failure, Limits, Me};
use crate::commands;
use crate::message::{self, Ping, TEXT_MAX};
use crate::poll::{self, Signal};
use crate::updates::{self, Asked};

/// Characters MochiPrep accepts in a place's name.
const NAME_MAX: usize = 64;
/// The people turned away that the owner is shown.
const TURNED_AWAY_SHOWN: usize = 3;
const MENUS_FAILED: &str = "The command menus could not be set up. Trying again.";
const UNREACHABLE: &str = "Telegram did not say who some places are. Trying again.";

/// Where Telegram is, and how long things take. Only tests change any of it.
#[derive(Clone)]
pub struct Options {
    pub base: Base,
    pub limits: Limits,
    /// How often to look again while something is not right.
    pub check: Duration,
    /// How long someone turned away is shown to the owner.
    pub forget: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            base: Base::telegram(),
            limits: Limits::default(),
            check: Duration::from_secs(60),
            forget: Duration::from_secs(10 * 60),
        }
    }
}

#[cfg(feature = "fake")]
impl Options {
    /// A fake Telegram at `address`, a port of this computer.
    pub fn fake(address: &str) -> Option<Self> {
        Some(Options {
            base: Base::fake(&format!("http://{address}"))?,
            ..Options::default()
        })
    }
}

/// The owner's settings, but for the token.
#[derive(Clone, Default, PartialEq, Eq)]
struct Choices {
    users: Vec<String>,
    chats: Vec<String>,
    /// What anyone in `chats` may use.
    open: Vec<String>,
}

impl Choices {
    fn listed(&self, user: &str) -> bool {
        self.users.iter().any(|listed| listed == user)
    }

    fn allowed(&self, chat: &str) -> bool {
        self.chats.iter().any(|allowed| allowed == chat)
    }
}

/// What belongs to one bot token.
struct Bot {
    token: Zeroizing<String>,
    api: Arc<Api>,
    /// The bot, once Telegram accepted the token.
    me: OnceLock<Me>,
    /// Asks to look at the places again, and to report when that is done.
    look: Notify,
}

/// A bot and the task that keeps it reading, which ends when this is dropped.
struct Running {
    bot: Arc<Bot>,
    task: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Shared {
    choices: Mutex<Arc<Choices>>,
    places: Mutex<Vec<Destination>>,
    /// The names of listed people, by id, as Telegram gave them.
    names: Mutex<BTreeMap<String, String>>,
}

impl Shared {
    fn choices(&self) -> Arc<Choices> {
        lock(&self.choices).clone()
    }
}

pub struct Telegram {
    options: Options,
    shared: Arc<Shared>,
    running: Mutex<Option<Running>>,
}

impl Telegram {
    pub fn new(options: Options) -> Self {
        Telegram {
            options,
            shared: Arc::default(),
            running: Mutex::default(),
        }
    }

    fn api(&self) -> Result<Arc<Api>, IntegrationError> {
        let running = lock(&self.running);
        let api = running.as_ref().map(|running| running.bot.api.clone());
        api.ok_or_else(|| invalid("The bot is not set up"))
    }
}

impl Integration for Telegram {
    const PROGRAM: &str = "mochi-integration-telegram";

    fn manifest() -> IntegrationManifest {
        crate::manifest()
    }

    async fn configure(
        &self,
        settings: Settings,
        events: EventSender,
    ) -> Result<(), IntegrationError> {
        *lock(&self.shared.choices) = Arc::new(Choices {
            users: settings.users,
            chats: settings.chats,
            open: settings.open,
        });
        let token = settings.config.get("token").cloned().unwrap_or_default();
        let mut running = lock(&self.running);
        if let Some(running) = running.as_ref() {
            if running.bot.token == token && !running.task.is_finished() {
                running.bot.look.notify_one();
                return Ok(());
            }
        }
        // Reading with the old token ends before reading with the new one begins.
        *running = None;
        lock(&self.shared.places).clear();
        lock(&self.shared.names).clear();
        let api = match Api::new(self.options.base.clone(), token.clone()) {
            Ok(api) => api.limits(self.options.limits),
            Err(failure) => {
                events.status(ConnectionState::Refused, Some(failure.text()));
                return Ok(());
            }
        };
        let bot = Arc::new(Bot {
            token,
            api: Arc::new(api),
            me: OnceLock::new(),
            look: Notify::new(),
        });
        let work = Work {
            bot: bot.clone(),
            shared: self.shared.clone(),
            events,
            forget: self.options.forget,
        };
        let task = tokio::spawn(work.run(self.options.check));
        *running = Some(Running { bot, task });
        Ok(())
    }

    async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
        // Telegram may not have been looked at since the owner took one off the list.
        let choices = self.shared.choices();
        let mut places = lock(&self.shared.places).clone();
        places.retain(|place| match place.id.strip_prefix("dm:") {
            Some(user) => choices.listed(user),
            None => choices.allowed(&place.id),
        });
        Ok(places)
    }

    async fn deliver(
        &self,
        destination: String,
        delivery: CardDelivery,
        users: Vec<String>,
        card: Card,
    ) -> Result<(), IntegrationError> {
        let choices = self.shared.choices();
        let api = self.api()?;
        let mut body = match destination.strip_prefix("dm:") {
            Some(user) if choices.listed(user) => {
                let (text, entities) = message::text(&card, Ping::None, TEXT_MAX);
                // A person is told only when the owner asked for a ping.
                let quiet = delivery != CardDelivery::Ping;
                let mut body = text_body(user, text, entities);
                body["disable_notification"] = quiet.into();
                body
            }
            Some(_) => return Err(invalid("This person is not on the list")),
            None if choices.allowed(&destination) => {
                let people: Vec<(String, String)> = {
                    let names = lock(&self.shared.names);
                    let name = |user: &String| names.get(user).unwrap_or(user).clone();
                    users
                        .iter()
                        .map(|user| (user.clone(), name(user)))
                        .collect()
                };
                let ping = match delivery {
                    CardDelivery::Ping if !people.is_empty() => Ping::Users(&people),
                    _ => Ping::None,
                };
                let (text, entities) = message::text(&card, ping, TEXT_MAX);
                text_body(&destination, text, entities)
            }
            None => return Err(invalid("This group is not on the list")),
        };
        if let Some(keyboard) = message::keyboard(&card) {
            body["reply_markup"] = keyboard;
        }
        Ok(api.send(&body).await?)
    }

    async fn shutdown(&self) {
        *lock(&self.running) = None;
    }
}

/// A `sendMessage` body with nothing in it that Telegram would read as markup.
fn text_body(chat: &str, text: String, entities: Vec<Value>) -> Value {
    let mut body = json!({
        "chat_id": chat_id(chat),
        "text": text,
        "link_preview_options": { "is_disabled": true },
    });
    if !entities.is_empty() {
        body["entities"] = entities.into();
    }
    body
}

/// What a look at the places found.
struct Found {
    choices: Arc<Choices>,
    places: Vec<Destination>,
    names: BTreeMap<String, String>,
    problems: Vec<String>,
    /// The settings the menus were last set up for.
    menus: Option<Choices>,
}

/// What reading says is not right, apart from a look at the places.
#[derive(Default)]
struct Live {
    /// Another program reads the bot.
    conflict: bool,
    /// Groups that became supergroups, to their new ids.
    migrated: BTreeMap<String, String>,
    /// People not on the list who wrote to the bot privately, oldest first: id, name, when.
    turned_away: VecDeque<(String, String, Instant)>,
}

impl Live {
    fn problems(&self, choices: &Choices) -> Vec<String> {
        let mut problems = Vec::new();
        for (from, to) in &self.migrated {
            if choices.allowed(from) {
                problems.push(format!(
                    "The group {from} has a new id: {to}. Allow it in its place."
                ));
            }
        }
        if self.conflict {
            problems.push(Failure::Conflict.text() + ".");
        }
        let shown: Vec<String> = self
            .turned_away
            .iter()
            .filter(|(id, _, _)| !choices.listed(id))
            .map(|(id, name, _)| format!("{name} ({id})"))
            .collect();
        if !shown.is_empty() {
            problems.push(format!(
                "Not on the list, wrote to the bot: {}.",
                shown.join(", ")
            ));
        }
        problems
    }

    fn turn_away(&mut self, id: String, name: String, now: Instant) {
        self.turned_away.retain(|(known, _, _)| *known != id);
        let name: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(NAME_MAX)
            .collect();
        self.turned_away.push_back((id, name, now));
        while self.turned_away.len() > TURNED_AWAY_SHOWN {
            self.turned_away.pop_front();
        }
    }

    fn forget(&mut self, choices: &Choices, older: Duration, now: Instant) {
        self.turned_away.retain(|(id, _, at)| {
            !choices.listed(id) && now.saturating_duration_since(*at) < older
        });
    }
}

#[derive(Clone)]
struct Work {
    bot: Arc<Bot>,
    shared: Arc<Shared>,
    events: EventSender,
    forget: Duration,
}

impl Work {
    async fn run(self, check: Duration) {
        let Some(me) = self.me().await else {
            return;
        };
        let _ = self.bot.me.set(me);
        let mut tasks = JoinSet::new();
        let (out, mut signals) = mpsc::channel(64);
        tasks.spawn(poll::run(self.bot.api.clone(), out));
        let (found, mut finds) = mpsc::unbounded_channel();
        let mut status = Status::new(self.events.clone());
        // Telegram answered; a read that is held open says nothing until something comes.
        status.connected = Some(true);
        let mut live = Live::default();
        let mut menus: Option<Choices> = None;
        // A look is under way; whether what it finds is out of date already; and whether to
        // report it even when nothing changed.
        let (mut looking, mut again, mut asked, mut start) = (false, false, true, true);
        let mut ticks = interval_at(Instant::now() + check, check);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if std::mem::take(&mut start) {
                if looking {
                    again = true;
                } else {
                    looking = true;
                    let (work, found, menus) = (self.clone(), found.clone(), menus.clone());
                    tasks.spawn(async move {
                        let _ = found.send(work.look(menus).await);
                    });
                }
            }
            let mut said = false;
            tokio::select! {
                signal = signals.recv() => match signal {
                    Some(Signal::Ready) => {
                        live.conflict = false;
                        status.connected = Some(true);
                    }
                    Some(Signal::Lost) => status.connected = Some(false),
                    // Messages still go out.
                    Some(Signal::Conflict) => {
                        live.conflict = true;
                        status.connected = Some(true);
                    }
                    Some(Signal::Refused(text)) => {
                        self.events.status(ConnectionState::Refused, Some(text.into()));
                        return;
                    }
                    Some(Signal::Migrated { from, to }) => {
                        live.migrated.insert(from, to);
                    }
                    Some(Signal::Update(update)) => self.take(&update, &mut live),
                    None => return,
                },
                Some(found) = finds.recv() => {
                    looking = false;
                    menus = found.menus.clone();
                    let current = Arc::ptr_eq(&found.choices, &self.shared.choices());
                    if std::mem::take(&mut again) || !current {
                        start = true;
                    } else {
                        let moved = *lock(&self.shared.places) != found.places;
                        *lock(&self.shared.places) = found.places;
                        *lock(&self.shared.names) = found.names;
                        status.looked = Some(found.problems);
                        said = std::mem::take(&mut asked) || moved;
                    }
                }
                () = self.bot.look.notified() => (start, asked) = (true, true),
                _ = ticks.tick() => {
                    live.forget(&self.shared.choices(), self.forget, Instant::now());
                    start = !status.fine() && !looking;
                }
                // Also lets go of the ones that are done.
                Some(_) = tasks.join_next() => {}
            }
            status.say(&live.problems(&self.shared.choices()), said);
        }
    }

    /// The bot, tried until Telegram answers.
    async fn me(&self) -> Option<Me> {
        for tries in 0.. {
            match self.bot.api.me().await {
                Ok(me) => return Some(me),
                Err(failure @ Failure::Unauthorized) => {
                    self.events
                        .status(ConnectionState::Refused, Some(failure.text()));
                    return None;
                }
                Err(_) => {
                    let reason = "Telegram cannot be reached. Trying again.".to_string();
                    self.events
                        .status(ConnectionState::Reconnecting, Some(reason));
                    sleep(backoff(tries)).await;
                }
            }
        }
        None
    }

    /// An update: relayed when its sender may use it, and remembered when someone not on the
    /// list wrote privately.
    fn take(&self, update: &Value, live: &mut Live) {
        let Some(me) = self.bot.me.get() else {
            return;
        };
        let choices = self.shared.choices();
        if let Some(sender) = updates::sender(update) {
            if sender.private && !choices.listed(&sender.id) {
                live.turn_away(sender.id, sender.name, Instant::now());
                return;
            }
        }
        let Some(incoming) = updates::read(update, me, now_ms()) else {
            return;
        };
        let origin = incoming.origin;
        let place = origin.private || choices.allowed(&origin.chat);
        if !(choices.listed(&origin.user) && place) {
            return;
        }
        match incoming.asked {
            Asked::Command { name, args } => self.events.command(origin, name, args),
        }
    }

    /// Sets up the menus unless that is done, and looks at every place the owner allows.
    async fn look(&self, menus: Option<Choices>) -> Found {
        let choices = self.shared.choices();
        let api = &self.bot.api;
        let mut problems = Vec::new();
        let menus = if menus.as_ref() == Some(&*choices) {
            menus
        } else {
            match self.menus(&choices, menus.as_ref()).await {
                Ok(()) => Some((*choices).clone()),
                Err(_) => {
                    problems.push(MENUS_FAILED.to_string());
                    menus
                }
            }
        };
        let mut places = Vec::new();
        let mut names = BTreeMap::new();
        for user in &choices.users {
            let name = match api.chat(user).await {
                Ok(chat) => {
                    names.insert(user.clone(), chat.name.clone());
                    chat.name
                }
                Err(Failure::Refused { .. }) => {
                    problems.push(format!(
                        "{user} has not started a chat with the bot, or blocked it."
                    ));
                    user.clone()
                }
                Err(_) => {
                    problems.push(UNREACHABLE.to_string());
                    user.clone()
                }
            };
            places.push(place(
                format!("dm:{user}"),
                &format!("{name} (private)"),
                true,
            ));
        }
        for chat in &choices.chats {
            let name = match api.chat(chat).await {
                Ok(found) if !found.private => found.name,
                Ok(_) => {
                    problems.push(format!("{chat} is a person, not a group."));
                    chat.clone()
                }
                Err(Failure::Migrated(to)) => {
                    problems.push(format!(
                        "The group {chat} has a new id: {to}. Allow it in its place."
                    ));
                    chat.clone()
                }
                Err(Failure::Refused { .. }) => {
                    problems.push(format!("The bot is not in the group {chat}."));
                    chat.clone()
                }
                Err(_) => {
                    problems.push(UNREACHABLE.to_string());
                    chat.clone()
                }
            };
            places.push(place(chat.clone(), &name, false));
        }
        problems.dedup();
        Found {
            choices,
            places,
            names,
            problems,
            menus,
        }
    }

    /// The command menus: none for everyone, all of them in a listed person's private chat and
    /// for them in an allowed group, and the open ones for everyone there.
    async fn menus(&self, choices: &Choices, before: Option<&Choices>) -> Result<(), Failure> {
        let api = &self.bot.api;
        let languages: Vec<Option<&str>> = commands::definitions()
            .into_iter()
            .map(|(language, _)| language)
            .collect();
        if before.is_none() {
            for language in &languages {
                api.delete_commands(&json!({ "type": "default" }), *language)
                    .await?;
            }
        }
        let all = commands::definitions();
        let open = commands::definitions_where(|name| commands::is_open(name, &choices.open));
        let wanted = scopes(choices);
        for (scope, everything) in &wanted {
            let lists = if *everything { &all } else { &open };
            for (language, list) in lists {
                if list.as_array().is_some_and(Vec::is_empty) {
                    api.delete_commands(scope, *language).await?;
                } else {
                    api.set_commands(scope, *language, list).await?;
                }
            }
        }
        // Menus of people and groups no longer on the list go.
        for (scope, _) in before.map(scopes).unwrap_or_default() {
            if !wanted.iter().any(|(kept, _)| *kept == scope) {
                for language in &languages {
                    api.delete_commands(&scope, *language).await?;
                }
            }
        }
        Ok(())
    }
}

/// Every place with a menu, and whether it has all the commands (else the open ones).
fn scopes(choices: &Choices) -> Vec<(Value, bool)> {
    let mut scopes = Vec::new();
    for user in &choices.users {
        scopes.push((json!({ "type": "chat", "chat_id": chat_id(user) }), true));
    }
    for chat in &choices.chats {
        scopes.push((json!({ "type": "chat", "chat_id": chat_id(chat) }), false));
        for user in &choices.users {
            let Ok(user) = user.parse::<i64>() else {
                continue;
            };
            let scope = json!({ "type": "chat_member", "chat_id": chat_id(chat), "user_id": user });
            scopes.push((scope, true));
        }
    }
    scopes
}

/// Tells MochiPrep how the connection is, whenever that changes.
struct Status {
    events: EventSender,
    /// Whether reading works; `None` until it was tried.
    connected: Option<bool>,
    /// What the last look at the places found wrong; `None` until there was one.
    looked: Option<Vec<String>>,
    /// What was said last.
    said: Option<(ConnectionState, Option<String>)>,
}

impl Status {
    fn new(events: EventSender) -> Self {
        Status {
            events,
            connected: None,
            looked: None,
            said: None,
        }
    }

    fn fine(&self) -> bool {
        self.looked.as_ref().is_some_and(Vec::is_empty)
    }

    /// Says how it is, when that changed or `again`: MochiPrep asks for the places each time it
    /// hears "connected".
    fn say(&mut self, live: &[String], again: bool) {
        let now = match (self.connected, &self.looked) {
            (Some(false), _) => (ConnectionState::Reconnecting, None),
            (Some(true), Some(problems)) => {
                let all: Vec<&str> = problems.iter().chain(live).map(String::as_str).collect();
                let reason = (!all.is_empty()).then(|| all.join(" "));
                (ConnectionState::Connected, reason)
            }
            _ => return,
        };
        let connected = now.0 == ConnectionState::Connected;
        if self.said.as_ref() != Some(&now) || (again && connected) {
            self.events.status(now.0, now.1.clone());
            self.said = Some(now);
        }
    }
}

fn place(id: String, name: &str, private: bool) -> Destination {
    let shown = name.chars().filter(|c| !c.is_control());
    Destination {
        id,
        name: shown.take(NAME_MAX).collect(),
        private,
        deliveries: BTreeSet::from([CardDelivery::On, CardDelivery::Ping]),
    }
}

fn now_ms() -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
}

fn invalid(text: &str) -> IntegrationError {
    IntegrationError::Invalid { text: text.into() }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
