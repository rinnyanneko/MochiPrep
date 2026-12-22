//! Starts a plugin when it is first needed and restarts it after it stops, with backoff and a
//! limit, after which it stays crashed until the owner retries.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use tokio::sync::{watch, Mutex};
use tokio::time::Instant;

use crate::link::{ExchangeProtocol, HostError, IntegrationProtocol, LinkOf, Protocol, SourceOf};
use crate::Redact;

/// How often a plugin may be restarted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartPolicy {
    /// Restarts allowed within `window`; one more and the plugin is crashed.
    pub max_restarts: usize,
    pub window: Duration,
    /// The wait before the first, second, … restart in the window; the last repeats.
    pub backoff: Vec<Duration>,
}

/// 5 restarts within 10 minutes, waiting 1, 2, 4, 8 and 16 s before them.
impl Default for RestartPolicy {
    fn default() -> Self {
        RestartPolicy {
            max_restarts: 5,
            window: Duration::from_secs(10 * 60),
            backoff: [1, 2, 4, 8, 16].map(Duration::from_secs).to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginState {
    /// Not running; the next use starts it.
    Stopped,
    Starting,
    Running,
    /// Not restarted again until the owner retries.
    Crashed {
        text: String,
    },
    /// The installed files did not pass their check before a start; not started again until
    /// the owner retries or reinstalls it.
    Invalid {
        text: String,
    },
}

struct Current<P: Protocol> {
    state: PluginState,
    /// Set as soon as its process runs, so a start given up during the handshake can still be
    /// waited for. Handed out only while `state` is `Running`.
    link: Option<Arc<LinkOf<P>>>,
}

/// Held while starting, so concurrent callers share one start.
struct Starts {
    /// Whether a start was ever tried; every later start is a restart.
    tried: bool,
    /// When each restart within the window began.
    restarts: VecDeque<Instant>,
}

/// Turns a `Starting` left by a cancelled [`SupervisorOf::link`] back into `Stopped`, and ends
/// what it started.
struct NotStarting<'a, P: Protocol>(&'a SupervisorOf<P>);

impl<P: Protocol> Drop for NotStarting<'_, P> {
    fn drop(&mut self) {
        let mut current = self.0.current();
        if current.state == PluginState::Starting {
            current.state = PluginState::Stopped;
            if let Some(link) = &current.link {
                link.kill();
            }
        }
    }
}

/// One plugin's lifecycle.
pub struct SupervisorOf<P: Protocol> {
    source: SourceOf<P>,
    redact: Redact,
    policy: RestartPolicy,
    current: StdMutex<Current<P>>,
    starts: Mutex<Starts>,
    generation: watch::Sender<u64>,
    /// Set by [`SupervisorOf::shut_down`]: never started again.
    retired: watch::Sender<bool>,
}

pub type Supervisor = SupervisorOf<ExchangeProtocol>;
pub type IntegrationSupervisor = SupervisorOf<IntegrationProtocol>;

/// Why a plugin that was shut down does not start.
const RETIRED: &str = "The plugin was stopped to be removed or replaced";

impl<P: Protocol> SupervisorOf<P> {
    pub fn new(source: SourceOf<P>, redact: Redact, policy: RestartPolicy) -> SupervisorOf<P> {
        SupervisorOf {
            source,
            redact,
            policy,
            current: StdMutex::new(Current {
                state: PluginState::Stopped,
                link: None,
            }),
            starts: Mutex::new(Starts {
                tried: false,
                restarts: VecDeque::new(),
            }),
            generation: watch::Sender::new(0),
            retired: watch::Sender::new(false),
        }
    }

    fn is_retired(&self) -> bool {
        *self.retired.borrow()
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Current<P>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_state(&self, state: PluginState) {
        self.current().state = state;
    }

    fn live_link(&self) -> Option<Arc<LinkOf<P>>> {
        let current = self.current();
        let running = current.state == PluginState::Running;
        current
            .link
            .as_ref()
            .filter(|link| running && !link.is_stopped())
            .cloned()
    }

    /// The link of a plugin running now, never starting one: for a message that only matters
    /// to a plugin already running.
    pub fn running_link(&self) -> Option<Arc<LinkOf<P>>> {
        self.live_link()
    }

    /// The running plugin's link. A plugin that is not running is started, or restarted after
    /// the policy's backoff; past the policy's limit it is crashed and this fails.
    pub async fn link(&self) -> Result<Arc<LinkOf<P>>, HostError> {
        if let Some(link) = self.live_link() {
            return Ok(link);
        }
        let mut starts = self.starts.lock().await;
        if self.is_retired() {
            return Err(HostError::Invalid(RETIRED.into()));
        }
        // Another caller may have started it while this one waited.
        if let Some(link) = self.live_link() {
            return Ok(link);
        }
        match self.state() {
            PluginState::Crashed { text } => return Err(HostError::Crashed(text)),
            PluginState::Invalid { text } => return Err(HostError::Invalid(text)),
            _ => {}
        }
        self.current().link = None;
        // A caller that gives up (a venue call's bound) leaves no start behind.
        let _starting = NotStarting(self);
        let mut last_error: Option<HostError> = None;
        loop {
            if starts.tried {
                let now = Instant::now();
                let window = self.policy.window;
                starts
                    .restarts
                    .retain(|started| now.duration_since(*started) < window);
                let restarts = starts.restarts.len();
                if restarts >= self.policy.max_restarts {
                    let mut text = "The plugin kept stopping and was not restarted".to_string();
                    if let Some(error) = last_error {
                        text = format!("{text}: {error}");
                    }
                    self.set_state(PluginState::Crashed { text: text.clone() });
                    return Err(HostError::Crashed(text));
                }
                let wait = self
                    .policy
                    .backoff
                    .get(restarts)
                    .or(self.policy.backoff.last())
                    .copied()
                    .unwrap_or_default();
                starts.restarts.push_back(now);
                self.set_state(PluginState::Starting);
                // A shut-down does not wait out the backoff.
                let mut retired = self.retired.subscribe();
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = retired.wait_for(|retired| *retired) => {
                        return Err(HostError::Invalid(RETIRED.into()));
                    }
                }
            }
            starts.tried = true;
            self.set_state(PluginState::Starting);
            match self.start().await {
                Ok(link) => {
                    self.set_state(PluginState::Running);
                    self.generation.send_modify(|generation| *generation += 1);
                    return Ok(link);
                }
                // Another start would speak the same protocol.
                Err(error @ HostError::Protocol { .. }) => {
                    self.set_state(PluginState::Crashed {
                        text: error.to_string(),
                    });
                    return Err(error);
                }
                // The same files would fail the same check.
                Err(HostError::Invalid(text)) => {
                    tracing::warn!("{}", (self.redact)(&text));
                    self.set_state(PluginState::Invalid { text: text.clone() });
                    return Err(HostError::Invalid(text));
                }
                Err(error) => {
                    tracing::warn!("{}", (self.redact)(&error.to_string()));
                    self.set_state(PluginState::Stopped);
                    last_error = Some(error);
                }
            }
        }
    }

    /// One start, handshake included. A plugin that fails it has ended when this returns.
    async fn start(&self) -> Result<Arc<LinkOf<P>>, HostError> {
        let (link, signed) = LinkOf::start(self.source.clone(), self.redact.clone()).await?;
        let link = Arc::new(link);
        self.current().link = Some(link.clone());
        if let Err(error) = link.hello(signed).await {
            link.stop().await;
            self.current().link = None;
            return Err(error);
        }
        Ok(link)
    }

    /// Whether a start that failed its handshake is waiting for its process to exit. Right after
    /// a pending [`Self::link`], nothing else leaves a stopped link there.
    #[cfg(feature = "test-seams")]
    pub fn awaits_failed_start(&self) -> bool {
        let current = self.current();
        let stopped = current.link.as_ref().is_some_and(|link| link.is_stopped());
        current.state == PluginState::Starting && stopped
    }

    pub fn state(&self) -> PluginState {
        let current = self.current();
        match (&current.state, &current.link) {
            (PluginState::Running, Some(link)) if link.is_stopped() => PluginState::Stopped,
            (state, _) => state.clone(),
        }
    }

    /// The owner's retry: clears `Crashed` or `Invalid` and the restart history, so the next use
    /// starts it at once, as if new. An installed plugin's files are checked again on that
    /// start, so one the owner reinstalled or repaired runs, and one still broken is invalid
    /// again. A running plugin is left as it is.
    pub async fn retry(&self) {
        let mut starts = self.starts.lock().await;
        starts.tried = false;
        starts.restarts.clear();
        let mut current = self.current();
        if matches!(
            current.state,
            PluginState::Crashed { .. } | PluginState::Invalid { .. }
        ) {
            current.state = PluginState::Stopped;
        }
    }

    /// Stops the plugin for good and waits until its process has exited, so its files can be
    /// replaced or removed: Windows cannot delete a running executable's folder. A start in
    /// progress finishes or gives up first; every later use is refused.
    pub async fn shut_down(&self) {
        self.retired.send_replace(true);
        let _starts = self.starts.lock().await;
        let link = {
            let mut current = self.current();
            current.state = PluginState::Stopped;
            current.link.take()
        };
        if let Some(link) = link {
            link.stop().await;
        }
    }

    /// Stops a running plugin that nothing needs for now, without retiring it: the next use
    /// starts it again, checked as every start is. A stop asked for is not a crash, so the
    /// restart history is cleared and that start waits out no backoff. A plugin that is not
    /// running (crashed, invalid, already stopped) is left as it is, and so is one whose process
    /// already died while still marked running: that is a crash the next start must count.
    pub async fn stop(&self) {
        let mut starts = self.starts.lock().await;
        let link = {
            let mut current = self.current();
            let alive = current.link.as_ref().is_some_and(|link| !link.is_stopped());
            if current.state != PluginState::Running || !alive {
                return;
            }
            current.state = PluginState::Stopped;
            current.link.take()
        };
        starts.tried = false;
        starts.restarts.clear();
        if let Some(link) = link {
            link.stop().await;
        }
    }

    /// Counts each start that reached `Running`: the first is 1. A session opened before the
    /// latest one is gone.
    pub fn on_restart(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }
}
