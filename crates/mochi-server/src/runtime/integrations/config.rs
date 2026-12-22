//! What the owner filled in for each integration: bot tokens and the like.
//!
//! Stored as a notification channel is: plaintext while no master password is set, only sealed
//! once one is, and in memory only after an unlock. No answer, log or `{:?}` ever holds a value.

use std::collections::BTreeMap;

use mochi_domain::{Topic, VaultStatus};
use mochi_plugin_protocol::integration::{ConfigField, FieldKind, IntegrationManifest};
use mochi_store::{key_line, IntegrationRecord};
use mochi_vault::{open, seal, DataKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use super::IntegrationView;
use crate::error::ApiError;
use crate::runtime::{unix_ms, Runtime};

/// Bytes one value may have, so that every field at its longest fits one request.
const VALUE_MAX: usize = 4096;

/// One value, and whether its field was secret when it was saved. Wiped when dropped.
#[derive(Clone, PartialEq, Eq)]
struct Saved {
    secret: bool,
    value: Zeroizing<String>,
}

/// How a value is stored: a secret as plain text, any other as `{"plain": …}`. What is not marked
/// counts as secret, so no later manifest can make it readable.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Stored {
    Secret(String),
    Plain { plain: String },
}

/// One integration's config: field name to value.
#[derive(Clone, Default, PartialEq, Eq)]
pub(in crate::runtime) struct IntegrationConfig(BTreeMap<String, Saved>);

/// Names only: a `{:?}` in a log or an error must not print a token.
impl std::fmt::Debug for IntegrationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl IntegrationConfig {
    fn parse(text: &str) -> Option<Self> {
        let stored: BTreeMap<String, Stored> = serde_json::from_str(text).ok()?;
        let saved = stored.into_iter().map(|(name, stored)| {
            let (secret, value) = match stored {
                Stored::Secret(value) => (true, value),
                Stored::Plain { plain } => (false, plain),
            };
            let value = Zeroizing::new(value);
            (name, Saved { secret, value })
        });
        Some(IntegrationConfig(saved.collect()))
    }

    fn text(&self) -> Zeroizing<String> {
        let stored: BTreeMap<&str, serde_json::Value> = self
            .0
            .iter()
            .map(|(name, saved)| {
                let value = saved.value.as_str();
                let stored = if saved.secret {
                    json!(value)
                } else {
                    json!({ "plain": value })
                };
                (name.as_str(), stored)
            })
            .collect();
        Zeroizing::new(serde_json::to_string(&stored).expect("a map of strings is JSON"))
    }

    /// The values as `configure` carries them; the link wipes them once written.
    pub(super) fn plain(&self) -> BTreeMap<String, String> {
        self.0
            .iter()
            .map(|(name, saved)| (name.clone(), saved.value.to_string()))
            .collect()
    }

    /// The saved value of `field`, unless this version of the plugin cannot have it: one it would
    /// not accept, or one saved as a secret that the field would now show.
    fn usable(&self, field: &ConfigField) -> Option<&Saved> {
        self.0
            .get(&field.name)
            .filter(|saved| (field.secret || !saved.secret) && accepts(field, &saved.value))
    }

    /// What the plugin runs with: the usable values of what `manifest` asks for, and its
    /// defaults for the rest.
    pub(super) fn in_use(&self, manifest: &IntegrationManifest) -> Self {
        let values = manifest.config_fields.iter().filter_map(|field| {
            let saved = self.usable(field).cloned().or_else(|| {
                let value = Zeroizing::new(field.default.clone()?);
                Some(Saved {
                    secret: field.secret,
                    value,
                })
            })?;
            Some((field.name.clone(), saved))
        });
        IntegrationConfig(values.collect())
    }

    /// The label of the first field `manifest` needs that has no value here. Asked of
    /// [`Self::in_use`], where defaults count.
    pub(super) fn missing<'m>(&self, manifest: &'m IntegrationManifest) -> Option<&'m str> {
        manifest
            .config_fields
            .iter()
            .find(|field| !field.optional && !self.0.contains_key(&field.name))
            .map(|field| field.label.as_str())
    }

    /// The fields of `manifest` with a usable saved value, by name.
    pub(super) fn configured(&self, manifest: &IntegrationManifest) -> Vec<String> {
        let fields = manifest.config_fields.iter();
        let mut names: Vec<String> = fields
            .filter(|field| self.usable(field).is_some())
            .map(|field| field.name.clone())
            .collect();
        names.sort();
        names
    }

    /// The values the owner may see again: those that are not secret.
    pub(super) fn shown(&self, manifest: &IntegrationManifest) -> BTreeMap<String, String> {
        let fields = manifest.config_fields.iter().filter(|field| !field.secret);
        fields
            .filter_map(|field| Some((field.name.clone(), self.usable(field)?.value.to_string())))
            .collect()
    }

    /// The values that must never appear in a text leaving the runtime: what was saved as a
    /// secret, or is one now. Without the manifest nothing says the latter, so all of them.
    pub(super) fn secrets<'a>(
        &'a self,
        manifest: Option<&'a IntegrationManifest>,
    ) -> impl Iterator<Item = &'a Zeroizing<String>> + 'a {
        self.0
            .iter()
            .filter(move |(name, saved)| {
                saved.secret
                    || manifest.is_none_or(|manifest| {
                        !manifest
                            .config_fields
                            .iter()
                            .any(|field| &&field.name == name && !field.secret)
                    })
            })
            .map(|(_, saved)| &saved.value)
    }
}

/// Whether `value` can be the value of `field`.
pub(super) fn accepts(field: &ConfigField, value: &str) -> bool {
    match field.kind {
        FieldKind::Text => {
            !value.is_empty()
                && value.trim() == value
                && value.len() <= VALUE_MAX
                && !value.chars().any(char::is_control)
        }
        FieldKind::Number => value.parse::<i64>().is_ok_and(|number| {
            // Written one way only, so the plugin never meets `+5` or `007`.
            number.to_string() == value
                && field.min.is_none_or(|min| min <= number)
                && field.max.is_none_or(|max| number <= max)
        }),
        FieldKind::Toggle => matches!(value, "true" | "false"),
        FieldKind::Select => field.options.iter().any(|option| option.value == value),
    }
}

/// What to say about a value `field` does not accept.
fn refusal(field: &ConfigField) -> String {
    let label = &field.label;
    match field.kind {
        FieldKind::Text => format!("{label} is too long or has characters that cannot be used"),
        FieldKind::Number => match (field.min, field.max) {
            (Some(min), Some(max)) => format!("{label} must be a whole number from {min} to {max}"),
            (Some(min), None) => format!("{label} must be a whole number, {min} or more"),
            (None, Some(max)) => format!("{label} must be a whole number, {max} or less"),
            (None, None) => format!("{label} must be a whole number"),
        },
        FieldKind::Toggle => format!("{label} must be on or off"),
        FieldKind::Select => format!("{label} must be one of its choices"),
    }
}

fn context(id: &str) -> String {
    format!("integration-config:{id}")
}

impl Runtime {
    /// The installed plugin, if it is still `publisher`'s: what the owner enters on a page opened
    /// for one publisher's plugin never goes to another's.
    pub(super) fn integration_from(
        &self,
        id: &str,
        publisher: &str,
    ) -> Result<IntegrationRecord, ApiError> {
        let record = self.required_integration(id)?;
        // The page only ever gets the key line, without the comment above it.
        if key_line(&record.publisher_key) != key_line(publisher) {
            return Err(ApiError::conflict(
                "Another publisher's plugin is installed now. Check it before you fill in its settings.",
            ));
        }
        Ok(record)
    }

    /// Saves what the owner filled in, sealed if a master password is set. A field left out keeps
    /// its saved value, and an empty one that is optional or has a default is cleared. Refused while locked, since it could not be sealed, and when the plugin
    /// is no longer `publisher`'s.
    pub fn set_integration_config(
        &mut self,
        id: &str,
        publisher: &str,
        values: BTreeMap<String, String>,
    ) -> Result<IntegrationView, ApiError> {
        let given: BTreeMap<String, Zeroizing<String>> = values
            .into_iter()
            .map(|(name, value)| (name, Zeroizing::new(value)))
            .collect();
        let record = self.integration_from(id, publisher)?;
        let vault = self.vault_status()?;
        if vault == VaultStatus::Locked {
            return Err(ApiError::bad_request(
                "Unlock the master password before saving a plugin's settings",
            ));
        }
        let manifest = self.integrations.manifest(id).ok_or_else(|| {
            ApiError::conflict("This plugin cannot be read, so its settings cannot be saved")
        })?;
        for (name, value) in &given {
            let Some(field) = manifest.config_fields.iter().find(|f| &f.name == name) else {
                return Err(ApiError::bad_request("The plugin has no such setting"));
            };
            let value = value.trim();
            if value.is_empty() && (field.optional || field.default.is_some()) {
                continue;
            }
            if value.is_empty() {
                return Err(ApiError::bad_request(format!("{} is missing", field.label)));
            }
            if !accepts(field, value) {
                return Err(ApiError::bad_request(refusal(field)));
            }
        }
        // Only what this version asks for: a field it dropped is not kept around.
        let mut config = IntegrationConfig::default();
        let saved = self.integrations.configs.get(id);
        for field in &manifest.config_fields {
            let value = match given.get(&field.name).map(|value| value.trim()) {
                Some("") => None,
                Some(value) => Some(Zeroizing::new(value.to_string())),
                None => saved
                    .and_then(|saved| saved.usable(field))
                    .map(|saved| saved.value.clone()),
            };
            if let Some(value) = value {
                let secret = field.secret;
                config.0.insert(field.name.clone(), Saved { secret, value });
            }
        }
        if let Some(label) = config.in_use(manifest).missing(manifest) {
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

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn manifest(fields: Value) -> IntegrationManifest {
        serde_json::from_value(json!({
            "kind": "integration", "id": "acme", "name": "Acme", "version": "1.0.0",
            "protocol_version": 1, "config_fields": fields, "domains": [], "scopes": []
        }))
        .unwrap()
    }

    fn size(options: &[&str], default: &str) -> Value {
        let options: Vec<Value> = options
            .iter()
            .map(|value| json!({ "value": value, "label": value }))
            .collect();
        json!([{ "name": "size", "label": "Size", "secret": false, "type": "select",
                 "default": default, "options": options }])
    }

    fn saved(text: &str) -> IntegrationConfig {
        IntegrationConfig::parse(text).unwrap()
    }

    fn sent(config: &IntegrationConfig, manifest: &IntegrationManifest) -> Value {
        json!(config.in_use(manifest).plain())
    }

    #[test]
    fn defaults_are_sent_until_the_owner_chooses() {
        let manifest = manifest(size(&["s", "l"], "s"));
        assert_eq!(
            sent(&IntegrationConfig::default(), &manifest),
            json!({ "size": "s" })
        );
        let chosen = saved(r#"{"size":{"plain":"l"}}"#);
        assert_eq!(sent(&chosen, &manifest), json!({ "size": "l" }));
    }

    #[test]
    fn a_value_no_longer_offered_falls_back_to_the_default() {
        let manifest = manifest(size(&["s", "m"], "m"));
        let chosen = saved(r#"{"size":{"plain":"l"}}"#);
        assert_eq!(sent(&chosen, &manifest), json!({ "size": "m" }));
        assert!(chosen.configured(&manifest).is_empty());
        assert!(chosen.shown(&manifest).is_empty());
    }

    #[test]
    fn only_a_required_field_without_a_default_is_missing() {
        let manifest = manifest(json!([
            { "name": "a", "label": "A", "secret": false, "optional": true },
            { "name": "b", "label": "B", "secret": false, "default": "x" },
            { "name": "c", "label": "C", "secret": true }
        ]));
        let empty = IntegrationConfig::default();
        assert_eq!(empty.in_use(&manifest).missing(&manifest), Some("C"));
        let filled = saved(r#"{"c":"secret"}"#);
        assert_eq!(filled.in_use(&manifest).missing(&manifest), None);
    }

    /// Text that was readable and is now called secret is hidden from then on, and still used.
    #[test]
    fn a_plain_value_can_become_secret() {
        let manifest = manifest(json!([{ "name": "a", "label": "A", "secret": true }]));
        let config = saved(r#"{"a":{"plain":"open"}}"#);
        assert_eq!(sent(&config, &manifest), json!({ "a": "open" }));
        assert!(config.shown(&manifest).is_empty());
        assert_eq!(config.secrets(Some(&manifest)).count(), 1);
    }
}
