//! Keeps one enabled integration running. Its task is the only one that talks to the plugin: it
//! starts it, hands it the owner's settings before anything else, asks where it can post,
//! listens for its status, and passes notifications on one at a time. After a crash it does all
//! of that again, until the supervisor gives the plugin up.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{BoxFuture, OptionFuture};
use futures_util::FutureExt;
use mochi_plugin_host::{IntegrationCallError, IntegrationLink, IntegrationSupervisor};
use mochi_plugin_protocol::integration::{
    Card, CardDelivery, ConnectionState, Destination, IntegrationEvent, IntegrationRequest,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use zeroize::Zeroizing;

use super::config::IntegrationConfig;
use super::manage::{is_place_id, LABEL_MAX};
use crate::runtime::execution::WeakRuntimeHandle;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a plugin gets to end by itself before it is killed.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Notifications waiting for one plugin. Past this its new ones are dropped, as a channel's are.
const QUEUE: usize = 64;
const DESTINATIONS_MAX: usize = 50;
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
}

/// One notification for one of the plugin's destinations.
pub(in crate::runtime) struct Job {
    pub(in crate::runtime) destination: String,
    pub(in crate::runtime) delivery: CardDelivery,
    /// Whom a ping mentions.
    pub(in crate::runtime) users: Vec<String>,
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
    settings: watch::Sender<Settings>,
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
        turn: Turn,
        runtime: WeakRuntimeHandle,
    ) -> Keeper {
        let (settings, settings_rx) = watch::channel(settings);
        let (jobs, jobs_rx) = mpsc::channel(QUEUE);
        let (running, stop) = oneshot::channel();
        let task = Task {
            id,
            supervisor: supervisor.clone(),
            settings: settings_rx,
            jobs: jobs_rx,
            runtime,
        };
        tokio::spawn(task.run(turn, stop));
        Keeper {
            supervisor,
            connection: None,
            settings,
            jobs,
            _running: running,
        }
    }

    /// Hands the plugin new settings, if they are new.
    pub(super) fn configure(&self, settings: Settings) {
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
        self.jobs.try_send(job).is_ok()
    }
}

struct Task {
    id: String,
    supervisor: Arc<IntegrationSupervisor>,
    settings: watch::Receiver<Settings>,
    jobs: mpsc::Receiver<Job>,
    runtime: WeakRuntimeHandle,
}

/// What one delivery came to, with the job's `done`.
type Delivered = (
    Option<oneshot::Sender<Result<(), String>>>,
    Result<Value, IntegrationCallError>,
);
type Asked = Result<Value, IntegrationCallError>;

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
                let mut dropped = 0;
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
        let mut delivering: OptionFuture<BoxFuture<'static, Delivered>> = None.into();
        let mut asking = false;
        let mut busy = false;
        loop {
            if ask_again && !asking && !link.is_stopped() {
                ask_again = false;
                asking = true;
                asked = Some(ask(link.clone()).boxed()).into();
            }
            tokio::select! {
                // In this order, so a stopped plugin is never given another card: those waiting
                // are for the next start. Events come last, as a plugin may send any number.
                biased;
                () = link.stopped() => {
                    // Only one under way: a finished one must not be polled again.
                    if busy {
                        if let Some((done, outcome)) = (&mut delivering).await {
                            self.delivered(link, done, outcome);
                        }
                    }
                    return;
                }
                changed = self.settings.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    refusal = self.configure(link).await;
                    ask_again = refusal.is_none();
                }
                Some(answer) = &mut asked, if asking => {
                    asking = false;
                    self.destinations(link, answer).await;
                }
                Some((done, outcome)) = &mut delivering, if busy => {
                    busy = false;
                    self.delivered(link, done, outcome);
                }
                Some(mut job) = self.jobs.recv(), if !busy => match &refusal {
                    Some(text) => self.tell(job.done, Err(text.clone())),
                    None => {
                        // The owner may have removed someone while it waited.
                        let allowed = self.settings.borrow().users.clone();
                        job.users.retain(|user| allowed.contains(user));
                        busy = true;
                        delivering = Some(deliver(link.clone(), job).boxed()).into();
                    }
                },
                event = events.recv() => match event {
                    // From a connection the earlier settings made: these were refused.
                    Ok(IntegrationEvent::Status { state, .. })
                        if refusal.is_some() && state != ConnectionState::Refused => {}
                    Ok(IntegrationEvent::Status { state, reason }) => {
                        // A new connection may reach other places.
                        ask_again |= state == ConnectionState::Connected;
                        self.connection(link, state, reason).await;
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
            }
        }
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
        };
        match link.call(request, CALL_TIMEOUT).await {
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

    async fn destinations(&self, link: &IntegrationLink, answer: Asked) {
        match answer {
            Ok(value) => {
                let destinations = usable(link, value);
                self.report(Report::Destinations(destinations)).await;
            }
            // Those it named before stay: they come back with the next answer.
            Err(error) => tracing::warn!(
                plugin = %self.id,
                reason = %failure(link, &error),
                "could not ask the plugin where it can post"
            ),
        }
    }

    fn delivered(
        &self,
        link: &IntegrationLink,
        done: Option<oneshot::Sender<Result<(), String>>>,
        outcome: Result<Value, IntegrationCallError>,
    ) {
        // Never sent again: it may have arrived.
        let outcome = outcome.map(|_| ()).map_err(|error| failure(link, &error));
        self.tell(done, outcome);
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

async fn ask(link: Arc<IntegrationLink>) -> Asked {
    link.call(IntegrationRequest::Destinations, CALL_TIMEOUT)
        .await
}

async fn deliver(link: Arc<IntegrationLink>, job: Job) -> Delivered {
    let request = IntegrationRequest::Deliver {
        destination: job.destination,
        delivery: job.delivery,
        users: job.users,
        card: job.card,
    };
    (job.done, link.call(request, CALL_TIMEOUT).await)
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

/// The destinations in the plugin's answer that can be offered; a bad one is left out.
fn usable(link: &IntegrationLink, answer: Value) -> Vec<Destination> {
    let Value::Array(entries) = answer else {
        return Vec::new();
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
    destinations
}
