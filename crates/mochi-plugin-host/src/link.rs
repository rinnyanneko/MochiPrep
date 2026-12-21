//! One running plugin: its pipes, the requests in flight, its events and its stderr log.
//!
//! Requests carry an `id` and are answered by the reply with the same `id`, in any order. When
//! the plugin's output ends (it exited, crashed or was killed) every request in flight resolves
//! as [`CallError::Stopped`], so the engine treats an order whose answer was lost as unknown and
//! looks it up instead of resending.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
#[cfg(feature = "test-seams")]
use std::path::PathBuf;
use std::pin::pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, OnceLock, PoisonError};
use std::task::Poll;
use std::time::Duration;

#[cfg(feature = "test-seams")]
use mochi_exchange::venue::BoxFuture;
use mochi_plugin_protocol::integration::{
    IntegrationError, IntegrationEvent, IntegrationManifest, IntegrationRequest, FEATURE_SUGGEST,
    INTEGRATION_PROTOCOL_VERSION,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::{Envelope, Event, Line, Outcome, Request, WireError};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
#[cfg(feature = "test-seams")]
use tokio::io::DuplexStream;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::callsite::{Callsite, Identifier};
use tracing::field::FieldSet;
use tracing::metadata::Kind;
use tracing::subscriber::Interest;
use tracing::{Level, Metadata};
use zeroize::{Zeroize, Zeroizing};

use crate::install::{InstalledTrust, InstallerOf};
use crate::package::PackagedManifest;
use crate::Redact;

/// The `hello` handshake's limit.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest line read from the plugin's stdout. Far above any real answer (an instrument list
/// is a few hundred kilobytes), and it keeps a broken plugin from filling the core's memory.
const MAX_LINE: usize = 16 << 20;
/// A longer stderr line is logged in pieces of this size.
const MAX_LOG_LINE: usize = 64 << 10;
/// Requests are a few hundred bytes; the buffer is reserved once so the credentials in an
/// `open_session` line are not left behind in a smaller allocation that grew.
const REQUEST_CAPACITY: usize = 4 << 10;
/// As [`REQUEST_CAPACITY`], for an integration's `configure`: the largest config, users and chats
/// the server saves fit.
const CONFIGURE_CAPACITY: usize = 1 << 20;
const EVENT_CAPACITY: usize = 1024;
#[cfg(feature = "test-seams")]
const PIPE_CAPACITY: usize = 1 << 16;

/// The only environment the plugin child gets: it must not see `MOCHIPREP_*` or anything else.
#[cfg(windows)]
const CHILD_ENV: &[&str] = &["PATH", "SYSTEMROOT", "TEMP", "TMP"];
#[cfg(not(windows))]
const CHILD_ENV: &[&str] = &["PATH"];
/// The plugin gets no console at all on Windows, so no window flashes up. `CREATE_NO_WINDOW`
/// still gives it a hidden console, and with it a `conhost.exe` of about 10 MiB working set that
/// the memory gate counts. Its stdin, stdout and stderr are pipes passed explicitly, so they do
/// not need a console.
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// What one kind of plugin says over the link. Everything else about the link is shared.
pub trait Protocol: Send + Sync + 'static {
    type Manifest: PackagedManifest;
    type Request: Serialize + Send + 'static;
    type Event: DeserializeOwned + Clone + Send + 'static;
    type Error: DeserializeOwned + Clone + fmt::Debug + PartialEq + Eq + Send + 'static;

    fn hello() -> Self::Request;
    /// How much to reserve for a request's line, so a secret in it is never left behind in a
    /// buffer that grew.
    fn capacity(request: &Self::Request) -> usize;
    /// Wipes the plaintext secrets in a request once it is written.
    fn scrub(request: &mut Self::Request);
    /// The call an event reports progress for, and the minutes done.
    fn progress(event: &Self::Event) -> Option<(u64, usize)>;
    /// The outcome of a call whose answer could not be read: unknown.
    fn unreadable(text: String) -> Self::Error;
    /// The outcome of a call that was never sent.
    fn invalid(text: String) -> Self::Error;
    fn error_text(error: &Self::Error) -> String;
}

/// `mochi_plugin_protocol::messages`: an exchange.
pub struct ExchangeProtocol;
/// `mochi_plugin_protocol::integration`: a chat platform.
pub struct IntegrationProtocol;

impl Protocol for ExchangeProtocol {
    type Manifest = Manifest;
    type Request = Request;
    type Event = Event;
    type Error = WireError;

    fn hello() -> Request {
        Request::Hello {
            protocol_version: PROTOCOL_VERSION,
        }
    }

    fn capacity(_: &Request) -> usize {
        REQUEST_CAPACITY
    }

    fn scrub(request: &mut Request) {
        if let Request::OpenSession { credentials, .. } = request {
            for value in credentials.values_mut() {
                value.zeroize();
            }
        }
    }

    fn progress(event: &Event) -> Option<(u64, usize)> {
        match event {
            Event::HistoryProgress { id, minutes } => Some((*id, *minutes)),
            _ => None,
        }
    }

    fn unreadable(text: String) -> WireError {
        WireError::Unknown { text }
    }

    fn invalid(text: String) -> WireError {
        WireError::Invalid { text }
    }

    fn error_text(error: &WireError) -> String {
        mochi_exchange::venue::VenueError::from(error.clone()).to_string()
    }
}

impl Protocol for IntegrationProtocol {
    type Manifest = IntegrationManifest;
    type Request = IntegrationRequest;
    type Event = IntegrationEvent;
    type Error = IntegrationError;

    fn hello() -> IntegrationRequest {
        IntegrationRequest::Hello {
            protocol_version: INTEGRATION_PROTOCOL_VERSION,
            features: vec![FEATURE_SUGGEST.into()],
        }
    }

    fn capacity(request: &IntegrationRequest) -> usize {
        match request {
            IntegrationRequest::Configure { .. } => CONFIGURE_CAPACITY,
            _ => REQUEST_CAPACITY,
        }
    }

    fn scrub(request: &mut IntegrationRequest) {
        if let IntegrationRequest::Configure { config, .. } = request {
            for value in config.values_mut() {
                value.zeroize();
            }
        }
    }

    fn progress(_: &IntegrationEvent) -> Option<(u64, usize)> {
        None
    }

    fn unreadable(text: String) -> IntegrationError {
        IntegrationError::Unknown { text }
    }

    fn invalid(text: String) -> IntegrationError {
        IntegrationError::Invalid { text }
    }

    fn error_text(error: &IntegrationError) -> String {
        error.text().to_string()
    }
}

/// Where a plugin runs. Outside tests only `Installed` exists, so nothing starts a plugin
/// without checking its signature and hash first.
pub enum SourceOf<P: Protocol> {
    /// An installed plugin. Every start, restarts included, first checks its files again
    /// ([`InstallerOf::verify_before_start`]), then starts the executable that passed; one that
    /// fails is never started.
    Installed {
        installer: Arc<InstallerOf<P::Manifest>>,
        id: String,
        /// The version the owner approved; another one on disk is not started.
        version: String,
        trust: InstalledTrust,
        /// The manifest the core already uses. A start whose verified files carry another one
        /// is refused, so the core never runs a plugin under rules it did not read.
        manifest: Box<P::Manifest>,
    },
    /// A process started with arguments, for the scripted test plugin (`mochi-test-plugin`).
    #[cfg(feature = "test-seams")]
    ProcessWithArgs {
        executable: PathBuf,
        args: Vec<String>,
    },
    /// A plugin run as a task in this process: it reads requests from the first stream and
    /// writes its lines to the second. It has no stderr and skips the signature check, so only
    /// tests can build it.
    #[cfg(feature = "test-seams")]
    InProcess(Arc<dyn Fn(DuplexStream, DuplexStream) -> BoxFuture<'static, ()> + Send + Sync>),
}

pub type PluginSource = SourceOf<ExchangeProtocol>;
pub type IntegrationSource = SourceOf<IntegrationProtocol>;

// Not derived: that would ask for a protocol that can be cloned.
impl<P: Protocol> Clone for SourceOf<P> {
    fn clone(&self) -> Self {
        match self {
            SourceOf::Installed {
                installer,
                id,
                version,
                trust,
                manifest,
            } => SourceOf::Installed {
                installer: installer.clone(),
                id: id.clone(),
                version: version.clone(),
                trust: trust.clone(),
                manifest: manifest.clone(),
            },
            #[cfg(feature = "test-seams")]
            SourceOf::ProcessWithArgs { executable, args } => SourceOf::ProcessWithArgs {
                executable: executable.clone(),
                args: args.clone(),
            },
            #[cfg(feature = "test-seams")]
            SourceOf::InProcess(run) => SourceOf::InProcess(run.clone()),
        }
    }
}

/// Why a plugin could not be started, or why the supervisor stopped restarting it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("The plugin could not be started: {0}")]
    Spawn(String),
    #[error("{0}")]
    Handshake(String),
    #[error("The {name} plugin speaks protocol {version}; this MochiPrep needs {needed}")]
    Protocol {
        name: String,
        version: u32,
        needed: u32,
    },
    #[error("{0}")]
    Crashed(String),
    /// The installed plugin's files did not pass their check, so it was not started.
    #[error("{0}")]
    Invalid(String),
}

/// How one call ended without an answer of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallErrorOf<E> {
    /// The plugin answered with an error.
    Wire(E),
    TimedOut,
    /// The plugin stopped before it answered.
    Stopped,
}

pub type CallError = CallErrorOf<WireError>;
pub type IntegrationCallError = CallErrorOf<IntegrationError>;

struct Pending<P: Protocol> {
    reply: oneshot::Sender<Outcome<P::Error>>,
    /// Only for a call made with progress.
    progress: Option<mpsc::UnboundedSender<usize>>,
}

/// What the link's tasks share.
struct Shared<P: Protocol> {
    /// `None` once the plugin stopped: nothing more can be answered.
    pending: StdMutex<Option<HashMap<u64, Pending<P>>>>,
    stopped: watch::Sender<bool>,
    events: broadcast::Sender<P::Event>,
    /// Longest first, so a secret that contains another is masked whole.
    secrets: StdMutex<Vec<Zeroizing<String>>>,
    redact: Redact,
    /// Set by the handshake; until then the plugin's name and log target are unknown.
    name: OnceLock<String>,
    log_site: OnceLock<&'static StderrSite>,
    /// Killed as soon as the plugin is seen to stop, so a plugin that closed its stdout cannot
    /// keep running with the credentials it holds. Dropped with the link (`kill_on_drop`).
    child: StdMutex<Option<Child>>,
}

/// One call in flight. Dropping it, when the call ends or its caller gives up, forgets the call;
/// dropped while its line is being written, it stops the plugin, because the half-written line
/// has broken the stream.
struct InFlight<'a, P: Protocol> {
    shared: &'a Shared<P>,
    id: u64,
    /// Set once the call holds the writer. While it only waits for another call's write, none of
    /// its line is out, so giving up then leaves a healthy plugin running.
    writing: bool,
}

impl<P: Protocol> Drop for InFlight<'_, P> {
    fn drop(&mut self) {
        self.shared.take(self.id);
        if self.writing {
            self.shared.fail();
        }
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<P: Protocol> Shared<P> {
    fn register(&self, id: u64, pending: Pending<P>) -> bool {
        match lock(&self.pending).as_mut() {
            Some(map) => {
                map.insert(id, pending);
                true
            }
            None => false,
        }
    }

    fn take(&self, id: u64) -> Option<Pending<P>> {
        lock(&self.pending).as_mut()?.remove(&id)
    }

    /// Every call in flight resolves as `Stopped` as its sender drops, and the child is killed.
    fn fail(&self) {
        lock(&self.pending).take();
        if let Some(child) = lock(&self.child).as_mut() {
            let _ = child.start_kill();
        }
        self.stopped.send_replace(true);
    }

    /// The session secrets masked as `***`, then the redactor.
    fn mask(&self, text: &str) -> String {
        let mut text = Zeroizing::new(text.to_string());
        for secret in lock(&self.secrets).iter() {
            if text.contains(secret.as_str()) {
                let masked = text.replace(secret.as_str(), "***");
                text.zeroize();
                *text = masked;
            }
        }
        (self.redact)(&text)
    }

    fn plugin(&self) -> String {
        match self.name.get() {
            Some(name) => format!("The {name} plugin"),
            None => "The plugin".to_string(),
        }
    }

    fn handle_line(&self, line: &[u8]) {
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Line<P::Event, P::Error>>(line) {
            Ok(Line::Reply(reply)) => match self.take(reply.id) {
                Some(pending) => {
                    let _ = pending.reply.send(reply.outcome);
                }
                // The call timed out and was given up already.
                None => tracing::debug!("{} answered request {} late", self.plugin(), reply.id),
            },
            Ok(Line::Event(event)) => match P::progress(&event) {
                Some((id, minutes)) => {
                    if let Some(Pending {
                        progress: Some(progress),
                        ..
                    }) = lock(&self.pending).as_ref().and_then(|map| map.get(&id))
                    {
                        let _ = progress.send(minutes);
                    }
                }
                // No subscriber is fine: nobody is listening to the feed yet.
                None => {
                    let _ = self.events.send(event);
                }
            },
            Err(error) => {
                // Never the line itself; serde's text can quote it, so it is masked first.
                tracing::warn!(
                    "{} sent a line that could not be read: {}",
                    self.plugin(),
                    self.mask(&error.to_string())
                );
                self.fail_unreadable_reply(line);
            }
        }
    }

    /// A reply that could not be read still ends its call, as unknown: an order it answered
    /// may have been placed.
    fn fail_unreadable_reply(&self, line: &[u8]) {
        let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if object.contains_key("event") {
            return;
        }
        let Some(id) = object.get("id").and_then(Value::as_u64) else {
            return;
        };
        if let Some(pending) = self.take(id) {
            let text = format!("{} sent an answer that could not be read", self.plugin());
            let _ = pending.reply.send(Outcome::Err(P::unreadable(text)));
        }
    }

    fn log_stderr(&self, text: &str) {
        let text = self.mask(text);
        match self.log_site.get() {
            Some(site) => site.emit(&text),
            // Before the handshake names the plugin.
            None => tracing::info!(target: "plugin", "{text}"),
        }
    }
}

/// The core's connection to one running plugin. Dropping it kills the plugin.
pub struct LinkOf<P: Protocol> {
    shared: Arc<Shared<P>>,
    writer: Mutex<Option<Box<dyn AsyncWrite + Send + Unpin>>>,
    next_id: AtomicU64,
    /// Held while waiting for the process to exit, which wakes only the last to ask.
    exit: Mutex<()>,
    pid: Option<u32>,
    /// The stdout reader, the stderr logger and an in-process plugin's task.
    tasks: Vec<JoinHandle<()>>,
}

pub type PluginLink = LinkOf<ExchangeProtocol>;
pub type IntegrationLink = LinkOf<IntegrationProtocol>;

impl<P: Protocol> Drop for LinkOf<P> {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.shared.fail();
    }
}

impl<P: Protocol> LinkOf<P> {
    /// Starts the plugin and reads its manifest with `hello`. `redact` masks every text the host
    /// logs about it, stderr included.
    pub async fn connect(
        source: SourceOf<P>,
        redact: Redact,
    ) -> Result<(LinkOf<P>, P::Manifest), HostError> {
        let (link, signed) = Self::start(source, redact).await?;
        let manifest = link.hello(signed).await?;
        Ok((link, manifest))
    }

    /// Starts the plugin, without a word to it yet. Also returns an installed plugin's verified
    /// manifest, for [`Self::hello`].
    pub(crate) async fn start(
        source: SourceOf<P>,
        redact: Redact,
    ) -> Result<(LinkOf<P>, Option<P::Manifest>), HostError> {
        let shared = Arc::new(Shared {
            pending: StdMutex::new(Some(HashMap::new())),
            stopped: watch::Sender::new(false),
            events: broadcast::Sender::new(EVENT_CAPACITY),
            secrets: StdMutex::new(Vec::new()),
            redact,
            name: OnceLock::new(),
            log_site: OnceLock::new(),
            child: StdMutex::new(None),
        });
        let mut tasks = Vec::new();
        // The manifest the core verified, for an installed plugin: its name and id, not the ones
        // the plugin's own `hello` claims, are what texts and the log target use.
        let ((writer, reader, child), signed): (Pipes, Option<P::Manifest>) = match source {
            SourceOf::Installed {
                installer,
                id,
                version,
                trust,
                manifest,
            } => {
                // Reads and hashes the files, so it runs off the async workers.
                let checked = tokio::task::spawn_blocking(move || {
                    installer.executable_for_start(&id, &version, trust.as_trust())
                })
                .await;
                let executable = match checked {
                    Ok(Ok((executable, verified))) if verified == *manifest => executable,
                    Ok(Ok(_)) => {
                        return Err(HostError::Invalid(
                            "The plugin's files changed since MochiPrep started".into(),
                        ))
                    }
                    Ok(Err(error)) => {
                        return Err(HostError::Invalid(shared.mask(&error.to_string())))
                    }
                    Err(_) => {
                        return Err(HostError::Invalid(
                            "The plugin's files could not be checked".into(),
                        ))
                    }
                };
                let pipes = spawn(Command::new(&executable), &shared, &mut tasks)?;
                (pipes, Some(*manifest))
            }
            #[cfg(feature = "test-seams")]
            SourceOf::ProcessWithArgs { executable, args } => {
                let mut command = Command::new(&executable);
                command.args(args);
                (spawn(command, &shared, &mut tasks)?, None)
            }
            #[cfg(feature = "test-seams")]
            SourceOf::InProcess(run) => {
                let (core_in, plugin_in) = tokio::io::duplex(PIPE_CAPACITY);
                let (plugin_out, core_out) = tokio::io::duplex(PIPE_CAPACITY);
                tasks.push(tokio::spawn(run(plugin_in, plugin_out)));
                ((Box::new(core_in), Box::new(core_out), None), None)
            }
        };
        tasks.push(tokio::spawn(read_lines(reader, shared.clone())));
        let pid = child.as_ref().and_then(Child::id);
        *lock(&shared.child) = child;
        let link = LinkOf {
            shared,
            writer: Mutex::new(Some(writer)),
            next_id: AtomicU64::new(1),
            exit: Mutex::new(()),
            pid,
            tasks,
        };
        Ok((link, signed))
    }

    /// The handshake. With `signed`, the verified manifest of an installed plugin, a plugin
    /// whose `hello` names another id is refused, and `signed` is the manifest returned.
    pub(crate) async fn hello(
        &self,
        signed: Option<P::Manifest>,
    ) -> Result<P::Manifest, HostError> {
        let value = self
            .call(P::hello(), HELLO_TIMEOUT)
            .await
            .map_err(|error| match error {
                CallErrorOf::TimedOut => {
                    HostError::Handshake("The plugin did not answer its handshake in time".into())
                }
                CallErrorOf::Stopped => {
                    HostError::Handshake("The plugin stopped during its handshake".into())
                }
                CallErrorOf::Wire(error) => HostError::Handshake(format!(
                    "The plugin refused its handshake: {}",
                    self.shared.mask(&P::error_text(&error))
                )),
            })?;
        let manifest: P::Manifest = serde_json::from_value(value).map_err(|error| {
            HostError::Handshake(format!(
                "The plugin's manifest could not be read: {}",
                self.shared.mask(&error.to_string())
            ))
        })?;
        if manifest.protocol_version() != P::Manifest::PROTOCOL {
            return Err(HostError::Protocol {
                name: signed.as_ref().unwrap_or(&manifest).name().to_string(),
                version: manifest.protocol_version(),
                needed: P::Manifest::PROTOCOL,
            });
        }
        if let Some(signed) = &signed {
            if manifest.id() != signed.id() {
                return Err(HostError::Invalid(format!(
                    "The {} plugin's handshake names another plugin than its signed manifest",
                    signed.name()
                )));
            }
        }
        let manifest = signed.unwrap_or(manifest);
        let _ = self.shared.name.set(manifest.name().to_string());
        let _ = self
            .shared
            .log_site
            .set(StderrSite::for_plugin(manifest.id()));
        Ok(manifest)
    }

    /// Sends `request` and waits up to `timeout` for its answer.
    pub async fn call(
        &self,
        request: P::Request,
        timeout: Duration,
    ) -> Result<Value, CallErrorOf<P::Error>> {
        let answer = self.exchange(request, timeout, None).await;
        answer.unwrap_or(Err(CallErrorOf::Stopped))
    }

    /// As [`LinkOf::call`], but `None` when the plugin had stopped before any of `request` was
    /// written, so it is safe to send to the next one. `Stopped` says nothing of the kind.
    pub async fn call_unless_stopped(
        &self,
        request: P::Request,
        timeout: Duration,
    ) -> Option<Result<Value, CallErrorOf<P::Error>>> {
        self.exchange(request, timeout, None).await
    }

    /// As [`LinkOf::call`], for `history_bars`: each progress event calls `on_progress`
    /// with the minutes done and starts the timeout again.
    pub async fn call_with_progress(
        &self,
        request: P::Request,
        timeout: Duration,
        on_progress: &(dyn Fn(usize) + Send + Sync),
    ) -> Result<Value, CallErrorOf<P::Error>> {
        let answer = self.exchange(request, timeout, Some(on_progress)).await;
        answer.unwrap_or(Err(CallErrorOf::Stopped))
    }

    /// `None` when the plugin had stopped before the request was registered: nothing was written.
    async fn exchange(
        &self,
        request: P::Request,
        timeout: Duration,
        on_progress: Option<&(dyn Fn(usize) + Send + Sync)>,
    ) -> Option<Result<Value, CallErrorOf<P::Error>>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut envelope = Envelope { id, request };
        let mut line = Zeroizing::new(Vec::with_capacity(P::capacity(&envelope.request)));
        let encoded = serde_json::to_writer(&mut *line, &envelope);
        P::scrub(&mut envelope.request);
        if encoded.is_err() {
            return Some(Err(CallErrorOf::Wire(P::invalid(
                "The request could not be written".into(),
            ))));
        }
        line.push(b'\n');

        let (reply, mut answer) = oneshot::channel();
        let (progress, mut progress_rx) = match on_progress {
            Some(_) => {
                let (sender, receiver) = mpsc::unbounded_channel();
                (Some(sender), Some(receiver))
            }
            None => (None, None),
        };
        if !self.shared.register(id, Pending { reply, progress }) {
            return None;
        }
        let mut in_flight = InFlight {
            shared: &self.shared,
            id,
            writing: false,
        };

        let mut deadline = Instant::now() + timeout;
        let written = tokio::time::timeout_at(deadline, self.write(&line, &mut in_flight)).await;
        match written {
            Ok(true) => in_flight.writing = false,
            Ok(false) => {
                in_flight.writing = false;
                return Some(Err(CallErrorOf::Stopped));
            }
            // Still queued behind another call's write: none of this line went out, and that
            // call's own deadline stops a plugin that no longer reads.
            Err(_) if !in_flight.writing => return Some(Err(CallErrorOf::TimedOut)),
            // A plugin that stopped reading is hung, and a half-written line has broken the
            // stream, so the plugin is stopped; its calls in flight resolve as `Stopped`.
            Err(_) => {
                drop(in_flight);
                self.shut_down().await;
                return Some(Err(CallErrorOf::TimedOut));
            }
        }
        drop(line);

        loop {
            tokio::select! {
                biased;
                outcome = &mut answer => {
                    // Progress the reader passed on before the reply.
                    if let (Some(receiver), Some(report)) = (progress_rx.as_mut(), on_progress) {
                        while let Ok(done) = receiver.try_recv() {
                            report(done);
                        }
                    }
                    return Some(match outcome {
                        Ok(Outcome::Ok(value)) => Ok(value),
                        Ok(Outcome::Err(error)) => Err(CallErrorOf::Wire(error)),
                        Err(_) => Err(CallErrorOf::Stopped),
                    });
                }
                Some(done) = next_progress(&mut progress_rx) => {
                    if let Some(report) = on_progress {
                        report(done);
                    }
                    deadline = Instant::now() + timeout;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Some(Err(CallErrorOf::TimedOut));
                }
            }
        }
    }

    /// `false` once the plugin's stdin is gone. A plugin that no longer reads can answer nothing
    /// more, so it is stopped then: the supervisor starts a new one, and sessions reopen on it.
    async fn write(&self, line: &[u8], in_flight: &mut InFlight<'_, P>) -> bool {
        let mut writer = self.writer.lock().await;
        in_flight.writing = true;
        let Some(sink) = writer.as_mut() else {
            return false;
        };
        let written = match sink.write_all(line).await {
            Ok(()) => sink.flush().await.is_ok(),
            Err(_) => false,
        };
        if !written {
            writer.take();
            self.shared.fail();
        }
        written
    }

    async fn shut_down(&self) {
        self.shared.fail();
        self.writer.lock().await.take();
        for task in &self.tasks {
            task.abort();
        }
    }

    /// Ends the plugin without waiting for its process to exit; [`Self::stop`] still can.
    pub(crate) fn kill(&self) {
        self.shared.fail();
    }

    /// Stops the plugin and waits until its process has exited, which releases its executable.
    pub async fn stop(&self) {
        self.shut_down().await;
        // `shut_down` started the kill; this waits for the exit. The child stays in its place
        // meanwhile, so when this is given up another stop can still wait for it.
        let _waiting = self.exit.lock().await;
        std::future::poll_fn(|cx| match lock(&self.shared.child).as_mut() {
            Some(child) => pin!(child.wait()).poll(cx).map(|_| ()),
            None => Poll::Ready(()),
        })
        .await;
    }

    /// The plugin's events, such as quotes and statuses.
    pub fn events(&self) -> broadcast::Receiver<P::Event> {
        self.shared.events.subscribe()
    }

    /// Masks `secret` as `***` in the plugin's stderr from now on.
    pub fn add_secret(&self, secret: Zeroizing<String>) {
        if secret.is_empty() {
            return;
        }
        let mut secrets = lock(&self.shared.secrets);
        if secrets.iter().any(|known| **known == *secret) {
            return;
        }
        secrets.push(secret);
        secrets.sort_by_key(|known| std::cmp::Reverse(known.len()));
    }

    /// `true` once the plugin stopped; nothing sent to it is answered any more.
    pub fn is_stopped(&self) -> bool {
        *self.shared.stopped.borrow()
    }

    /// Waits until the plugin stops.
    pub async fn stopped(&self) {
        let mut stopped = self.shared.stopped.subscribe();
        let _ = stopped.wait_for(|stopped| *stopped).await;
    }

    /// The child's process id; `None` for an in-process plugin.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// `text` with the session secrets masked and the redactor applied: for logging, and for
    /// every text from the plugin that is saved or shown.
    pub fn mask(&self, text: &str) -> String {
        self.shared.mask(text)
    }
}

type Pipes = (
    Box<dyn AsyncWrite + Send + Unpin>,
    Box<dyn AsyncRead + Send + Unpin>,
    Option<Child>,
);

/// Starts the child with piped stdio and a cleared environment, and starts logging its stderr.
fn spawn<P: Protocol>(
    mut command: Command,
    shared: &Arc<Shared<P>>,
    tasks: &mut Vec<JoinHandle<()>>,
) -> Result<Pipes, HostError> {
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in CHILD_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(windows)]
    command.creation_flags(DETACHED_PROCESS);
    let mut child = command
        .spawn()
        .map_err(|error| HostError::Spawn(shared.mask(&error.to_string())))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(HostError::Spawn("its pipes could not be opened".into()));
    };
    tasks.push(tokio::spawn(log_stderr(stderr, shared.clone())));
    Ok((Box::new(stdin), Box::new(stdout), Some(child)))
}

async fn next_progress(receiver: &mut Option<mpsc::UnboundedReceiver<usize>>) -> Option<usize> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// Reads up to `limit` bytes of one line; `Ok(0)` is the end of the stream.
async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<usize> {
    reader.take(limit as u64).read_until(b'\n', line).await
}

/// The plugin's stdout, until it ends; then every call in flight is stopped.
async fn read_lines<P: Protocol>(
    reader: Box<dyn AsyncRead + Send + Unpin>,
    shared: Arc<Shared<P>>,
) {
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line(&mut reader, &mut line, MAX_LINE + 1).await {
            Ok(0) | Err(_) => break,
            Ok(read) if read > MAX_LINE => {
                tracing::warn!(
                    "{} sent a line over the limit; stopping it",
                    shared.plugin()
                );
                break;
            }
            Ok(_) => shared.handle_line(&line),
        }
    }
    shared.fail();
}

async fn log_stderr<P: Protocol>(stderr: tokio::process::ChildStderr, shared: Arc<Shared<P>>) {
    let mut reader = tokio::io::BufReader::new(stderr);
    // A plugin may write a credential to its log; the buffer is wiped after each line.
    let mut line = Zeroizing::new(Vec::with_capacity(MAX_LOG_LINE));
    loop {
        line.zeroize();
        match read_line(&mut reader, &mut line, MAX_LOG_LINE).await {
            Ok(0) | Err(_) => break,
            // Over the cap. A piece could hold part of a secret that the mask cannot match, so
            // the whole line is dropped, with a fixed note in its place.
            Ok(_) if line.len() >= MAX_LOG_LINE && line.last() != Some(&b'\n') => {
                let ended = skip_rest_of_line(&mut reader, &mut line).await;
                shared.log_stderr("(a log line over the length limit was dropped)");
                if ended {
                    break;
                }
            }
            Ok(_) => {
                let text = Zeroizing::new(String::from_utf8_lossy(&line).into_owned());
                let text = text.trim_end_matches(['\r', '\n']);
                if !text.is_empty() {
                    shared.log_stderr(text);
                }
            }
        }
    }
    line.zeroize();
}

/// Reads and wipes the rest of an over-long line; `true` when the stream ended first.
async fn skip_rest_of_line<R: AsyncBufRead + Unpin>(reader: &mut R, line: &mut Vec<u8>) -> bool {
    loop {
        line.zeroize();
        match read_line(reader, line, MAX_LOG_LINE).await {
            Ok(0) | Err(_) => return true,
            Ok(_) if line.last() == Some(&b'\n') => {
                line.zeroize();
                return false;
            }
            Ok(_) => {}
        }
    }
}

/// A tracing callsite whose target is `plugin::<id>`. Tracing's macros need a target known at
/// compile time, and plugin ids are not, so each id gets one leaked callsite, made once.
struct StderrSite {
    metadata: OnceLock<Metadata<'static>>,
}

impl Callsite for StderrSite {
    fn set_interest(&self, _: Interest) {}

    fn metadata(&self) -> &Metadata<'_> {
        self.metadata.get().expect("set before it is registered")
    }
}

impl StderrSite {
    fn for_plugin(id: &str) -> &'static StderrSite {
        static SITES: LazyLock<StdMutex<HashMap<String, &StderrSite>>> =
            LazyLock::new(Default::default);
        let mut sites = lock(&SITES);
        if let Some(site) = sites.get(id) {
            return site;
        }
        let target: &'static str = Box::leak(format!("plugin::{id}").into_boxed_str());
        let site: &'static StderrSite = Box::leak(Box::new(StderrSite {
            metadata: OnceLock::new(),
        }));
        let _ = site.metadata.set(Metadata::new(
            "plugin stderr",
            target,
            Level::INFO,
            None,
            None,
            None,
            FieldSet::new(&["message"], Identifier(site)),
            Kind::EVENT,
        ));
        tracing::callsite::register(site);
        sites.insert(id.to_string(), site);
        site
    }

    fn emit(&'static self, text: &str) {
        if Level::INFO > tracing::level_filters::LevelFilter::current() {
            return;
        }
        let Some(metadata) = self.metadata.get() else {
            return;
        };
        let fields = metadata.fields();
        let Some(message) = fields.field("message") else {
            return;
        };
        let value = tracing::field::display(text);
        let values = [(&message, Some(&value as &dyn tracing::Value))];
        let values = fields.value_set(&values);
        tracing::dispatcher::get_default(|dispatch| {
            if dispatch.enabled(metadata) {
                dispatch.event(&tracing::Event::new(metadata, &values));
            }
        });
    }
}

#[cfg(all(test, feature = "test-seams"))]
mod tests {
    use mochi_plugin_protocol::integration::IntegrationRequest;

    use super::*;

    /// While a plugin stops, its calls are closed a moment before it reads as stopped.
    #[tokio::test]
    async fn a_request_never_written_is_told_apart() {
        let source = SourceOf::InProcess(Arc::new(|_input, _output| {
            Box::pin(std::future::pending::<()>())
        }));
        let redact: Redact = Arc::new(|text: &str| text.to_string());
        let (link, _) = IntegrationLink::start(source, redact).await.unwrap();
        lock(&link.shared.pending).take();
        assert!(!link.is_stopped());
        let request = || IntegrationRequest::Destinations;
        let wait = Duration::from_secs(1);
        assert_eq!(link.call_unless_stopped(request(), wait).await, None);
        assert_eq!(link.call(request(), wait).await, Err(CallErrorOf::Stopped));
    }
}
