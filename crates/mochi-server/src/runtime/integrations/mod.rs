//! The integration plugins (chat platforms) the owner installed: their state, and what the
//! Settings page is shown. `manage` holds the owner's changes, `config` what they filled in,
//! `keeper` runs an enabled plugin, and `notify` sends it the owner's notifications.
//!
//! As with exchange plugins, which ones run comes from the owner's records and the files under
//! the plugins folder, a plugin's key comes from its record and never from the files, and its
//! files are checked again before every start. Both kinds share that folder and one namespace
//! of ids.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use mochi_domain::{Topic, VaultStatus};
use mochi_plugin_host::package::key_id;
use mochi_plugin_host::{
    InstalledTrust, IntegrationInstaller, IntegrationSource, IntegrationSupervisor, PluginState,
    RestartPolicy,
};
use mochi_plugin_protocol::integration::{
    ConfigField, Destination, IntegrationManifest, Scope, Translations,
};
use mochi_store::{key_line, IntegrationAccess, IntegrationRecord, StoreError};
use rusqlite::Connection;
use serde::Serialize;

use super::catalog::Catalog;
use super::plugins::Pending;
use super::redact::redact_secrets;
use super::Runtime;
use crate::error::ApiError;
use config::IntegrationConfig;
use keeper::{Keeper, Report, Settings, Turn};

mod commands;
mod config;
mod keeper;
mod manage;
mod notify;

pub use keeper::ConnectionView;
pub use notify::PluginDestination;

/// The ids whose files are being changed, until what is installed now is recorded with them
/// taken out: after a crash, it tells whether a change was done.
const CHANGING_SETTING: &str = "integrations_changing";

pub(super) fn unrecorded_changes(conn: &Connection) -> Result<Vec<String>, StoreError> {
    super::plugins::unrecorded_in(conn, CHANGING_SETTING)
}

fn set_unrecorded(conn: &Connection, id: &str, unrecorded: bool) -> Result<(), StoreError> {
    super::plugins::set_unrecorded_in(conn, CHANGING_SETTING, id, unrecorded)
}

/// What an integration's files held when they were last checked.
enum Slot {
    Ready(Box<IntegrationManifest>),
    /// They failed the check, for this reason.
    Invalid(String),
}

#[derive(Default)]
pub(super) struct Integrations {
    /// `None`: no plugins folder, so nothing can be installed.
    installer: Option<Arc<IntegrationInstaller>>,
    /// `None` offline.
    catalog: Option<Catalog>,
    /// Being downloaded from it right now.
    downloading: HashSet<String>,
    plugins: HashMap<String, Slot>,
    /// Uploads waiting for the owner's approval.
    pending: Pending<IntegrationManifest>,
    /// What the owner filled in, by id; empty while the master password is locked.
    configs: HashMap<String, IntegrationConfig>,
    /// Being installed or removed right now.
    changing: HashSet<String>,
    /// The plugins kept running, by id. One that was given up after crashing stays here, with
    /// its supervisor saying why, until the owner retries or changes it.
    keepers: HashMap<String, Keeper>,
    /// Each plugin's [`Turn`], kept for as long as the runtime runs.
    turns: HashMap<String, Turn>,
    restarts: RestartPolicy,
    /// What each plugin's people asked lately, kept for as long as the runtime runs.
    gates: HashMap<String, commands::Gate>,
    /// When the runtime started, in unix ms.
    started: i64,
    /// How long a plugin may take to answer, when it is not the usual time.
    timeout: Option<Duration>,
    /// Tests' plugins, run in place of the installed executable.
    #[cfg(feature = "test-seams")]
    sources: HashMap<String, IntegrationSource>,
}

impl Integrations {
    pub(super) fn new(
        installer: Option<Arc<IntegrationInstaller>>,
        catalog: Option<Catalog>,
        records: &[IntegrationRecord],
        unrecorded: &[String],
    ) -> Self {
        let mut integrations = Integrations {
            installer,
            catalog,
            started: super::unix_ms(),
            ..Default::default()
        };
        for record in records {
            integrations.load(record);
            integrations.settle(record, unrecorded.contains(&record.id));
        }
        integrations
    }

    /// Runs `sources` in place of the installed executables of those ids, restarted by `restarts`.
    #[cfg(feature = "test-seams")]
    pub(super) fn set_test_sources(
        &mut self,
        sources: HashMap<String, IntegrationSource>,
        restarts: Option<RestartPolicy>,
        timeout: Option<Duration>,
    ) {
        self.timeout = timeout;
        self.sources = sources;
        self.restarts = restarts.unwrap_or_default();
    }

    /// Stops `id`'s plugin. Whoever holds the returned turn knows its process has ended.
    fn stop(&mut self, id: &str) -> Turn {
        self.keepers.remove(id);
        self.turns.entry(id.to_string()).or_default().clone()
    }

    /// Stops every plugin at once, for the end of the runtime. The turns include those of
    /// plugins that were already stopping.
    pub(super) fn stop_all(&mut self) -> Vec<Turn> {
        self.keepers.clear();
        self.turns.values().cloned().collect()
    }

    /// Where `record`'s plugin runs from: its files, checked again on every start.
    fn source(
        &self,
        record: &IntegrationRecord,
        manifest: &IntegrationManifest,
    ) -> Option<IntegrationSource> {
        #[cfg(feature = "test-seams")]
        if let Some(source) = self.sources.get(&record.id) {
            return Some(source.clone());
        }
        Some(IntegrationSource::Installed {
            installer: self.installer.clone()?,
            id: record.id.clone(),
            version: record.version.clone(),
            trust: trust_of(record),
            manifest: Box::new(manifest.clone()),
        })
    }

    /// Reads `record`'s plugin from its files, in place of what was read before.
    fn load(&mut self, record: &IntegrationRecord) {
        let slot = match &self.installer {
            Some(installer) => check_files(installer, record),
            None => Slot::Invalid("There is no plugins folder".into()),
        };
        self.plugins.insert(record.id.clone(), slot);
    }

    /// Ends a change the last run did not finish: the files it set aside come back when the
    /// change was `unrecorded`, or the record does not mean the files in their place. Whether this
    /// build may run them does not matter: another build may.
    fn settle(&mut self, record: &IntegrationRecord, unrecorded: bool) {
        let installer = self.installer.as_ref();
        let Some(left) = installer.and_then(|installer| installer.left_aside(&record.id)) else {
            return;
        };
        let in_place = installer.is_some_and(|installer| {
            installer.holds(&record.id, &record.version, &record.publisher_key)
        });
        left.finish(!unrecorded && in_place);
        self.load(record);
    }

    fn manifest(&self, id: &str) -> Option<&IntegrationManifest> {
        match self.plugins.get(id)? {
            Slot::Ready(manifest) => Some(manifest),
            Slot::Invalid(_) => None,
        }
    }
}

fn check_files(installer: &IntegrationInstaller, record: &IntegrationRecord) -> Slot {
    if record.needs_approval() {
        return Slot::Invalid(
            "Its publisher key changed. Upload it again to approve the new key.".into(),
        );
    }
    if record.official && !installer.is_official_key(&record.publisher_key) {
        return Slot::Invalid(super::plugins::UNACCEPTED_KEY.into());
    }
    let installed = installer.installed();
    let mut same_id = installed.iter().filter(|plugin| plugin.id == record.id);
    let Some(files) = same_id
        .clone()
        .find(|plugin| plugin.version == record.version)
    else {
        return Slot::Invalid(match same_id.next_back() {
            Some(other) => format!(
                "Version {} is installed, but {} was approved",
                other.version, record.version
            ),
            None => "Its files are missing. Install it again.".into(),
        });
    };
    match installer.verified_manifest(files, trust_of(record).as_trust()) {
        Ok(manifest) => Slot::Ready(Box::new(manifest)),
        Err(error) => Slot::Invalid(error.to_string()),
    }
}

/// The key a plugin's files are checked with: from the owner's record only. For an official one
/// too, since files signed by another official key are not the plugin the owner installed.
fn trust_of(record: &IntegrationRecord) -> InstalledTrust {
    InstalledTrust::Publisher(record.publisher_key.clone())
}

/// Scopes as the API and the records name them.
fn scope_names(scopes: &BTreeSet<Scope>) -> Vec<String> {
    scopes
        .iter()
        .filter_map(|scope| Some(serde_json::to_value(scope).ok()?.as_str()?.to_string()))
        .collect()
}

/// One installed integration. Never a secret config value, only that it is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub official: bool,
    pub key_id: String,
    /// The key line itself, as for exchange plugins.
    pub publisher_key: String,
    pub enabled: bool,
    /// What the owner granted.
    pub scopes: Vec<String>,
    pub domains: Vec<String>,
    pub config_fields: Vec<ConfigField>,
    /// The texts of `config_fields` in other languages.
    pub translations: Translations,
    /// The config fields with a saved value.
    pub configured: Vec<String>,
    /// The saved values of the fields that are not secret.
    pub values: BTreeMap<String, String>,
    pub access: IntegrationAccess,
    /// Where it last said it can post.
    pub destinations: Vec<Destination>,
    /// `disabled`, `locked`, `needs_config`, `stopped`, `starting`, `running`, `crashed` or
    /// `invalid`.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Its connection to its platform, while it runs and once it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<ConnectionView>,
}

/// `GET /api/integrations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IntegrationListView {
    pub installed: Vec<IntegrationView>,
    /// A master password is set and not unlocked: saved configs cannot be read or changed.
    pub locked: bool,
}

/// An upload waiting for the owner's approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIntegrationView {
    pub token: String,
    pub id: String,
    pub name: String,
    pub version: String,
    /// Approved without typing `TRUST <KEYID>`.
    pub official: bool,
    pub key_id: String,
    pub publisher_key: String,
    /// The hosts the plugin says it talks to.
    pub domains: Vec<String>,
    pub scopes: Vec<String>,
    /// The scopes the installed version was not granted.
    pub new_scopes: Vec<String>,
}

/// What an upload led to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IntegrationUpload {
    Installed(Box<IntegrationView>),
    Pending(Box<PendingIntegrationView>),
}

impl Runtime {
    fn integration_records(&self) -> Result<Vec<IntegrationRecord>, ApiError> {
        mochi_store::integrations(self.connection()).map_err(|e| self.api_error(e))
    }

    fn integration_record(&self, id: &str) -> Result<Option<IntegrationRecord>, ApiError> {
        let records = self.integration_records()?;
        Ok(records.into_iter().find(|record| record.id == id))
    }

    fn required_integration(&self, id: &str) -> Result<IntegrationRecord, ApiError> {
        self.integration_record(id)?
            .ok_or_else(|| ApiError::not_found(format!("No integration is called {id:?}")))
    }

    pub fn integration_list(&self) -> Result<IntegrationListView, ApiError> {
        Ok(IntegrationListView {
            installed: self
                .integration_records()?
                .iter()
                .map(|record| self.integration_view(record))
                .collect::<Result<_, _>>()?,
            locked: self.vault_status()? == VaultStatus::Locked,
        })
    }

    fn integration_view(&self, record: &IntegrationRecord) -> Result<IntegrationView, ApiError> {
        let manifest = self.integrations.manifest(&record.id);
        let access = mochi_store::integration_access(self.connection(), &record.id)
            .map_err(|e| self.api_error(e))?;
        let destinations = mochi_store::integration_destinations(self.connection(), &record.id)
            .map_err(|e| self.api_error(e))?;
        let (state, problem) = self.integration_state(record)?;
        let config = self.integrations.configs.get(&record.id);
        Ok(IntegrationView {
            id: record.id.clone(),
            name: manifest.map_or_else(|| record.id.clone(), |m| m.name.clone()),
            version: record.version.clone(),
            official: record.official,
            key_id: key_id(&record.publisher_key).unwrap_or_default(),
            publisher_key: key_line(&record.publisher_key).to_string(),
            enabled: record.enabled,
            scopes: record.scopes.clone(),
            domains: manifest.map(|m| m.domains.clone()).unwrap_or_default(),
            config_fields: manifest
                .map(|m| m.config_fields.clone())
                .unwrap_or_default(),
            translations: manifest.map(|m| m.translations.clone()).unwrap_or_default(),
            configured: config
                .zip(manifest)
                .map(|(config, manifest)| config.configured(manifest))
                .unwrap_or_default(),
            values: config
                .zip(manifest)
                .map(|(config, manifest)| config.shown(manifest))
                .unwrap_or_default(),
            access,
            destinations: serde_json::from_str(&destinations).unwrap_or_default(),
            state,
            problem: problem.map(|problem| self.redact(&problem)),
            connection: self
                .integrations
                .keepers
                .get(&record.id)
                .and_then(|keeper| keeper.connection.clone()),
        })
    }

    /// The state as the API names it, and why when it cannot run.
    fn integration_state(
        &self,
        record: &IntegrationRecord,
    ) -> Result<(&'static str, Option<String>), ApiError> {
        if !record.enabled {
            return Ok(("disabled", None));
        }
        let manifest = match self.integrations.plugins.get(&record.id) {
            Some(Slot::Invalid(problem)) => return Ok(("invalid", Some(problem.clone()))),
            Some(Slot::Ready(manifest)) => manifest,
            // Being installed or removed.
            None => return Ok(("stopped", None)),
        };
        if self.ready_config(&record.id, manifest).is_some() {
            let Some(keeper) = self.integrations.keepers.get(&record.id) else {
                return Ok(("stopped", None));
            };
            return Ok(match keeper.supervisor.state() {
                PluginState::Running => ("running", None),
                // Kept running, so about to start.
                PluginState::Stopped | PluginState::Starting => ("starting", None),
                PluginState::Crashed { text } => ("crashed", Some(text)),
                PluginState::Invalid { text } => ("invalid", Some(text)),
            });
        }
        Ok(match self.vault_status()? {
            VaultStatus::Locked => ("locked", None),
            _ => ("needs_config", None),
        })
    }

    /// The config a plugin runs with, once it has everything its manifest asks for. One that
    /// asks for nothing needs none, but waits for the unlock like the others.
    fn ready_config(&self, id: &str, manifest: &IntegrationManifest) -> Option<IntegrationConfig> {
        if !matches!(self.vault_status(), Ok(status) if status != VaultStatus::Locked) {
            return None;
        }
        let config = self
            .integrations
            .configs
            .get(id)
            .unwrap_or(&IntegrationConfig::default())
            .in_use(manifest);
        config.missing(manifest).is_none().then_some(config)
    }

    /// Starts, reconfigures and stops the plugins to match the owner's records and settings:
    /// one runs while it is enabled, its files passed their check and everything it asks for is
    /// filled in. Called after every change to any of those.
    pub(super) fn refresh_integrations(&mut self) {
        let Some(runtime) = self.handle.clone() else {
            return;
        };
        let records = match self.integration_records() {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(error = %error.message(), "could not read the integrations");
                return;
            }
        };
        let mut wanted = HashSet::new();
        for record in records {
            let id = &record.id;
            if !record.enabled || self.integrations.changing.contains(id) {
                continue;
            }
            let Some(manifest) = self.integrations.manifest(id) else {
                continue;
            };
            let Some(config) = self.ready_config(id, manifest) else {
                continue;
            };
            let Some(source) = self.integrations.source(&record, manifest) else {
                continue;
            };
            // An access list that cannot be read allows no one.
            let access = mochi_store::integration_access(self.connection(), id)
                .unwrap_or_else(|_| IntegrationAccess::closed());
            let pings = access
                .users
                .iter()
                .filter(|user| user.ping)
                .map(|user| user.id.clone())
                .collect();
            let settings = Settings {
                secrets: config.secrets(Some(manifest)).cloned().collect(),
                config,
                users: access.users.into_iter().map(|user| user.id).collect(),
                chats: access.chats.into_iter().map(|chat| chat.id).collect(),
                open: access.open,
            };
            wanted.insert(id.clone());
            if let Some(keeper) = self.integrations.keepers.get(id) {
                keeper.configure(settings, pings);
                continue;
            }
            let turn = self.integrations.stop(id);
            let supervisor = Arc::new(IntegrationSupervisor::new(
                source,
                Arc::new(|text: &str| redact_secrets(text, [])),
                self.integrations.restarts.clone(),
            ));
            let keeper = Keeper::start(
                id.clone(),
                supervisor,
                settings,
                pings,
                turn,
                runtime.clone(),
                self.integrations.timeout,
            );
            self.integrations.keepers.insert(id.clone(), keeper);
        }
        // Dropping a keeper stops its plugin.
        self.integrations
            .keepers
            .retain(|id, _| wanted.contains(id));
    }

    /// Takes in what a keeper says of its plugin, unless the plugin was replaced meanwhile.
    fn integration_reported(
        &mut self,
        id: &str,
        supervisor: &Arc<IntegrationSupervisor>,
        report: Report,
    ) {
        let Some(keeper) = self
            .integrations
            .keepers
            .get_mut(id)
            .filter(|keeper| Arc::ptr_eq(&keeper.supervisor, supervisor))
        else {
            return;
        };
        match report {
            Report::State => {}
            Report::Connection(connection) => {
                if connection.is_none() {
                    // This start of it is over, and the questions asked through it too.
                    keeper.prompts = commands::Prompts::default();
                }
                if keeper.connection == connection {
                    return;
                }
                keeper.connection = connection;
            }
            Report::Destinations(destinations) => {
                let text = serde_json::to_string(&destinations).expect("destinations are JSON");
                let stored = mochi_store::integration_destinations(self.connection(), id);
                if stored.is_ok_and(|stored| stored == text) {
                    return;
                }
                if let Err(error) =
                    mochi_store::set_integration_destinations(self.connection(), id, &text)
                {
                    tracing::warn!(%error, "could not save where an integration can post");
                    return;
                }
            }
        }
        self.invalidate(&[Topic::Integrations]);
    }
}
