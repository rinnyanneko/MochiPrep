//! The runtime: one task that owns the paper engine, the replay tape, each exchange's live feed,
//! the settings, agent futures, provider keys, the master password's data key and the instrument
//! registry, the exchange plugins and the exchange sessions. Slow analysis, key derivation and
//! exchange requests leave the actor with owned snapshots and return to apply their result.
//!
//! Routes reach it through [`RuntimeHandle`]: every method sends a message to that one task and
//! awaits the answer. The engine is synchronous and not `Sync`, so this way it is only ever used
//! by one thread at a time, in the order requests arrive, with no lock for a route to forget.

mod agent_cycle;
mod agent_execution;
mod agent_pairs;
pub(crate) mod arena;
pub(crate) mod attribution;
mod candles;
mod chart_image;
mod closed_positions;
mod exchange;
mod exchange_sync;
mod execution;
mod position_watch;
pub use exchange::{
    Connected, ExchangeConnect, ExchangeStatus, UnprotectedFillView, ARM_PHRASE, TRANSFER_WARNING,
};
pub use exchange_pairs::PairList;
pub use execution::{
    ClosePosition, ExecutionEngine, ExecutionTarget, ProtectionFailure, ProtectionMeta,
};
mod ai_api;
pub use agent_execution::effective_risk;
pub mod agents;
pub mod catalog;
pub mod events;
mod exchange_pairs;
pub mod integrations;
mod ip_refusal;
pub mod live_feed;
pub mod news;
pub mod notify;
pub mod notify_message;
pub mod notify_routing;
mod pair_scan;
pub mod plugin_feed;
pub mod plugins;
mod position_alert;
pub mod redact;
mod removed_pairs;
pub mod replay_clock;
mod replay_data;
pub mod rss_feed;
mod scheduling;
mod track_record;
mod vault;
pub use vault::{UnlockOutcome, VAULT_RESET_PHRASE};

use std::borrow::Cow;
use std::fmt::Display;
use std::net::Ipv4Addr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use mochi_core::paper::{
    EngineError, EngineEvent, PaperEngineDeps, PaperExecutionEngine, PaperStore,
};
use mochi_domain::registry::{ExchangeInstruments, Instruments};
use mochi_domain::{
    default_instrument, AccountBalance, AccountVenue, Candle, DataSource, Environment, ExchangeId,
    FeedState, FeedStatus, InstrumentSpecification, PaperAccount, PositionSide, Quote, ReplayPair,
    ReplayState, ServerEvent, Timeframe, ToastLevel, Topic, VaultStatus, DEFAULT_SYMBOLS,
};
use mochi_exchange::engine::Now;
use mochi_market::replay::{ReplayMarketData, TapeTooShort};
use mochi_plugin_host::{Installer, IntegrationInstaller};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_store::{
    delete_instrument, get_setting, has_vault, list_instruments, rows, save_instrument,
    set_setting, SqlitePaperStore, StoreError,
};
use mochi_vault::{KdfParams, DEFAULT_KDF};
use rusqlite::Connection;
use serde::{Serialize, Serializer};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{interval_at, sleep_until, Instant, MissedTickBehavior};

use crate::error::ApiError;
use events::EventHub;
use live_feed::{ExchangeFeed, LiveFeeds, SwitchFeed};
pub use live_feed::{LiveFeed, NeedsPluginFeed, OfflineFeed};
pub use news::{NewsService, OfflineNews};
use plugin_feed::FeedSenders;
pub use plugins::{
    ExchangePlugins, InstalledPluginView, PendingPluginView, PluginListView, PluginStatus,
    PluginUpload,
};
use plugins::{LiveSwitch, Pending};
use redact::redact_secrets;
pub use replay_clock::ReplayClock;
use replay_clock::DEFAULT_SPEED;
pub use replay_data::{
    ReplayChoice, ReplayDataView, ReplayPlan, ReplayRange, MAX_REPLAY_PAIRS, NOT_LOADED,
};
/// How long a shutdown waits for the integration plugins: their own 5 s, and their kill.
const PLUGINS_STOP: Duration = Duration::from_secs(6);
/// Equity history points on the replay, in tape time (Node's REPLAY_EQUITY_EVERY_MS).
const REPLAY_EQUITY_EVERY_MS: i64 = 15 * 60_000;
/// Equity history points on live data, in wall-clock time (LIVE_EQUITY_EVERY_MS).
const LIVE_EQUITY_EVERY: Duration = Duration::from_secs(60);
/// Node's `liveTimer` interval.
const LIVE_TICK: Duration = Duration::from_secs(1);
/// Messages waiting for the runtime task. A full queue makes callers wait, not fail.
const COMMAND_QUEUE: usize = 256;
/// Other exchanges' quotes waiting for the runtime task; a full queue makes their feeds wait.
const EXCHANGE_QUOTE_QUEUE: usize = 1024;

/// The provider name Node's `ReplayMarketData` reports.
const REPLAY_PROVIDER: &str = "Synthetic replay";
/// The replay of recorded OKX one-minute bars.
const HISTORY_PROVIDER: &str = "OKX history replay";

pub type Engine = PaperExecutionEngine<SqlitePaperStore>;

/// A message to the runtime task: some work to run on the runtime.
type Command = Box<dyn FnOnce(&mut Runtime) + Send>;

pub struct RuntimeOptions {
    /// An open, migrated database (`mochi_store::open_database`).
    pub db: Connection,
    /// Tape length in minutes; `None` is the bundled 18 days. Tests use short tapes.
    pub replay_minutes: Option<usize>,
    /// The built-in pairs, which are the pairs on the replay tape: `DEFAULT_SYMBOLS`. Tests
    /// that replay recordings from the Node backend pass the three pairs Node shipped.
    pub builtin_symbols: Vec<&'static str>,
    /// Replay recorded OKX history, downloaded through `live` the first time the replay is used.
    /// Off, the bundled synthetic tape plays from the start, as tests and offline runs need.
    pub replay_history: bool,
    pub live: Arc<dyn LiveFeed>,
    /// Take the live feed from the OKX plugin instead of `live` and the two channels below: its
    /// [`plugin_feed::PluginFeed`], or [`NeedsPluginFeed`] while it cannot run. It follows the
    /// owner installing, retrying and removing the plugin. Another exchange's accounts take their
    /// quotes from their own plugin's feed only when this is set; offline they have none.
    pub plugin_feed: bool,
    /// Quotes the live feed receives, in arrival order. `None` when it sends none.
    pub live_quotes: Option<mpsc::Receiver<Quote>>,
    /// The live feed's connection changes, each sent to the web app as a `feed` event.
    pub live_statuses: Option<mpsc::UnboundedReceiver<FeedStatus>>,
    /// Headlines for `/api/news`, fetched outside the runtime task.
    pub news: NewsService,
    pub provider_factory: Option<agents::ProviderFactory>,
    /// The scrypt cost for new password wraps. Tests use a cheap one; a stored wrap always
    /// carries its own cost, so this never affects unlocking.
    pub kdf: KdfParams,
    /// The installed exchange plugins: `plugins/` in the data folder. `None`: none installed.
    pub plugins_dir: Option<std::path::PathBuf>,
    /// The official plugin catalog ([`catalog::Catalog::official`]). `None` offline: nothing is
    /// downloaded, and the OKX plugin is not installed on upgrade.
    pub plugin_catalog: Option<catalog::Catalog>,
    /// The official catalog of integration plugins ([`catalog::Catalog::integrations`]). `None`
    /// offline.
    pub integration_catalog: Option<catalog::Catalog>,
    /// The port the API is served on, which the RSS feed must not take.
    pub api_port: Option<u16>,
    /// The address the RSS feed is served on: every one of this computer's, for its network to
    /// reach. Tests stay on loopback, since Windows asks about each new program that does not.
    pub rss_host: Ipv4Addr,
    /// Timestamps exchange engine decisions, in Unix milliseconds. Tests fix it.
    pub exchange_clock: Now,
    pub operation_logs: Option<Arc<crate::operation_log::OperationLog>>,
    /// Tests' plugins, by exchange id (`okx`): run in this process, with the manifest given as
    /// their signed one, in place of anything installed.
    #[cfg(feature = "test-seams")]
    pub plugin_sources:
        std::collections::HashMap<String, (mochi_plugin_host::PluginSource, Manifest)>,
    /// A test key to treat as the official one, so tests can sign official packages.
    #[cfg(feature = "test-seams")]
    pub official_key: Option<String>,
    /// Tests' plugins, by exchange id, run in this process in place of the executable of
    /// whatever plugin of that exchange is installed, once its record and files pass their
    /// check.
    #[cfg(feature = "test-seams")]
    pub installed_sources: std::collections::HashMap<String, mochi_plugin_host::PluginSource>,
    /// Tests' integrations, by id, run in this process in place of the installed executable, and
    /// how often one may be restarted.
    #[cfg(feature = "test-seams")]
    pub integration_sources:
        std::collections::HashMap<String, mochi_plugin_host::IntegrationSource>,
    #[cfg(feature = "test-seams")]
    pub integration_restarts: Option<mochi_plugin_host::RestartPolicy>,
    /// How long an integration may take to answer, in place of 30 seconds.
    #[cfg(feature = "test-seams")]
    pub integration_timeout: Option<std::time::Duration>,
    /// Holds the startup install of the OKX plugin before the step that begins it: the sender
    /// is told it is held, and it goes on once the receiver hears or its sender is dropped.
    #[cfg(feature = "test-seams")]
    pub startup_install_gate: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
    /// Run the other exchanges' plugin feeds even though OKX's comes from `live` rather than its
    /// plugin, so a test can give OKX quotes of its own beside them.
    #[cfg(feature = "test-seams")]
    pub exchange_feeds_without_okx_plugin: bool,
}

impl RuntimeOptions {
    /// The full tape and no network at all: no live connection, and news feeds that never
    /// connect.
    pub fn new(db: Connection) -> Self {
        RuntimeOptions {
            db,
            replay_minutes: None,
            builtin_symbols: DEFAULT_SYMBOLS.to_vec(),
            replay_history: false,
            live: Arc::new(OfflineFeed),
            plugin_feed: false,
            live_quotes: None,
            live_statuses: None,
            news: NewsService::with_transport(Arc::new(OfflineNews), Arc::new(unix_ms)),
            provider_factory: None,
            kdf: DEFAULT_KDF,
            plugins_dir: None,
            plugin_catalog: None,
            integration_catalog: None,
            api_port: None,
            rss_host: Ipv4Addr::UNSPECIFIED,
            exchange_clock: Arc::new(unix_ms),
            operation_logs: None,
            #[cfg(feature = "test-seams")]
            plugin_sources: Default::default(),
            #[cfg(feature = "test-seams")]
            official_key: None,
            #[cfg(feature = "test-seams")]
            installed_sources: Default::default(),
            #[cfg(feature = "test-seams")]
            integration_sources: Default::default(),
            #[cfg(feature = "test-seams")]
            integration_restarts: None,
            #[cfg(feature = "test-seams")]
            integration_timeout: None,
            #[cfg(feature = "test-seams")]
            startup_install_gate: None,
            #[cfg(feature = "test-seams")]
            exchange_feeds_without_okx_plugin: false,
        }
    }

    /// Live market data from the OKX plugin's public feed, its quotes and status changes wired
    /// to the runtime, recorded OKX history for the replay, and the real news feeds.
    pub fn with_live_feed(db: Connection) -> Self {
        RuntimeOptions {
            replay_history: true,
            plugin_feed: true,
            news: NewsService::new(),
            ..RuntimeOptions::new(db)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("Cannot read the database: {0}")]
    Store(#[from] StoreError),
    #[error(transparent)]
    Replay(#[from] TapeTooShort),
    #[error("Cannot remove the old demo data: {0}")]
    LegacyDemo(String),
}

/// The `/api/state` body, keys in Node's order.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateBody {
    pub vault: VaultStatus,
    pub replay: ReplayState,
    pub feeds: Vec<FeedStatus>,
    /// Written as Node's INSTRUMENTS object: `{ "BTCUSDT": spec, ... }` in registry order.
    #[serde(serialize_with = "instruments_as_object")]
    pub instruments: Vec<InstrumentSpecification>,
}

/// Serialize instruments keyed by symbol, matching the Node state response.
fn instruments_as_object<S: Serializer>(
    specs: &[InstrumentSpecification],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(specs.iter().map(|spec| (&spec.symbol, spec)))
}

/// How routes talk to the runtime. Cheap to clone; every clone reaches the same task.
#[derive(Clone)]
pub struct RuntimeHandle {
    commands: mpsc::Sender<Command>,
    events: broadcast::Sender<ServerEvent>,
}

impl RuntimeHandle {
    /// Builds the runtime and spawns its task. Must be called inside a tokio runtime.
    pub fn start(options: RuntimeOptions) -> Result<Self, StartError> {
        Self::start_with_operation_log(options, || None)
    }

    /// Publishes the log files after fallible runtime initialization and before processing events.
    pub fn start_with_operation_log(
        options: RuntimeOptions,
        open_log: impl FnOnce() -> Option<Arc<crate::operation_log::OperationLog>>,
    ) -> Result<Self, StartError> {
        #[cfg(feature = "test-seams")]
        let official_key = options.official_key;
        #[cfg(feature = "test-seams")]
        let startup_gate = options
            .startup_install_gate
            .map(|(reached, release)| plugins::Gate { reached, release });
        let installers = options.plugins_dir.map(|dir| {
            #[cfg(feature = "test-seams")]
            if let Some(key) = official_key {
                return (
                    Arc::new(Installer::with_official_key(&dir, &key)),
                    Arc::new(IntegrationInstaller::with_official_key(&dir, &key)),
                );
            }
            let mut exchanges = Installer::new(&dir);
            let mut integrations = IntegrationInstaller::new(&dir);
            if let Some(key) = crate::dev_plugin_key() {
                exchanges = exchanges.also_official(&key);
                integrations = integrations.also_official(key);
            }
            (Arc::new(exchanges), Arc::new(integrations))
        });
        let (installer, integration_installer) = installers.unzip();
        #[cfg_attr(not(feature = "test-seams"), allow(unused_mut))]
        let mut integrations = integrations::Integrations::new(
            integration_installer,
            options.integration_catalog,
            &mochi_store::integrations(&options.db)?,
            &integrations::unrecorded_changes(&options.db)?,
        );
        #[cfg(feature = "test-seams")]
        integrations.set_test_sources(
            options.integration_sources,
            options.integration_restarts,
            options.integration_timeout,
        );
        #[allow(unused_mut)]
        let mut plugins = ExchangePlugins::new(
            installer,
            &mochi_store::plugins(&options.db)?,
            &plugins::unrecorded_changes(&options.db)?,
        );
        #[cfg(feature = "test-seams")]
        if !options.installed_sources.is_empty() {
            for (id, source) in options.installed_sources {
                if let Some(exchange) = ExchangeId::new(&id) {
                    plugins.set_installed_source(exchange, source);
                }
            }
            // Loaded again, so plugins already installed run from their test sources too.
            for record in mochi_store::plugins(&options.db)? {
                plugins.reload(&record);
            }
        }
        #[cfg(feature = "test-seams")]
        for (id, (source, manifest)) in options.plugin_sources {
            if let Some(exchange) = ExchangeId::new(&id) {
                plugins.set_override(exchange, source, manifest);
            }
        }
        // Online, every other exchange's accounts take market data from their own plugin's feed.
        #[allow(unused_mut)]
        let mut exchange_feeds_online = options.plugin_feed;
        #[cfg(feature = "test-seams")]
        {
            exchange_feeds_online |= options.exchange_feeds_without_okx_plugin;
        }
        // The OKX plugin's feed shares its process with OKX trading.
        let (live_feed, quotes, statuses, live_switch) = if options.plugin_feed {
            let (senders, (quotes, statuses)) = FeedSenders::new();
            let (feed, serving) = plugins::okx_feed(&plugins, &senders);
            let feed = Arc::new(SwitchFeed::new(feed));
            let switch = LiveSwitch {
                feed: feed.clone(),
                senders,
                serving,
            };
            let feed: Arc<dyn LiveFeed> = feed;
            (feed, Some(quotes), Some(statuses), Some(switch))
        } else {
            (
                options.live,
                options.live_quotes,
                options.live_statuses,
                None,
            )
        };
        let (exchange_quotes, exchange_quotes_rx) = mpsc::channel(EXCHANGE_QUOTE_QUEUE);
        let live = LiveChannels {
            quotes,
            statuses,
            exchange_quotes: exchange_quotes_rx,
        };
        let replay = if options.replay_history {
            ReplayMarketData::unloaded()
        } else {
            ReplayMarketData::with_symbols(options.replay_minutes, &options.builtin_symbols)?
        };
        let mut runtime = Runtime::open(
            options.db,
            (replay, options.builtin_symbols),
            live_feed,
            options.news,
            options.provider_factory,
            options.kdf,
            Exchanges {
                plugins,
                integrations,
                clock: options.exchange_clock,
                live_switch,
                catalog: options.plugin_catalog,
                feeds_online: exchange_feeds_online,
                quotes: exchange_quotes,
            },
        )?;
        runtime.replay_history = options.replay_history;
        runtime.api_port = options.api_port;
        runtime.rss_host = options.rss_host;
        runtime.follow_rss_config();
        #[cfg(feature = "test-seams")]
        {
            runtime.test_hooks.startup_gate = startup_gate;
        }
        runtime.operation_logs = options.operation_logs.or_else(open_log);
        let events = runtime.events.sender();
        let (commands, inbox) = mpsc::channel(COMMAND_QUEUE);
        let handle = RuntimeHandle { commands, events };
        runtime.handle = Some(handle.downgrade());
        runtime.refresh_integrations();
        // After the added pairs are tracked, so the first subscribe covers them (Node's
        // `runtime.start()` after the constructor).
        runtime.feeds.okx.start();
        // In the background, never holding up the start or the replay; its first call waits in
        // the queue until the task below runs.
        if runtime.catalog.is_some() {
            let installer = handle.clone();
            let task = tokio::spawn(async move { installer.install_okx_on_upgrade().await });
            #[cfg(feature = "test-seams")]
            {
                runtime.startup_install = Some(task);
            }
            #[cfg(not(feature = "test-seams"))]
            drop(task);
        }
        tokio::spawn(run(runtime, inbox, live));
        Ok(handle)
    }

    /// Every event from now on. A receiver that falls behind skips the oldest events.
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events.subscribe()
    }

    /// How many event subscriptions are open: one per connected `/api/events` stream.
    pub fn subscriber_count(&self) -> usize {
        self.events.receiver_count()
    }

    /// Runs `work` on the runtime task and returns its result. Calls run one at a time, in the
    /// order they arrive. Engine events the work causes are handled before the answer is sent.
    pub async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Runtime) -> T + Send + 'static,
    ) -> Result<T, ApiError> {
        let (reply, answer) = oneshot::channel();
        let command: Command = Box::new(move |runtime| {
            let value = work(runtime);
            runtime.handle_engine_events();
            // The caller may have gone away (a closed request); the work is done regardless.
            let _ = reply.send(value);
        });
        self.commands.send(command).await.map_err(|_| stopped())?;
        answer.await.map_err(|_| self.reply_error())
    }

    // A caught panic can drop a reply while the actor still accepts commands.
    fn reply_error(&self) -> ApiError {
        if self.commands.is_closed() {
            stopped()
        } else {
            internal_error()
        }
    }

    pub async fn invalidate(&self, topics: &[Topic]) -> Result<(), ApiError> {
        let topics = topics.to_vec();
        self.call(move |runtime| runtime.invalidate(&topics)).await
    }

    pub async fn replay_state(&self) -> Result<ReplayState, ApiError> {
        self.call(|runtime| runtime.replay_state()).await
    }

    pub async fn set_playing(&self, playing: bool) -> Result<(), ApiError> {
        self.call(move |runtime| runtime.set_playing(playing)).await
    }

    pub async fn set_speed(&self, speed: u32) -> Result<(), ApiError> {
        self.call(move |runtime| runtime.set_speed(speed)).await?
    }

    /// Returns once these steps have run. A timer batch in progress finishes first.
    pub async fn step_replay(&self, steps: u32) -> Result<(), ApiError> {
        let (reply, done) = oneshot::channel();
        self.call(move |runtime| runtime.queue_replay(steps, Some(reply)))
            .await?;
        done.await.map_err(|_| self.reply_error())?
    }

    pub async fn state(&self) -> Result<StateBody, ApiError> {
        self.call(|runtime| runtime.state()).await?
    }

    /// Pauses the replay and stops the task, which closes the database, then waits for the
    /// integration plugins to end. Returns when done; later calls on any clone answer 503.
    pub async fn shutdown(&self) {
        let (done, finished) = oneshot::channel();
        let (ending, plugins) = oneshot::channel();
        let command: Command = Box::new(move |runtime| {
            let _ = ending.send(runtime.integrations.stop_all());
            runtime.stopping = Some(done);
        });
        if self.commands.send(command).await.is_ok() {
            let _ = finished.await;
            // After the database closed: a plugin slow to end never holds that up.
            let plugins = plugins.await.unwrap_or_default();
            let ended = futures_util::future::join_all(plugins.iter().map(|turn| turn.lock()));
            if tokio::time::timeout(PLUGINS_STOP, ended).await.is_err() {
                tracing::warn!("an integration plugin did not stop in time");
            }
        }
    }
}

/// A request whose work panicked. The panic itself is logged; the client learns nothing more.
fn internal_error() -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

fn stopped() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "The backend is shutting down",
    )
}

/// Everything the runtime task owns. Only reachable through [`RuntimeHandle::call`].
pub struct Runtime {
    engine: Engine,
    operation_logs: Option<Arc<crate::operation_log::OperationLog>>,
    agents: agents::Agents,
    replay_batch: Option<scheduling::ReplayBatch>,
    replay_queue: std::collections::VecDeque<scheduling::ReplayRequest>,
    replay_idle: Vec<oneshot::Sender<()>>,
    signal_raised: bool,
    /// Shared with the engine's quote and clock callbacks, which cannot borrow the runtime.
    /// Only the runtime task locks it, so it is never contended.
    replay: Arc<Mutex<ReplayMarketData>>,
    /// Each exchange's live feed. OKX's is the paper engine's and the replay downloads'.
    feeds: LiveFeeds,
    news: NewsService,
    /// Built-ins first, then added pairs in the order registered: the key order of Node's
    /// global INSTRUMENTS object, which `/api/state` sends. The engine keeps its own copy,
    /// updated alongside this one in `register_instrument` and `unregister_instrument`.
    instruments: Vec<InstrumentSpecification>,
    /// Each exchange's own contract specs. OKX's is kept in step with `instruments`; an account
    /// reads the registry of the exchange it trades on.
    exchange_instruments: ExchangeInstruments,
    /// The pairs the app ships with, which the synthetic tape has. Their specs always stay
    /// registered.
    builtin: Vec<&'static str>,
    /// The built-in pairs the owner removed (see [`removed_pairs`]).
    removed_pairs: Vec<&'static str>,
    exchange_pairs: exchange_pairs::ExchangePairs,
    agent_pairs: agent_pairs::AgentPairs,
    /// The replay plays recorded OKX history rather than the synthetic tape.
    replay_history: bool,
    replay_download: Option<replay_data::Download>,
    replay_error: Option<String>,
    /// The dates of the loaded recorded replay.
    replay_window: Option<replay_data::Window>,
    clock: ReplayClock,
    events: EventHub,
    /// What the engine reported during the current piece of work, handled right after it.
    engine_events: Arc<Mutex<Vec<EngineEvent>>>,
    last_replay_equity_at: i64,
    last_live_equity_at: Option<Instant>,
    /// Set by `shutdown`; the task stops after the current message.
    stopping: Option<oneshot::Sender<()>>,
    vault: vault::VaultState,
    /// Connected exchange accounts by account id. Memory only: a restart forgets them.
    exchanges: std::collections::HashMap<String, execution::ExchangeSession>,
    /// Proof of non-dispatch from retired sessions whose finalization has yet to commit.
    retired_unsent_orders:
        std::collections::HashMap<String, Vec<mochi_exchange::engine::UnsentOrder>>,
    /// Counts changes to exchange sessions and saved keys: every registered session, disconnect
    /// and forgotten key. A connect notes it when it starts and is refused if its account changed
    /// after that, so a connect or unlock reconnect still out on OKX never undoes a disconnect,
    /// replaces the owner's newer session (and its arming), or saves a key the owner replaced or
    /// chose to forget.
    session_seq: u64,
    /// The `session_seq` of each account's last change.
    session_changed_at: std::collections::HashMap<String, u64>,
    /// The `session_seq` of each account's last change of ceilings outside a connect, so a
    /// connect that began before it keeps them rather than writing the ones it brought.
    ceilings_changed_at: std::collections::HashMap<String, u64>,
    /// Accounts owing a lost-sync pause that did not complete. Kept per account, not per
    /// session, so a reconnect does not drop it: retried on every sync until it succeeds, and
    /// until then the account's agents are not scheduled.
    pause_owed: std::collections::HashSet<String>,
    /// Where outside notifications go (see [`notify`]).
    notifier: notify::Notifier,
    rss: rss_feed::RssFeed,
    rss_host: Ipv4Addr,
    api_port: Option<u16>,
    /// The exchange plugins sessions trade through.
    plugins: ExchangePlugins,
    /// Set while the live feed comes from the OKX plugin, so it can follow plugin changes.
    live_switch: Option<LiveSwitch>,
    /// Third-party plugin uploads waiting for the owner's approval.
    pending_plugins: Pending<Manifest>,
    /// The chat plugins.
    integrations: integrations::Integrations,
    /// Exchanges whose plugin is being installed or removed right now.
    plugins_changing: std::collections::HashSet<ExchangeId>,
    /// The official plugin catalog; `None` offline.
    catalog: Option<catalog::Catalog>,
    /// Exchanges whose plugin is being downloaded from the catalog and installed right now.
    catalog_installs: std::collections::HashSet<ExchangeId>,
    /// Why each exchange's last install from the catalog failed, until one succeeds.
    catalog_problems: std::collections::HashMap<ExchangeId, String>,
    /// The startup install of the OKX plugin, for tests to wait on.
    #[cfg(feature = "test-seams")]
    startup_install: Option<tokio::task::JoinHandle<()>>,
    /// Signals tests order their steps by.
    #[cfg(feature = "test-seams")]
    test_hooks: plugins::TestHooks,
    /// The `session_seq` of each exchange's last plugin change, so a connect that began on the
    /// old plugin is refused at registration.
    plugin_changed_at: std::collections::HashMap<ExchangeId, u64>,
    /// Timestamps exchange engine decisions.
    exchange_clock: Now,
    /// The task's own handle, weak so that work it owns never keeps it alive. Set by `start`.
    handle: Option<execution::WeakRuntimeHandle>,
    /// Work out on the network that ends with something for the task to run.
    tasks:
        futures_util::stream::FuturesUnordered<futures_util::future::BoxFuture<'static, Command>>,
    /// When the live tick last synced the exchange accounts; `None` syncs on the first tick.
    last_exchange_sync_at: Option<Instant>,
    /// A private stream reported a change: the next live tick syncs without waiting the full
    /// interval (see `exchange_sync::EARLY_SYNC_GAP`).
    sync_requested: bool,
    /// A live tick waiting on its exchange sync: later ticks are skipped until it is done.
    live_ticking: bool,
    /// Other exchanges' plugin feeds may run: off offline, where they have no market data.
    exchange_feeds_online: bool,
    /// How long another exchange's plugin runs unused before it is stopped.
    idle_shutdown: Duration,
    /// Since when each other exchange's running plugin has been unused.
    plugin_idle_since: std::collections::HashMap<ExchangeId, Instant>,
    /// Connects under way, by exchange: each uses its exchange's plugin and feed.
    connecting: std::collections::HashMap<ExchangeId, usize>,
    /// Other exchanges' plugins being stopped as idle, reserved in the step that last found them
    /// unused. Until the stop is done nothing starts that plugin or its feed: connects and retries
    /// wait (see `RuntimeHandle::after_idle_stop`). Dropping the sender wakes them.
    plugins_stopping: std::collections::HashMap<ExchangeId, tokio::sync::watch::Sender<()>>,
    /// Everything each other exchange's plugin listed at its last connect, its registry's source.
    exchange_listings: std::collections::HashMap<ExchangeId, Vec<InstrumentSpecification>>,
    /// Leverage and maintenance margin per pair that an exchange reports only per account
    /// (Binance's brackets, ruling 7), read at each connect: the stricter of every account's in
    /// that environment. Demo and real accounts can have different limits, so a read in one never
    /// completes or tightens a pair for the other. They complete the specs its public list leaves
    /// partial.
    exchange_brackets: std::collections::HashMap<
        (ExchangeId, Environment),
        std::collections::HashMap<String, exchange::Bracket>,
    >,
    /// The exchanges whose plugin feed declares its instrument list partial: a pair it lists is
    /// tradable only once a bracket read completed its spec.
    partial_listings: std::collections::HashSet<ExchangeId>,
    /// Per exchange, the pairs of its registry that a partial listing left incomplete: known, but
    /// not tradable until a connect reads their brackets. Never sized, traded or shown as listed.
    exchange_pending: std::collections::HashMap<ExchangeId, Instruments>,
    /// Where other exchanges' feeds send their quotes, for the web app.
    exchange_quotes: mpsc::Sender<(ExchangeId, Quote)>,
}

/// Fills the leverage and maintenance margin a partial listing left out (`0` and empty) from a
/// bracket read at connect. A listing that has them keeps its own, so an exchange that lists them
/// publicly (OKX, Bybit) is never changed.
fn complete_spec(spec: &mut InstrumentSpecification, bracket: &exchange::Bracket) {
    if spec.max_leverage == 0 {
        if let Some(leverage) = bracket.max_leverage {
            spec.max_leverage = leverage;
        }
    }
    if spec.maintenance_margin_rate.is_empty() {
        if let Some(rate) = &bracket.maintenance_margin_rate {
            spec.maintenance_margin_rate = rate.to_fixed();
        }
    }
}

/// Whether a spec still lacks what a partial listing leaves out. Such a pair is never traded on a
/// guessed leverage or margin rate.
fn incomplete(spec: &InstrumentSpecification) -> bool {
    spec.max_leverage == 0 || spec.maintenance_margin_rate.is_empty()
}

/// The specs in `registry`, in `order` when given (the pairs it lists that the registry holds),
/// else by symbol.
fn ordered_specs(
    registry: &Instruments,
    order: Option<&[InstrumentSpecification]>,
) -> Vec<InstrumentSpecification> {
    if let Some(order) = order {
        return order
            .iter()
            .filter_map(|spec| registry.get(&spec.symbol).cloned())
            .collect();
    }
    let mut specs: Vec<_> = registry.specs().cloned().collect();
    specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    specs
}

/// How exchange accounts are reached, and the integrations, for [`Runtime::open`].
struct Exchanges {
    plugins: ExchangePlugins,
    integrations: integrations::Integrations,
    clock: Now,
    live_switch: Option<LiveSwitch>,
    catalog: Option<catalog::Catalog>,
    /// Other exchanges' plugin feeds may run: off offline.
    feeds_online: bool,
    quotes: mpsc::Sender<(ExchangeId, Quote)>,
}

/// The data behind a poisoned lock is still consistent here: nothing panics halfway through
/// changing the tape.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn unix_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before 1970");
    i64::try_from(since_epoch.as_millis()).expect("timestamp fits in i64")
}

impl Runtime {
    /// Node's constructor order: the engine over the open database, every added pair
    /// registered and tracked, then the tape cursor and speed restored. The replay is paused.
    fn open(
        db: Connection,
        (replay, builtin): (ReplayMarketData, Vec<&'static str>),
        live: Arc<dyn LiveFeed>,
        news: NewsService,
        provider_factory: Option<agents::ProviderFactory>,
        kdf: KdfParams,
        exchanges: Exchanges,
    ) -> Result<Self, StartError> {
        let replay = Arc::new(Mutex::new(replay));
        let engine_events: Arc<Mutex<Vec<EngineEvent>>> = Arc::default();
        let by_market = live_feed::MarketFeeds::default();
        let engine = PaperExecutionEngine::new(PaperEngineDeps {
            store: SqlitePaperStore::new(db),
            instruments: Instruments::with_builtin(&builtin),
            get_quote: {
                let (replay, live, others) = (replay.clone(), live.clone(), by_market.clone());
                Box::new(move |account, symbol| match account.source {
                    DataSource::Replay => lock(&replay).get_quote_on(&account.market(), symbol),
                    DataSource::Live => {
                        let market = account.market();
                        if market == ExchangeId::okx() {
                            return live.get_quote(symbol);
                        }
                        live_feed::market_feed(&others, &market)?.get_quote(symbol)
                    }
                })
            },
            now: {
                let replay = replay.clone();
                // Replay time is the tape's (bar time + 60 s); live time is the wall clock.
                Box::new(move |source| match source {
                    DataSource::Replay => lock(&replay).now(),
                    DataSource::Live => unix_ms(),
                })
            },
            // `<prefix>_<uuid v4>`, as Node's engine draws with `crypto.randomUUID()`.
            new_id: Box::new(|prefix| format!("{prefix}_{}", uuid::Uuid::new_v4())),
            on_event: {
                let queue = engine_events.clone();
                Box::new(move |event| lock(&queue).push(event))
            },
        });

        let mut runtime = Runtime {
            engine,
            operation_logs: None,
            agents: agents::Agents {
                factory: provider_factory,
                ..Default::default()
            },
            replay_batch: None,
            replay_queue: Default::default(),
            replay_idle: Vec::new(),
            signal_raised: false,
            replay,
            feeds: LiveFeeds::new(live, by_market),
            news,
            instruments: builtin
                .iter()
                .filter_map(|symbol| default_instrument(symbol))
                .collect(),
            exchange_instruments: ExchangeInstruments::with_okx(Instruments::with_builtin(
                &builtin,
            )),
            builtin,
            removed_pairs: Vec::new(),
            exchange_pairs: Default::default(),
            agent_pairs: Default::default(),
            replay_history: false,
            replay_download: None,
            replay_error: None,
            replay_window: None,
            clock: ReplayClock::new(DEFAULT_SPEED),
            events: EventHub::new(),
            engine_events,
            last_replay_equity_at: 0,
            last_live_equity_at: None,
            stopping: None,
            vault: vault::VaultState::new(kdf),
            exchanges: Default::default(),
            retired_unsent_orders: Default::default(),
            session_seq: 0,
            session_changed_at: Default::default(),
            ceilings_changed_at: Default::default(),
            pause_owed: Default::default(),
            plugins: exchanges.plugins,
            live_switch: exchanges.live_switch,
            pending_plugins: Default::default(),
            integrations: exchanges.integrations,
            plugins_changing: Default::default(),
            catalog: exchanges.catalog,
            catalog_installs: Default::default(),
            catalog_problems: Default::default(),
            #[cfg(feature = "test-seams")]
            startup_install: None,
            #[cfg(feature = "test-seams")]
            test_hooks: Default::default(),
            plugin_changed_at: Default::default(),
            exchange_clock: exchanges.clock,
            handle: None,
            tasks: Default::default(),
            last_exchange_sync_at: None,
            sync_requested: false,
            live_ticking: false,
            exchange_feeds_online: exchanges.feeds_online,
            idle_shutdown: plugins::IDLE_SHUTDOWN,
            plugin_idle_since: Default::default(),
            connecting: Default::default(),
            plugins_stopping: Default::default(),
            exchange_listings: Default::default(),
            exchange_brackets: Default::default(),
            partial_listings: Default::default(),
            exchange_pending: Default::default(),
            exchange_quotes: exchanges.quotes,
            notifier: Default::default(),
            rss: Default::default(),
            rss_host: Ipv4Addr::UNSPECIFIED,
            api_port: None,
        };

        // Demo mode and the mock AI were removed: a database that used them loses the demo
        // data, and the mock provider row unless an agent of the user's still points at it.
        runtime
            .remove_legacy_demo()
            .map_err(|e| StartError::LegacyDemo(e.message().to_string()))?;
        rows::remove_unused_mock_provider(runtime.connection())?;
        for spec in list_instruments(runtime.connection())? {
            runtime.feeds.okx.track(&spec.symbol);
            runtime.register_instrument(spec);
        }
        runtime.load_removed_pairs()?;
        runtime.load_exchange_pairs()?;
        runtime.load_agent_pairs();

        if !has_vault(runtime.connection())? {
            runtime.agents.keys = rows::get_provider_keys(runtime.connection())?;
            runtime.load_plain_notification_channels()?;
            runtime.load_plain_integration_configs()?;
        }
        // All durable state is in SQLite; only the tape cursor needs seeking.
        if let Some(cursor) = get_setting::<i64>(runtime.connection(), "replay.cursor")? {
            lock(&runtime.replay).seek(cursor);
        }
        let speed = get_setting::<u32>(runtime.connection(), "replay.speed")?;
        runtime.clock.set_speed(speed.unwrap_or(DEFAULT_SPEED));
        runtime.last_replay_equity_at = lock(&runtime.replay).now();
        // Agents never survive the process: nothing trades after a restart until the owner
        // starts it. Pending futures are intentionally process-local.
        if rows::pause_agents_after_restart(runtime.connection())? > 0 {
            runtime.invalidate(&[Topic::Agents]);
        }
        Ok(runtime)
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// For routes that change paper state. Events the engine reports are handled when the
    /// `call` that used this returns.
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }

    pub fn connection(&self) -> &Connection {
        self.engine.store().connection()
    }

    /// Every loaded AI key and saved gateway header value, including invalid provider rows, then
    /// each OKX session's key, secret and passphrase (Node's `secrets()` order).
    pub fn secrets(&self) -> Vec<String> {
        let mut secrets: Vec<_> = self.agents.keys.values().cloned().collect();
        // Invalid provider metadata must not hide otherwise valid saved gateway credentials.
        if let Ok(mut statement) = self
            .connection()
            .prepare("SELECT extra_headers FROM providers")
        {
            if let Ok(headers) = statement.query_map([], |r| r.get::<_, String>(0)) {
                for raw in headers.flatten() {
                    if let Ok(headers) =
                        serde_json::from_str::<std::collections::HashMap<String, String>>(&raw)
                    {
                        secrets.extend(headers.into_values());
                    }
                }
            }
        }
        for session in self.exchanges.values() {
            secrets.extend(session.secrets.iter().map(|s| s.to_string()));
        }
        secrets.extend(self.notification_secrets());
        secrets.extend(self.integration_secrets());
        secrets
    }

    /// Node's `runtime.redact`.
    pub fn redact(&self, text: &str) -> String {
        let secrets = self.secrets();
        redact_secrets(text, secrets.iter().map(String::as_str))
    }

    /// A runtime or engine failure as the 400 Node's error handler sends, with secrets removed.
    pub fn api_error(&self, error: impl Display) -> ApiError {
        ApiError::bad_request(self.redact(&error.to_string()))
    }

    pub fn emit(&self, event: ServerEvent) {
        self.events.emit(event);
    }

    pub fn invalidate(&mut self, topics: &[Topic]) {
        self.events.invalidate(topics);
    }

    /// Adds or replaces a pair in both registries (Node's `registerInstrument`).
    pub fn register_instrument(&mut self, spec: InstrumentSpecification) {
        match self
            .instruments
            .iter_mut()
            .find(|s| s.symbol == spec.symbol)
        {
            Some(existing) => *existing = spec.clone(),
            None => self.instruments.push(spec.clone()),
        }
        self.exchange_instruments
            .for_exchange_mut(&ExchangeId::okx())
            .register(spec.clone());
        self.engine.instruments_mut().register(spec);
    }

    /// Removes an added pair from both registries. Built-in pairs always stay.
    pub fn unregister_instrument(&mut self, symbol: &str) {
        if !self.builtin.contains(&symbol) {
            self.instruments.retain(|s| s.symbol != symbol);
        }
        self.exchange_instruments
            .for_exchange_mut(&ExchangeId::okx())
            .unregister(symbol);
        self.engine.instruments_mut().unregister(symbol);
    }

    /// The specs an account on `exchange` checks against its exchange's contracts. OKX's come in
    /// the order of `instruments()`, which is kept in step with them; any other exchange's by
    /// symbol. An exchange with no registry has none.
    pub fn contract_specs(&self, exchange: &ExchangeId) -> Vec<InstrumentSpecification> {
        let Some(registry) = self.exchange_instruments.for_exchange(exchange) else {
            return Vec::new();
        };
        let order = (*exchange == ExchangeId::okx()).then_some(self.instruments.as_slice());
        ordered_specs(registry, order)
    }

    /// `exchange`'s own contract registry, when it has one.
    pub fn contract_registry(&self, exchange: &ExchangeId) -> Option<&Instruments> {
        self.exchange_instruments.for_exchange(exchange)
    }

    /// The specs an engine on `exchange` sizes and books orders by: OKX's are the registered
    /// pairs, exactly as before there was another exchange; any other's its own registry, with
    /// the pairs waiting for their brackets. Their public lot, tick and contract value are enough
    /// to show, size and close a held position, so exits stay possible; the engine's
    /// `pre_trade_refusal` refuses anything that opens or adds on them.
    pub(super) fn exchange_specs(
        &self,
        exchange: &ExchangeId,
    ) -> Cow<'_, [InstrumentSpecification]> {
        if *exchange == ExchangeId::okx() {
            Cow::Borrowed(self.instruments.as_slice())
        } else {
            Cow::Owned(self.known_specs(exchange))
        }
    }

    /// [`Self::exchange_specs`] for the exchange `account_id` trades on. An account that cannot
    /// be read gets OKX's, as every account did before.
    pub(super) fn account_specs(&self, account_id: &str) -> Cow<'_, [InstrumentSpecification]> {
        let (exchange, environment) = self
            .engine
            .store()
            .get_account(account_id)
            .ok()
            .flatten()
            .map(|account| match execution::exchange_of(&account.venue) {
                Some((exchange, environment)) => (exchange, Some(environment)),
                None => (account.market(), None),
            })
            .unwrap_or_else(|| (ExchangeId::okx(), None));
        match environment {
            Some(environment) => Cow::Owned(self.environment_specs(&exchange, environment)),
            None => self.exchange_specs(&exchange),
        }
    }

    /// [`Self::exchange_specs`] as an account in `environment` sees them. Where a listing is
    /// partial, a pair's leverage and margin rate are completed only from brackets read in that
    /// environment, so a Demo read never makes a pair tradable for real money. A pair left
    /// incomplete keeps `0` and an empty rate: `pre_trade_refusal` refuses entries on it and
    /// exits stay possible.
    pub fn environment_specs(
        &self,
        exchange: &ExchangeId,
        environment: Environment,
    ) -> Vec<InstrumentSpecification> {
        if *exchange == ExchangeId::okx() || !self.partial_listings.contains(exchange) {
            return self.exchange_specs(exchange).into_owned();
        }
        let mut specs = self.known_specs(exchange);
        let listed = self.exchange_listings.get(exchange);
        let brackets = self.exchange_brackets.get(&(exchange.clone(), environment));
        for spec in &mut specs {
            // The registry's specs hold the stricter of both environments; start over from the
            // listing's own values.
            if let Some(raw) = listed.and_then(|l| l.iter().find(|raw| raw.symbol == spec.symbol)) {
                spec.max_leverage = raw.max_leverage;
                spec.maintenance_margin_rate = raw.maintenance_margin_rate.clone();
            }
            if let Some(bracket) = brackets.and_then(|b| b.get(&spec.symbol)) {
                complete_spec(spec, bracket);
            }
        }
        specs
    }

    /// Keeps `listed`, everything `exchange`'s plugin lists, and fills that exchange's registry
    /// from it (see [`Self::refresh_exchange_registry`]).
    pub(super) fn fill_exchange_registry(
        &mut self,
        exchange: &ExchangeId,
        listed: Vec<InstrumentSpecification>,
    ) {
        // Without its manifest the listing cannot be known complete, so it counts as partial.
        let partial = self.plugins.manifest(exchange).is_none_or(|manifest| {
            manifest
                .feed
                .as_ref()
                .is_some_and(|feed| feed.instruments_partial)
        });
        if partial {
            self.partial_listings.insert(exchange.clone());
        } else {
            self.partial_listings.remove(exchange);
        }
        self.exchange_listings.insert(exchange.clone(), listed);
        self.refresh_exchange_registry(exchange);
    }

    /// Every spec a connect checks against `exchange`'s contracts: the tradable registry, and the
    /// pairs still waiting for their brackets, whose read there completes them. By symbol.
    pub(super) fn known_specs(&self, exchange: &ExchangeId) -> Vec<InstrumentSpecification> {
        let mut specs = self.contract_specs(exchange);
        if let Some(pending) = self.exchange_pending.get(exchange) {
            specs.extend(pending.specs().cloned());
            specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        }
        specs
    }

    /// Why `symbol` cannot be traded on `exchange`, whose registry is known: it is not listed, or
    /// (ruling 2) it is listed but no connect has read its brackets yet. `None` when tradable.
    pub fn not_tradable_on(&self, exchange: &ExchangeId, symbol: &str) -> Option<String> {
        self.not_tradable_in(exchange, None, symbol)
    }

    /// [`Self::not_tradable_on`] for an account in `environment`: a pair the shared registry
    /// holds can still wait for a bracket read in that environment.
    pub fn not_tradable_in(
        &self,
        exchange: &ExchangeId,
        environment: Option<Environment>,
        symbol: &str,
    ) -> Option<String> {
        let name = plugins::display_name(exchange);
        if self
            .contract_registry(exchange)
            .is_some_and(|registry| registry.get(symbol).is_some())
        {
            let environment = environment?;
            if !self.awaits_brackets_in(exchange, environment, symbol) {
                return None;
            }
            let (which, account) = match environment {
                Environment::Live => ("real-money", format!("a real-money {name}")),
                Environment::Demo => ("Demo", format!("a {name} Demo")),
            };
            return Some(format!(
                "{name} has not reported {symbol}'s leverage brackets for {which} accounts yet. Reconnect {account} account to read them."
            ));
        }
        Some(if self.awaits_brackets(exchange, symbol) {
            format!(
                "{name} has not reported {symbol}'s leverage brackets yet. Reconnect {} {name} account to read them.",
                plugins::article(&name).to_ascii_lowercase()
            )
        } else {
            match self.exchange_listings.get(exchange) {
                Some(listed) if listed.iter().any(|spec| spec.symbol == symbol) => {
                    exchange_pairs::not_in_list(exchange, symbol)
                }
                _ => format!("{name} does not list {symbol}"),
            }
        })
    }

    /// [`Self::awaits_brackets`], or: the listing is partial and `symbol`'s spec is still
    /// incomplete for an account in `environment`, because only the other environment read it.
    pub(super) fn awaits_brackets_in(
        &self,
        exchange: &ExchangeId,
        environment: Environment,
        symbol: &str,
    ) -> bool {
        self.awaits_brackets(exchange, symbol)
            || (self.partial_listings.contains(exchange)
                && self
                    .environment_specs(exchange, environment)
                    .iter()
                    .any(|spec| spec.symbol == symbol && incomplete(spec)))
    }

    /// The pairs `exchange` lists that wait for a bracket read, by symbol, each with why it cannot
    /// open a position. A held position on one still closes reduce-only, so the web offers its
    /// exit with this text instead of an entry.
    pub fn pending_pairs(&self, exchange: &ExchangeId) -> Vec<(InstrumentSpecification, String)> {
        let pending = self.exchange_pending.get(exchange);
        let pending = pending
            .into_iter()
            .flat_map(|pending| pending.specs().cloned());
        let mut specs = self.offered_on(exchange, pending.collect());
        // A paper position or order on a pair the exchange no longer lists: only its exit, so
        // the web can still offer it.
        if self.exchange_listings.contains_key(exchange) {
            specs.extend(self.retained_paper(exchange));
        }
        specs.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        specs
            .into_iter()
            .filter_map(|spec| {
                let text = self.not_tradable_on(exchange, &spec.symbol)?;
                Some((spec, text))
            })
            .collect()
    }

    /// Whether any pair listed on `exchange` waits for a bracket read to be tradable.
    pub(super) fn has_pending_pairs(&self, exchange: &ExchangeId) -> bool {
        self.exchange_pending
            .get(exchange)
            .is_some_and(|pending| pending.specs().next().is_some())
    }

    /// Whether `symbol` is listed on `exchange` but waits for a bracket read to be tradable.
    pub(super) fn awaits_brackets(&self, exchange: &ExchangeId, symbol: &str) -> bool {
        self.exchange_pending
            .get(exchange)
            .is_some_and(|pending| pending.get(symbol).is_some())
    }

    /// Ruling 7: `exchange`'s registry is the contracts its plugin listed that MochiPrep uses,
    /// the exchange's own pair list, and any pair an agent or a position or open
    /// order on one of its accounts uses. A pair the exchange does not list is left out, so
    /// nothing is sized for it and its agents skip it. Its running feed follows: pairs that joined
    /// are tracked, pairs that left are not. Nothing happens before the plugin has listed.
    ///
    /// Ruling 2: when its listing is partial, a pair whose spec no bracket read has completed is
    /// kept aside as pending instead, so refusals, sizing, agents and the web treat it as not
    /// listed yet; the next connect reads its brackets.
    pub(super) fn refresh_exchange_registry(&mut self, exchange: &ExchangeId) {
        if !self.exchange_listings.contains_key(exchange) {
            return;
        }
        let shown = self.listing_view(exchange);
        self.rebuild_exchange_registry(exchange);
        // The web reads the registry and the pending pairs: a reinstall, a bracket read or a
        // refused connect changes them without any other event.
        if self.listing_view(exchange) != shown {
            self.invalidate(&[Topic::Instruments]);
        }
    }

    /// What the web is shown of `exchange`'s contracts, to see whether a refresh changed it.
    fn listing_view(&self, exchange: &ExchangeId) -> (Vec<InstrumentSpecification>, Vec<String>) {
        let retained = self.retained_paper(exchange);
        let retained = retained.into_iter().map(|spec| spec.symbol).collect();
        (self.known_specs(exchange), retained)
    }

    fn rebuild_exchange_registry(&mut self, exchange: &ExchangeId) {
        let Some(listed) = self.exchange_listings.get(exchange) else {
            return;
        };
        let mut wanted: std::collections::HashSet<String> =
            self.pair_list(exchange).into_iter().collect();
        let (in_use, complete) = self.symbols_in_use(exchange);
        wanted.extend(in_use.iter().cloned());
        // A store read that failed may have hidden a pair an open position needs to size its
        // close. Exits stay possible: every pair already registered stays until a full read.
        if !complete {
            if let Some(old) = self.contract_registry(exchange) {
                wanted.extend(old.specs().map(|spec| spec.symbol.clone()));
            }
            // A pending pair's exit spec is just as needed, so it stays pending the same way.
            if let Some(old) = self.exchange_pending.get(exchange) {
                wanted.extend(old.specs().map(|spec| spec.symbol.clone()));
            }
        }
        let merged = self.merged_brackets(exchange);
        let brackets = Some(&merged);
        let partial = self.partial_listings.contains(exchange);
        let mut registry = Instruments::empty();
        let mut pending = Instruments::empty();
        for spec in listed {
            if wanted.contains(&spec.symbol) {
                let mut spec = spec.clone();
                if let Some(bracket) = brackets.and_then(|b| b.get(&spec.symbol)) {
                    complete_spec(&mut spec, bracket);
                }
                // Ruling 2: a partial listing's pair waits for its brackets, never guessed.
                if partial && incomplete(&spec) {
                    pending.register(spec);
                } else {
                    registry.register(spec);
                }
            }
        }
        // Pending pairs are tracked too: a held position on one needs quotes for its agent's
        // exit or protection. The web's quotes still leave them out (`live_quotes_on`). So is a
        // pair the exchange no longer lists that a paper position or order still uses, for its
        // exit: the paper engine keeps its last spec (see `refresh_paper_market`).
        let held: std::collections::HashSet<String> = self
            .engine
            .market_instruments(exchange)
            .into_iter()
            .flat_map(|registry| registry.specs())
            .map(|spec| spec.symbol.clone())
            .filter(|symbol| !complete || in_use.contains(symbol))
            .collect();
        let before: Vec<String> = self
            .known_specs(exchange)
            .into_iter()
            .map(|spec| spec.symbol)
            .collect();
        if let Some(feed) = self.feeds.other(exchange).map(|feed| feed.feed.clone()) {
            // A plugin's feed follows the built-in pairs unless told otherwise.
            let default = DEFAULT_SYMBOLS.iter().copied();
            for symbol in before.iter().map(String::as_str).chain(default) {
                let kept = registry.get(symbol).is_some()
                    || pending.get(symbol).is_some()
                    || held.contains(symbol);
                if !kept {
                    feed.untrack(symbol);
                }
            }
            for spec in registry.specs().chain(pending.specs()) {
                feed.track(&spec.symbol);
            }
            for symbol in &held {
                feed.track(symbol);
            }
        }
        *self.exchange_instruments.for_exchange_mut(exchange) = registry;
        self.exchange_pending.insert(exchange.clone(), pending);
        self.refresh_paper_market(exchange, &in_use, complete);
    }

    /// Ruling 7: what a connect read of `exchange`'s per-account brackets, kept as the stricter
    /// of every account's, then the registry again with them.
    pub(super) fn note_brackets(
        &mut self,
        exchange: &ExchangeId,
        environment: Environment,
        read: Vec<(String, exchange::Bracket)>,
    ) {
        let known = self
            .exchange_brackets
            .entry((exchange.clone(), environment))
            .or_default();
        for (symbol, bracket) in read {
            let merged = match known.get(&symbol) {
                Some(old) => old.stricter(&bracket),
                None => bracket,
            };
            known.insert(symbol, merged);
        }
        self.save_brackets(exchange);
        self.refresh_exchange_registry(exchange);
    }

    /// The stricter of both environments' brackets, over the ones an earlier session saved, which
    /// the shared registry (and so the web's pair list and paper accounts) is built from.
    pub(super) fn merged_brackets(
        &self,
        exchange: &ExchangeId,
    ) -> std::collections::HashMap<String, exchange::Bracket> {
        let mut merged: std::collections::HashMap<String, exchange::Bracket> = Default::default();
        for environment in [Environment::Demo, Environment::Live] {
            let Some(read) = self.exchange_brackets.get(&(exchange.clone(), environment)) else {
                continue;
            };
            for (symbol, bracket) in read {
                let next = match merged.get(symbol) {
                    Some(old) => old.stricter(bracket),
                    None => bracket.clone(),
                };
                merged.insert(symbol.clone(), next);
            }
        }
        let mut all = self.saved_brackets(exchange);
        all.extend(merged);
        all
    }

    /// The pairs the agents, positions and open orders of `exchange`'s accounts use, and whether
    /// every store read behind them succeeded. A failed read is logged and leaves the set
    /// incomplete, never silently empty.
    fn symbols_in_use(&self, exchange: &ExchangeId) -> (std::collections::HashSet<String>, bool) {
        let mut symbols = std::collections::HashSet::new();
        let mut complete = true;
        let mut read = |what: &str, error: &dyn std::fmt::Display| {
            tracing::warn!(
                exchange = exchange.as_str(),
                "could not read {what} for the registry: {error}"
            );
            complete = false;
        };
        let store = self.engine.store();
        let accounts: Vec<PaperAccount> = match store.list_accounts() {
            Ok(accounts) => accounts,
            Err(error) => {
                read("accounts", &error);
                Vec::new()
            }
        }
        .into_iter()
        .filter(|account| account.market() == *exchange)
        .collect();
        match rows::list_agents(self.connection()) {
            Ok(agents) => {
                for agent in agents {
                    if accounts
                        .iter()
                        .any(|account| account.id == agent.account_id)
                    {
                        symbols.extend(agent.symbols);
                    }
                }
            }
            Err(error) => read("agents", &error),
        }
        for account in &accounts {
            if let Some(session) = self.exchange_session(&account.id) {
                let positions = session.engine.positions();
                symbols.extend(positions.into_iter().map(|p| p.position.symbol));
            }
            match store.list_open_positions(&account.id) {
                Ok(positions) => symbols.extend(positions.into_iter().map(|p| p.symbol)),
                Err(error) => read("open positions", &error),
            }
            match store.list_open_orders(&account.id) {
                Ok(orders) => symbols.extend(orders.into_iter().map(|o| o.symbol)),
                Err(error) => read("open orders", &error),
            }
        }
        // The loaded replay's pairs on this exchange: its accounts are filled by these specs.
        let replayed = lock(&self.replay).markets().into_iter();
        let replayed = replayed.filter(|(market, _)| market == exchange);
        symbols.extend(replayed.map(|(_, symbol)| symbol));
        (symbols, complete)
    }

    /// The live feed whose quotes `exchange`'s engines check orders against. OKX's is
    /// `feeds.okx`, as always. Any other exchange's is its plugin's own feed, started here with
    /// the plugin and kept while that plugin runs; offline, or without a plugin feed, one with no
    /// quotes, so its orders are refused for want of market data and never checked against
    /// another exchange's.
    pub(super) fn exchange_feed(&mut self, exchange: &ExchangeId) -> Arc<dyn LiveFeed> {
        if *exchange == ExchangeId::okx() {
            return self.feeds.okx.clone();
        }
        let name = plugins::display_name(exchange);
        if !self.exchange_feeds_online {
            return Arc::new(NeedsPluginFeed::cannot_start(format!(
                "Live {name} market data is turned off (MOCHIPREP_OFFLINE=1)"
            )));
        }
        let (supervisor, manifest) = match self.plugins.venue(exchange) {
            Ok(plugin) => plugin,
            Err(error) => return Arc::new(NeedsPluginFeed::cannot_start(error.message().into())),
        };
        if let Some(current) = self.feeds.other(exchange) {
            if Arc::ptr_eq(&current.serving, &supervisor) {
                return current.feed.clone();
            }
        }
        self.stop_exchange_feed(exchange);
        // Its quotes go to the web app and the paper engine with their exchange.
        let (senders, (mut quotes, _statuses)) = FeedSenders::new();
        let Some(feed) = plugin_feed::PluginFeed::new(supervisor.clone(), &manifest, &senders)
        else {
            return Arc::new(NeedsPluginFeed::cannot_start(format!(
                "The {name} plugin has no market data"
            )));
        };
        let forward = self.exchange_quotes.clone();
        let id = exchange.clone();
        // Ends once the feed is stopped and dropped, or the runtime is gone.
        tokio::spawn(async move {
            while let Some(quote) = quotes.recv().await {
                if forward.send((id.clone(), quote)).await.is_err() {
                    return;
                }
            }
        });
        let feed: Arc<dyn LiveFeed> = Arc::new(feed);
        // With the pairs waiting for their brackets, as `refresh_exchange_registry` tracks them.
        let mut known = self.known_specs(exchange);
        known.extend(self.retained_paper(exchange));
        for spec in &known {
            feed.track(&spec.symbol);
        }
        for symbol in DEFAULT_SYMBOLS {
            let follows = known.iter().any(|spec| spec.symbol == symbol);
            if !follows && !self.offers_on(exchange, symbol) {
                feed.untrack(symbol);
            }
        }
        feed.start();
        self.feeds.insert(
            exchange.clone(),
            ExchangeFeed {
                feed: feed.clone(),
                serving: supervisor,
            },
        );
        feed
    }

    /// `exchange`'s live feed as [`Self::exchange_feed`] gives it, without starting one.
    #[cfg(feature = "test-seams")]
    pub(super) fn exchange_feed_if_running(
        &self,
        exchange: &ExchangeId,
    ) -> Option<Arc<dyn LiveFeed>> {
        self.feeds.get(exchange)
    }

    /// Stops `exchange`'s feed, before its plugin is shut down, so it never starts that plugin
    /// again.
    pub(super) fn stop_exchange_feed(&mut self, exchange: &ExchangeId) {
        if let Some(old) = self.feeds.remove(exchange) {
            old.feed.stop();
        }
    }

    fn stop_exchange_feeds(&mut self) {
        for feed in self.feeds.drain_others() {
            feed.feed.stop();
        }
    }

    /// The exchange plugins: what is installed, and each one's state.
    pub fn plugins(&self) -> &ExchangePlugins {
        &self.plugins
    }

    /// The exchange's own id for `symbol`, by its plugin's rule; `None` without the plugin.
    pub fn instrument_id(&self, exchange: &ExchangeId, symbol: &str) -> Option<String> {
        self.plugins
            .manifest(exchange)
            .map(|manifest| manifest.instrument_ids.apply(symbol))
    }

    pub fn instruments(&self) -> &[InstrumentSpecification] {
        &self.instruments
    }

    /// Node's `INSTRUMENTS[symbol]`: a built-in or added pair.
    pub fn has_instrument(&self, symbol: &str) -> bool {
        self.instruments.iter().any(|spec| spec.symbol == symbol)
    }

    /// The live feed, for the routes that await it (candles, the OKX instrument list) outside
    /// this task.
    pub fn live(&self) -> Arc<dyn LiveFeed> {
        self.feeds.okx.clone()
    }

    /// `exchange`'s live feed, for the routes that await it: OKX's always, another's while its
    /// plugin runs. Never starts one.
    pub fn live_feed_of(&self, exchange: &ExchangeId) -> Option<Arc<dyn LiveFeed>> {
        self.feeds.get(exchange)
    }

    /// The second half of Node's `addInstrument`, once the spec has come fresh from OKX: saved,
    /// registered, tracked live. For OKX only: every other exchange has its own list.
    pub fn add_instrument(&mut self, spec: InstrumentSpecification) -> Result<(), ApiError> {
        save_instrument(self.connection(), &spec).map_err(|e| self.api_error(e))?;
        let symbol = spec.symbol.clone();
        self.register_instrument(spec);
        self.feeds.okx.track(&symbol);
        self.invalidate(&[Topic::Instruments]);
        Ok(())
    }

    /// Node's `removeInstrument`, refusals in its order, and the built-in pairs too. Positions are Node's `positionsOf`: a
    /// connected exchange account's from its last sync, none for a disconnected one.
    pub fn remove_instrument(&mut self, symbol: &str) -> Result<(), ApiError> {
        if !self.offers(symbol) {
            return Err(ApiError::bad_request(format!(
                "{symbol} is not an added pair"
            )));
        }
        if self.instruments.len() - self.removed_pairs.len() <= 1 {
            return Err(ApiError::bad_request("Keep at least one pair"));
        }
        self.assert_unused_on(&ExchangeId::okx(), symbol)?;
        if self.builtin.contains(&symbol) {
            return self.remove_builtin(symbol);
        }
        delete_instrument(self.connection(), symbol).map_err(|e| self.api_error(e))?;
        self.feeds.okx.untrack(symbol);
        self.unregister_instrument(symbol);
        self.invalidate(&[Topic::Instruments]);
        Ok(())
    }

    /// Refuses when an agent, a position or an open order on one of `exchange`'s accounts uses
    /// `symbol`. The same symbol on another exchange is another pair.
    fn assert_unused_on(&self, exchange: &ExchangeId, symbol: &str) -> Result<(), ApiError> {
        let agents = rows::list_agents(self.connection()).map_err(|e| self.api_error(e))?;
        let store = self.engine.store();
        let accounts = store.list_accounts().map_err(|e| self.api_error(e))?;
        let elsewhere = |id: &str| {
            let account = accounts.iter().find(|account| account.id == id);
            account.is_some_and(|account| account.market() != *exchange)
        };
        if agents
            .iter()
            .any(|agent| !elsewhere(&agent.account_id) && agent.symbols.iter().any(|s| s == symbol))
        {
            return Err(ApiError::bad_request("Agents still use this pair"));
        }
        for account in &accounts {
            if account.market() != *exchange {
                continue;
            }
            let held = if account.venue == AccountVenue::Paper {
                store
                    .list_open_positions(&account.id)
                    .map_err(|e| self.api_error(e))?
                    .iter()
                    .any(|p| p.symbol == symbol)
            } else {
                self.exchange_session(&account.id).is_some_and(|session| {
                    session
                        .engine
                        .positions()
                        .iter()
                        .any(|p| p.position.symbol == symbol)
                })
            };
            if held {
                return Err(ApiError::bad_request(format!(
                    "{} has an open {symbol} position",
                    account.name
                )));
            }
            let orders = store
                .list_open_orders(&account.id)
                .map_err(|e| self.api_error(e))?;
            if orders.iter().any(|o| o.symbol == symbol) {
                return Err(ApiError::bad_request(format!(
                    "{} has open {symbol} orders",
                    account.name
                )));
            }
        }
        Ok(())
    }

    // ---- accounts -------------------------------------------------------------------------

    /// The account, or Node's 404 `Unknown account`.
    pub fn require_account(&self, id: &str) -> Result<PaperAccount, ApiError> {
        self.engine
            .store()
            .get_account(id)
            .map_err(|e| self.api_error(e))?
            .ok_or_else(|| ApiError::not_found("Unknown account"))
    }

    /// Node's `balanceOf`: a read model that never fails for a missing exchange session. A
    /// connected exchange account shows its last synced balance; otherwise it shows its last
    /// equity point, or its initial balance before it has one, as Node does while disconnected.
    pub fn balance_of(&self, account: &PaperAccount) -> Result<AccountBalance, ApiError> {
        if account.venue == AccountVenue::Paper {
            return self
                .engine
                .balance_of(&account.id)
                .map_err(|e| self.api_error(e));
        }
        if let Some(balance) = self
            .exchange_session(&account.id)
            .and_then(|session| session.engine.cached_balance())
        {
            return Ok(balance);
        }
        let point = self
            .engine
            .store()
            .list_equity(&account.id, 1)
            .map_err(|e| self.api_error(e))?
            .pop();
        let equity = point
            .as_ref()
            .map_or_else(|| account.initial_balance.clone(), |p| p.equity.clone());
        Ok(AccountBalance {
            account_id: account.id.clone(),
            initial_balance: account.initial_balance.clone(),
            wallet_balance: point
                .as_ref()
                .map_or_else(|| equity.clone(), |p| p.wallet.clone()),
            available_balance: "0".to_string(),
            used_margin: "0".to_string(),
            order_margin: "0".to_string(),
            equity,
            realized_pnl: "0".to_string(),
            unrealized_pnl: point.map_or_else(|| "0".to_string(), |p| p.unrealized),
            fees_paid: "0".to_string(),
            funding_paid: "0".to_string(),
        })
    }

    /// What each open OKX position has made, as of the last sync, or `None` while the account has
    /// no session.
    pub fn exchange_open_results(
        &self,
        account_id: &str,
    ) -> Option<Vec<mochi_exchange::engine::OpenPositionResult>> {
        self.exchange_session(account_id)
            .map(|session| session.engine.open_results())
    }

    /// `{ ...account, balance }`, in Node's key order.
    pub fn account_view(&self, id: &str) -> Result<serde_json::Value, ApiError> {
        let account = self.require_account(id)?;
        let balance = self.balance_of(&account)?;
        let mut view = serde_json::to_value(&account).map_err(|e| self.api_error(e))?;
        let balance = serde_json::to_value(&balance).map_err(|e| self.api_error(e))?;
        if let serde_json::Value::Object(fields) = &mut view {
            fields.insert("balance".to_string(), balance);
        }
        Ok(view)
    }

    // ---- market ---------------------------------------------------------------------------

    /// A replay account trades only the pairs on its replay: the ones the owner chose for the
    /// recorded history, or the built-in ones on the synthetic tape.
    pub fn assert_tradable(&self, symbol: &str, source: DataSource) -> Result<(), ApiError> {
        if !self.instruments.iter().any(|spec| spec.symbol == symbol) {
            return Err(ApiError::bad_request(format!(
                "{symbol} is not an added pair. Add it in Settings first."
            )));
        }
        if source == DataSource::Replay && !self.replay_history && !self.builtin.contains(&symbol) {
            return Err(ApiError::bad_request(format!(
                "{symbol} has no replay data. Use a Live OKX account."
            )));
        }
        if source == DataSource::Replay {
            self.assert_replay_loaded()?;
            if self.replay_history && !lock(&self.replay).has(symbol) {
                return Err(ApiError::bad_request(format!(
                    "The loaded replay has no {symbol}. Open the replay data and choose it."
                )));
            }
        }
        Ok(())
    }

    /// [`Self::assert_listed_on`], and the owner keeps the pair on that exchange.
    pub fn assert_tradable_on(&self, account: &PaperAccount, symbol: &str) -> Result<(), ApiError> {
        let exchange = account.market();
        if exchange == ExchangeId::okx() {
            self.assert_not_removed(symbol)?;
        }
        self.assert_listed_on(account, symbol)?;
        // The replay's pairs were picked from the list when it was loaded.
        if account.source == DataSource::Replay && exchange != ExchangeId::okx() {
            return Ok(());
        }
        self.assert_offered_on(&exchange, symbol)
    }

    /// A replay account on another exchange trades the loaded replay's pairs of that exchange,
    /// whatever the exchange lists today: the bars are from when it listed them.
    fn assert_replayed_on(&self, exchange: &ExchangeId, symbol: &str) -> Result<(), ApiError> {
        self.assert_replay_loaded()?;
        let replayed = lock(&self.replay).has_on(exchange, symbol);
        let known = self.engine.market_instruments(exchange);
        if replayed && known.is_some_and(|registry| registry.get(symbol).is_some()) {
            return Ok(());
        }
        Err(ApiError::bad_request(format!(
            "The loaded replay has no {} {symbol}. Open the replay data and choose it.",
            plugins::display_name(exchange)
        )))
    }

    /// [`Self::assert_tradable`] for a pair on `account`, checked against the account's own
    /// exchange (ruling 7). A pair another exchange lists is tradable there even when it is not
    /// an added OKX pair, and one it does not list is not. Before that exchange's registry is
    /// known, its pair list is the rule; a paper account waits for the contracts instead.
    fn assert_listed_on(&self, account: &PaperAccount, symbol: &str) -> Result<(), ApiError> {
        let exchange = Self::market_exchange(account);
        if exchange == ExchangeId::okx() {
            return self.assert_tradable(symbol, account.source);
        }
        if account.source == DataSource::Replay {
            return self.assert_replayed_on(&exchange, symbol);
        }
        if self.contract_registry(&exchange).is_none() {
            if account.venue == AccountVenue::Paper {
                return Err(ApiError::bad_request(format!(
                    "{}'s contracts are not loaded yet. Try again in a moment.",
                    plugins::display_name(&exchange)
                )));
            }
            return self.assert_offered_on(&exchange, symbol);
        }
        let environment =
            execution::exchange_of(&account.venue).map(|(_, environment)| environment);
        match self.not_tradable_in(&exchange, environment, symbol) {
            Some(text) => Err(ApiError::bad_request(text)),
            None => Ok(()),
        }
    }

    /// [`Self::assert_tradable_on`] for an order that only reduces a position. A removed pair, or
    /// one waiting for its brackets, can still be exited: exits stay possible, and need no
    /// leverage or margin rate.
    pub fn assert_exit_on(&self, account: &PaperAccount, symbol: &str) -> Result<(), ApiError> {
        if self.awaits_brackets_for(account, symbol) || self.holds_paper(account, symbol) {
            return Ok(());
        }
        self.assert_listed_on(account, symbol)
    }

    /// The latest quote of every offered pair that has one, in registry order.
    pub fn quotes(&self, source: DataSource) -> Vec<Quote> {
        self.instruments
            .iter()
            .filter(|spec| !self.is_removed(&spec.symbol))
            .filter_map(|spec| match source {
                DataSource::Replay => lock(&self.replay).get_quote(&spec.symbol),
                DataSource::Live => self.feeds.okx.get_quote(&spec.symbol),
            })
            .collect()
    }

    /// The latest live quote of every pair in `exchange`'s registry that has one, by symbol: what
    /// a chart of that exchange's accounts shows. None while its feed does not run. OKX's are
    /// [`Self::quotes`].
    pub fn live_quotes_on(&self, exchange: &ExchangeId) -> Vec<Quote> {
        let Some(feed) = self.feeds.get(exchange) else {
            return Vec::new();
        };
        self.offered_on(exchange, self.contract_specs(exchange))
            .iter()
            .filter_map(|spec| feed.get_quote(&spec.symbol))
            .collect()
    }

    /// Replay candles, oldest first. Live candles come from the live feed, awaited by the route.
    pub fn replay_candles(&self, symbol: &str, timeframe: Timeframe, limit: usize) -> Vec<Candle> {
        lock(&self.replay).get_candles(symbol, timeframe, limit)
    }

    /// [`Self::replay_candles`] of another exchange's pair on the loaded replay.
    pub fn replay_candles_on(
        &self,
        exchange: &ExchangeId,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, ApiError> {
        self.assert_replay_loaded()?;
        let replay = lock(&self.replay);
        if !replay.has_on(exchange, symbol) {
            return Err(ApiError::bad_request(format!(
                "The loaded replay has no {} {symbol}. Open the replay data and choose it.",
                plugins::display_name(exchange)
            )));
        }
        Ok(replay.get_candles_on(exchange, symbol, timeframe, limit))
    }

    /// The replay's latest quote of each of another exchange's pairs it plays.
    pub fn replay_quotes_on(&self, exchange: &ExchangeId) -> Vec<Quote> {
        let replay = lock(&self.replay);
        let markets = replay.markets().into_iter();
        let ours = markets.filter(|(market, _)| market == exchange);
        ours.filter_map(|(market, symbol)| replay.get_quote_on(&market, &symbol))
            .collect()
    }

    // ---- read models ----------------------------------------------------------------------

    /// Expose the replay cursor and controls using the feed's current bounds.
    pub fn replay_state(&self) -> ReplayState {
        let replay = lock(&self.replay);
        let start = replay.first_playable_time();
        let end = replay.end_time();
        let now = replay.now();
        // Before bars are loaded there is no clock: no time to show, and nothing played.
        let loaded = replay.is_loaded();
        ReplayState {
            loaded,
            playing: self.clock.playing(),
            speed: self.clock.speed(),
            now: loaded.then_some(now),
            start_time: loaded.then_some(start),
            end_time: loaded.then_some(end),
            at_end: replay.at_end(),
            // Like Math.min(1, Math.max(0, x)), NaN included.
            progress: if loaded {
                ((now - start) as f64 / (end - start) as f64).clamp(0.0, 1.0)
            } else {
                0.0
            },
            downloading: self.replay_download.as_ref().map(|d| d.fraction()),
            load_error: self.replay_error.clone(),
            pairs: (loaded && self.replay_history).then(|| {
                let markets = replay.markets().into_iter();
                markets
                    .map(|(exchange, symbol)| ReplayPair::new(exchange, symbol))
                    .collect()
            }),
        }
    }

    /// REPLAY first, then LIVE, as Node's `feeds()`.
    pub fn feeds(&self) -> Vec<FeedStatus> {
        let replay = FeedStatus {
            source: DataSource::Replay,
            provider: if self.replay_history {
                HISTORY_PROVIDER
            } else {
                REPLAY_PROVIDER
            }
            .to_string(),
            state: FeedState::OfflineReplay,
            last_message_at: Some(lock(&self.replay).now()),
            detail: None,
        };
        vec![replay, self.feeds.okx.status()]
    }

    /// Assemble state from the actor-owned database and feeds without inventing missing data.
    pub fn state(&self) -> Result<StateBody, ApiError> {
        Ok(StateBody {
            vault: self.vault_status()?,
            replay: self.replay_state(),
            feeds: self.feeds(),
            instruments: self.offered(self.instruments.clone()),
        })
    }

    // ---- replay ---------------------------------------------------------------------------

    /// Emits the replay state only when `playing` changes, as Node does. A replay without its
    /// bars cannot play, nor can one whose next dates are downloading: playing the old bars
    /// would save a cursor the new dates then start from. The route refuses both first; this
    /// holds when a load starts between that check and this command.
    pub fn set_playing(&mut self, playing: bool) {
        if playing && (!self.replay_loaded() || self.replay_download.is_some()) {
            return;
        }
        if self.clock.set_playing(playing) {
            self.emit(ServerEvent::Replay {
                state: self.replay_state(),
            });
        }
    }

    /// Update the replay clock, persist its speed, and publish the new control state.
    pub fn set_speed(&mut self, speed: u32) -> Result<(), ApiError> {
        self.clock.set_speed(speed);
        set_setting(self.connection(), "replay.speed", &speed).map_err(|e| self.api_error(e))?;
        self.emit(ServerEvent::Replay {
            state: self.replay_state(),
        });
        Ok(())
    }

    /// Pauses the tape and says why: `Replay stopped: <message>`, secrets removed.
    fn stop_replay_with(&mut self, message: &str) {
        self.set_playing(false);
        let message = format!("Replay stopped: {}", self.redact(message));
        self.emit(ServerEvent::Toast {
            level: ToastLevel::Error,
            message,
        });
    }

    /// An equity point for every paper account on `source`.
    fn record_equity(&mut self, source: DataSource) -> Result<(), EngineError> {
        for account in self.engine.store().list_accounts()? {
            if account.source == source && account.venue == AccountVenue::Paper {
                self.engine.record_equity(&account.id)?;
            }
        }
        Ok(())
    }

    // ---- live -----------------------------------------------------------------------------

    /// Every live quote reaches the engine (resting orders, liquidation, funding), then the
    /// subscribers.
    fn on_live_quote(&mut self, quote: Quote) {
        let result = self.engine.on_quote(&quote);
        self.handle_engine_events();
        if let Err(error) = result {
            // Node lets this throw out of the WebSocket handler. Here the quote still goes out
            // for display, and the next quote tries again.
            tracing::warn!(error = %self.redact(&error.to_string()), "live quote failed in the paper engine");
        }
        self.events.emit_live_quote(quote);
    }

    /// The rest of the live tick, after any exchange sync: agent scheduling each second, and
    /// equity sampling on its own 60 s cadence.
    pub(super) fn after_live_sync(&mut self) {
        if let Err(error) = self.tick_agents(DataSource::Live) {
            self.emit(ServerEvent::Toast {
                level: ToastLevel::Error,
                message: self.redact(error.message()),
            });
        }
        let now = Instant::now();
        if self
            .last_live_equity_at
            .is_some_and(|at| now - at < LIVE_EQUITY_EVERY)
        {
            return;
        }
        self.last_live_equity_at = Some(now);
        match self.record_equity(DataSource::Live) {
            Ok(()) => self.invalidate(&[Topic::Arena]),
            Err(error) => {
                let message = self.redact(&error.to_string());
                self.emit(ServerEvent::Toast {
                    level: ToastLevel::Error,
                    message,
                });
            }
        }
    }

    /// Puts the runtime back in a usable state after work panicked: the engine's queued events
    /// belong to a rolled-back transaction, so they are discarded. An asynchronous replay
    /// batch survives unrelated command failures and must keep blocking timer credit.
    fn recover_from_panic(&mut self, panic: &(dyn std::any::Any + Send)) {
        self.engine.discard_queued_events();
        lock(&self.engine_events).clear();
        if self.replay_batch.is_none() {
            self.clock.end_batch();
        }
        let text = match (panic.downcast_ref::<&str>(), panic.downcast_ref::<String>()) {
            (Some(text), _) => text.to_string(),
            (_, Some(text)) => text.clone(),
            _ => "a panic without a message".to_string(),
        };
        tracing::error!(error = %self.redact(&text), "runtime work panicked; carrying on");
    }

    /// Starts a batch without ending it, so a test can panic in the middle of one.
    #[doc(hidden)]
    pub fn begin_batch_for_test(&mut self) {
        self.clock.begin_batch();
    }

    // ---- engine events --------------------------------------------------------------------

    /// Node's `onEngineEvent`: anything the engine changed makes the web app refetch, and a
    /// liquidation also gets a toast.
    fn handle_engine_events(&mut self) {
        let events = std::mem::take(&mut *lock(&self.engine_events));
        for event in events {
            if let Some(log) = &self.operation_logs {
                match &event {
                    EngineEvent::Fill { .. } => log.record(format_args!("paper fill")),
                    EngineEvent::Liquidation { .. } => {
                        log.record(format_args!("paper liquidation"))
                    }
                    EngineEvent::Funding { .. } => {
                        log.record(format_args!("paper funding applied"))
                    }
                    EngineEvent::Order { order } => {
                        log.record(format_args!("paper order -> {:?}", order.status))
                    }
                }
            }
            self.invalidate(&[
                Topic::Accounts,
                Topic::Orders,
                Topic::Positions,
                Topic::Arena,
            ]);
            if let EngineEvent::Liquidation { position } = event {
                let _ = self.pause_account_agents(&position.account_id, "Paused after liquidation");
                let name = match self.engine.store().get_account(&position.account_id) {
                    Ok(Some(account)) => account.name,
                    _ => "Account".to_string(),
                };
                let side = match position.side {
                    PositionSide::Long => "LONG",
                    PositionSide::Short => "SHORT",
                };
                self.emit(ServerEvent::Toast {
                    level: ToastLevel::Error,
                    message: format!(
                        "{name}: {side} {} was liquidated (simulated)",
                        position.symbol
                    ),
                });
            }
        }
    }
}

/// What woke the runtime task.
enum Wake {
    Command(Command),
    /// Every handle is gone.
    HandlesDropped,
    ReplayTick,
    FlushInvalidate,
    LiveQuote(Quote),
    LiveFeedClosed,
    LiveStatus(FeedStatus),
    LiveStatusesClosed,
    /// Another exchange's live quote.
    ExchangeQuote(ExchangeId, Quote),
    LiveTick,
    Agent(Box<agent_cycle::Completion>),
    /// Network work done; what it returned runs on the task.
    Task(Command),
}

/// What the live feed sends the runtime task.
struct LiveChannels {
    quotes: Option<mpsc::Receiver<Quote>>,
    statuses: Option<mpsc::UnboundedReceiver<FeedStatus>>,
    /// Other exchanges' quotes, with their exchange. The runtime keeps a sender, so this never
    /// closes while it runs.
    exchange_quotes: mpsc::Receiver<(ExchangeId, Quote)>,
}

/// The runtime task: handles one thing at a time until shut down.
async fn run(mut runtime: Runtime, mut inbox: mpsc::Receiver<Command>, mut live: LiveChannels) {
    // The first tick is one second away, like setInterval's.
    let mut live_tick = interval_at(Instant::now() + LIVE_TICK, LIVE_TICK);
    live_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let flush_at = runtime.events.flush_at();
        let wake = tokio::select! {
            command = inbox.recv() => match command {
                Some(command) => Wake::Command(command),
                None => Wake::HandlesDropped,
            },
            () = runtime.clock.next_tick() => Wake::ReplayTick,
            () = sleep_until_some(flush_at) => Wake::FlushInvalidate,
            quote = next_quote(&mut live.quotes) => match quote {
                Some(quote) => Wake::LiveQuote(quote),
                None => Wake::LiveFeedClosed,
            },
            status = next_status(&mut live.statuses) => match status {
                Some(status) => Wake::LiveStatus(status),
                None => Wake::LiveStatusesClosed,
            },
            Some((exchange, quote)) = live.exchange_quotes.recv() => Wake::ExchangeQuote(exchange, quote),
            _ = live_tick.tick() => Wake::LiveTick,
            Some(completion) = futures_util::StreamExt::next(&mut runtime.agents.pending), if !runtime.agents.pending.is_empty() => Wake::Agent(Box::new(completion)),
            Some(work) = futures_util::StreamExt::next(&mut runtime.tasks), if !runtime.tasks.is_empty() => Wake::Task(work),
        };
        let cycle = match &wake {
            Wake::Agent(completion) => Some(completion.identity()),
            _ => None,
        };
        let work: Box<dyn FnOnce(&mut Runtime)> = match wake {
            Wake::HandlesDropped => break,
            Wake::LiveFeedClosed => {
                live.quotes = None;
                continue;
            }
            Wake::LiveStatusesClosed => {
                live.statuses = None;
                continue;
            }
            Wake::Command(command) => command,
            Wake::ReplayTick => Box::new(Runtime::on_replay_tick),
            Wake::FlushInvalidate => Box::new(|runtime| runtime.events.flush_invalidate()),
            Wake::LiveQuote(quote) => Box::new(move |runtime| runtime.on_live_quote(quote)),
            // Node's `live.onStatus((status) => this.emit({ type: 'feed', status }))`.
            Wake::LiveStatus(status) => {
                Box::new(move |runtime| runtime.emit(ServerEvent::Feed { status }))
            }
            Wake::ExchangeQuote(exchange, quote) => {
                Box::new(move |runtime| runtime.on_exchange_quote(exchange, quote))
            }
            Wake::LiveTick => Box::new(Runtime::live_tick),
            Wake::Agent(completion) => Box::new(move |r| r.complete_cycle(*completion)),
            Wake::Task(work) => work,
        };
        // A panic fails only this piece of work, as a thrown error fails one request in Node;
        // the task, and with it live paper trading, carries on. Unwind safety: the store rolls
        // its transaction back while unwinding, and `recover_from_panic` clears the rest.
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| work(&mut runtime))) {
            // The completion owns the reply and is dropped on unwind. Release only its
            // matching cycle so the replay barrier and later requests cannot be stranded.
            runtime.recover_from_panic(panic.as_ref());
            if let Some((id, token)) = cycle {
                if runtime.agents.active.get(&id) == Some(&token) {
                    let settled = catch_unwind(AssertUnwindSafe(|| runtime.abandon_cycle(&id)));
                    if let Err(panic) = settled {
                        runtime.recover_from_panic(panic.as_ref());
                    }
                }
            }
        }
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| runtime.pump_replay())) {
            runtime.recover_from_panic(panic.as_ref());
        }
        if let Some(done) = runtime.stopping.take() {
            // Node's `stop()`: pause, stop the live feed, and drop pending timers. Dropping the
            // runtime closes the database before `shutdown` returns.
            runtime.set_playing(false);
            runtime.feeds.okx.stop();
            runtime.stop_exchange_feeds();
            runtime.drain_unsent_orders_for_shutdown();
            // Mark shutdown before dropping pending reply senders.
            inbox.close();
            drop(runtime);
            let _ = done.send(());
            return;
        }
    }
    runtime.set_playing(false);
    runtime.feeds.okx.stop();
    runtime.stop_exchange_feeds();
}

/// Disable an optional select branch by waiting forever when no deadline exists.
async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Disable quote polling when no live receiver exists.
async fn next_quote(quotes: &mut Option<mpsc::Receiver<Quote>>) -> Option<Quote> {
    match quotes {
        Some(quotes) => quotes.recv().await,
        None => std::future::pending().await,
    }
}

/// Disable status polling when no live receiver exists.
async fn next_status(
    statuses: &mut Option<mpsc::UnboundedReceiver<FeedStatus>>,
) -> Option<FeedStatus> {
    match statuses {
        Some(statuses) => statuses.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(symbol: &str) -> InstrumentSpecification {
        let mut spec = default_instrument("SOLUSDT").expect("a default pair");
        spec.symbol = symbol.to_string();
        spec
    }

    /// Another exchange's registry has no order of its own, so its specs come by symbol.
    #[test]
    fn other_exchanges_specs_come_by_symbol() {
        let mut registry = Instruments::empty();
        for symbol in ["XRPUSDT", "ADAUSDT", "DOGEUSDT"] {
            registry.register(spec(symbol));
        }
        let symbols: Vec<_> = ordered_specs(&registry, None)
            .into_iter()
            .map(|spec| spec.symbol)
            .collect();
        assert_eq!(symbols, ["ADAUSDT", "DOGEUSDT", "XRPUSDT"]);
        // With an order, that order, and only the pairs the registry holds.
        let order = [spec("XRPUSDT"), spec("BTCUSDT"), spec("ADAUSDT")];
        let symbols: Vec<_> = ordered_specs(&registry, Some(&order))
            .into_iter()
            .map(|spec| spec.symbol)
            .collect();
        assert_eq!(symbols, ["XRPUSDT", "ADAUSDT"]);
    }
}
