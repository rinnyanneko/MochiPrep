//! The integration plugins (chat platforms) the owner installed: their state, and what the
//! Settings page is shown. `manage` holds the owner's changes, `config` what they filled in.
//!
//! As with exchange plugins, which ones run comes from the owner's records and the files under
//! the plugins folder, a plugin's key comes from its record and never from the files, and its
//! files are checked again before every start. Both kinds share that folder and one namespace
//! of ids.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use mochi_domain::VaultStatus;
use mochi_plugin_host::package::key_id;
use mochi_plugin_host::{InstalledTrust, IntegrationInstaller};
use mochi_plugin_protocol::integration::{ConfigField, Destination, IntegrationManifest, Scope};
use mochi_store::{key_line, IntegrationAccess, IntegrationRecord};
use serde::Serialize;

use super::plugins::Pending;
use super::Runtime;
use crate::error::ApiError;
use config::IntegrationConfig;

mod config;
mod manage;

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
    plugins: HashMap<String, Slot>,
    /// Uploads waiting for the owner's approval.
    pending: Pending<IntegrationManifest>,
    /// What the owner filled in, by id; empty while the master password is locked.
    configs: HashMap<String, IntegrationConfig>,
    /// Being installed or removed right now.
    changing: HashSet<String>,
}

impl Integrations {
    pub(super) fn new(
        installer: Option<Arc<IntegrationInstaller>>,
        records: &[IntegrationRecord],
    ) -> Self {
        let mut integrations = Integrations {
            installer,
            ..Default::default()
        };
        for record in records {
            integrations.load(record);
        }
        integrations
    }

    /// Reads `record`'s plugin from its files, in place of what was read before.
    fn load(&mut self, record: &IntegrationRecord) {
        let slot = match &self.installer {
            Some(installer) => check_files(installer, record),
            None => Slot::Invalid("There is no plugins folder".into()),
        };
        self.plugins.insert(record.id.clone(), slot);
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

/// The key a plugin's files are checked with: from the owner's record only.
fn trust_of(record: &IntegrationRecord) -> InstalledTrust {
    if record.official {
        InstalledTrust::Official
    } else {
        InstalledTrust::Publisher(record.publisher_key.clone())
    }
}

/// Scopes as the API and the records name them.
fn scope_names(scopes: &BTreeSet<Scope>) -> Vec<String> {
    scopes
        .iter()
        .map(|scope| match scope {
            Scope::Notify => "notify".to_string(),
        })
        .collect()
}

/// One installed integration. Never a config value, only which ones are set.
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
    /// The config fields with a saved value.
    pub configured: Vec<String>,
    pub access: IntegrationAccess,
    /// Where it last said it can post.
    pub destinations: Vec<Destination>,
    /// `disabled`, `locked`, `needs_config`, `stopped`, `starting`, `running`, `crashed` or
    /// `invalid`.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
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
    Installed(IntegrationView),
    Pending(PendingIntegrationView),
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
            configured: config
                .zip(manifest)
                .map(|(config, manifest)| config.configured(manifest))
                .unwrap_or_default(),
            access,
            destinations: serde_json::from_str(&destinations).unwrap_or_default(),
            state,
            problem: problem.map(|problem| self.redact(&problem)),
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
            return Ok(("stopped", None));
        }
        Ok(match self.vault_status()? {
            VaultStatus::Locked => ("locked", None),
            _ => ("needs_config", None),
        })
    }

    /// The config a plugin runs with, once it has everything its manifest asks for. One that
    /// asks for nothing needs none.
    fn ready_config(&self, id: &str, manifest: &IntegrationManifest) -> Option<IntegrationConfig> {
        let config = self
            .integrations
            .configs
            .get(id)
            .cloned()
            .unwrap_or_default();
        config.missing(manifest).is_none().then_some(config)
    }
}
