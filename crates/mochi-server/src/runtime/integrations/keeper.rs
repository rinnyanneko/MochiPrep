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
use tokio::sync::mpsc::error::TrySendError;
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
        };
        tokio::spawn(task.run(turn, stop));
        Keeper {
            supervisor,
            connection: None,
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
        let mut delivering: OptionFuture<BoxFuture<'static, Delivered>> = None.into();
        let mut asking = false;
        // Whether the settings changed since it was asked: its answer is about the earlier ones.
        let mut outdated = false;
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
                        if let Some(delivered) = (&mut delivering).await {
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
                Some(delivered) = &mut delivering, if busy => {
                    busy = false;
                    self.delivered(link, delivered);
                }
                Some(job) = next_job(&mut self.unsent, &mut self.jobs), if !busy => match &refusal {
                    Some(text) => self.tell(job.done, Err(text.clone())),
                    None => {
                        if let Some((job, users)) = self.as_wanted_now(job) {
                            busy = true;
                            delivering = Some(deliver(link.clone(), job, users).boxed()).into();
                        }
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
                    Ok(IntegrationEvent::Command { .. } | IntegrationEvent::Press { .. }) => {}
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

async fn ask(link: Arc<IntegrationLink>) -> Asked {
    link.call(IntegrationRequest::Destinations, CALL_TIMEOUT)
        .await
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

async fn deliver(link: Arc<IntegrationLink>, job: Job, users: Vec<String>) -> Delivered {
    let request = IntegrationRequest::Deliver {
        destination: job.destination.clone(),
        delivery: job.delivery,
        users,
        card: job.card.clone(),
    };
    match link.call_unless_stopped(request, CALL_TIMEOUT).await {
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

    #[tokio::test]
    async fn a_card_for_a_plugin_already_stopped_comes_back() {
        let link = link().await;
        link.stop().await;
        let job = Job {
            destination: "room".into(),
            delivery: CardDelivery::On,
            card: Card {
                color: 0,
                mark: String::new(),
                title: "Agent paused".into(),
                fields: Vec::new(),
                note: None,
                at_ms: 0,
                buttons: Vec::new(),
            },
            done: None,
        };
        let back = deliver(link, job, Vec::new()).await.err().unwrap();
        assert_eq!(back.card.title, "Agent paused");
    }
}
