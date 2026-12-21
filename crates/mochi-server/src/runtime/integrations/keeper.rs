//! Keeps one enabled integration running. Its task is the only one that talks to the plugin: it
//! starts it, hands it the owner's settings before anything else, asks where it can post,
//! listens for its status, passes notifications on one at a time, and answers what people ask
//! through it. After a crash it does all of that again, until the supervisor gives the plugin up.
//! A plugin that stopped answering is stopped, which counts as a crash.

use std::collections::{BTreeSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{BoxFuture, OptionFuture};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use mochi_plugin_host::{IntegrationCallError, IntegrationLink, IntegrationSupervisor};
use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, ConnectionState, Destination, IntegrationEvent, IntegrationRequest,
    Origin,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch, Mutex, Semaphore};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use super::commands::{self, Ask, Caller, Prompts};
use super::config::IntegrationConfig;
use super::manage::{is_place_id, LABEL_MAX};
use crate::runtime::execution::WeakRuntimeHandle;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a plugin gets to end by itself before it is killed.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Notifications waiting for one plugin. Past this its new ones are dropped, as a channel's are.
const QUEUE: usize = 64;
const DESTINATIONS_MAX: usize = 50;
/// Commands being answered at once. Most are refused in no time; past this, the others wait,
/// except those that only lower risk.
const ANSWERING_MAX: usize = 64;
/// Past this those wait too, though never for the plugin: strangers get no answer by then.
const STOPPING_MAX: usize = 512;
/// How many may wait. Past this they are dropped; those that only lower risk are not, the
/// plugin's events wait then.
const WAITING_MAX: usize = 256;
/// Suggestions answered at once, and waiting. Asked for on every key, so past these they are
/// dropped: the platform shows nothing, as when the answer comes late.
const SUGGESTING_MAX: usize = 8;
const SUGGESTIONS_WAITING_MAX: usize = 32;
/// Cards and answers in a row a plugin may leave unanswered before it is restarted.
const SILENCE_MAX: usize = 3;
/// A plugin's own text, as shown to the owner.
const TEXT_MAX: usize = 300;

/// What a plugin is told with `configure`.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) config: IntegrationConfig,
    /// The config values to mask in everything the plugin says.
    pub(super) secrets: Vec<Zeroizing<String>>,
    pub(super) users: Vec<String>,
    pub(super) chats: Vec<String>,
    pub(super) open: Vec<String>,
}

/// One notification for one of the plugin's destinations.
pub(in crate::runtime) struct Job {
    pub(in crate::runtime) destination: String,
    pub(in crate::runtime) delivery: CardDelivery,
    pub(in crate::runtime) card: Card,
    /// Told how it went, for a test notification.
    pub(in crate::runtime) done: Option<oneshot::Sender<Result<(), String>>>,
}

/// The plugin's connection to its platform, as it last reported it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectionView {
    pub state: ConnectionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What a keeper tells the runtime about its plugin.
pub(super) enum Report {
    /// Its state changed; the supervisor knows which it is now.
    State,
    Connection(Option<ConnectionView>),
    Destinations(Vec<Destination>),
}

/// A keeper's end of the runtime. Dropping it stops the plugin.
pub(super) struct Keeper {
    pub(super) supervisor: Arc<IntegrationSupervisor>,
    pub(super) connection: Option<ConnectionView>,
    /// The questions people were asked through it, gone with it.
    pub(super) prompts: Prompts,
    settings: watch::Sender<Settings>,
    /// Whom a ping mentions. Not in [`Settings`]: the plugin is only told with each card.
    pings: watch::Sender<Vec<String>>,
    jobs: mpsc::Sender<Job>,
    /// Never sent on: the task stops once it is dropped.
    _running: oneshot::Sender<()>,
}

/// Held by a keeper's task until its plugin's process has ended, so the next one for the same
/// plugin, and a change to its files, wait for that.
pub(super) type Turn = Arc<Mutex<()>>;

impl Keeper {
    pub(super) fn start(
        id: String,
        supervisor: Arc<IntegrationSupervisor>,
        settings: Settings,
        pings: Vec<String>,
        turn: Turn,
        runtime: WeakRuntimeHandle,
        timeout: Option<Duration>,
    ) -> Keeper {
        let (settings, settings_rx) = watch::channel(settings);
        let (pings, pings_rx) = watch::channel(pings);
        let (jobs, jobs_rx) = mpsc::channel(QUEUE);
        let (running, stop) = oneshot::channel();
        let task = Task {
            id,
            supervisor: supervisor.clone(),
            settings: settings_rx,
            pings: pings_rx,
            jobs: jobs_rx,
            unsent: None,
            places: None,
            runtime,
            timeout: timeout.unwrap_or(CALL_TIMEOUT),
            slots: Arc::new(Semaphore::new(commands::AT_ONCE)),
            sent: Arc::default(),
        };
        tokio::spawn(task.run(turn, stop));
        Keeper {
            supervisor,
            connection: None,
            prompts: Prompts::default(),
            settings,
            pings,
            jobs,
            _running: running,
        }
    }

    /// Hands the plugin new settings, if they are new.
    pub(super) fn configure(&self, settings: Settings, pings: Vec<String>) {
        self.pings.send_replace(pings);
        self.settings.send_if_modified(|current| {
            let changed = *current != settings;
            if changed {
                *current = settings;
            }
            changed
        });
    }

    /// Queues `job`; `false` when the queue is full or the plugin was given up.
    pub(super) fn deliver(&self, job: Job) -> bool {
        let Err(error) = self.jobs.try_send(job) else {
            return true;
        };
        if let TrySendError::Full(Job {
            done: Some(done), ..
        }) = error
        {
            let _ = done.send(Err("too many notifications are waiting".into()));
        }
        false
    }
}

struct Task {
    id: String,
    supervisor: Arc<IntegrationSupervisor>,
    settings: watch::Receiver<Settings>,
    pings: watch::Receiver<Vec<String>>,
    jobs: mpsc::Receiver<Job>,
    /// Taken from `jobs`, but the plugin stopped before it was sent: the next one gets it first.
    unsent: Option<Job>,
    /// Where the plugin last said it can post, once it did.
    places: Option<Vec<Destination>>,
    runtime: WeakRuntimeHandle,
    /// How long the plugin may take to answer.
    timeout: Duration,
    /// For the commands that may take a while.
    slots: Arc<Semaphore>,
    /// How many cards and answers it was sent: each gets the number before it.
    sent: Arc<AtomicU64>,
}

/// What one delivery came to, with the job's `done`; the job itself when it was never sent.
type Delivered = Result<
    (
        Option<oneshot::Sender<Result<(), String>>>,
        Result<Value, IntegrationCallError>,
    ),
    Box<Job>,
>;
type Asked = Result<Value, IntegrationCallError>;
/// An answer being worked out and given, then its number and what came of it. `None`: none was
/// given.
type Answering = JoinHandle<Option<(u64, Asked)>>;

impl Task {
    async fn run(mut self, turn: Turn, mut stop: oneshot::Receiver<()>) {
        let _turn = tokio::select! {
            biased;
            _ = &mut stop => return,
            turn = turn.lock_owned() => turn,
        };
        tokio::select! {
            biased;
            _ = &mut stop => {}
            () = self.keep() => {
                // Crashed or invalid: left as it is until the owner retries.
                self.report(Report::State).await;
                self.jobs.close();
                let mut dropped = usize::from(self.unsent.take().is_some());
                while self.jobs.try_recv().is_ok() {
                    dropped += 1;
                }
                if dropped > 0 {
                    tracing::warn!(plugin = %self.id, dropped, "notifications dropped: the plugin is not running");
                }
                return;
            }
        }
        if let Some(link) = self.supervisor.running_link() {
            let _ = link
                .call(IntegrationRequest::Shutdown, SHUTDOWN_TIMEOUT)
                .await;
        }
        self.supervisor.shut_down().await;
    }

    /// Runs the plugin until the supervisor gives it up.
    async fn keep(&mut self) {
        loop {
            self.report(Report::State).await;
            let Ok(link) = self.supervisor.link().await else {
                return;
            };
            self.report(Report::State).await;
            self.serve(&link).await;
            self.report(Report::Connection(None)).await;
        }
    }

    /// Everything said over one link, until the plugin stops.
    async fn serve(&mut self, link: &Arc<IntegrationLink>) {
        // Before `configure`, so no status it leads to is missed.
        let mut events = link.events();
        let mut refusal = self.configure(link).await;
        let mut asked: OptionFuture<BoxFuture<'static, Asked>> = None.into();
        let mut ask_again = refusal.is_none();
        let mut delivering: OptionFuture<BoxFuture<'static, (u64, Delivered)>> = None.into();
        let mut asking = false;
        // Whether the settings changed since it was asked: its answer is about the earlier ones.
        let mut outdated = false;
        let mut busy = false;
        let mut answering: FuturesUnordered<Answering> = FuturesUnordered::new();
        let mut waiting: VecDeque<(Origin, Ask)> = VecDeque::new();
        let mut stopping: VecDeque<(Origin, Ask)> = VecDeque::new();
        // Apart from both: suggestions never take the room of a command or a stop.
        let mut suggesting: FuturesUnordered<Answering> = FuturesUnordered::new();
        let mut suggestions: VecDeque<(Origin, Ask)> = VecDeque::new();
        let mut unanswered = Unanswered::default();
        loop {
            if unanswered.in_a_row >= SILENCE_MAX && !link.is_stopped() {
                tracing::warn!(plugin = %self.id, "the plugin stopped answering");
                link.stop().await;
            }
            if ask_again && !asking && !link.is_stopped() {
                ask_again = false;
                asking = true;
                asked = Some(apart(ask(link.clone(), self.timeout))).into();
            }
            while answering.len() < STOPPING_MAX {
                let Some((origin, what)) = stopping.pop_front() else {
                    break;
                };
                let room = answering.len() < ANSWERING_MAX;
                answering.extend(self.answer(link, origin, what, room));
            }
            while answering.len() < ANSWERING_MAX {
                let Some((origin, what)) = waiting.pop_front() else {
                    break;
                };
                answering.extend(self.answer(link, origin, what, true));
            }
            while suggesting.len() < SUGGESTING_MAX {
                let Some((origin, what)) = suggestions.pop_front() else {
                    break;
                };
                suggesting.extend(self.answer(link, origin, what, true));
            }
            tokio::select! {
                // In this order, so a stopped plugin is never given another card: those waiting
                // are for the next start. Events come last, as a plugin may send any number.
                biased;
                () = link.stopped() => {
                    // Only one under way: a finished one must not be polled again.
                    if busy {
                        if let Some((_, delivered)) = (&mut delivering).await {
                            self.delivered(link, delivered);
                        }
                    }
                    return;
                }
                changed = self.settings.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    outdated |= asking;
                    refusal = self.configure(link).await;
                    ask_again = refusal.is_none();
                }
                Some(answer) = &mut asked, if asking => {
                    asking = false;
                    if !std::mem::take(&mut outdated) {
                        self.destinations(link, answer).await;
                    }
                }
                Some((number, delivered)) = &mut delivering, if busy => {
                    busy = false;
                    if let Ok((_, Err(IntegrationCallError::TimedOut))) = &delivered {
                        unanswered.add(number);
                    }
                    self.delivered(link, delivered);
                }
                Some(job) = next_job(&mut self.unsent, &mut self.jobs), if !busy => match &refusal {
                    Some(text) => self.tell(job.done, Err(text.clone())),
                    None => {
                        if let Some((job, users)) = self.as_wanted_now(job) {
                            busy = true;
                            let sent = self.sent.clone();
                            let call = deliver(link.clone(), job, users, self.timeout);
                            let call = async move {
                                // Only now, so an answer sent meanwhile comes before it.
                                let number = sent.fetch_add(1, Ordering::Relaxed);
                                (number, call.await)
                            };
                            delivering = Some(apart(call)).into();
                        }
                    }
                },
                Some(given) = answering.next(), if !answering.is_empty() => {
                    if let Ok(Some((number, Err(error)))) = given {
                        if error == IntegrationCallError::TimedOut {
                            unanswered.add(number);
                        }
                        let reason = failure(link, &error);
                        tracing::warn!(plugin = %self.id, %reason, "could not answer a command");
                    }
                }
                Some(given) = suggesting.next(), if !suggesting.is_empty() => {
                    if let Ok(Some((number, Err(IntegrationCallError::TimedOut)))) = given {
                        unanswered.add(number);
                    }
                }
                event = events.recv(), if stopping.len() < WAITING_MAX => match event {
                    // From a connection the earlier settings made: these were refused.
                    Ok(IntegrationEvent::Status { state, .. })
                        if refusal.is_some() && state != ConnectionState::Refused => {}
                    Ok(IntegrationEvent::Status { state, reason }) => {
                        // A new connection may reach other places.
                        ask_again |= state == ConnectionState::Connected;
                        self.connection(link, state, reason).await;
                    }
                    // From a connection the earlier settings made, as above.
                    Ok(
                        IntegrationEvent::Command { .. }
                        | IntegrationEvent::Press { .. }
                        | IntegrationEvent::Suggest { .. },
                    ) if refusal.is_some() => {}
                    // Stopping never waits for answers the plugin is slow to take.
                    Ok(IntegrationEvent::Command { origin, name, args })
                        if commands::only_lowers_risk(&name, &args) =>
                    {
                        stopping.push_back((origin, Ask::Command { name, args }));
                    }
                    Ok(IntegrationEvent::Command { origin, name, args }) => {
                        self.wait(&mut waiting, origin, Ask::Command { name, args });
                    }
                    Ok(IntegrationEvent::Press { origin, value }) => {
                        self.wait(&mut waiting, origin, Ask::Press { value });
                    }
                    // Asked for on every key: in a lane of their own, never behind commands that
                    // take a while, and never in front of one.
                    Ok(IntegrationEvent::Suggest { origin, name, option, typed }) => {
                        if suggestions.len() < SUGGESTIONS_WAITING_MAX {
                            suggestions.push_back((origin, Ask::Suggest { name, option, typed }));
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
            }
        }
    }

    fn wait(&self, waiting: &mut VecDeque<(Origin, Ask)>, origin: Origin, ask: Ask) {
        if waiting.len() < WAITING_MAX {
            waiting.push_back((origin, ask));
        } else {
            tracing::warn!(plugin = %self.id, "skipped a command: too many are waiting");
        }
    }

    /// Works out the answer to one thing asked, and gives it. Without `room` a stranger gets none,
    /// so only people on the list, who may ask so much a minute, can have more under way. `None`:
    /// what was sent is not usable.
    fn answer(
        &self,
        link: &Arc<IntegrationLink>,
        origin: Origin,
        ask: Ask,
        room: bool,
    ) -> Option<Answering> {
        if !commands::is_well_formed(&origin, &ask) {
            tracing::warn!(plugin = %self.id, "skipped a command over a limit");
            return None;
        }
        let interaction = origin.interaction.clone();
        let caller = Caller {
            id: self.id.clone(),
            supervisor: self.supervisor.clone(),
            origin,
        };
        let (link, timeout, sent) = (link.clone(), self.timeout, self.sent.clone());
        let worked_out = commands::answer(self.runtime.clone(), caller, ask, self.slots.clone());
        // In a task of its own: what was begun ends, and is logged, even when the plugin stops.
        // Its answer is then lost, never given to the next start.
        Some(tokio::spawn(async move {
            let (answer, _slot) = worked_out.await?;
            if !room && answer == Answer::Denied {
                return None;
            }
            let request = IntegrationRequest::Respond {
                interaction,
                answer,
            };
            let number = sent.fetch_add(1, Ordering::Relaxed);
            let outcome = link.call_unless_stopped(request, timeout).await?;
            Some((number, outcome))
        }))
    }

    /// Sends the current settings. `Some` is why the plugin refused them: it keeps running, and
    /// waits for others. One that does not answer is stopped, so the supervisor starts it again.
    async fn configure(&mut self, link: &Arc<IntegrationLink>) -> Option<String> {
        let settings = self.settings.borrow_and_update().clone();
        for secret in settings.secrets {
            link.add_secret(secret);
        }
        let request = IntegrationRequest::Configure {
            config: settings.config.plain(),
            users: settings.users,
            chats: settings.chats,
            open: settings.open,
        };
        match link.call(request, self.timeout).await {
            Ok(_) => None,
            Err(IntegrationCallError::Wire(error)) => {
                let reason = shown(link, error.text());
                self.connection(link, ConnectionState::Refused, Some(reason.clone()))
                    .await;
                Some(reason)
            }
            Err(IntegrationCallError::TimedOut) => {
                tracing::warn!(plugin = %self.id, "the plugin did not take its settings in time");
                link.stop().await;
                Some("The plugin did not answer".into())
            }
            Err(IntegrationCallError::Stopped) => Some("The plugin stopped".into()),
        }
    }

    async fn connection(
        &self,
        link: &IntegrationLink,
        state: ConnectionState,
        reason: Option<String>,
    ) {
        let reason = reason
            .map(|reason| shown(link, &reason))
            .filter(|reason| !reason.is_empty());
        self.report(Report::Connection(Some(ConnectionView { state, reason })))
            .await;
    }

    async fn destinations(&mut self, link: &IntegrationLink, answer: Asked) {
        let reason = match answer.map(|value| usable(link, value)) {
            Ok(Some(destinations)) => {
                self.places = Some(destinations.clone());
                self.report(Report::Destinations(destinations)).await;
                return;
            }
            Ok(None) => "its answer is not a list".into(),
            Err(error) => failure(link, &error),
        };
        // Those it named before stay: they come back with the next answer.
        tracing::warn!(plugin = %self.id, %reason, "could not ask the plugin where it can post");
    }

    /// `job` as it should go out now, with whom it pings: the owner's choices and what the place
    /// offers may have changed while it waited. `None` when it should not be sent any more.
    fn as_wanted_now(&self, mut job: Job) -> Option<(Job, Vec<String>)> {
        // Whoever asked for this test was already told it timed out.
        if job.done.as_ref().is_some_and(|done| done.is_closed()) {
            return None;
        }
        if let Some(places) = &self.places {
            let place = places.iter().find(|place| place.id == job.destination);
            let Some(delivery) = place.and_then(|place| offered(place, Some(job.delivery))) else {
                self.tell(job.done, Err("the plugin can no longer post there".into()));
                return None;
            };
            job.delivery = delivery;
        }
        let users = match job.delivery {
            CardDelivery::On => Vec::new(),
            CardDelivery::Ping => self.pings.borrow().clone(),
        };
        Some((job, users))
    }

    fn delivered(&mut self, link: &IntegrationLink, delivered: Delivered) {
        match delivered {
            // Never sent again: it may have arrived.
            Ok((done, outcome)) => {
                let outcome = outcome.map(|_| ()).map_err(|error| failure(link, &error));
                self.tell(done, outcome);
            }
            Err(job) => self.unsent = Some(*job),
        }
    }

    fn tell(&self, done: Option<oneshot::Sender<Result<(), String>>>, outcome: Result<(), String>) {
        if let Err(reason) = &outcome {
            tracing::warn!(plugin = %self.id, %reason, "could not send a notification");
        }
        if let Some(done) = done {
            let _ = done.send(outcome);
        }
    }

    async fn report(&self, report: Report) {
        let (id, supervisor) = (self.id.clone(), self.supervisor.clone());
        let _ = self
            .runtime
            .call(move |r| r.integration_reported(&id, &supervisor, report))
            .await;
    }
}

async fn ask(link: Arc<IntegrationLink>, timeout: Duration) -> Asked {
    link.call(IntegrationRequest::Destinations, timeout).await
}

/// Runs `call` in a task of its own. A plugin takes one line at a time, so one that is half
/// written must go on while the keeper does something else, or everything after it would wait.
fn apart<T: Send + 'static>(
    call: impl Future<Output = T> + Send + 'static,
) -> BoxFuture<'static, T> {
    let task = tokio::spawn(call);
    async move {
        match task.await.map_err(tokio::task::JoinError::try_into_panic) {
            Ok(outcome) => outcome,
            Err(Ok(panic)) => std::panic::resume_unwind(panic),
            // Only the end of everything cancels it.
            Err(Err(_)) => std::future::pending().await,
        }
    }
    .boxed()
}

/// The cards and answers a plugin left unanswered, by their number. They are known to be in
/// another order than they were sent in: an answer it gave at once says nothing about later ones.
#[derive(Default)]
struct Unanswered {
    numbers: BTreeSet<u64>,
    /// The most that were sent one after the other.
    in_a_row: usize,
}

impl Unanswered {
    fn add(&mut self, number: u64) {
        let known = |n: &u64| self.numbers.contains(n);
        let before = (0..number).rev().take_while(known).count();
        let after = (number + 1..).take_while(known).count();
        self.in_a_row = self.in_a_row.max(before + 1 + after);
        self.numbers.insert(number);
        // Long after the others that were under way.
        if self.numbers.len() > 2 * ANSWERING_MAX {
            self.numbers.pop_first();
        }
    }
}

/// The next card to send. Nothing is lost when this is dropped before it is done.
async fn next_job(unsent: &mut Option<Job>, jobs: &mut mpsc::Receiver<Job>) -> Option<Job> {
    match unsent.take() {
        Some(job) => Some(job),
        None => jobs.recv().await,
    }
}

/// How a card for `place` goes out: the delivery wanted, or one it has when it does not offer
/// that (any more), since an alert is never lost over how loud it is.
pub(super) fn offered(place: &Destination, wanted: Option<CardDelivery>) -> Option<CardDelivery> {
    wanted
        .filter(|delivery| place.deliveries.contains(delivery))
        .or_else(|| place.deliveries.first().copied())
}

async fn deliver(
    link: Arc<IntegrationLink>,
    job: Job,
    users: Vec<String>,
    timeout: Duration,
) -> Delivered {
    let request = IntegrationRequest::Deliver {
        destination: job.destination.clone(),
        delivery: job.delivery,
        users,
        card: job.card.clone(),
    };
    match link.call_unless_stopped(request, timeout).await {
        Some(outcome) => Ok((job.done, outcome)),
        None => Err(Box::new(job)),
    }
}

/// A plugin's text on one line, without secrets and not too long.
fn shown(link: &IntegrationLink, text: &str) -> String {
    one_line(&link.mask(text), TEXT_MAX)
}

fn one_line(text: &str, max: usize) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    text.trim().to_string()
}

fn failure(link: &IntegrationLink, error: &IntegrationCallError) -> String {
    match error {
        IntegrationCallError::Wire(error) => shown(link, error.text()),
        IntegrationCallError::TimedOut => "timed out".into(),
        IntegrationCallError::Stopped => "the plugin stopped".into(),
    }
}

/// The destinations in the plugin's answer that can be offered; a bad one is left out. `None`
/// when the answer is not a list at all, which says nothing about where it can post.
fn usable(link: &IntegrationLink, answer: Value) -> Option<Vec<Destination>> {
    let Value::Array(entries) = answer else {
        return None;
    };
    let mut destinations: Vec<Destination> = Vec::new();
    for entry in entries {
        if destinations.len() == DESTINATIONS_MAX {
            break;
        }
        let Ok(mut destination) = serde_json::from_value::<Destination>(entry) else {
            continue;
        };
        let known = destinations.iter().any(|d| d.id == destination.id);
        if known
            || !is_place_id(&destination.id)
            || destination.deliveries.is_empty()
            || link.mask(&destination.id) != destination.id
        {
            continue;
        }
        destination.name = one_line(&link.mask(&destination.name), LABEL_MAX);
        if destination.name.is_empty() {
            destination.name.clone_from(&destination.id);
        }
        destinations.push(destination);
    }
    Some(destinations)
}

#[cfg(test)]
mod tests {
    use mochi_plugin_host::IntegrationSource;
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;

    /// A plugin that answers `hello` and nothing else.
    async fn link() -> Arc<IntegrationLink> {
        let source = IntegrationSource::InProcess(Arc::new(|input, mut output| {
            Box::pin(async move {
                let mut lines = BufReader::new(input).lines();
                while let Ok(Some(_)) = lines.next_line().await {
                    let hello = json!({ "id": 1, "outcome": { "ok": {
                        "kind": "integration", "id": "fake", "name": "Fake", "version": "1.0.0",
                        "protocol_version": 1, "config_fields": [], "domains": [], "scopes": []
                    } } });
                    let _ = output.write_all(format!("{hello}\n").as_bytes()).await;
                }
            })
        }));
        let redact = Arc::new(|text: &str| text.to_string());
        Arc::new(IntegrationLink::connect(source, redact).await.unwrap().0)
    }

    #[tokio::test]
    async fn an_answer_that_is_no_list_is_not_an_empty_one() {
        let link = link().await;
        assert_eq!(usable(&link, Value::Null), None);
        assert_eq!(usable(&link, json!({})), None);
        assert_eq!(usable(&link, json!([])), Some(Vec::new()));
        assert_eq!(usable(&link, json!([7])), Some(Vec::new()));
    }

    fn job(title: &str) -> Job {
        Job {
            destination: "room".into(),
            delivery: CardDelivery::On,
            card: Card {
                color: 0,
                mark: String::new(),
                title: title.into(),
                fields: Vec::new(),
                note: None,
                at_ms: 0,
                buttons: Vec::new(),
            },
            done: None,
        }
    }

    #[test]
    fn only_neighbours_are_unanswered_in_a_row() {
        let mut unanswered = Unanswered::default();
        // 1, 3 and 5 were answered, at once.
        for number in [0, 2, 4, 6] {
            unanswered.add(number);
            assert_eq!(unanswered.in_a_row, 1);
        }
        for (number, in_a_row) in [(9, 1), (7, 2), (8, 4)] {
            unanswered.add(number);
            assert_eq!(unanswered.in_a_row, in_a_row);
        }
    }

    /// A chart does not fit in the pipe at once: it goes on although nothing asks about it.
    #[tokio::test]
    async fn a_half_written_card_does_not_hold_up_a_stop() {
        let source = IntegrationSource::InProcess(Arc::new(|input, mut output| {
            Box::pin(async move {
                let mut lines = BufReader::new(input).lines();
                let _ = lines.next_line().await;
                let hello = json!({ "id": 1, "outcome": { "ok": {
                    "kind": "integration", "id": "fake", "name": "Fake", "version": "1.0.0",
                    "protocol_version": 1, "config_fields": [], "domains": [], "scopes": []
                } } });
                let _ = output.write_all(format!("{hello}\n").as_bytes()).await;
                // It reads no more.
                std::future::pending::<()>().await;
            })
        }));
        let redact = Arc::new(|text: &str| text.to_string());
        let link = Arc::new(IntegrationLink::connect(source, redact).await.unwrap().0);
        let big = job(&"x".repeat(1 << 20));
        let mut sent = apart(deliver(
            link.clone(),
            big,
            Vec::new(),
            Duration::from_secs(1),
        ));
        assert!(futures_util::poll!(&mut sent).is_pending());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stopped = tokio::time::timeout(Duration::from_secs(10), link.stop()).await;
        stopped.expect("the plugin stops");
        drop(sent);
    }

    #[tokio::test]
    async fn a_card_for_a_plugin_already_stopped_comes_back() {
        let link = link().await;
        link.stop().await;
        let back = deliver(link, job("Agent paused"), Vec::new(), CALL_TIMEOUT)
            .await
            .err()
            .unwrap();
        assert_eq!(back.card.title, "Agent paused");
    }
}
