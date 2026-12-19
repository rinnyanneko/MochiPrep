//! What the owner filled in for each integration: bot tokens and the like.
//!
//! Stored as a notification channel is: plaintext while no master password is set, only sealed
//! once one is, and in memory only after an unlock. No answer, log or `{:?}` ever holds a value.

use std::collections::BTreeMap;

use mochi_domain::{Topic, VaultStatus};
use mochi_plugin_protocol::integration::IntegrationManifest;
use mochi_store::key_line;
use mochi_vault::{open, seal, DataKey};
use zeroize::Zeroizing;

use super::IntegrationView;
use crate::error::ApiError;
use crate::runtime::{unix_ms, Runtime};

/// Bytes one value may have, so that every field at its longest fits one request.
const VALUE_MAX: usize = 4096;

/// One integration's config: field name to value. Wiped when dropped.
#[derive(Clone, Default, PartialEq, Eq)]
pub(in crate::runtime) struct IntegrationConfig(BTreeMap<String, Zeroizing<String>>);

/// Names only: a `{:?}` in a log or an error must not print a token.
impl std::fmt::Debug for IntegrationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl IntegrationConfig {
    fn parse(text: &str) -> Option<Self> {
        serde_json::from_str::<BTreeMap<String, String>>(text)
            .ok()
            .map(Self::from)
    }

    fn text(&self) -> Zeroizing<String> {
        let values: BTreeMap<&str, &str> = self
            .0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        Zeroizing::new(serde_json::to_string(&values).expect("a map of strings is JSON"))
    }

    /// The values as `configure` carries them; the link wipes them once written.
    pub(super) fn plain(&self) -> BTreeMap<String, String> {
        self.0
            .iter()
            .map(|(name, value)| (name.clone(), value.to_string()))
            .collect()
    }

    /// Only what `manifest` asks for: what an update dropped is not sent any more.
    pub(super) fn declared(&self, manifest: &IntegrationManifest) -> Self {
        let mut config = self.clone();
        config
            .0
            .retain(|name, _| manifest.config_fields.iter().any(|f| &f.name == name));
        config
    }

    /// The label of the first field `manifest` needs that has no value.
    pub(super) fn missing<'m>(&self, manifest: &'m IntegrationManifest) -> Option<&'m str> {
        manifest
            .config_fields
            .iter()
            .find(|field| !self.0.contains_key(&field.name))
            .map(|field| field.label.as_str())
    }

    /// The fields of `manifest` that have a value, by name.
    pub(super) fn configured(&self, manifest: &IntegrationManifest) -> Vec<String> {
        let known = |name: &&String| manifest.config_fields.iter().any(|f| &f.name == *name);
        self.0.keys().filter(known).cloned().collect()
    }

    /// The values that must never appear in a text leaving the runtime. Without the manifest
    /// nothing says which are secret, so all of them.
    pub(super) fn secrets<'a>(
        &'a self,
        manifest: Option<&'a IntegrationManifest>,
    ) -> impl Iterator<Item = &'a Zeroizing<String>> + 'a {
        self.0
            .iter()
            .filter(move |(name, _)| {
                manifest.is_none_or(|manifest| {
                    !manifest
                        .config_fields
                        .iter()
                        .any(|field| &&field.name == name && !field.secret)
                })
            })
            .map(|(_, value)| value)
    }
}

impl From<BTreeMap<String, String>> for IntegrationConfig {
    fn from(values: BTreeMap<String, String>) -> Self {
        IntegrationConfig(
            values
                .into_iter()
                .map(|(name, value)| (name, Zeroizing::new(value)))
                .collect(),
        )
    }
}

fn context(id: &str) -> String {
    format!("integration-config:{id}")
}

impl Runtime {
    /// Saves what the owner filled in, sealed if a master password is set. A field left out keeps
    /// its saved value. Refused while locked, since it could not be sealed, and when the plugin
    /// is no longer `publisher`'s.
    pub fn set_integration_config(
        &mut self,
        id: &str,
        publisher: &str,
        values: BTreeMap<String, String>,
    ) -> Result<IntegrationView, ApiError> {
        let given = IntegrationConfig::from(values);
        let record = self.required_integration(id)?;
        // The page only ever gets the key line, without the comment above it.
        if key_line(&record.publisher_key) != key_line(publisher) {
            return Err(ApiError::conflict(
                "Another publisher's plugin is installed now. Check it before you fill in its settings.",
            ));
        }
        let vault = self.vault_status()?;
        if vault == VaultStatus::Locked {
            return Err(ApiError::bad_request(
                "Unlock the master password before saving a plugin's settings",
            ));
        }
        let manifest = self.integrations.manifest(id).ok_or_else(|| {
            ApiError::conflict("This plugin cannot be read, so its settings cannot be saved")
        })?;
        for (name, value) in &given.0 {
            let Some(field) = manifest.config_fields.iter().find(|f| &f.name == name) else {
                return Err(ApiError::bad_request("The plugin has no such setting"));
            };
            let value = value.trim();
            if value.is_empty() {
                return Err(ApiError::bad_request(format!("{} is missing", field.label)));
            }
            if value.len() > VALUE_MAX || value.chars().any(char::is_control) {
                return Err(ApiError::bad_request(format!(
                    "{} is too long or has characters that cannot be used",
                    field.label
                )));
            }
        }
        // Only what this version asks for: a field it dropped is not kept around.
        let mut config = IntegrationConfig::default();
        let saved = self.integrations.configs.get(id);
        for field in &manifest.config_fields {
            let value = match given.0.get(&field.name) {
                Some(value) => Some(Zeroizing::new(value.trim().to_string())),
                None => saved.and_then(|saved| saved.0.get(&field.name)).cloned(),
            };
            if let Some(value) = value {
                config.0.insert(field.name.clone(), value);
            }
        }
        if let Some(label) = config.missing(manifest) {
            return Err(ApiError::bad_request(format!("{label} is missing")));
        }
        let text = config.text();
        let now = unix_ms();
        match self.data_key() {
            Some(key) => {
                let sealed = seal(key, &text, &context(id));
                mochi_store::save_sealed_integration_config(self.connection(), id, &sealed, now)
            }
            None => mochi_store::save_integration_config(self.connection(), id, &text, now),
        }
        .map_err(|e| self.api_error(e))?;
        self.integrations.configs.insert(id.to_string(), config);
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
        self.integration_view(&record)
    }

    /// Every secret the owner gave an integration, for redaction.
    pub(in crate::runtime) fn integration_secrets(&self) -> Vec<String> {
        self.integrations
            .configs
            .iter()
            .flat_map(|(id, config)| config.secrets(self.integrations.manifest(id)))
            .map(|value| value.to_string())
            .collect()
    }

    /// Loads the plaintext configs at start, when no master password is set.
    pub(in crate::runtime) fn load_plain_integration_configs(
        &mut self,
    ) -> Result<(), mochi_store::StoreError> {
        for (id, text) in mochi_store::integration_configs(self.connection())? {
            let text = Zeroizing::new(text);
            match IntegrationConfig::parse(&text) {
                Some(config) => {
                    self.integrations.configs.insert(id, config);
                }
                None => tracing::warn!(%id, "ignored an integration's unreadable settings"),
            }
        }
        Ok(())
    }

    /// Every sealed config, opened, for an unlock. One that fails to open is skipped and
    /// reported, so a damaged row never blocks the unlock.
    pub(in crate::runtime) fn open_sealed_integration_configs(
        &self,
        data_key: &DataKey,
    ) -> Vec<(String, IntegrationConfig)> {
        let (opened, failed) = self.try_open_integration_configs(data_key);
        for id in failed {
            tracing::warn!(%id, "could not open an integration's sealed settings");
        }
        opened
    }

    /// Every sealed config, opened, for turning the password off. That deletes the sealed rows,
    /// so one that cannot be opened refuses it instead of being lost unseen.
    pub(in crate::runtime) fn open_all_sealed_integration_configs(
        &self,
        data_key: &DataKey,
    ) -> Result<Vec<(String, IntegrationConfig)>, ApiError> {
        let (opened, failed) = self.try_open_integration_configs(data_key);
        match failed.first() {
            None => Ok(opened),
            Some(id) => Err(ApiError::bad_request(format!(
                "The saved settings of the {id} integration could not be opened. Save them \
                 again, or remove it, in Settings > Integrations before turning the master \
                 password off."
            ))),
        }
    }

    /// The configs that opened, and the ids of those that did not (a read error counts as none
    /// opened).
    fn try_open_integration_configs(
        &self,
        data_key: &DataKey,
    ) -> (Vec<(String, IntegrationConfig)>, Vec<String>) {
        let sealed = match mochi_store::sealed_integration_configs(self.connection()) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "could not read the integrations' sealed settings");
                // Unreadable storage must never pass for no configs.
                let ids = mochi_store::saved_integration_config_ids(self.connection())
                    .ok()
                    .filter(|ids| !ids.is_empty())
                    .unwrap_or_else(|| vec!["first".into()]);
                return (Vec::new(), ids);
            }
        };
        let mut opened = Vec::new();
        let mut failed = Vec::new();
        for (id, value) in sealed {
            let text = open(data_key, &value, &context(&id))
                .ok()
                .map(Zeroizing::new);
            match text.and_then(|text| IntegrationConfig::parse(&text)) {
                Some(config) => opened.push((id, config)),
                None => failed.push(id),
            }
        }
        (opened, failed)
    }

    /// Seals every plaintext config, inside the caller's transaction (turning the password on).
    pub(in crate::runtime) fn seal_plain_integration_configs(
        conn: &rusqlite::Connection,
        data_key: &DataKey,
        now: i64,
    ) -> Result<(), mochi_store::StoreError> {
        for (id, text) in mochi_store::integration_configs(conn)? {
            let sealed = seal(data_key, &Zeroizing::new(text), &context(&id));
            mochi_store::save_sealed_integration_config(conn, &id, &sealed, now)?;
        }
        Ok(())
    }

    /// Writes opened configs back as plaintext, inside the caller's transaction (turning the
    /// password off).
    pub(in crate::runtime) fn unseal_integration_configs(
        conn: &rusqlite::Connection,
        configs: &[(String, IntegrationConfig)],
        now: i64,
    ) -> Result<(), mochi_store::StoreError> {
        for (id, config) in configs {
            mochi_store::save_integration_config(conn, id, &config.text(), now)?;
        }
        Ok(())
    }

    /// Makes `configs` the ones in use, after the vault opened or closed.
    pub(in crate::runtime) fn use_integration_configs(
        &mut self,
        configs: Vec<(String, IntegrationConfig)>,
    ) {
        self.integrations.configs = configs.into_iter().collect();
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
    }
}
