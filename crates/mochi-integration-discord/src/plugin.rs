//! The plugin itself: the owner's settings, the places it can post to, and what goes between
//! MochiPrep and Discord.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mochi_plugin_protocol::integration::{
    choices_fit, Answer, Card, CardDelivery, ConnectionState, Destination, IntegrationError,
    IntegrationManifest, Origin,
};
use mochi_plugin_sdk::feed::backoff;
use mochi_plugin_sdk::integration::{EventSender, Integration, Settings};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval_at, sleep, timeout, Instant, MissedTickBehavior};
use zeroize::Zeroizing;

use crate::commands::{self, definitions};
use crate::gateway::{self, GatewayAddress, Signal};
use crate::interactions::{self, Asked, Interaction, Open, Waiting};
use crate::message::{body, Ping};
use crate::rest::{Base, Dm, Failure, Limits, Rest};

/// View Channel, Send Messages, Embed Links and Attach Files.
const PERMISSIONS: u32 = 1024 + 2048 + 16384 + 32768;
/// Delivered without a sound.
const SILENT: u64 = 4096;
/// Characters MochiPrep accepts in a place's name.
const NAME_MAX: usize = 64;
/// Interactions handled or waiting for their answer at once. One more is not acknowledged, so
/// Discord says that it failed and it never runs.
const OPEN_MAX: usize = 1000;
const COMMANDS_FAILED: &str = "Commands could not be set up. Trying again.";
/// Said so that it is looked at again: only a look without a problem is the last.
const SERVERS_UNKNOWN: &str =
    "Discord did not say whether the bot is in a server. Trying again soon.";

/// Where Discord is, and how long things take. Only tests change any of it.
#[derive(Clone)]
pub struct Options {
    pub base: Base,
    pub gateway: GatewayAddress,
    pub limits: Limits,
    /// How often to look again while something is not right.
    pub check: Duration,
    /// How long to wait for MochiPrep's answer: Discord takes one for 15 minutes.
    pub keep: Duration,
    /// How long to wait for suggestions: Discord takes them for 3 seconds.
    pub suggest_wait: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            base: Base::discord(),
            gateway: GatewayAddress::discord(),
            limits: Limits::default(),
            check: Duration::from_secs(60),
            keep: Duration::from_secs(14 * 60),
            suggest_wait: Duration::from_millis(2500),
        }
    }
}

#[cfg(feature = "fake")]
impl Options {
    /// A fake Discord at `address`, a port of this computer.
    pub fn fake(address: &str) -> Option<Self> {
        Some(Options {
            base: Base::fake(&format!("http://{address}/api/v10"))?,
            gateway: GatewayAddress::fake(&format!("ws://{address}/gateway"))?,
            ..Options::default()
        })
    }
}

/// The owner's settings, but for the token.
#[derive(Default)]
struct Choices {
    users: Vec<String>,
    chats: Vec<String>,
    /// What anyone in `chats` may use.
    open: Vec<String>,
    /// Whether MochiPrep can suggest what an option may be.
    suggest: bool,
    private_answers: bool,
    timeframe: String,
}

/// What belongs to one bot token.
struct Bot {
    token: Zeroizing<String>,
    rest: Rest,
    /// Its application, once Discord accepted the token.
    app: OnceLock<String>,
    /// The private chats found so far, by the person's id.
    dms: Mutex<BTreeMap<String, Arc<Dm>>>,
    open: Mutex<Open>,
    /// Asks to look at the places again, and to report when that is done.
    look: Notify,
}

/// A bot and the task that keeps it connected, which ends when this is dropped.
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
}

impl Shared {
    fn choices(&self) -> Arc<Choices> {
        lock(&self.choices).clone()
    }
}

pub struct Discord {
    options: Options,
    shared: Arc<Shared>,
    running: Mutex<Option<Running>>,
}

impl Discord {
    pub fn new(options: Options) -> Self {
        Discord {
            options,
            shared: Arc::default(),
            running: Mutex::default(),
        }
    }

    fn bot(&self) -> Result<Arc<Bot>, IntegrationError> {
        let running = lock(&self.running);
        let bot = running.as_ref().map(|running| running.bot.clone());
        bot.ok_or_else(|| invalid("The bot is not set up"))
    }
}

impl Integration for Discord {
    const PROGRAM: &str = "mochi-integration-discord";

    fn manifest() -> IntegrationManifest {
        crate::manifest()
    }

    async fn configure(
        &self,
        settings: Settings,
        events: EventSender,
    ) -> Result<(), IntegrationError> {
        let text = |name: &str| settings.config.get(name).map(|value| value.as_str());
        *lock(&self.shared.choices) = Arc::new(Choices {
            users: settings.users,
            chats: settings.chats,
            open: settings.open,
            suggest: settings.features.iter().any(|feature| feature == "suggest"),
            private_answers: text("private_answers") == Some("true"),
            timeframe: text("timeframe").unwrap_or("1h").to_string(),
        });
        let token = settings.config.get("token").cloned().unwrap_or_default();
        let mut running = lock(&self.running);
        if let Some(running) = running.as_ref() {
            if running.bot.token == token && !running.task.is_finished() {
                running.bot.look.notify_one();
                return Ok(());
            }
        }
        // The connection with the old token ends before one with the new token begins.
        *running = None;
        lock(&self.shared.places).clear();
        let rest = match Rest::new(self.options.base.clone(), &token, self.options.limits) {
            Ok(rest) => rest,
            Err(failure) => {
                events.status(ConnectionState::Refused, Some(failure.text()));
                return Ok(());
            }
        };
        let bot = Arc::new(Bot {
            token,
            rest,
            app: OnceLock::new(),
            dms: Mutex::default(),
            open: Mutex::default(),
            look: Notify::new(),
        });
        let work = Work {
            bot: bot.clone(),
            shared: self.shared.clone(),
            events,
            keep: self.options.keep,
            suggest_wait: self.options.suggest_wait,
        };
        let task = tokio::spawn(work.run(self.options.gateway.clone(), self.options.check));
        *running = Some(Running { bot, task });
        Ok(())
    }

    async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
        // Discord may not have been looked at since the owner took one off the list.
        let choices = self.shared.choices();
        let mut places = lock(&self.shared.places).clone();
        places.retain(|place| match place.id.strip_prefix("dm:") {
            Some(user) => choices.users.iter().any(|allowed| allowed == user),
            None => choices.chats.contains(&place.id),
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
        let bot = self.bot()?;
        if let Some(user) = destination.strip_prefix("dm:") {
            if !choices.users.iter().any(|allowed| allowed == user) {
                return Err(invalid("This person is not on the list"));
            }
            let dm = bot.dm(user).await?;
            let mut message = body(&card, Ping::None, false);
            if delivery == CardDelivery::On {
                message["flags"] = SILENT.into();
            }
            return Ok(bot.rest.send(&dm.channel, &message).await?);
        }
        if !choices.chats.contains(&destination) {
            return Err(invalid("This channel is not on the list"));
        }
        let ping = match delivery {
            CardDelivery::Ping if !users.is_empty() => Ping::Users(&users),
            _ => Ping::None,
        };
        let message = body(&card, ping, false);
        Ok(bot.rest.send(&destination, &message).await?)
    }

    async fn respond(&self, interaction: String, answer: Answer) -> Result<(), IntegrationError> {
        let bot = self.bot()?;
        let (waiting, app) = lock(&bot.open)
            .take(&interaction)
            .zip(bot.app.get())
            .ok_or_else(|| invalid("Nobody waits for this answer"))?;
        if let Some(id) = &waiting.suggest {
            let given = match &answer {
                Answer::Choices { choices } if choices_fit(choices) => choices.as_slice(),
                _ => &[],
            };
            let body = interactions::choices(given);
            return Ok(bot.rest.acknowledge(id, &waiting.token, &body).await?);
        }
        let result = bot.say(app, &waiting, answer).await;
        // "Thinking…" is still there, so it is cleaned up when the time is over. Not after an
        // unknown outcome, when that might remove the answer.
        if !matches!(result, Ok(()) | Err(IntegrationError::Unknown { .. })) {
            let late = lock(&bot.open).put_back(interaction, waiting);
            if let Some(waiting) = late {
                let _ = bot.rest.delete_answer(app, &waiting.token).await;
            }
        }
        result
    }

    async fn shutdown(&self) {
        *lock(&self.running) = None;
    }
}

impl Bot {
    async fn say(
        &self,
        app: &str,
        waiting: &Waiting,
        answer: Answer,
    ) -> Result<(), IntegrationError> {
        match answer {
            Answer::Card { card, image } => {
                let png = image
                    .map(|image| STANDARD.decode(image))
                    .transpose()
                    .map_err(|_| invalid("The image cannot be read"))?;
                let message = body(&card, Ping::None, png.is_some());
                let edit = self.rest.edit_answer(app, &waiting.token, &message, png);
                edit.await?;
            }
            Answer::Choices { .. } => return Err(invalid("Choices answer only a suggestion")),
            Answer::Denied => {
                // Everyone can see "thinking…", and no one but them may see this.
                self.rest.delete_answer(app, &waiting.token).await?;
                let text = interactions::not_available(&waiting.locale);
                let text = interactions::private_text(text);
                self.rest.follow_up(app, &waiting.token, &text).await?;
            }
        }
        Ok(())
    }

    async fn dm(&self, user: &str) -> Result<Arc<Dm>, Failure> {
        if let Some(dm) = lock(&self.dms).get(user) {
            return Ok(dm.clone());
        }
        let dm = Arc::new(self.rest.open_dm(user).await?);
        lock(&self.dms).insert(user.to_string(), dm.clone());
        Ok(dm)
    }
}

/// What a look at Discord found.
struct Found {
    places: Vec<Destination>,
    /// What the owner has to put right.
    problems: Vec<String>,
    /// What was opened, and whether options were suggested, when the commands were set up last;
    /// `None` until they were.
    commands_set: Option<(Vec<String>, bool)>,
    /// The settings it was for.
    choices: Arc<Choices>,
}

/// Keeps one bot connected.
#[derive(Clone)]
struct Work {
    bot: Arc<Bot>,
    shared: Arc<Shared>,
    events: EventSender,
    keep: Duration,
    suggest_wait: Duration,
}

impl Work {
    async fn run(self, address: GatewayAddress, check: Duration) {
        let Some(app) = self.application().await else {
            return;
        };
        let app = self.bot.app.get_or_init(|| app);

        let mut tasks = JoinSet::new();
        let (out, mut signals) = mpsc::channel(64);
        tasks.spawn(gateway::run(address, self.bot.token.clone(), out));
        let (found, mut finds) = mpsc::unbounded_channel();

        let mut status = Status::new(self.events.clone());
        let mut commands_set: Option<(Vec<String>, bool)> = None;
        // A look is under way; whether what it finds is out of date already; and whether to
        // report it even when nothing changed.
        let (mut looking, mut again, mut asked) = (false, false, true);
        let mut start = true;
        let mut ticks = interval_at(Instant::now() + check, check);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if std::mem::take(&mut start) {
                if looking {
                    again = true;
                } else {
                    looking = true;
                    let (work, app, found) = (self.clone(), app.clone(), found.clone());
                    let set = commands_set.clone();
                    tasks.spawn(async move {
                        let _ = found.send(work.look(&app, set).await);
                    });
                }
            }
            tokio::select! {
                signal = signals.recv() => match signal {
                    Some(Signal::Ready) => status.connection(true),
                    Some(Signal::Lost) => status.connection(false),
                    Some(Signal::Interaction(raw)) => {
                        let timeframe = self.shared.choices().timeframe.clone();
                        let read = interactions::read(&raw, &timeframe);
                        if let Some(interaction) = read.filter(|_| tasks.len() < OPEN_MAX) {
                            tasks.spawn(self.clone().handle(app.clone(), interaction));
                        }
                    }
                    Some(Signal::Refused(text)) => {
                        self.events.status(ConnectionState::Refused, Some(text.into()));
                        return;
                    }
                    None => return,
                },
                Some(found) = finds.recv() => {
                    looking = false;
                    // After a failure nobody knows which ones Discord has.
                    commands_set = found.commands_set.clone();
                    let current = Arc::ptr_eq(&found.choices, &self.shared.choices());
                    if std::mem::take(&mut again) || !current {
                        start = true;
                    } else {
                        self.apply(found, &mut status, std::mem::take(&mut asked));
                    }
                }
                () = self.bot.look.notified() => (start, asked) = (true, true),
                _ = ticks.tick() => start = !status.fine() && !looking,
                // Also lets go of the ones that are done.
                Some(_) = tasks.join_next() => {}
            }
        }
    }

    /// The bot's application, tried until Discord answers.
    async fn application(&self) -> Option<String> {
        for tries in 0.. {
            match self.bot.rest.application_id().await {
                Ok(app) => return Some(app),
                Err(failure @ Failure::Unauthorized) => {
                    self.events
                        .status(ConnectionState::Refused, Some(failure.text()));
                    return None;
                }
                Err(_) => {
                    let reason = "Discord cannot be reached. Trying again.".to_string();
                    self.events
                        .status(ConnectionState::Reconnecting, Some(reason));
                    sleep(backoff(tries)).await;
                }
            }
        }
        None
    }

    fn apply(&self, found: Found, status: &mut Status, asked: bool) {
        let mut places = lock(&self.shared.places);
        let moved = *places != found.places;
        *places = found.places;
        drop(places);
        let problems = found.problems.join(" ");
        status.looked((!problems.is_empty()).then_some(problems), asked || moved);
    }

    /// Sets up the commands unless that is done, and looks at every place the owner allows.
    async fn look(&self, app: &str, commands_set: Option<(Vec<String>, bool)>) -> Found {
        let choices = self.shared.choices();
        let rest = &self.bot.rest;
        let mut problems = Vec::new();
        let wanted = (choices.open.clone(), choices.suggest);
        let commands_set = match commands_set {
            Some(set) if set == wanted => Some(set),
            _ => {
                let all = definitions(&choices.open, choices.suggest);
                let set = rest.set_commands(app, &all).await;
                set.ok().map(|()| wanted)
            }
        };
        if commands_set.is_none() {
            problems.push(COMMANDS_FAILED.to_string());
        }
        let in_a_server = rest.in_a_server().await;
        if in_a_server.is_err() {
            problems.push(SERVERS_UNKNOWN.to_string());
        }
        let alone = in_a_server == Ok(false);
        if alone {
            problems.push(format!(
                "The bot is in no server yet. Add it with this link: \
                 https://discord.com/oauth2/authorize?client_id={app}\
                 &scope=bot+applications.commands&permissions={PERMISSIONS}"
            ));
        }
        let mut places = Vec::new();
        for user in &choices.users {
            // One that cannot be opened now is tried again when there is something to send.
            let name = match self.bot.dm(user).await {
                Ok(dm) => dm.name.clone(),
                Err(_) => user.clone(),
            };
            places.push(place(format!("dm:{user}"), &format!("@{name}"), true));
        }
        for chat in &choices.chats {
            let name = match rest.channel(chat).await {
                Ok(channel) if channel.guild.is_some() => channel.name,
                Ok(_)
                | Err(Failure::Refused {
                    status: 403 | 404, ..
                }) => {
                    if !alone {
                        problems.push(format!("The bot cannot see the channel {chat}."));
                    }
                    continue;
                }
                Err(_) => chat.clone(),
            };
            places.push(place(chat.clone(), &format!("#{name}"), false));
        }
        Found {
            places,
            problems,
            commands_set,
            choices,
        }
    }

    /// Acknowledges one command or press, and relays it once Discord took that: a person who was
    /// told that it failed can safely try again.
    /// Relays someone typing in an option, and gives Discord MochiPrep's choices, or none when
    /// they are not `allowed` to be offered any or MochiPrep is slow.
    async fn suggest(
        self,
        id: String,
        token: Zeroizing<String>,
        origin: Origin,
        (name, option, typed): (String, String, String),
        allowed: bool,
    ) {
        let rest = &self.bot.rest;
        let none = interactions::choices(&[]);
        if !allowed {
            let _ = rest.acknowledge(&id, &token, &none).await;
            return;
        }
        let (answered, wait) = oneshot::channel();
        let waiting = Waiting {
            token,
            locale: String::new(),
            suggest: Some(id.clone()),
            answered,
        };
        lock(&self.bot.open).add(id.clone(), waiting);
        self.events.suggest(origin, name, option, typed);
        if timeout(self.suggest_wait, wait).await.is_err() {
            let given_up = lock(&self.bot.open).take(&id);
            if let Some(waiting) = given_up {
                let _ = rest.acknowledge(&id, &waiting.token, &none).await;
            }
        }
    }

    async fn handle(self, app: String, interaction: Interaction) {
        let Interaction {
            token,
            origin,
            asked,
            locale,
        } = interaction;
        let choices = self.shared.choices();
        let rest = &self.bot.rest;
        let id = origin.interaction.clone();
        let listed = choices.users.contains(&origin.user);
        let in_listed_chat = !origin.private && choices.chats.contains(&origin.chat);
        // Someone not on the list, in a listed channel, may use what the owner opened.
        let opened = match &asked {
            Asked::Command { name, args } => {
                in_listed_chat && commands::may_anyone_use(name, args, &choices.open)
            }
            Asked::Press { value } => {
                in_listed_chat && commands::may_anyone_press(value, &choices.open)
            }
            Asked::Suggest { name, option, .. } => {
                // An account's chart needs its own opening, as typing one would. A symbol is
                // part of either chart.
                let may = |args| commands::may_anyone_use(name, args, &choices.open);
                in_listed_chat && (may("_ _ _") || option != "account" && may(""))
            }
        };
        if let Asked::Suggest {
            name,
            option,
            typed,
        } = asked
        {
            let allowed =
                choices.suggest && (listed && (origin.private || in_listed_chat) || opened);
            self.suggest(id, token, origin, (name, option, typed), allowed)
                .await;
            return;
        }
        let refusal = if !listed && !opened {
            Some(interactions::not_available(&locale).to_string())
        } else if listed && !origin.private && !choices.chats.contains(&origin.chat) {
            Some(interactions::channel_not_listed(&locale, &origin.chat))
        } else {
            None
        };
        if let Some(text) = refusal {
            let text = interactions::only_you(&text);
            let _ = rest.acknowledge(&id, &token, &text).await;
            return;
        }
        let thinking = interactions::thinking(choices.private_answers && !origin.private);
        if rest.acknowledge(&id, &token, &thinking).await.is_err() {
            return;
        }
        let (answered, wait) = oneshot::channel();
        let waiting = Waiting {
            token,
            locale,
            suggest: None,
            answered,
        };
        lock(&self.bot.open).add(id.clone(), waiting);
        match asked {
            Asked::Command { name, args } => self.events.command(origin, name, args),
            Asked::Press { value } => self.events.press(origin, value),
            Asked::Suggest { .. } => unreachable!("handled above"),
        }
        if timeout(self.keep, wait).await.is_err() {
            let given_up = lock(&self.bot.open).take(&id);
            if let Some(waiting) = given_up {
                let _ = rest.delete_answer(&app, &waiting.token).await;
            }
        }
    }
}

/// Tells MochiPrep how the connection is, whenever that changes.
struct Status {
    events: EventSender,
    connected: bool,
    looked: bool,
    problem: Option<String>,
}

impl Status {
    fn new(events: EventSender) -> Self {
        Status {
            events,
            connected: false,
            looked: false,
            problem: None,
        }
    }

    fn fine(&self) -> bool {
        self.looked && self.problem.is_none()
    }

    fn connection(&mut self, connected: bool) {
        self.connected = connected;
        if connected {
            self.say_connected();
        } else {
            self.events.status(ConnectionState::Reconnecting, None);
        }
    }

    /// A look is done. MochiPrep asks for the places each time it hears "connected", so that is
    /// said again when they are `new`.
    fn looked(&mut self, problem: Option<String>, new: bool) {
        let changed = !self.looked || problem != self.problem;
        self.looked = true;
        self.problem = problem;
        if changed || new {
            self.say_connected();
        }
    }

    /// Once it is, and the places are known.
    fn say_connected(&self) {
        if self.connected && self.looked {
            self.events
                .status(ConnectionState::Connected, self.problem.clone());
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

fn invalid(text: &str) -> IntegrationError {
    IntegrationError::Invalid { text: text.into() }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
