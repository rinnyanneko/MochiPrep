//! The exchange plugins the runtime reaches exchanges through: one [`Supervisor`] per installed
//! and approved plugin, started the first time something needs it. Trading sessions and the OKX
//! market feed of one exchange share its plugin process.
//!
//! Which plugins run comes from the owner's records (`exchange_plugins`) and the files under the
//! plugins folder, read when the runtime starts and again for the exchange the owner installs,
//! approves, removes or retries a plugin of. A plugin's key comes from its record, never from
//! the files, and its files are checked again before every start.
//!
//! Installing over a plugin or removing it first disarms and disconnects every account of its
//! exchange and stops its process, then changes the files: Windows cannot replace or delete a
//! running executable. A third-party package waits in memory, for at most ten minutes, until the
//! owner types `TRUST <KEYID>`; an official one, or an update signed by the key the owner already
//! approved, installs at once.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Bytes;
use mochi_core::paper::PaperStore;
use mochi_domain::{ExchangeId, Topic};
use mochi_plugin_host::install::InstallerOf;
use mochi_plugin_host::package::{
    key_id, safe_id, same_key, PackageError, PackageOf, PackagedManifest, Trust, VerifiedPackage,
    VerifiedPackageOf,
};
use mochi_plugin_host::{
    InstalledPlugin, InstalledTrust, Installer, PluginSource, PluginState, Redact, RestartPolicy,
    SetAside, Supervisor,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_store::{key_line, PluginRecord, StoreError};
use rusqlite::Connection;
use serde::Serialize;
use tokio::time::Instant;

use super::execution::{exchange_of, WeakRuntimeHandle};
use super::live_feed::{LiveFeed, NeedsPluginFeed, SwitchFeed};
use super::plugin_feed::{FeedSenders, PluginFeed};
use super::redact::redact_secrets;
use super::{internal_error, unix_ms, Runtime, RuntimeHandle};
use crate::error::ApiError;

/// How long a third-party upload waits for the owner's approval.
const PENDING_FOR: Duration = Duration::from_secs(10 * 60);
/// Uploads waiting at once; another one drops the oldest. Each can be 64 MiB.
const MAX_PENDING: usize = 3;
/// How long a retry waits for the plugin to start before it answers with the state it is in:
/// longer than the plugin's handshake.
const RETRY_WAIT: Duration = Duration::from_secs(15);
/// How long another exchange's plugin keeps running once nothing uses it (ruling 13). OKX's
/// plugin is never stopped for this: its feed serves the paper engine whenever online.
pub(super) const IDLE_SHUTDOWN: Duration = Duration::from_secs(60);
/// How long a connect or retry waits for an idle stop of its plugin to end before it is refused,
/// to be tried again. A stop takes far less: it ends the plugin's link.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// How texts name an exchange: OKX, Bybit and Binance are spelled as their owners do, any other
/// by its id. Fixed here rather than read from a manifest, since a missing plugin has none.
pub fn display_name(exchange: &ExchangeId) -> String {
    match exchange.as_str() {
        "okx" => "OKX".to_string(),
        "bybit" => "Bybit".to_string(),
        "binance" => "Binance".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

/// "An" or "A" before an exchange's display name, by its first letter: "An OKX", "A Bybit".
pub fn article(name: &str) -> &'static str {
    match name.chars().next().map(|c| c.to_ascii_uppercase()) {
        Some('A' | 'E' | 'I' | 'O' | 'U') => "An",
        _ => "A",
    }
}

/// What an exchange without its plugin says.
pub fn needs_plugin(exchange: &ExchangeId) -> String {
    format!(
        "Needs the {} plugin. Install it in Settings > Exchanges.",
        display_name(exchange)
    )
}

/// One exchange's plugin, as the owner would be shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    /// No installed and approved plugin for this exchange.
    NotInstalled,
    /// Installed, but its files did not pass their check.
    Invalid {
        problem: String,
    },
    Stopped,
    Starting,
    Running,
    /// Stopped too often; not restarted until the owner retries.
    Crashed {
        problem: String,
    },
}

impl From<PluginState> for PluginStatus {
    fn from(state: PluginState) -> Self {
        match state {
            PluginState::Stopped => PluginStatus::Stopped,
            PluginState::Starting => PluginStatus::Starting,
            PluginState::Running => PluginStatus::Running,
            PluginState::Crashed { text } => PluginStatus::Crashed { problem: text },
            PluginState::Invalid { text } => PluginStatus::Invalid { problem: text },
        }
    }
}

impl PluginStatus {
    /// The state as the API names it.
    fn name(&self) -> &'static str {
        match self {
            PluginStatus::NotInstalled => "missing",
            PluginStatus::Invalid { .. } => "invalid",
            PluginStatus::Stopped => "stopped",
            PluginStatus::Starting => "starting",
            PluginStatus::Running => "running",
            PluginStatus::Crashed { .. } => "crashed",
        }
    }

    fn problem(&self) -> Option<&str> {
        match self {
            PluginStatus::Invalid { problem } | PluginStatus::Crashed { problem } => Some(problem),
            _ => None,
        }
    }
}

/// An exchange's plugin state in `ExchangeStatus`: `missing`, `invalid`, `stopped`, `starting`,
/// `running` or `crashed`, with why when it cannot run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginStateView {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One installed plugin in `GET /api/exchange-plugins`. `publisherKey` is the key line itself:
/// a minisign key id is whatever its publisher chose, so only the whole key identifies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub official: bool,
    pub key_id: String,
    pub publisher_key: String,
    /// `stopped`, `starting`, `running`, `crashed` or `invalid`.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// What the catalog offers in its place. Only `GET /api/exchange-plugins` fills it in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<PluginUpdateView>,
    /// What the web UI builds its connect dialog and hides unsupported controls from. Absent
    /// when the plugin's manifest cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect: Option<PluginConnectView>,
}

/// An official version to install over the installed one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginUpdateView {
    pub version: String,
    /// The installed one cannot run in this build, so the offer may be an older version.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reinstall: bool,
}

/// The parts of a plugin's manifest the web UI needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginConnectView {
    /// `demo` and `live`.
    pub environments: Vec<mochi_domain::Environment>,
    pub credential_fields: Vec<mochi_plugin_protocol::manifest::CredentialField>,
    /// The exchange can hold a trailing stop for us (`native_protection.trailing`).
    pub trailing_stop: bool,
    /// Its trailing stop can take a spread, not only a ratio (`native_protection.trailing_spread`).
    /// Left out when true, so OKX's and Bybit's lists stay exactly as they were.
    #[serde(skip_serializing_if = "is_true")]
    pub trailing_spread: bool,
    /// It holds several trailing stops on one position (`native_protection.trailing_stages`). Left
    /// out when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub trailing_stages: bool,
    /// The exchange holds an entry's stop from its first fill (`attached_protection`). False where
    /// the stop is placed after the fill, so the web can say a new position is briefly
    /// unprotected. Left out when true, as above.
    #[serde(skip_serializing_if = "is_true")]
    pub attached_protection: bool,
}

fn is_true(value: &bool) -> bool {
    *value
}

impl PluginConnectView {
    fn of(manifest: &Manifest) -> Self {
        Self {
            environments: manifest.environments.clone(),
            credential_fields: manifest.credential_fields.clone(),
            trailing_stop: manifest.capabilities.native_protection.trailing,
            trailing_spread: manifest.capabilities.native_protection.trailing_spread,
            trailing_stages: manifest.capabilities.native_protection.trailing_stages,
            attached_protection: manifest.capabilities.attached_protection,
        }
    }
}

/// An exchange the owner has accounts on but no plugin for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeededPluginView {
    pub id: String,
    pub name: String,
    /// Why its install from the catalog failed, at startup or when the owner asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A plugin the official catalog offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
}

/// The official catalog (`runtime/catalog.rs`): what it offers this computer, or why it could not
/// be read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogView {
    pub available: Vec<CatalogEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `GET /api/exchange-plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginListView {
    pub installed: Vec<InstalledPluginView>,
    pub needed: Vec<NeededPluginView>,
    pub catalog: CatalogView,
}

/// A third-party upload waiting for the owner's `TRUST <KEYID>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPluginView {
    pub token: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub key_id: String,
    pub publisher_key: String,
    /// The hosts the plugin says it talks to.
    pub domains: Vec<String>,
}

/// What an upload led to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginUpload {
    Installed(InstalledPluginView),
    Pending(PendingPluginView),
}

/// The ids whose files are being changed, until what is installed now is recorded with them
/// taken out: after a crash, it tells whether a change was done.
const CHANGING_SETTING: &str = "exchange_plugins_changing";

pub(super) fn unrecorded_changes(conn: &Connection) -> Result<Vec<String>, StoreError> {
    unrecorded_in(conn, CHANGING_SETTING)
}

/// The ids kept under `setting`, which each kind of plugin has its own of.
pub(super) fn unrecorded_in(conn: &Connection, setting: &str) -> Result<Vec<String>, StoreError> {
    Ok(mochi_store::get_setting(conn, setting)?.unwrap_or_default())
}

pub(super) fn set_unrecorded_in(
    conn: &Connection,
    setting: &str,
    id: &str,
    unrecorded: bool,
) -> Result<(), StoreError> {
    let mut ids = unrecorded_in(conn, setting)?;
    ids.retain(|other| other != id);
    if unrecorded {
        ids.push(id.to_string());
    }
    mochi_store::set_setting(conn, setting, &ids)
}

/// An official plugin this build does not take as official.
pub(super) const UNACCEPTED_KEY: &str =
    "It is signed with a key this version of MochiPrep does not accept. Install MochiPrep's \
     own plugin again.";

/// One recorded plugin, read from its files under the record's trust. `None` when the record
/// does not let it run (turned off, or a key the owner has not approved) or it has no files.
/// The files of the record's own version are used; another version alone is invalid.
fn load(
    installer: &Arc<Installer>,
    record: &PluginRecord,
    installed: &[InstalledPlugin],
) -> Option<Slot> {
    if !record.enabled || record.needs_approval() {
        return None;
    }
    let mut same_id = installed.iter().filter(|plugin| plugin.id == record.id);
    let files = match same_id
        .clone()
        .find(|plugin| plugin.version == record.version)
    {
        Some(files) => files,
        None => {
            let other = same_id.next_back()?;
            return Some(Slot::Invalid(format!(
                "Version {} is installed, but {} was approved",
                other.version, record.version
            )));
        }
    };
    // A plugin from a Dev build after a switch to Stable, say.
    if record.official && !installer.is_official_key(&record.publisher_key) {
        return Some(Slot::Invalid(UNACCEPTED_KEY.into()));
    }
    // Always the recorded key itself: with two official keys, files signed by the other one are
    // not the plugin the owner installed.
    let trust = InstalledTrust::Publisher(record.publisher_key.clone());
    Some(match installer.verified_manifest(files, trust.as_trust()) {
        Ok(manifest) => Slot::Ready(Box::new(Plugin {
            source: PluginSource::Installed {
                installer: installer.clone(),
                id: record.id.clone(),
                version: record.version.clone(),
                trust,
                manifest: Box::new(manifest.clone()),
            },
            manifest,
            supervisor: OnceLock::new(),
        })),
        Err(error) => Slot::Invalid(error.to_string()),
    })
}

struct Plugin {
    /// The signed manifest, checked when the plugin was loaded; a start whose files carry
    /// another is refused.
    manifest: Manifest,
    source: PluginSource,
    supervisor: OnceLock<Arc<Supervisor>>,
}

enum Slot {
    Ready(Box<Plugin>),
    /// Its files failed their check when it was loaded, for this reason.
    Invalid(String),
}

pub struct ExchangePlugins {
    plugins: HashMap<ExchangeId, Slot>,
    /// `None`: no plugins folder, so nothing can be installed.
    installer: Option<Arc<Installer>>,
    redact: Redact,
    /// Tests' in-process plugins, run in place of an installed plugin's executable once its
    /// record and files have passed their check.
    #[cfg(feature = "test-seams")]
    installed_sources: HashMap<ExchangeId, PluginSource>,
}

impl ExchangePlugins {
    /// The plugins the owner installed and approved under `installer`. Each manifest's
    /// signature is checked under the record's key now; the executable is hashed only before
    /// each start, off the async workers. One that fails is kept as invalid, with the reason,
    /// and never started.
    ///
    /// `unrecorded`: the ids the last run began to change and recorded nothing for.
    pub fn new(
        installer: Option<Arc<Installer>>,
        records: &[PluginRecord],
        unrecorded: &[String],
    ) -> Self {
        let mut plugins = ExchangePlugins {
            plugins: HashMap::new(),
            installer,
            // The link masks each session's credentials itself; this catches key shapes.
            redact: Arc::new(|text: &str| redact_secrets(text, std::iter::empty::<&str>())),
            #[cfg(feature = "test-seams")]
            installed_sources: HashMap::new(),
        };
        if let Some(installer) = plugins.installer.clone() {
            let installed = installer.installed();
            for record in records {
                plugins.load_record(&installer, record, &installed);
                plugins.settle(&installer, record, unrecorded.contains(&record.id));
            }
        }
        plugins
    }

    /// Ends a change the last run did not finish: the files it set aside come back when the
    /// change was `unrecorded`, or those in their place are not the recorded plugin's. Whether
    /// this build may run the recorded plugin does not matter: another build may.
    fn settle(&mut self, installer: &Arc<Installer>, record: &PluginRecord, unrecorded: bool) {
        let Some(left) = installer.left_aside(&record.id) else {
            return;
        };
        let in_place = installer.holds(&record.id, &record.version, &record.publisher_key);
        left.finish(!unrecorded && in_place);
        self.reload(record);
    }

    fn load_record(
        &mut self,
        installer: &Arc<Installer>,
        record: &PluginRecord,
        installed: &[InstalledPlugin],
    ) {
        let Some(exchange) = ExchangeId::new(&record.id) else {
            return;
        };
        #[allow(unused_mut)]
        let mut slot = load(installer, record, installed);
        #[cfg(feature = "test-seams")]
        if let (Some(Slot::Ready(plugin)), Some(source)) =
            (&mut slot, self.installed_sources.get(&exchange))
        {
            plugin.source = source.clone();
        }
        match slot {
            Some(slot) => self.plugins.insert(exchange, slot),
            None => self.plugins.remove(&exchange),
        };
    }

    /// Reads `record`'s plugin from its files again, in place of what its exchange had. The
    /// plugin it replaces must have been taken out and shut down first ([`Self::take`]).
    pub fn reload(&mut self, record: &PluginRecord) {
        if let Some(installer) = self.installer.clone() {
            let installed = installer.installed();
            self.load_record(&installer, record, &installed);
        }
    }

    /// Takes `exchange`'s plugin out, so nothing new trades or feeds through it. Returns its
    /// supervisor when it was ever started, to be shut down.
    pub fn take(&mut self, exchange: &ExchangeId) -> Option<Arc<Supervisor>> {
        match self.plugins.remove(exchange)? {
            Slot::Ready(plugin) => plugin.supervisor.into_inner(),
            Slot::Invalid(_) => None,
        }
    }

    /// The folder plugins are installed into, when there is one.
    pub fn installer(&self) -> Option<Arc<Installer>> {
        self.installer.clone()
    }

    /// Whether `exchange` has a plugin that passed its check when it was loaded.
    fn is_ready(&self, exchange: &ExchangeId) -> bool {
        matches!(self.plugins.get(exchange), Some(Slot::Ready(_)))
    }

    /// A test's plugin for `exchange`, run in this process with `manifest` as its signed one.
    #[cfg(feature = "test-seams")]
    pub fn set_override(&mut self, exchange: ExchangeId, source: PluginSource, manifest: Manifest) {
        let plugin = Plugin {
            manifest,
            source,
            supervisor: OnceLock::new(),
        };
        self.plugins.insert(exchange, Slot::Ready(Box::new(plugin)));
    }

    /// A test's plugin for `exchange`, run in this process whenever an installed plugin of it
    /// is loaded, with the installed plugin's manifest.
    #[cfg(feature = "test-seams")]
    pub fn set_installed_source(&mut self, exchange: ExchangeId, source: PluginSource) {
        self.installed_sources.insert(exchange, source);
    }

    /// The plugin to trade `exchange` through, with its manifest. Nothing is started yet.
    pub fn venue(&self, exchange: &ExchangeId) -> Result<(Arc<Supervisor>, Manifest), ApiError> {
        match self.plugins.get(exchange) {
            None => Err(ApiError::bad_request(needs_plugin(exchange))),
            Some(Slot::Invalid(problem)) => Err(ApiError::bad_request(format!(
                "The {} plugin cannot start: {problem}",
                display_name(exchange)
            ))),
            Some(Slot::Ready(plugin)) => {
                let supervisor = plugin.supervisor.get_or_init(|| {
                    Arc::new(Supervisor::new(
                        plugin.source.clone(),
                        self.redact.clone(),
                        RestartPolicy::default(),
                    ))
                });
                Ok((supervisor.clone(), plugin.manifest.clone()))
            }
        }
    }

    /// Whether `supervisor` is still the one `exchange`'s plugin runs through. A plugin replaced
    /// or removed meanwhile gets a new one, so a connect that read through the old one is stale.
    pub(super) fn is_current(&self, exchange: &ExchangeId, supervisor: &Arc<Supervisor>) -> bool {
        match self.plugins.get(exchange) {
            Some(Slot::Ready(plugin)) => plugin
                .supervisor
                .get()
                .is_some_and(|current| Arc::ptr_eq(current, supervisor)),
            _ => false,
        }
    }

    /// Every plugin that was ever started, by exchange, with its supervisor.
    pub(super) fn started(&self) -> Vec<(ExchangeId, Arc<Supervisor>)> {
        self.plugins
            .iter()
            .filter_map(|(exchange, slot)| match slot {
                Slot::Ready(plugin) => plugin
                    .supervisor
                    .get()
                    .map(|supervisor| (exchange.clone(), supervisor.clone())),
                Slot::Invalid(_) => None,
            })
            .collect()
    }

    /// The exchanges other than OKX whose plugin can run, by id.
    pub(super) fn installed_others(&self) -> Vec<ExchangeId> {
        let mut exchanges: Vec<ExchangeId> = self
            .plugins
            .iter()
            .filter(|(_, slot)| matches!(slot, Slot::Ready(_)))
            .map(|(exchange, _)| exchange.clone())
            .filter(|exchange| *exchange != ExchangeId::okx())
            .collect();
        exchanges.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        exchanges
    }

    /// The manifest of `exchange`'s plugin, when one can run.
    pub fn manifest(&self, exchange: &ExchangeId) -> Option<&Manifest> {
        match self.plugins.get(exchange)? {
            Slot::Ready(plugin) => Some(&plugin.manifest),
            Slot::Invalid(_) => None,
        }
    }

    pub fn state(&self, exchange: &ExchangeId) -> PluginStatus {
        match self.plugins.get(exchange) {
            None => PluginStatus::NotInstalled,
            Some(Slot::Invalid(problem)) => PluginStatus::Invalid {
                problem: problem.clone(),
            },
            Some(Slot::Ready(plugin)) => plugin
                .supervisor
                .get()
                .map_or(PluginStatus::Stopped, |supervisor| {
                    supervisor.state().into()
                }),
        }
    }
}

// ---- the live feed ---------------------------------------------------------------------------

/// The live feed while it comes from the OKX plugin: replaced when the plugin is installed,
/// retried or removed, so no restart is needed.
pub(super) struct LiveSwitch {
    pub feed: Arc<SwitchFeed>,
    pub senders: FeedSenders,
    /// The plugin the current feed runs on; `None` while it says why there is none.
    pub serving: Option<Arc<Supervisor>>,
}

/// OKX's live feed as its plugin stands: the plugin's own, with the supervisor it runs on, or one
/// that says why there is none.
pub(super) fn okx_feed(
    plugins: &ExchangePlugins,
    senders: &FeedSenders,
) -> (Arc<dyn LiveFeed>, Option<Arc<Supervisor>>) {
    let okx = ExchangeId::okx();
    match plugins.venue(&okx) {
        Ok((supervisor, manifest)) => match PluginFeed::new(supervisor.clone(), &manifest, senders)
        {
            Some(feed) => (Arc::new(feed), Some(supervisor)),
            None => (Arc::new(NeedsPluginFeed::missing()), None),
        },
        // Installed but broken: say why, not that it is missing.
        Err(error) if plugins.state(&okx) != PluginStatus::NotInstalled => (
            Arc::new(NeedsPluginFeed::cannot_start(error.message().to_string())),
            None,
        ),
        Err(_) => (Arc::new(NeedsPluginFeed::missing()), None),
    }
}

// ---- idle shutdown ---------------------------------------------------------------------------

impl Runtime {
    /// Whether anything uses `exchange`'s plugin now: a session of one of its accounts, whose
    /// engine trades through it and checks orders against its quotes, a live paper account, whose
    /// prices are its quotes, or a connect under way.
    fn plugin_in_use(&self, exchange: &ExchangeId) -> bool {
        self.exchanges
            .values()
            .any(|session| session.exchange == *exchange)
            || self.connecting.get(exchange).is_some_and(|n| *n > 0)
            // An unreadable account list is no proof that no paper account needs it.
            || self
                .paper_markets()
                .map_or(true, |markets| markets.contains(exchange))
    }

    /// A connect to `exchange` began (`true`) or ended. While one is under way its plugin is in
    /// use; once the last ends, its idle time counts from then.
    pub(super) fn note_connecting(&mut self, exchange: &ExchangeId, began: bool) {
        let count = self.connecting.entry(exchange.clone()).or_default();
        if began {
            *count += 1;
        } else {
            *count = count.saturating_sub(1);
        }
        self.plugin_idle_since.remove(exchange);
    }

    /// Ruling 13, on every live tick: another exchange's plugin that has run unused for
    /// `idle_shutdown` is stopped, its feed first so that feed never starts it again. The next
    /// connect, unlock reconnect or install starts both anew. OKX's plugin keeps running.
    pub(super) fn stop_idle_plugins(&mut self) {
        let now = Instant::now();
        for (exchange, supervisor) in self.plugins.started() {
            if exchange == ExchangeId::okx() {
                continue;
            }
            // Only a running plugin can be stopped: `Supervisor::stop` leaves one that is still
            // starting alone, so its idle time starts once it runs.
            let running = supervisor.state() == PluginState::Running;
            if !running
                || self.plugins_changing.contains(&exchange)
                || self.plugins_stopping.contains_key(&exchange)
                || self.plugin_in_use(&exchange)
            {
                self.plugin_idle_since.remove(&exchange);
                continue;
            }
            let since = *self
                .plugin_idle_since
                .entry(exchange.clone())
                .or_insert(now);
            if now.duration_since(since) < self.idle_shutdown {
                continue;
            }
            self.plugin_idle_since.remove(&exchange);
            let Some(runtime) = self.handle.clone() else {
                continue;
            };
            // Checked again on the task right before the stop, so a connect or install that began
            // since this tick keeps the plugin. In that same step the stop is reserved, so a
            // connect or retry arriving before it is done waits for it instead of starting this
            // supervisor's plugin only to have it stopped; and the feed stops, before the plugin,
            // so it never starts the plugin again.
            tokio::spawn(async move {
                // The reservation is this task's own channel. Its guard exists before the step
                // that reserves, so however this task ends (the step's answer lost to a panic
                // after the reservation, an error, a cancelled task) the reservation is cleared,
                // and only if it is still this one.
                let (reservation, token) = tokio::sync::watch::channel(());
                let _stopping = Stopping {
                    runtime: runtime.clone(),
                    exchange: exchange.clone(),
                    token,
                };
                let idle = runtime
                    .call({
                        let exchange = exchange.clone();
                        move |r| {
                            let idle = !r.plugin_in_use(&exchange)
                                && !r.plugins_changing.contains(&exchange)
                                && !r.plugins_stopping.contains_key(&exchange);
                            if idle {
                                r.plugins_stopping.insert(exchange.clone(), reservation);
                                #[cfg(feature = "test-seams")]
                                if let Some(tell) = r.test_hooks.idle_stop_fails.take() {
                                    let _ = tell.send(());
                                    panic!("idle stop failed for a test");
                                }
                                r.stop_exchange_feed(&exchange);
                            }
                            idle
                        }
                    })
                    .await
                    .unwrap_or(false);
                if idle {
                    #[cfg(feature = "test-seams")]
                    if let Some(runtime) = runtime.upgrade() {
                        runtime.pass_gate(|hooks| hooks.idle_stop_gate.take()).await;
                    }
                    supervisor.stop().await;
                }
            });
        }
    }
}

/// An idle stop under way: once it ends, its reservation is cleared, which wakes whatever waits
/// on it, and the web app reads the plugin's state anew.
struct Stopping {
    runtime: WeakRuntimeHandle,
    exchange: ExchangeId,
    /// A receiver of this stop's reservation, to tell it from a later stop's.
    token: tokio::sync::watch::Receiver<()>,
}

impl Drop for Stopping {
    fn drop(&mut self) {
        let (Some(runtime), Ok(tokio)) = (
            self.runtime.upgrade(),
            tokio::runtime::Handle::try_current(),
        ) else {
            return;
        };
        let exchange = self.exchange.clone();
        let token = self.token.clone();
        tokio.spawn(async move {
            let _ = runtime
                .call(move |r| {
                    let ours = r
                        .plugins_stopping
                        .get(&exchange)
                        .is_some_and(|stopping| stopping.subscribe().same_channel(&token));
                    if ours {
                        r.plugins_stopping.remove(&exchange);
                        r.invalidate(&[Topic::Exchange]);
                    }
                })
                .await;
        });
    }
}

impl RuntimeHandle {
    /// Runs `step` once no idle stop of `exchange`'s plugin is under way, in the same actor step
    /// as that check, so no stop can be reserved between them. A step that starts the plugin or
    /// its feed, or opens a session on it, thus never races the stop. Waiting longer than
    /// [`STOP_WAIT`] is refused before anything was started or sent, so it can be tried again.
    pub(super) async fn after_idle_stop<T: Send + 'static>(
        &self,
        exchange: &ExchangeId,
        step: impl FnOnce(&mut Runtime) -> T + Clone + Send + 'static,
    ) -> Result<T, ApiError> {
        let deadline = Instant::now() + STOP_WAIT;
        loop {
            let id = exchange.clone();
            let run = step.clone();
            let waiter = self
                .call(move |r| match r.plugins_stopping.get(&id) {
                    Some(stopping) => Err(stopping.subscribe()),
                    None => Ok(run(r)),
                })
                .await?;
            let mut waiter = match waiter {
                Ok(value) => return Ok(value),
                Err(waiter) => waiter,
            };
            #[cfg(feature = "test-seams")]
            if let Ok(Some(tell)) = self.call(|r| r.test_hooks.stop_waiter.take()).await {
                let _ = tell.send(());
            }
            // Wakes once the reservation is cleared, which drops its sender.
            if tokio::time::timeout_at(deadline, waiter.changed())
                .await
                .is_err()
            {
                return Err(ApiError::conflict(format!(
                    "The {} plugin is stopping. Try again in a moment.",
                    display_name(exchange)
                )));
            }
        }
    }
}

// ---- pending uploads -------------------------------------------------------------------------

pub(super) struct PendingUpload<M> {
    pub(super) verified: VerifiedPackageOf<M>,
    pub(super) bytes: Bytes,
    at: Instant,
}

/// Uploads of one kind waiting for approval, by a random token. Memory only.
pub(super) struct Pending<M>(HashMap<String, PendingUpload<M>>);

impl<M> Default for Pending<M> {
    fn default() -> Self {
        Pending(HashMap::new())
    }
}

impl<M> Pending<M> {
    fn forget_expired(&mut self) {
        let now = Instant::now();
        self.0
            .retain(|_, pending| now.duration_since(pending.at) < PENDING_FOR);
    }

    /// Holds `verified` and returns its token.
    pub(super) fn hold(&mut self, verified: VerifiedPackageOf<M>, bytes: Bytes) -> String {
        self.forget_expired();
        while self.0.len() >= MAX_PENDING {
            let oldest = self
                .0
                .iter()
                .min_by_key(|(_, pending)| pending.at)
                .map(|(token, _)| token.clone());
            match oldest {
                Some(token) => self.0.remove(&token),
                None => break,
            };
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        self.0.insert(
            token.clone(),
            PendingUpload {
                verified,
                bytes,
                at: Instant::now(),
            },
        );
        token
    }

    pub(super) fn forget(&mut self, token: &str) {
        self.0.remove(token);
    }

    pub(super) fn get(&mut self, token: &str) -> Result<&PendingUpload<M>, ApiError> {
        self.forget_expired();
        self.0.get(token).ok_or_else(|| {
            ApiError::not_found(
                "That upload is no longer waiting for approval. Upload the plugin again.",
            )
        })
    }
}

// ---- the owner's changes ---------------------------------------------------------------------

/// The exchange a plugin id names; an id that names none is not installed.
pub(super) fn exchange_id(id: &str) -> Result<ExchangeId, ApiError> {
    ExchangeId::new(id).ok_or_else(|| ApiError::not_found(format!("No plugin is called {id:?}")))
}

/// Whether version `offered` comes after `installed` by SemVer precedence, where a Dev build's
/// `0.2.2-dev.31` comes before `0.2.2`. A version that is not SemVer is neither.
fn is_newer(offered: &str, installed: &str) -> bool {
    let parse = semver::Version::parse;
    matches!((parse(offered), parse(installed)), (Ok(offered), Ok(installed))
        if offered.cmp_precedence(&installed).is_gt())
}

pub(super) fn no_plugins_folder() -> ApiError {
    ApiError::bad_request("Plugins cannot be installed: there is no plugins folder")
}

/// Official and third-party plugins of one id never replace each other silently: the owner
/// removes the installed one first. `installed` says whether that one, if any, is official.
pub(super) fn mix_refusal(
    installed: Option<bool>,
    official: bool,
    name: &str,
) -> Result<(), ApiError> {
    match installed {
        Some(true) if !official => Err(ApiError::conflict(format!(
            "MochiPrep's own {name} plugin is installed. Remove it first to install another \
             publisher's."
        ))),
        Some(false) if official => Err(ApiError::conflict(format!(
            "A third-party {name} plugin is installed. Remove it first to install \
             MochiPrep's own."
        ))),
        _ => Ok(()),
    }
}

/// A package's signature, hash, target and protocol: under the official key when it names
/// that key, else under the key it names, which the owner still has to approve.
pub(super) fn check_package<M: PackagedManifest>(
    installer: &InstallerOf<M>,
    bytes: &[u8],
) -> Result<VerifiedPackageOf<M>, PackageError> {
    let package = PackageOf::<M>::parse(bytes)?;
    let trust = if installer.is_official_key(package.publisher_key()) {
        Trust::Official
    } else {
        Trust::Publisher(package.publisher_key())
    };
    installer.verify(&package, trust)
}

/// What to do with a checked upload.
enum Upload {
    Install(Box<VerifiedPackage>, Bytes),
    Pending(PendingPluginView),
}

/// How a checked package is installed.
#[derive(Debug, Default)]
pub(super) struct InstallAs {
    /// The owner's approval of a third-party key; `None` keeps an earlier approval of the same
    /// key.
    pub(super) approved_at: Option<i64>,
    /// The held upload's token, forgotten once it is installed.
    pub(super) held: Option<String>,
    /// Only when nothing of the plugin is installed by the time the install begins: a catalog
    /// download that started with none.
    pub(super) only_if_absent: bool,
    /// The startup install: not when the owner removed the OKX plugin during the download.
    pub(super) unless_removed: bool,
    /// Only over this version: the installed one when the owner agreed to the update.
    pub(super) replaces: Option<String>,
}

/// A change under way: the installer, the exchange, and its plugin to shut down first.
type Change = (Arc<Installer>, ExchangeId, Option<Arc<Supervisor>>);

/// A plugin id from a caller, as installed plugins are named: lowercase, and safe as a folder
/// name. Checked before anything is changed, so an id that could never be removed does not
/// disconnect the exchange's accounts first.
fn plugin_id(id: &str) -> Result<String, ApiError> {
    let exchange = exchange_id(id)?;
    if !safe_id(exchange.as_str()) {
        return Err(ApiError::not_found(format!("No plugin is called {id:?}")));
    }
    Ok(exchange.as_str().to_string())
}

/// A step of a plugin change, as tests are told it.
#[cfg(feature = "test-seams")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginChangeStep {
    /// The exchange's accounts are disconnected and its plugin taken out.
    Begun(ExchangeId),
    /// The outcome is recorded and the plugin loaded again.
    Finished(ExchangeId),
}

/// Holds a step for a test: `reached` is told, then it waits for `release` (or for it to be
/// dropped).
#[cfg(feature = "test-seams")]
pub(super) struct Gate {
    pub(super) reached: tokio::sync::oneshot::Sender<()>,
    pub(super) release: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(feature = "test-seams")]
impl Gate {
    pub(super) async fn pass(self) {
        let _ = self.reached.send(());
        let _ = self.release.await;
    }
}

/// Signals that let tests order their steps without sleeping.
#[cfg(feature = "test-seams")]
#[derive(Default)]
pub(super) struct TestHooks {
    pub(super) plugin_changes: Option<tokio::sync::mpsc::UnboundedSender<PluginChangeStep>>,
    /// The next connect, once its checks on the exchange are done, before it writes the account.
    pub(super) connect_gate: Option<Gate>,
    /// The next install of a checked package, before the step that begins it.
    pub(super) install_gate: Option<Gate>,
    /// The startup install of the OKX plugin, before the step that begins it.
    pub(super) startup_gate: Option<Gate>,
    /// The next idle stop, once it is reserved and the feed stopped, before the plugin stops.
    pub(super) idle_stop_gate: Option<Gate>,
    /// Told when a step next waits for an idle stop to end.
    pub(super) stop_waiter: Option<tokio::sync::oneshot::Sender<()>>,
    /// The next idle stop panics right after it is reserved, once it has told this sender.
    pub(super) idle_stop_fails: Option<tokio::sync::oneshot::Sender<()>>,
}

#[cfg(feature = "test-seams")]
impl Runtime {
    fn plugin_change_step(&self, step: PluginChangeStep) {
        if let Some(steps) = &self.test_hooks.plugin_changes {
            let _ = steps.send(step);
        }
    }
}

#[cfg(feature = "test-seams")]
impl RuntimeHandle {
    /// Waits at the gate `take` takes from the hooks, if a test set one.
    pub(super) async fn pass_gate(&self, take: fn(&mut TestHooks) -> Option<Gate>) {
        if let Ok(Some(gate)) = self.call(move |r| take(&mut r.test_hooks)).await {
            gate.pass().await;
        }
    }
}

impl Runtime {
    fn plugin_record(&self, id: &str) -> Result<Option<PluginRecord>, ApiError> {
        let records = mochi_store::plugins(self.connection()).map_err(|e| self.api_error(e))?;
        Ok(records.into_iter().find(|record| record.id == id))
    }

    /// The plugin state shown with each exchange account.
    pub(super) fn plugin_state_view(&self, exchange: &ExchangeId) -> PluginStateView {
        let status = self.plugins.state(exchange);
        let problem = match &status {
            PluginStatus::NotInstalled => Some(needs_plugin(exchange)),
            status => status.problem().map(|problem| self.redact(problem)),
        };
        PluginStateView {
            state: status.name(),
            problem,
        }
    }

    fn installed_view(
        &self,
        record: &PluginRecord,
        installed: &[InstalledPlugin],
    ) -> InstalledPluginView {
        let exchange = ExchangeId::new(&record.id);
        let files = installed
            .iter()
            .find(|plugin| plugin.id == record.id && plugin.version == record.version);
        let name = files
            .map(|files| files.manifest.name.clone())
            .or_else(|| {
                let manifest = self.plugins.manifest(exchange.as_ref()?)?;
                Some(manifest.name.clone())
            })
            .unwrap_or_else(|| exchange.as_ref().map_or(record.id.clone(), display_name));
        let status = exchange
            .as_ref()
            .map_or(PluginStatus::NotInstalled, |exchange| {
                self.plugins.state(exchange)
            });
        let (state, problem) = match status {
            // Recorded, yet not loaded: say why.
            PluginStatus::NotInstalled => {
                let why = if !record.enabled {
                    "It is turned off"
                } else if record.needs_approval() {
                    "Its publisher key changed. Upload it again to approve the new key."
                } else {
                    "Its files are missing. Install it again."
                };
                ("invalid", Some(why.to_string()))
            }
            status => (
                status.name(),
                status.problem().map(|problem| self.redact(problem)),
            ),
        };
        let connect = files
            .map(|files| PluginConnectView::of(&files.manifest))
            .or_else(|| {
                let manifest = self.plugins.manifest(exchange.as_ref()?)?;
                Some(PluginConnectView::of(manifest))
            });
        InstalledPluginView {
            id: record.id.clone(),
            name,
            version: record.version.clone(),
            official: record.official,
            key_id: key_id(&record.publisher_key).unwrap_or_default(),
            publisher_key: key_line(&record.publisher_key).to_string(),
            state,
            problem,
            update: None,
            connect,
        }
    }

    /// The installed plugin `id` as the list shows it.
    fn installed_view_of(&self, id: &str) -> Result<InstalledPluginView, ApiError> {
        let record = self
            .plugin_record(id)?
            .ok_or_else(|| ApiError::not_found(format!("No plugin is called {id:?}")))?;
        let installed = self
            .plugins
            .installer()
            .map(|installer| installer.installed())
            .unwrap_or_default();
        Ok(self.installed_view(&record, &installed))
    }

    /// `GET /api/exchange-plugins`: every recorded plugin, the exchanges the owner has accounts
    /// on but no plugin for, and `catalog` as fetched.
    pub fn plugin_list(&self, catalog: CatalogView) -> Result<PluginListView, ApiError> {
        let records = mochi_store::plugins(self.connection()).map_err(|e| self.api_error(e))?;
        let installed_files = self
            .plugins
            .installer()
            .map(|installer| installer.installed())
            .unwrap_or_default();
        let installed = records
            .iter()
            .map(|record| InstalledPluginView {
                update: self.plugin_update(record, &catalog.available),
                ..self.installed_view(record, &installed_files)
            })
            .collect();
        let accounts = self
            .engine()
            .store()
            .list_accounts()
            .map_err(|e| self.api_error(e))?;
        let needed: BTreeSet<String> = accounts
            .iter()
            .filter_map(|account| match exchange_of(&account.venue) {
                Some((exchange, _)) => Some(exchange),
                None => account.market_exchange.clone(),
            })
            .filter(|exchange| {
                self.plugins.state(exchange) == PluginStatus::NotInstalled
                    && !records.iter().any(|record| record.id == exchange.as_str())
            })
            .map(|exchange| exchange.as_str().to_string())
            .collect();
        let needed = needed
            .into_iter()
            .filter_map(|id| {
                let exchange = ExchangeId::new(&id)?;
                Some(NeededPluginView {
                    name: display_name(&exchange),
                    problem: self.catalog_problems.get(&exchange).cloned(),
                    id,
                })
            })
            .collect();
        Ok(PluginListView {
            installed,
            needed,
            catalog,
        })
    }

    /// What `available` offers in place of `record`'s plugin: a newer version, or any at all when
    /// this build does not accept the key of the installed one. Official plugins only, since the
    /// catalog has no others.
    fn plugin_update(
        &self,
        record: &PluginRecord,
        available: &[CatalogEntry],
    ) -> Option<PluginUpdateView> {
        let installer = self.plugins.installer().filter(|_| record.official)?;
        let offered = available.iter().find(|entry| entry.id == record.id)?;
        let reinstall = !installer.is_official_key(&record.publisher_key);
        (reinstall || is_newer(&offered.version, &record.version)).then(|| PluginUpdateView {
            version: offered.version.clone(),
            reinstall,
        })
    }

    /// Why `exchange` has no `symbol` to add, given what the catalog offers. An old plugin may
    /// leave out a contract the exchange has, so a newer one is named when there is one.
    pub(super) fn unlisted_text(
        &self,
        exchange: &ExchangeId,
        symbol: &str,
        available: &[CatalogEntry],
    ) -> Result<String, ApiError> {
        let name = display_name(exchange);
        let record = self.plugin_record(exchange.as_str())?;
        let update = record
            .as_ref()
            .and_then(|record| Some((record, self.plugin_update(record, available)?)));
        Ok(match update {
            Some((record, update)) => format!(
                "The {name} plugin {} does not list {symbol}. Version {} is available in \
                 Settings > Exchanges and may add it.",
                record.version, update.version
            ),
            None => format!("{symbol} is not a USDT perpetual MochiPrep can trade on {name}"),
        })
    }

    /// Makes the live feed follow the OKX plugin as it now stands. Nothing changes while the
    /// feed already runs on the same plugin.
    pub(super) fn refresh_live_feed(&mut self) {
        let Some(switch) = &self.live_switch else {
            return;
        };
        let (feed, serving) = okx_feed(&self.plugins, &switch.senders);
        let same = match (&switch.serving, &serving) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => switch.feed.status() == feed.status(),
            _ => false,
        };
        if same {
            return;
        }
        let old = switch.feed.replace(feed.clone());
        // The old feed's driver ends here, so it never starts a plugin that is going away.
        old.stop();
        for spec in &self.instruments {
            if !self.builtin.contains(&spec.symbol.as_str()) {
                feed.track(&spec.symbol);
            }
        }
        for symbol in &self.removed_pairs {
            feed.untrack(symbol);
        }
        feed.start();
        // After the old feed's last status, so the web app ends on the new one.
        switch.senders.send_status(feed.status());
        if let Some(switch) = &mut self.live_switch {
            switch.serving = serving;
        }
    }

    /// Disarms and ends the session of every connected account on `exchange`. Their saved keys
    /// stay: they reconnect when a plugin is installed again while unlocked, else on the next
    /// unlock.
    ///
    /// Every account on the exchange, connected or not, and the exchange itself count as
    /// changed: a connect or unlock reconnect still out on the old plugin is refused when it
    /// comes back to register, even one for an account it has yet to create.
    fn end_sessions_on(&mut self, exchange: &ExchangeId) -> Result<(), ApiError> {
        let accounts = self
            .engine()
            .store()
            .list_accounts()
            .map_err(|e| self.api_error(e))?;
        self.session_seq += 1;
        self.plugin_changed_at
            .insert(exchange.clone(), self.session_seq);
        let reason = format!("{} disconnected", display_name(exchange));
        for account in accounts {
            if !exchange_of(&account.venue).is_some_and(|(e, _)| e == *exchange) {
                continue;
            }
            self.bump_session(&account.id);
            if !self.exchanges.contains_key(&account.id) {
                continue;
            }
            self.disarm(Some(&account.id));
            // The session is gone even when a later step failed, and the plugin stops anyway.
            // Agents not paused stay unscheduled until a pause succeeds (`pause_owed`).
            if let Err(error) = self.end_exchange_session(&account.id, false, &reason) {
                tracing::warn!(account = %account.id, error = %error.message(), "could not fully disconnect an account for a plugin change");
                self.pause_owed.insert(account.id.clone());
            }
        }
        Ok(())
    }

    /// The first half of an install or a remove: refuses a mix of official and third-party
    /// (`official`, for an install) and a change already under way, then disconnects the
    /// exchange's accounts and takes its plugin out. The caller shuts the returned supervisor
    /// down before it touches the files, and always calls [`Self::finish_plugin_change`].
    fn begin_plugin_change(
        &mut self,
        id: &str,
        official: Option<bool>,
    ) -> Result<Change, ApiError> {
        let installer = self.plugins.installer().ok_or_else(no_plugins_folder)?;
        let exchange = exchange_id(id)?;
        let name = display_name(&exchange);
        if let Some(official) = official {
            self.refuse_integration_id(id)?;
            let installed = self.plugin_record(id)?.map(|record| record.official);
            mix_refusal(installed, official, &name)?;
        }
        if self.plugins_changing.contains(&exchange) {
            return Err(ApiError::conflict(format!(
                "The {name} plugin is being changed. Try again when that is done."
            )));
        }
        // What an earlier change could not delete must not pass for this one's backup. Files that
        // change still has to put back are: `set_aside` sees to them.
        let unrecorded = unrecorded_changes(self.connection()).map_err(|e| self.api_error(e))?;
        let recorded = !unrecorded.iter().any(|other| other == id);
        if let Some(left) = installer.left_aside(id).filter(|_| recorded) {
            left.finish(true);
            if installer.left_aside(id).is_some() {
                return Err(ApiError::conflict(format!(
                    "The {name} plugin's earlier files could not be cleaned up. Try again in a \
                     moment."
                )));
            }
        }
        set_unrecorded_in(self.connection(), CHANGING_SETTING, id, true)
            .map_err(|e| self.api_error(e))?;
        self.end_sessions_on(&exchange)?;
        self.plugins_changing.insert(exchange.clone());
        // Before the plugin is taken out and shut down, so its feed never starts it again.
        self.stop_exchange_feed(&exchange);
        // The plugin that comes back counts its idle time anew.
        self.plugin_idle_since.remove(&exchange);
        let old = self.plugins.take(&exchange);
        self.refresh_live_feed();
        #[cfg(feature = "test-seams")]
        self.plugin_change_step(PluginChangeStep::Begun(exchange.clone()));
        Ok((installer, exchange, old))
    }

    /// Refuses installing an exchange plugin under an id an integration holds.
    fn refuse_integration_id(&self, id: &str) -> Result<(), ApiError> {
        if self.integration_holds(id)? {
            return Err(ApiError::conflict(format!(
                "An integration is already installed as {id:?}. Remove it first."
            )));
        }
        Ok(())
    }

    /// Whether anything of plugin `id` is installed: a record, or a loaded plugin.
    pub(super) fn plugin_present(&self, id: &str) -> Result<bool, ApiError> {
        let exchange = exchange_id(id)?;
        Ok(self.plugin_record(exchange.as_str())?.is_some()
            || self.plugins.state(&exchange) != PluginStatus::NotInstalled)
    }

    /// Records that the owner removed the OKX plugin, before its record goes, so the startup
    /// install never puts it back.
    fn remember_removal(&self, exchange: &ExchangeId) -> Result<(), StoreError> {
        if *exchange != ExchangeId::okx() {
            return Ok(());
        }
        mochi_store::set_setting(self.connection(), super::catalog::OKX_REMOVED_KEY, &true)
    }

    /// Writes what is installed now, and that the change is recorded. Both or neither.
    fn record_plugin_change(
        &self,
        exchange: &ExchangeId,
        record: Option<PluginRecord>,
    ) -> Result<(), StoreError> {
        let transaction = self.connection().unchecked_transaction()?;
        match record {
            Some(record) => mochi_store::upsert_plugin(&transaction, &record)?,
            None => {
                self.remember_removal(exchange)?;
                mochi_store::delete_plugin(&transaction, exchange.as_str())?;
            }
        }
        set_unrecorded_in(&transaction, CHANGING_SETTING, exchange.as_str(), false)?;
        Ok(transaction.commit()?)
    }

    /// The second half: records the outcome, then loads whatever the record and the files now
    /// say. `earlier`, the files an install replaced, are deleted once it is recorded and put
    /// back when it is not, so a failed change leaves the earlier plugin running.
    fn finish_plugin_change(
        &mut self,
        exchange: &ExchangeId,
        outcome: Result<Option<PluginRecord>, String>,
        earlier: Option<SetAside>,
    ) -> Result<(), ApiError> {
        self.plugins_changing.remove(exchange);
        let written = match outcome {
            Ok(record) => self
                .record_plugin_change(exchange, record)
                .map_err(|e| self.api_error(e)),
            Err(text) => Err(ApiError::bad_request(self.redact(&text))),
        };
        if let Some(earlier) = earlier {
            earlier.finish(written.is_ok());
        }
        if written.is_ok() {
            // Installed or removed, however: why an earlier catalog install failed (a
            // third-party plugin in the way, say) no longer applies.
            self.catalog_problems.remove(exchange);
        }
        match self.plugin_record(exchange.as_str()) {
            Ok(Some(record)) => self.plugins.reload(&record),
            _ => {
                self.plugins.take(exchange);
            }
        }
        self.refresh_live_feed();
        self.invalidate(&[Topic::Exchange]);
        #[cfg(feature = "test-seams")]
        self.plugin_change_step(PluginChangeStep::Finished(exchange.clone()));
        written
    }

    fn upload_decision(
        &mut self,
        verified: VerifiedPackage,
        bytes: Bytes,
    ) -> Result<Upload, ApiError> {
        let manifest = verified.manifest();
        let exchange = ExchangeId::new(&manifest.id).ok_or_else(|| {
            ApiError::bad_request(format!(
                "The plugin id {:?} cannot name an exchange",
                manifest.id
            ))
        })?;
        self.refuse_integration_id(&manifest.id)?;
        let record = self.plugin_record(&manifest.id)?;
        mix_refusal(
            record.as_ref().map(|record| record.official),
            verified.official(),
            &display_name(&exchange),
        )?;
        let approved_key = record.as_ref().is_some_and(|record| {
            !record.needs_approval() && same_key(&record.publisher_key, verified.trusted_key())
        });
        if verified.official() || approved_key {
            return Ok(Upload::Install(Box::new(verified), bytes));
        }
        let view = PendingPluginView {
            token: String::new(),
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            key_id: verified.key_id().to_string(),
            publisher_key: key_line(verified.trusted_key()).to_string(),
            domains: manifest.domains.clone(),
        };
        let token = self.pending_plugins.hold(verified, bytes);
        Ok(Upload::Pending(PendingPluginView { token, ..view }))
    }

    /// The held upload `token` names, once `confirmation` is exactly `TRUST <KEYID>`. It stays
    /// held until it is installed, so a refused install does not need another upload.
    fn approved_upload(
        &mut self,
        token: &str,
        confirmation: &str,
    ) -> Result<(VerifiedPackage, Bytes), ApiError> {
        let pending = self.pending_plugins.get(token)?;
        let phrase = format!("TRUST {}", pending.verified.key_id());
        if confirmation != phrase {
            return Err(ApiError::bad_request(format!("Type exactly: {phrase}")));
        }
        // The official plugin may have been installed since the upload; the upload stays held.
        let id = pending.verified.manifest().id.clone();
        let name = ExchangeId::new(&id).map_or_else(|| id.clone(), |e| display_name(&e));
        let installed = self.plugin_record(&id)?.map(|record| record.official);
        mix_refusal(installed, false, &name)?;
        let pending = self.pending_plugins.get(token)?;
        Ok((pending.verified.clone(), pending.bytes.clone()))
    }

    /// Whether anything of plugin `id` is there to remove.
    fn require_plugin(&self, id: &str) -> Result<(), ApiError> {
        let exchange = exchange_id(id)?;
        let has_files = self
            .plugins
            .installer()
            .is_some_and(|installer| installer.installed().iter().any(|p| p.id == id));
        if self.plugin_record(id)?.is_some()
            || self.plugins.state(&exchange) != PluginStatus::NotInstalled
            || has_files
        {
            return Ok(());
        }
        Err(ApiError::not_found(format!(
            "The {} plugin is not installed",
            display_name(&exchange)
        )))
    }

    /// The plugin a retry starts: one that failed its check when loaded is read from its files
    /// again first, and the live feed follows it.
    fn prepare_retry(&mut self, id: &str) -> Result<Arc<Supervisor>, ApiError> {
        let exchange = exchange_id(id)?;
        if self.plugins_changing.contains(&exchange) {
            return Err(ApiError::conflict(format!(
                "The {} plugin is being changed. Try again when that is done.",
                display_name(&exchange)
            )));
        }
        if !self.plugins.is_ready(&exchange) {
            let record = self.plugin_record(id)?.ok_or_else(|| {
                ApiError::not_found(format!(
                    "The {} plugin is not installed",
                    display_name(&exchange)
                ))
            })?;
            self.plugins.reload(&record);
        }
        self.refresh_live_feed();
        let (supervisor, _) = self.plugins.venue(&exchange)?;
        Ok(supervisor)
    }
}

/// A blocking task's result; a panic in it is an internal error.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| internal_error())
}

impl RuntimeHandle {
    /// `POST /api/exchange-plugins/upload`: checks the package, then installs it at once or
    /// holds it for approval.
    pub async fn upload_plugin(&self, bytes: Bytes) -> Result<PluginUpload, ApiError> {
        let installer = self
            .call(|r| r.plugins.installer())
            .await?
            .ok_or_else(no_plugins_folder)?;
        let checked = blocking({
            let bytes = bytes.clone();
            move || check_package(&installer, &bytes)
        })
        .await?;
        let verified = checked.map_err(|error| ApiError::bad_request(error.to_string()))?;
        match self
            .call(move |r| r.upload_decision(verified, bytes))
            .await??
        {
            Upload::Pending(view) => Ok(PluginUpload::Pending(view)),
            Upload::Install(verified, bytes) => Ok(PluginUpload::Installed(
                self.install_plugin(*verified, bytes, InstallAs::default())
                    .await?,
            )),
        }
    }

    /// `POST /api/exchange-plugins/approve`: installs a held upload, recording the owner's
    /// approval of its key.
    pub async fn approve_plugin(
        &self,
        token: String,
        confirmation: String,
    ) -> Result<InstalledPluginView, ApiError> {
        let (verified, bytes) = self
            .call({
                let token = token.clone();
                move |r| r.approved_upload(&token, &confirmation)
            })
            .await??;
        let install = InstallAs {
            approved_at: Some(unix_ms()),
            held: Some(token),
            only_if_absent: false,
            replaces: None,
            unless_removed: false,
        };
        self.install_plugin(verified, bytes, install).await
    }

    /// Stops the exchange's plugin, writes the package's files and records it, then, while
    /// unlocked, reconnects the exchange's accounts that have a saved key.
    ///
    /// Runs as its own task: a change once begun always finishes, even when the client goes
    /// away, or the exchange would stay "being changed".
    pub(super) async fn install_plugin(
        &self,
        verified: VerifiedPackage,
        bytes: Bytes,
        install: InstallAs,
    ) -> Result<InstalledPluginView, ApiError> {
        let handle = self.clone();
        tokio::spawn(async move { handle.install_now(verified, bytes, install).await })
            .await
            .unwrap_or_else(|_| Err(internal_error()))
    }

    async fn install_now(
        &self,
        verified: VerifiedPackage,
        bytes: Bytes,
        install: InstallAs,
    ) -> Result<InstalledPluginView, ApiError> {
        let InstallAs {
            approved_at,
            held,
            only_if_absent,
            unless_removed,
            replaces,
        } = install;
        let id = verified.manifest().id.clone();
        let official = verified.official();
        #[cfg(feature = "test-seams")]
        self.pass_gate(|hooks| hooks.install_gate.take()).await;
        let (installer, exchange, old) = self
            .call({
                let id = id.clone();
                let held = held.clone();
                move |r| {
                    // Both checked in the same step that disconnects the accounts. A download
                    // that ends late never replaces a plugin the owner installed meanwhile.
                    if only_if_absent && r.plugin_present(&id)? {
                        let name =
                            exchange_id(&id).map_or_else(|_| id.clone(), |e| display_name(&e));
                        return Err(ApiError::conflict(format!(
                            "The {name} plugin was installed while the catalog's plugin was \
                             downloading. Nothing was changed."
                        )));
                    }
                    if let Some(replaces) = &replaces {
                        let installed = r.plugin_record(&id)?.map(|record| record.version);
                        if installed.as_ref() != Some(replaces) {
                            let name =
                                exchange_id(&id).map_or_else(|_| id.clone(), |e| display_name(&e));
                            return Err(ApiError::conflict(format!(
                                "Version {replaces} of the {name} plugin is no longer the \
                                 installed one. Nothing was changed. Check the installed version \
                                 and try again."
                            )));
                        }
                    }
                    if unless_removed && r.okx_removed_by_owner() {
                        return Err(ApiError::conflict(
                            "The OKX plugin was removed while the catalog's plugin was                              downloading. Nothing was changed.",
                        ));
                    }
                    // An approval whose upload another approval installed meanwhile changes
                    // nothing. The token is only forgotten once an install succeeds.
                    if let Some(token) = &held {
                        r.pending_plugins.get(token)?;
                    }
                    r.begin_plugin_change(&id, Some(official))
                }
            })
            .await??;
        if let Some(old) = old {
            old.shut_down().await;
        }
        let installed = blocking(move || installer.replace(&verified, &bytes))
            .await
            .and_then(|installed| {
                installed.map_err(|error| ApiError::bad_request(error.to_string()))
            })
            .map_err(|error| error.message().to_string());
        let (outcome, earlier) = match installed {
            Ok((plugin, earlier)) => {
                let record = PluginRecord {
                    id: plugin.id,
                    version: plugin.version,
                    publisher_key: plugin.publisher_key,
                    official,
                    enabled: true,
                    approved_at,
                };
                (Ok(Some(record)), Some(earlier))
            }
            Err(error) => (Err(error), None),
        };
        let (view, data_key) = self
            .call({
                let exchange = exchange.clone();
                move |r| {
                    let finished = r.finish_plugin_change(&exchange, outcome, earlier);
                    let view = finished.and_then(|()| {
                        if let Some(token) = held {
                            r.pending_plugins.forget(&token);
                        }
                        r.installed_view_of(&id)
                    });
                    // After a failure only when the earlier plugin is back to connect through.
                    let connects = view.is_ok() || r.plugins.is_ready(&exchange);
                    (view, r.data_key().filter(|_| connects).cloned())
                }
            })
            .await?;
        // The keys the owner saved reconnect now, as on unlock: every connect check, and never
        // armed. Locked, they reconnect on the next unlock instead.
        if let Some(data_key) = data_key {
            if let Err(error) = self.reconnect_saved(&data_key, Some(&exchange)).await {
                tracing::warn!(error = %error.message(), "could not reconnect saved keys after a plugin install");
            }
        }
        view
    }

    /// `DELETE /api/exchange-plugins/{id}`: disarms and disconnects every account of the
    /// exchange, stops its plugin, then deletes the files and the record. Accounts and their
    /// history stay. Runs as its own task, as an install does.
    pub async fn remove_plugin(&self, id: String) -> Result<(), ApiError> {
        let handle = self.clone();
        tokio::spawn(async move { handle.remove_now(id).await })
            .await
            .unwrap_or_else(|_| Err(internal_error()))
    }

    async fn remove_now(&self, id: String) -> Result<(), ApiError> {
        let id = plugin_id(&id)?;
        let (installer, exchange, old) = self
            .call({
                let id = id.clone();
                move |r| {
                    r.require_plugin(&id)?;
                    r.begin_plugin_change(&id, None)
                }
            })
            .await??;
        if let Some(old) = old {
            old.shut_down().await;
        }
        let removed = blocking(move || installer.remove(&id))
            .await
            .and_then(|removed| removed.map_err(|error| ApiError::bad_request(error.to_string())))
            .map(|()| None)
            .map_err(|error| error.message().to_string());
        self.call(move |r| r.finish_plugin_change(&exchange, removed, None))
            .await?
    }

    /// `POST /api/exchange-plugins/{id}/retry`: clears a crash or a failed check and starts the
    /// plugin again, answering once it runs or [`RETRY_WAIT`] has passed.
    pub async fn retry_plugin(&self, id: String) -> Result<InstalledPluginView, ApiError> {
        // Lowercased first, as records are named: `OKX` would otherwise start the plugin, then
        // find no record of that name to answer with.
        let id = plugin_id(&id)?;
        // A plugin being stopped as idle is started again only once that stop is done.
        let supervisor = self
            .after_idle_stop(&exchange_id(&id)?, {
                let id = id.clone();
                move |r| r.prepare_retry(&id)
            })
            .await??;
        supervisor.retry().await;
        // The start goes on even if this request stops waiting for it.
        let start = tokio::spawn(async move {
            let _ = supervisor.link().await;
        });
        let _ = tokio::time::timeout(RETRY_WAIT, start).await;
        self.call(move |r| {
            r.invalidate(&[Topic::Exchange]);
            r.installed_view_of(&id)
        })
        .await?
    }
}

#[cfg(feature = "test-seams")]
impl RuntimeHandle {
    /// How long another exchange's plugin may run unused before it is stopped, in place of
    /// [`IDLE_SHUTDOWN`].
    #[doc(hidden)]
    pub async fn set_idle_shutdown_for_test(&self, after: Duration) -> Result<(), ApiError> {
        self.call(move |r| r.idle_shutdown = after).await
    }

    /// Holds the next idle stop once it is reserved and its feed stopped, before the plugin
    /// stops. The first receiver is told when it is held; it goes on once the sender is used or
    /// dropped.
    #[doc(hidden)]
    pub async fn hold_next_idle_stop_for_test(
        &self,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ),
        ApiError,
    > {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release) = tokio::sync::oneshot::channel();
        self.call(move |r| r.test_hooks.idle_stop_gate = Some(Gate { reached, release }))
            .await?;
        Ok((reached_rx, release_tx))
    }

    /// Makes the next idle stop panic right after it is reserved; the returned receiver is told
    /// just before.
    #[doc(hidden)]
    pub async fn fail_next_idle_stop_for_test(
        &self,
    ) -> Result<tokio::sync::oneshot::Receiver<()>, ApiError> {
        let (tell, told) = tokio::sync::oneshot::channel();
        self.call(move |r| r.test_hooks.idle_stop_fails = Some(tell))
            .await?;
        Ok(told)
    }

    /// Tells the returned receiver when a connect or retry next waits for an idle stop to end.
    #[doc(hidden)]
    pub async fn tell_next_stop_wait_for_test(
        &self,
    ) -> Result<tokio::sync::oneshot::Receiver<()>, ApiError> {
        let (tell, told) = tokio::sync::oneshot::channel();
        self.call(move |r| r.test_hooks.stop_waiter = Some(tell))
            .await?;
        Ok(told)
    }

    /// A test's plugin for exchange `id`, run in this process, as if the owner had installed it
    /// now: the live feed follows it.
    #[doc(hidden)]
    pub async fn set_plugin_for_test(
        &self,
        id: &str,
        source: PluginSource,
        manifest: Manifest,
    ) -> Result<(), ApiError> {
        let exchange = exchange_id(id)?;
        self.call(move |r| {
            r.stop_exchange_feed(&exchange);
            r.plugins.set_override(exchange, source, manifest);
            r.refresh_live_feed();
        })
        .await
    }

    /// Each step of every plugin change from now on, as it happens.
    #[doc(hidden)]
    pub async fn plugin_changes_for_test(
        &self,
    ) -> Result<tokio::sync::mpsc::UnboundedReceiver<PluginChangeStep>, ApiError> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.call(move |r| r.test_hooks.plugin_changes = Some(sender))
            .await?;
        Ok(receiver)
    }

    /// Holds the next connect once its checks on the exchange are done, before it writes the
    /// account. The first receiver is told when it is held; it goes on once the sender is used
    /// or dropped.
    #[doc(hidden)]
    pub async fn hold_next_connect_for_test(
        &self,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ),
        ApiError,
    > {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release) = tokio::sync::oneshot::channel();
        self.call(move |r| r.test_hooks.connect_gate = Some(Gate { reached, release }))
            .await?;
        Ok((reached_rx, release_tx))
    }

    /// Holds the next install of a checked package (an upload, an approval or a catalog
    /// download) before the step that begins it. The first receiver is told when it is held; it
    /// goes on once the sender is used or dropped.
    #[doc(hidden)]
    pub async fn hold_next_install_for_test(
        &self,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ),
        ApiError,
    > {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release) = tokio::sync::oneshot::channel();
        self.call(move |r| r.test_hooks.install_gate = Some(Gate { reached, release }))
            .await?;
        Ok((reached_rx, release_tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ruling 13: another exchange's plugin stops a minute after it was last used.
    #[test]
    fn idle_plugins_stop_after_a_minute() {
        assert_eq!(IDLE_SHUTDOWN, Duration::from_secs(60));
    }

    /// Only an exchange whose trailing stop takes no spread, or whose stop follows the fill, says
    /// so, and only one that holds trailing stages says that; Bybit's connect info keeps exactly
    /// its old keys.
    #[test]
    fn connect_view_says_only_what_is_missing() {
        let view =
            |manifest: &Manifest| serde_json::to_value(PluginConnectView::of(manifest)).unwrap();
        let binance = view(&mochi_exchange_binance::manifest());
        assert_eq!(binance["trailingStop"], true);
        assert_eq!(binance["trailingSpread"], false);
        assert_eq!(binance["attachedProtection"], false);
        assert_eq!(binance.get("trailingStages"), None);
        let old = ["environments", "credentialFields", "trailingStop"];
        let with_stages = [&old[..], &["trailingStages"]].concat();
        for (manifest, expected) in [
            (mochi_exchange_okx::manifest(), &with_stages[..]),
            (mochi_exchange_bybit::manifest(), &old[..]),
        ] {
            let json = view(&manifest);
            let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
            assert_eq!(keys, expected, "{json}");
        }
    }

    #[test]
    fn article_follows_the_name() {
        assert_eq!(article("OKX"), "An");
        assert_eq!(article("Bybit"), "A");
    }

    #[test]
    fn needs_plugin_names_okx_and_others() {
        assert_eq!(
            needs_plugin(&ExchangeId::okx()),
            "Needs the OKX plugin. Install it in Settings > Exchanges."
        );
        assert_eq!(
            needs_plugin(&ExchangeId::new("bybit").unwrap()),
            "Needs the Bybit plugin. Install it in Settings > Exchanges."
        );
        assert_eq!(
            needs_plugin(&ExchangeId::new("acme").unwrap()),
            "Needs the ACME plugin. Install it in Settings > Exchanges."
        );
    }

    #[test]
    fn newer_is_by_semver_precedence() {
        assert!(is_newer("0.2.2", "0.2.2-dev.31"));
        assert!(!is_newer("0.2.2-dev.31", "0.2.2"));
        // Build metadata names the same release.
        assert!(!is_newer("1.0.0+build.1", "1.0.0"));
    }

    #[test]
    fn nothing_installed_is_not_installed() {
        let plugins = ExchangePlugins::new(None, &[], &[]);
        assert_eq!(
            plugins.state(&ExchangeId::okx()),
            PluginStatus::NotInstalled
        );
        let error = plugins.venue(&ExchangeId::okx()).err().unwrap();
        assert_eq!(
            error.message(),
            "Needs the OKX plugin. Install it in Settings > Exchanges."
        );
        assert!(plugins.manifest(&ExchangeId::okx()).is_none());
    }
}
