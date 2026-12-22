//! The owner's changes to integration plugins: install, approve, turn on and off, whom one may
//! serve, and remove.
//!
//! An upload, or a package from the official catalog, is held until the owner approves it, unless it updates an approved plugin under the
//! same key and asks for nothing new. A third-party key needs `TRUST <KEYID>` typed; an official
//! plugin only a confirmation, since what it may do is still the owner's choice.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use axum::body::Bytes;
use futures_util::FutureExt;
use mochi_domain::{ExchangeId, Topic};
use mochi_plugin_host::package::{safe_id, same_key, VerifiedIntegration};
use mochi_plugin_host::{IntegrationInstaller, SetAside};
use mochi_plugin_protocol::integration::{
    ConfigField, FieldKind, IntegrationManifest, Translations,
};
use mochi_store::{key_line, IntegrationAccess, IntegrationRecord, OPENABLE};

use super::config::accepts;
use super::keeper::Turn;
use super::{
    scope_names, set_unrecorded, unrecorded_changes, IntegrationUpload, IntegrationView,
    PendingIntegrationView,
};
use crate::error::ApiError;
use crate::runtime::catalog::{Catalog, CATALOG_OFFLINE_TEXT};
use crate::runtime::plugins::{
    blocking, check_package, mix_refusal, no_plugins_folder, CatalogView,
};
use crate::runtime::{internal_error, unix_ms, Runtime, RuntimeHandle};

/// Users, and chats, the owner can allow per plugin.
const ACCESS_MAX: usize = 50;
/// Discord snowflakes and Telegram user ids both fit in 20 decimal digits.
const USER_ID_DIGITS_MAX: usize = 20;
const ID_MAX: usize = 64;
/// An owner's name for someone, and what a plugin calls a place.
pub(super) const LABEL_MAX: usize = 64;
/// With the longest value each may hold, a config still fits the link's request buffer.
const CONFIG_FIELDS_MAX: usize = 16;
const OPTIONS_MAX: usize = 20;
const HELP_MAX: usize = 300;
const LANGUAGES_MAX: usize = 16;

/// What to do with a checked upload.
enum Upload {
    Install(Box<VerifiedIntegration>, Bytes),
    Pending(PendingIntegrationView),
}

fn is_label(text: &str) -> bool {
    text.chars().count() <= LABEL_MAX && !text.chars().any(char::is_control)
}

/// 1 to 64 printable ASCII characters without spaces.
pub(super) fn is_place_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ID_MAX && id.bytes().all(|b| b.is_ascii_graphic())
}

/// A text a plugin shows, of at most `max` characters on one line.
fn is_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

/// Whether the Settings page can draw `field`, and the owner fill it in.
fn is_field(field: &ConfigField) -> bool {
    let values: HashSet<&str> = field.options.iter().map(|o| o.value.as_str()).collect();
    let kind = match field.kind {
        FieldKind::Text => true,
        FieldKind::Number => match (field.min, field.max) {
            (Some(min), Some(max)) => min <= max,
            _ => true,
        },
        FieldKind::Toggle => !field.optional && field.default.is_some(),
        FieldKind::Select => {
            !field.optional
                && field.default.is_some()
                && (2..=OPTIONS_MAX).contains(&field.options.len())
                && values.len() == field.options.len()
                && field
                    .options
                    .iter()
                    .all(|o| is_place_id(&o.value) && is_text(&o.label, LABEL_MAX))
        }
    };
    kind && is_place_id(&field.name)
        && is_text(&field.label, LABEL_MAX)
        && field.help.as_ref().is_none_or(|t| is_text(t, HELP_MAX))
        && field.section.as_ref().is_none_or(|t| is_text(t, LABEL_MAX))
        && field
            .default
            .as_ref()
            .is_none_or(|default| !field.secret && accepts(field, default))
        && (!field.secret || field.kind == FieldKind::Text)
        && (field.options.is_empty() || field.kind == FieldKind::Select)
        && (field.kind == FieldKind::Number || (field.min.is_none() && field.max.is_none()))
}

/// Whether every translation is of a text in `fields`, and fits where that one is shown.
fn are_translations(translations: &Translations, fields: &[ConfigField]) -> bool {
    let mut longest: HashMap<&str, usize> = HashMap::new();
    for field in fields {
        let short = [&field.label].into_iter().chain(&field.section);
        for text in short.chain(field.options.iter().map(|option| &option.label)) {
            longest.insert(text, LABEL_MAX);
        }
    }
    for help in fields.iter().filter_map(|field| field.help.as_ref()) {
        longest.entry(help).or_insert(HELP_MAX);
    }
    translations.len() <= LANGUAGES_MAX
        && translations.iter().all(|(language, texts)| {
            is_place_id(language)
                && texts.iter().all(|(text, translation)| {
                    longest
                        .get(text.as_str())
                        .is_some_and(|max| is_text(translation, *max))
                })
        })
}

/// Refuses a manifest the Settings page could not show or the owner could not fill in.
fn check_manifest(manifest: &IntegrationManifest) -> Result<(), ApiError> {
    let fields = &manifest.config_fields;
    let names: HashSet<&str> = fields.iter().map(|field| field.name.as_str()).collect();
    let ok = is_text(&manifest.name, LABEL_MAX)
        && fields.len() <= CONFIG_FIELDS_MAX
        && names.len() == fields.len()
        && fields.iter().all(is_field)
        && are_translations(&manifest.translations, fields);
    if ok {
        return Ok(());
    }
    Err(ApiError::bad_request(
        "The plugin's manifest has a name or settings MochiPrep cannot use",
    ))
}

fn check_access(access: &IntegrationAccess) -> Result<(), ApiError> {
    if access.users.len() > ACCESS_MAX || access.chats.len() > ACCESS_MAX {
        return Err(ApiError::bad_request(format!(
            "Allow at most {ACCESS_MAX} users and {ACCESS_MAX} chats"
        )));
    }
    let user_id = |id: &str| {
        !id.is_empty() && id.len() <= USER_ID_DIGITS_MAX && id.bytes().all(|b| b.is_ascii_digit())
    };
    if !access.users.iter().all(|user| user_id(&user.id)) {
        return Err(ApiError::bad_request("A user id is a number"));
    }
    if !access.chats.iter().all(|chat| is_place_id(&chat.id)) {
        return Err(ApiError::bad_request(
            "A chat id is up to 64 letters, digits and signs, without spaces",
        ));
    }
    let mut labels = access
        .users
        .iter()
        .map(|user| &user.label)
        .chain(access.chats.iter().map(|chat| &chat.label));
    if !labels.all(|label| is_label(label)) {
        return Err(ApiError::bad_request("A name is at most 64 characters"));
    }
    let users: HashSet<&str> = access.users.iter().map(|user| user.id.as_str()).collect();
    let chats: HashSet<&str> = access.chats.iter().map(|chat| chat.id.as_str()).collect();
    if users.len() != access.users.len() || chats.len() != access.chats.len() {
        return Err(ApiError::bad_request("A user or chat is listed twice"));
    }
    let open: HashSet<&str> = access.open.iter().map(String::as_str).collect();
    if open.len() != access.open.len() || !open.iter().all(|name| OPENABLE.contains(name)) {
        return Err(ApiError::bad_request(
            "Only commands that read can be opened, each once",
        ));
    }
    Ok(())
}

/// What the owner granted the installed plugin, if it was this package's very key they approved.
fn granted(record: IntegrationRecord, verified: &VerifiedIntegration) -> Option<Vec<String>> {
    (record.approved_at.is_some() && same_key(&record.publisher_key, verified.trusted_key()))
        .then_some(record.scopes)
}

impl Runtime {
    /// Whether an integration holds `id`, or is being installed under it. The exchange plugins'
    /// installer asks, since both kinds share one namespace.
    pub(in crate::runtime) fn integration_holds(&self, id: &str) -> Result<bool, ApiError> {
        Ok(self.integrations.changing.contains(id) || self.integration_record(id)?.is_some())
    }

    /// Refuses installing an integration under an id an exchange plugin holds.
    fn refuse_exchange_id(&self, id: &str) -> Result<(), ApiError> {
        // An id that cannot name an exchange is held by none.
        let Some(exchange) = ExchangeId::new(id) else {
            return Ok(());
        };
        if self.plugins_changing.contains(&exchange) || self.plugin_present(id)? {
            return Err(ApiError::conflict(format!(
                "An exchange plugin is already installed as {id:?}. Remove it first."
            )));
        }
        Ok(())
    }

    /// Starts a download of plugin `id` from the official catalog, one at a time.
    fn begin_download(
        &mut self,
        id: &str,
    ) -> Result<(Catalog, Arc<IntegrationInstaller>), ApiError> {
        if !safe_id(id) {
            return Err(ApiError::bad_request("That is not a plugin id"));
        }
        let integrations = &mut self.integrations;
        let catalog = integrations.catalog.clone();
        let catalog = catalog.ok_or_else(|| ApiError::bad_request(CATALOG_OFFLINE_TEXT))?;
        let installer = integrations.installer.clone();
        let installer = installer.ok_or_else(no_plugins_folder)?;
        if !integrations.downloading.insert(id.to_string()) {
            return Err(ApiError::conflict(
                "This plugin is being installed. Try again when that is done.",
            ));
        }
        Ok((catalog, installer))
    }

    fn integration_upload(
        &mut self,
        verified: VerifiedIntegration,
        bytes: Bytes,
    ) -> Result<Upload, ApiError> {
        let manifest = verified.manifest();
        check_manifest(manifest)?;
        self.refuse_exchange_id(&manifest.id)?;
        let record = self.integration_record(&manifest.id)?;
        mix_refusal(
            record.as_ref().map(|record| record.official),
            verified.official(),
            &manifest.name,
        )?;
        let scopes = scope_names(&manifest.scopes);
        let granted = record.and_then(|record| granted(record, &verified));
        let new_scopes: Vec<String> = scopes
            .iter()
            .filter(|scope| !granted.iter().flatten().any(|held| held == *scope))
            .cloned()
            .collect();
        if granted.is_some() && new_scopes.is_empty() {
            return Ok(Upload::Install(Box::new(verified), bytes));
        }
        let view = PendingIntegrationView {
            token: String::new(),
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            official: verified.official(),
            key_id: verified.key_id().to_string(),
            publisher_key: key_line(verified.trusted_key()).to_string(),
            domains: manifest.domains.clone(),
            scopes,
            new_scopes,
        };
        let token = self.integrations.pending.hold(verified, bytes);
        Ok(Upload::Pending(PendingIntegrationView { token, ..view }))
    }

    /// The held upload `token` names, once the owner confirmed it. It stays held until it is
    /// installed, so a refused install does not need another upload.
    fn approved_integration(
        &mut self,
        token: &str,
        confirmation: &str,
    ) -> Result<(VerifiedIntegration, Bytes), ApiError> {
        let held = self.integrations.pending.get(token)?;
        if held.verified.official() {
            if !confirmation.is_empty() {
                return Err(ApiError::bad_request("An official plugin needs no phrase"));
            }
        } else {
            let phrase = format!("TRUST {}", held.verified.key_id());
            if confirmation != phrase {
                return Err(ApiError::bad_request(format!("Type exactly: {phrase}")));
            }
        }
        Ok((held.verified.clone(), held.bytes.clone()))
    }

    /// The first half of an install (`install`: its name, and whether it is official) or a
    /// remove: refuses a mix of kinds or publishers and a change already under way, then stops
    /// the plugin. The caller waits for the returned turn before it touches the files, and
    /// always calls [`Self::finish_integration_change`].
    fn begin_integration_change(
        &mut self,
        id: &str,
        install: Option<(&str, bool)>,
    ) -> Result<(Arc<IntegrationInstaller>, Turn), ApiError> {
        let installer = self
            .integrations
            .installer
            .clone()
            .ok_or_else(no_plugins_folder)?;
        match install {
            Some((name, official)) => {
                self.refuse_exchange_id(id)?;
                let installed = self.integration_record(id)?.map(|record| record.official);
                mix_refusal(installed, official, name)?;
            }
            None => {
                self.required_integration(id)?;
            }
        }
        if self.integrations.changing.contains(id) {
            return Err(ApiError::conflict(
                "This plugin is being changed. Try again when that is done.",
            ));
        }
        // What an earlier change could not delete must not pass for this one's backup. Files that
        // change still has to put back are: `set_aside` sees to them once the plugin stopped.
        let unrecorded = unrecorded_changes(self.connection()).map_err(|e| self.api_error(e))?;
        let recorded = !unrecorded.iter().any(|other| other == id);
        if let Some(left) = installer.left_aside(id).filter(|_| recorded) {
            left.finish(true);
            if installer.left_aside(id).is_some() {
                return Err(ApiError::conflict(
                    "The plugin's earlier files could not be cleaned up. Try again in a moment.",
                ));
            }
        }
        set_unrecorded(self.connection(), id, true).map_err(|e| self.api_error(e))?;
        self.integrations.changing.insert(id.to_string());
        self.integrations.plugins.remove(id);
        Ok((installer, self.integrations.stop(id)))
    }

    /// The second half: records the outcome, then loads whatever the record and the files now
    /// say. The earlier files are deleted once that is recorded, and put back when it fails.
    fn finish_integration_change(
        &mut self,
        id: &str,
        outcome: Result<(Option<IntegrationRecord>, SetAside), String>,
    ) -> Result<(), ApiError> {
        self.integrations.changing.remove(id);
        let mut before = None;
        let written = match outcome {
            Ok((record, earlier)) => {
                let written = self.integration_record(id).and_then(|found| {
                    before = found;
                    self.record_integration_change(id, before.as_ref(), record)
                });
                earlier.finish(written.is_ok());
                written
            }
            Err(text) => Err(ApiError::bad_request(self.redact(&text))),
        };
        let after = self.integration_record(id)?;
        if let Some(record) = &after {
            self.integrations.load(record);
        }
        // The store dropped a removed plugin's config with its record, and that of one replaced
        // by another publisher, who must get neither the token nor the notifications.
        let same_publisher = matches!((&before, &after), (Some(before), Some(after))
            if before.same_publisher(after));
        if written.is_ok() && !same_publisher {
            self.integrations.configs.remove(id);
        }
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
        written
    }

    /// Writes what is installed now, and with it drops the routes to a removed plugin or to
    /// another publisher's, who never gets the old one's notifications. All of it or nothing.
    fn record_integration_change(
        &self,
        id: &str,
        before: Option<&IntegrationRecord>,
        record: Option<IntegrationRecord>,
    ) -> Result<(), ApiError> {
        let same_publisher = matches!((before, &record), (Some(before), Some(after))
            if before.same_publisher(after));
        let transaction = self
            .connection()
            .unchecked_transaction()
            .map_err(|e| self.api_error(mochi_store::StoreError::from(e)))?;
        if !same_publisher {
            self.forget_plugin_routes(id)?;
        }
        match record {
            Some(record) => mochi_store::upsert_integration(&transaction, &record),
            None => mochi_store::delete_integration(&transaction, id),
        }
        .and_then(|()| set_unrecorded(&transaction, id, false))
        .map_err(|e| self.api_error(e))?;
        transaction
            .commit()
            .map_err(|e| self.api_error(mochi_store::StoreError::from(e)))
    }

    pub fn set_integration_enabled(
        &mut self,
        id: &str,
        enabled: bool,
    ) -> Result<IntegrationView, ApiError> {
        let record = IntegrationRecord {
            enabled,
            ..self.required_integration(id)?
        };
        mochi_store::upsert_integration(self.connection(), &record)
            .map_err(|e| self.api_error(e))?;
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
        self.integration_view(&record)
    }

    /// Refused when the plugin is no longer `publisher`'s.
    pub fn set_integration_access(
        &mut self,
        id: &str,
        publisher: &str,
        access: &IntegrationAccess,
    ) -> Result<IntegrationView, ApiError> {
        let record = self.integration_from(id, publisher)?;
        check_access(access)?;
        mochi_store::set_integration_access(self.connection(), id, access)
            .map_err(|e| self.api_error(e))?;
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
        self.integration_view(&record)
    }

    /// `POST /api/integrations/{id}/retry`: reads the plugin's files again and starts it as if
    /// new, whatever it was doing.
    pub fn retry_integration(&mut self, id: &str) -> Result<IntegrationView, ApiError> {
        let record = self.required_integration(id)?;
        if self.integrations.changing.contains(id) {
            return Err(ApiError::conflict(
                "This plugin is being changed. Try again when that is done.",
            ));
        }
        self.integrations.stop(id);
        self.integrations.load(&record);
        self.refresh_integrations();
        self.invalidate(&[Topic::Integrations]);
        self.integration_view(&record)
    }
}

impl RuntimeHandle {
    /// `POST /api/integrations/upload`: checks the package, then installs it at once or holds it
    /// for approval.
    pub async fn upload_integration(&self, bytes: Bytes) -> Result<IntegrationUpload, ApiError> {
        let installer = self
            .call(|r| r.integrations.installer.clone())
            .await?
            .ok_or_else(no_plugins_folder)?;
        let verified = blocking({
            let bytes = bytes.clone();
            move || check_package(&installer, &bytes)
        })
        .await?
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
        self.take_integration(verified, bytes).await
    }

    /// Installs a checked package at once, or holds it for the owner's approval.
    async fn take_integration(
        &self,
        verified: VerifiedIntegration,
        bytes: Bytes,
    ) -> Result<IntegrationUpload, ApiError> {
        match self
            .call(move |r| r.integration_upload(verified, bytes))
            .await??
        {
            Upload::Pending(view) => Ok(IntegrationUpload::Pending(Box::new(view))),
            Upload::Install(verified, bytes) => Ok(IntegrationUpload::Installed(Box::new(
                self.install_integration(*verified, bytes, None).await?,
            ))),
        }
    }

    /// `GET /api/integrations/catalog`: the official integrations for this computer. Apart from
    /// the list of installed ones, which must not wait for a download.
    pub async fn integration_catalog(&self) -> Result<CatalogView, ApiError> {
        let (catalog, installer) = self
            .call(|r| {
                let integrations = &r.integrations;
                (integrations.catalog.clone(), integrations.installer.clone())
            })
            .await?;
        Ok(Catalog::view(catalog, installer).await)
    }

    /// `POST /api/integrations/install`: downloads the official plugin `id`, then goes on as
    /// with an upload of it. Runs as its own task, so it always ends what it began.
    pub async fn download_integration(&self, id: String) -> Result<IntegrationUpload, ApiError> {
        let handle = self.clone();
        tokio::spawn(async move {
            let begin = handle.call({
                let id = id.clone();
                move |r| r.begin_download(&id)
            });
            let (catalog, installer) = begin.await??;
            let download = async {
                let (verified, bytes) = catalog.fetch(installer, &id, None, None).await?;
                handle.take_integration(verified, bytes).await
            };
            let result = AssertUnwindSafe(download)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(internal_error()));
            let ended = handle.call(move |r| r.integrations.downloading.remove(&id));
            let _ = ended.await;
            result
        })
        .await
        .unwrap_or_else(|_| Err(internal_error()))
    }

    /// `POST /api/integrations/approve`: installs a held upload and grants what it asks for.
    pub async fn approve_integration(
        &self,
        token: String,
        confirmation: String,
    ) -> Result<IntegrationView, ApiError> {
        let (verified, bytes) = self
            .call({
                let token = token.clone();
                move |r| r.approved_integration(&token, &confirmation)
            })
            .await??;
        self.install_integration(verified, bytes, Some(token)).await
    }

    /// Stops the plugin, writes the package's files and records it. `held` is the approved
    /// upload's token; without one an earlier approval of the same key stands. Runs as its own
    /// task: a change once begun always finishes, even when the client goes away.
    async fn install_integration(
        &self,
        verified: VerifiedIntegration,
        bytes: Bytes,
        held: Option<String>,
    ) -> Result<IntegrationView, ApiError> {
        let handle = self.clone();
        tokio::spawn(async move { handle.install_integration_now(verified, bytes, held).await })
            .await
            .unwrap_or_else(|_| Err(internal_error()))
    }

    async fn install_integration_now(
        &self,
        verified: VerifiedIntegration,
        bytes: Bytes,
        held: Option<String>,
    ) -> Result<IntegrationView, ApiError> {
        let manifest = verified.manifest();
        let (id, name) = (manifest.id.clone(), manifest.name.clone());
        let scopes = scope_names(&manifest.scopes);
        let official = verified.official();
        let (installer, turn) = self
            .call({
                let (id, held) = (id.clone(), held.clone());
                let (verified, scopes) = (verified.clone(), scopes.clone());
                move |r| {
                    match &held {
                        // Another approval of the same upload may have installed it meanwhile.
                        Some(token) => {
                            r.integrations.pending.get(token)?;
                        }
                        // The owner may have removed or replaced the plugin meanwhile, and with
                        // it the approval this install stands on.
                        None => {
                            let granted = r
                                .integration_record(&id)?
                                .and_then(|record| granted(record, &verified));
                            if !granted.is_some_and(|held| scopes.iter().all(|s| held.contains(s)))
                            {
                                return Err(ApiError::conflict(
                                    "The installed plugin changed. Upload the package again.",
                                ));
                            }
                        }
                    }
                    r.begin_integration_change(&id, Some((&name, official)))
                }
            })
            .await??;
        // Held until the change is done: Windows cannot replace a running program.
        let _stopped = turn.lock_owned().await;
        let installed = blocking(move || installer.replace(&verified, &bytes))
            .await
            .and_then(|installed| {
                installed.map_err(|error| ApiError::bad_request(error.to_string()))
            })
            .map_err(|error| error.message().to_string());
        self.call(move |r| {
            // An update stays off when the owner turned the plugin off.
            let enabled = !matches!(r.integration_record(&id), Ok(Some(record)) if !record.enabled);
            let outcome = installed.map(|(plugin, earlier)| {
                let record = IntegrationRecord {
                    id: plugin.id,
                    version: plugin.version,
                    publisher_key: plugin.publisher_key,
                    official,
                    enabled,
                    approved_at: held.is_some().then(unix_ms),
                    scopes,
                };
                (Some(record), earlier)
            });
            r.finish_integration_change(&id, outcome)?;
            if let Some(token) = held {
                r.integrations.pending.forget(&token);
            }
            let record = r.required_integration(&id)?;
            r.integration_view(&record)
        })
        .await?
    }

    /// `DELETE /api/integrations/{id}`: stops the plugin, then deletes its files, its record and
    /// its config. Runs as its own task, as an install does.
    pub async fn remove_integration(&self, id: String) -> Result<(), ApiError> {
        let handle = self.clone();
        tokio::spawn(async move { handle.remove_integration_now(id).await })
            .await
            .unwrap_or_else(|_| Err(internal_error()))
    }

    async fn remove_integration_now(&self, id: String) -> Result<(), ApiError> {
        if !safe_id(&id) {
            return Err(ApiError::not_found(format!(
                "No integration is called {id:?}"
            )));
        }
        let (installer, turn) = self
            .call({
                let id = id.clone();
                move |r| r.begin_integration_change(&id, None)
            })
            .await??;
        let _stopped = turn.lock_owned().await;
        let removed = blocking({
            let id = id.clone();
            move || installer.set_aside(&id)
        })
        .await
        .and_then(|removed| removed.map_err(|error| ApiError::bad_request(error.to_string())))
        .map(|earlier| (None, earlier))
        .map_err(|error| error.message().to_string());
        self.call(move |r| r.finish_integration_change(&id, removed))
            .await?
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{check_access, check_manifest};

    fn usable(fields: Value, translations: Value) -> bool {
        let manifest = serde_json::from_value(json!({
            "kind": "integration", "id": "acme", "name": "Acme", "version": "1.0.0",
            "protocol_version": 1, "config_fields": fields, "domains": [], "scopes": [],
            "translations": translations
        }))
        .unwrap();
        check_manifest(&manifest).is_ok()
    }

    /// A field with `over` on top of a name, a label and `secret: false`.
    fn field(over: Value) -> Value {
        let mut field = json!({ "name": "f", "label": "Field", "secret": false });
        let over = over.as_object().unwrap().clone();
        field.as_object_mut().unwrap().extend(over);
        field
    }

    fn options(count: usize) -> Value {
        (0..count)
            .map(|n| json!({ "value": format!("v{n}"), "label": format!("Option {n}") }))
            .collect()
    }

    #[test]
    fn a_manifest_with_unusable_settings_is_refused() {
        let select = |count, default: &str| json!({ "type": "select", "options": options(count), "default": default });
        for good in [
            json!({}),
            json!({ "secret": true, "optional": true }),
            json!({ "help": "h".repeat(300), "section": "s".repeat(64), "default": "x" }),
            json!({ "type": "number", "min": -5, "max": -5, "default": "-5" }),
            json!({ "type": "number", "optional": true }),
            json!({ "type": "toggle", "default": "true" }),
            select(2, "v1"),
            select(20, "v19"),
        ] {
            assert!(usable(json!([field(good.clone())]), json!({})), "{good}");
        }
        let repeated = json!({ "type": "select", "default": "a", "options": [
            { "value": "a", "label": "A" }, { "value": "a", "label": "B" }] });
        let spaced = json!({ "type": "select", "default": "a", "options": [
            { "value": "a", "label": "A" }, { "value": "b c", "label": "B" }] });
        let unlabelled = json!({ "type": "select", "default": "a", "options": [
            { "value": "a", "label": "A" }, { "value": "b", "label": " " }] });
        for bad in [
            json!({ "label": " " }),
            json!({ "label": "l".repeat(65) }),
            json!({ "help": "h".repeat(301) }),
            json!({ "help": "two\nlines" }),
            json!({ "section": "s".repeat(65) }),
            json!({ "section": "" }),
            // A default the field would not take, or one for a secret.
            json!({ "default": "" }),
            json!({ "default": " x" }),
            json!({ "default": "a\tb" }),
            json!({ "secret": true, "default": "x" }),
            json!({ "type": "number", "default": "x" }),
            json!({ "type": "number", "default": "007" }),
            json!({ "type": "number", "max": 2, "default": "3" }),
            json!({ "type": "number", "min": 2, "max": 1 }),
            json!({ "type": "toggle", "default": "yes" }),
            json!({ "type": "toggle" }),
            select(2, "v2"),
            select(1, "v0"),
            select(21, "v0"),
            json!({ "type": "select", "options": options(2) }),
            repeated,
            spaced,
            unlabelled,
            // What belongs to another kind.
            json!({ "type": "toggle", "default": "true", "secret": true }),
            json!({ "type": "toggle", "default": "true", "optional": true }),
            json!({ "min": 1 }),
            json!({ "options": options(2) }),
        ] {
            assert!(!usable(json!([field(bad.clone())]), json!({})), "{bad}");
        }
    }

    #[test]
    fn translations_cover_only_texts_the_manifest_has() {
        let fields = json!([field(json!({
            "help": "Some help", "section": "Heading",
            "type": "select", "options": options(2), "default": "v0"
        }))]);
        let all = json!({ "zh-Hant": { "Field": "欄位", "Some help": "說".repeat(300), "Heading": "標題", "Option 1": "選項" } });
        assert!(usable(fields.clone(), all));
        for bad in [
            json!({ "ja": { "Another": "別" } }),
            json!({ "ja": { "v0": "値" } }),
            json!({ "ja": { "Field": "" } }),
            json!({ "ja": { "Field": "長".repeat(65) } }),
            json!({ "ja": { "Some help": "長".repeat(301) } }),
            json!({ "ja": { "Field": "a\u{7}" } }),
            json!({ "j a": { "Field": "欄" } }),
        ] {
            assert!(!usable(fields.clone(), bad.clone()), "{bad}");
        }
    }

    #[test]
    fn only_openable_names_are_saved() {
        let with = |open: Value| {
            let access = serde_json::from_value(json!({ "users": [], "chats": [], "open": open }));
            check_access(&access.unwrap()).is_ok()
        };
        assert!(with(json!([])));
        assert!(with(json!(["chart", "chart_account", "trades", "signals"])));
        assert!(!with(json!(["close"])));
        assert!(!with(json!(["help"])));
        assert!(!with(json!(["chart", "chart"])));
    }
}
