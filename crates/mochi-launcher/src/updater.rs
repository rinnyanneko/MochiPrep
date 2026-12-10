//! Downloads signed updates in the background. Installation starts only from a desktop action.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_launcher_core::settings::UpdateChannel;
use mochi_launcher_core::update::{
    install_kind, InstallKind, UpdateOffer, CHECK_INTERVAL, RELEASES_PAGE,
};
use mochi_launcher_core::update_parts::{self, Part};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Url};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::app::{self, lock, AppState};
use crate::tray::refresh_menu;
use crate::windows::INTERFACE;

const DEV_INTERVAL: Duration = Duration::from_secs(15 * 60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const STABLE_RELEASE_API: &str =
    "https://api.github.com/repos/rinnyanneko/MochiPrep/releases/latest";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Ready,
    Installing,
    WaitingForStable,
    Error,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    id: String,
    version: String,
    commit: Option<String>,
}

#[derive(Default)]
pub struct UpdateState {
    generation: u64,
    checking: bool,
    phase: Phase,
    candidate: Option<Candidate>,
    ready: Option<(Update, Arc<[u8]>)>,
    progress: Option<u8>,
    error: Option<String>,
}

impl UpdateState {
    pub fn is_installing(&self) -> bool {
        self.phase == Phase::Installing
    }

    pub fn can_retry_check(&self) -> bool {
        self.phase == Phase::Error
    }

    fn allows_refresh(&self) -> Result<bool, String> {
        if self.is_installing() {
            return Err("An update is installing".into());
        }
        Ok(!self.checking)
    }

    fn change(&mut self, generation: u64, f: impl FnOnce(&mut Self)) -> bool {
        if self.generation != generation || self.is_installing() {
            return false;
        }
        f(self);
        true
    }

    fn complete_check(
        &mut self,
        result: Result<Option<(Candidate, Downloaded)>, String>,
        waiting: bool,
    ) {
        self.checking = false;
        self.progress = None;
        match result {
            Ok(Some((candidate, ready))) => {
                self.candidate = Some(candidate);
                self.ready = ready;
                self.phase = Phase::Ready;
            }
            Ok(None) => {
                self.candidate = None;
                self.ready = None;
                self.phase = if waiting {
                    Phase::WaitingForStable
                } else {
                    Phase::Idle
                };
            }
            Err(error) if self.phase == Phase::Ready => self.error = Some(error),
            Err(error) => {
                self.candidate = None;
                self.ready = None;
                self.phase = Phase::Error;
                self.error = Some(error);
            }
        }
    }

    fn begin_install(&mut self) {
        // Any background check still in flight belongs to the previous state.
        self.generation = self.generation.wrapping_add(1);
        self.checking = false;
        self.phase = Phase::Installing;
    }

    fn restore_ready(&mut self, error: Option<String>) {
        self.phase = Phase::Ready;
        self.error = error;
    }

    pub fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub fn offer(&self) -> Option<(UpdateOffer, String)> {
        let candidate = self.install_candidate(None)?;
        Some((
            UpdateOffer {
                version: candidate.version.clone(),
                kind: this_install(),
            },
            candidate.id.clone(),
        ))
    }

    fn install_candidate(&self, requested: Option<&str>) -> Option<&Candidate> {
        self.candidate.as_ref().filter(|candidate| {
            self.phase == Phase::Ready && requested.is_none_or(|id| id == candidate.id)
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateView {
    phase: Phase,
    candidate: Option<Candidate>,
    progress: Option<u8>,
    error: Option<String>,
    version: String,
    commit: Option<&'static str>,
    installed_channel: UpdateChannel,
    package_managed: bool,
}

pub fn view(app: &AppHandle) -> UpdateView {
    let state = app.state::<AppState>();
    let settings = lock(&state.settings);
    let update = lock(&state.update);
    let phase = if update.phase == Phase::Idle
        && settings.check_updates
        && return_since(app, settings.waiting_for_stable_since).is_some()
    {
        Phase::WaitingForStable
    } else {
        update.phase
    };
    UpdateView {
        phase,
        candidate: update.candidate.clone(),
        progress: update.progress,
        error: update.error.clone(),
        version: app.package_info().version.to_string(),
        commit: build_commit(),
        installed_channel: installed_channel(app),
        package_managed: this_install() == InstallKind::PackageManaged,
    }
}

fn checked_commit(value: &str) -> Option<&str> {
    (value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(value)
}

fn build_commit() -> Option<&'static str> {
    option_env!("MOCHIPREP_BUILD_COMMIT").and_then(checked_commit)
}

pub fn installed_channel(app: &AppHandle) -> UpdateChannel {
    if app.package_info().version.pre.as_str().starts_with("dev.") {
        UpdateChannel::Dev
    } else {
        UpdateChannel::Stable
    }
}

pub fn now() -> Result<i64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .map_err(|_| "The system clock is invalid".into())
}

fn return_since(app: &AppHandle, since: Option<i64>) -> Option<i64> {
    since.filter(|_| installed_channel(app) == UpdateChannel::Dev)
}

fn feed_endpoint(base: &str, channel: &str) -> Option<Url> {
    let url = Url::parse(&format!(
        "{}/{channel}/latest.json",
        base.trim_end_matches('/')
    ))
    .ok()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn dev_source() -> Option<(Url, &'static str)> {
    let base = option_env!("MOCHIPREP_UPDATE_FEED_BASE")?;
    let key = option_env!("MOCHIPREP_DEV_UPDATER_PUBKEY")?.trim();
    (!key.is_empty()).then_some((feed_endpoint(base, "dev")?, key))
}

pub fn can_select_dev() -> bool {
    dev_source().is_some() && this_install() == InstallKind::SelfUpdating
}

pub fn start(app: &AppHandle) {
    if cfg!(debug_assertions) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move { check_loop(handle).await });
}

pub fn refresh(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let settings = lock(&state.settings);
    if !settings.check_updates {
        return Err("Enable automatic update checks in Desktop settings first".into());
    }
    if cfg!(debug_assertions) {
        return Err("Update checks are unavailable in debug builds".into());
    }
    let update = lock(&state.update);
    if !update.allows_refresh()? {
        return Ok(());
    }
    state.update_wake.notify_one();
    drop(update);
    drop(settings);
    refresh_menu(app);
    Ok(())
}

async fn check_loop(app: AppHandle) {
    let state = app.state::<AppState>();
    loop {
        let (enabled, channel, since, generation) = {
            let settings = lock(&state.settings);
            let channel = effective_channel(settings.update_channel, this_install());
            let since = (channel == UpdateChannel::Stable)
                .then(|| return_since(&app, settings.waiting_for_stable_since))
                .flatten();
            (
                settings.check_updates,
                channel,
                since,
                lock(&state.update).generation,
            )
        };
        if !enabled {
            state.update_wake.notified().await;
            continue;
        }
        tokio::select! {
            biased;
            () = state.update_wake.notified() => continue,
            () = check(&app, channel, since, generation) => {}
        }
        let interval = if channel == UpdateChannel::Dev {
            DEV_INTERVAL
        } else {
            CHECK_INTERVAL
        };
        tokio::select! {
            () = state.update_wake.notified() => {},
            () = tokio::time::sleep(interval) => {}
        }
    }
}

fn change(app: &AppHandle, generation: u64, f: impl FnOnce(&mut UpdateState)) -> bool {
    let state = app.state::<AppState>();
    let mut update = lock(&state.update);
    update.change(generation, f)
}

async fn check(app: &AppHandle, channel: UpdateChannel, since: Option<i64>, generation: u64) {
    if !change(app, generation, |state| {
        state.checking = true;
        if state.phase != Phase::Ready {
            state.phase = Phase::Checking;
        }
        state.error = None;
    }) {
        return;
    }
    let result = find_and_download(app, channel, since, generation).await;
    change(app, generation, |state| {
        state.complete_check(result, since.is_some())
    });
    refresh_menu(app);
}

type Downloaded = Option<(Update, Arc<[u8]>)>;

async fn find_and_download(
    app: &AppHandle,
    channel: UpdateChannel,
    since: Option<i64>,
    generation: u64,
) -> Result<Option<(Candidate, Downloaded)>, String> {
    let mut builder = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .version_comparator(|current, remote| newer_version(&current, &remote.version));
    let stable_feed = (channel == UpdateChannel::Stable)
        .then(|| {
            option_env!("MOCHIPREP_UPDATE_FEED_BASE").and_then(|base| feed_endpoint(base, "stable"))
        })
        .flatten();
    let stable_from_forgejo = stable_feed.is_some();
    if let Some(endpoint) = stable_feed {
        builder = builder
            .endpoints(vec![endpoint])
            .map_err(|error| error.to_string())?;
    }
    // The key the plugin checks a whole bundle with, which a bundle in parts is checked with too.
    let mut public_key = configured_public_key(app);
    if channel == UpdateChannel::Dev {
        let (endpoint, key) = dev_source().ok_or("Dev updates are unavailable in this build")?;
        public_key = Some(key.to_owned());
        builder = builder
            .endpoints(vec![endpoint])
            .map_err(|error| error.to_string())?
            .pubkey(key);
    }
    let updater = builder.build().map_err(|error| error.to_string())?;
    let Some(mut found) = updater.check().await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let commit = found
        .raw_json
        .get("commit")
        .and_then(|value| value.as_str())
        .and_then(checked_commit)
        .map(str::to_owned);
    if channel == UpdateChannel::Dev && !new_dev_commit(commit.as_deref(), build_commit())? {
        return Ok(None);
    }
    if let Some(since) = since {
        let eligible = if stable_from_forgejo {
            manifest_published_since(&found.raw_json, &found.version, since)?
        } else {
            published_since(&found.version, since).await?
        };
        if !eligible {
            return Ok(None);
        }
    }
    let id = format!(
        "{}:{}",
        found.version,
        commit.as_deref().unwrap_or_default()
    );
    let candidate = Candidate {
        id,
        version: found.version.clone(),
        commit,
    };
    if this_install() == InstallKind::PackageManaged {
        return Ok(Some((candidate, None)));
    }

    let state = app.state::<AppState>();
    {
        let state = lock(&state.update);
        if state
            .candidate
            .as_ref()
            .is_some_and(|old| old.id == candidate.id)
        {
            if let Some(ready) = &state.ready {
                return Ok(Some((candidate, Some(ready.clone()))));
            }
        }
    }
    if !change(app, generation, |state| {
        state.phase = Phase::Downloading;
        state.candidate = Some(candidate.clone());
        state.ready = None;
        state.progress = None;
    }) {
        return Ok(None);
    }
    refresh_menu(app);
    found.timeout = Some(DOWNLOAD_TIMEOUT);
    let mut received = 0_u64;
    let bytes = if let Some(parts) = update_parts::parts_for(&found.raw_json, &found.download_url)?
    {
        let key = public_key.ok_or("This build has no updater key")?;
        let bytes = download_parts(app, generation, &parts).await?;
        update_parts::verify_bundle(&bytes, &found.signature, &key, &found.version)?;
        bytes
    } else {
        found
            .download(
                |chunk, total| {
                    received = received.saturating_add(chunk as u64);
                    if let Some(total) = total.filter(|total| *total > 0) {
                        change(app, generation, |state| {
                            state.progress =
                                Some((received.saturating_mul(100) / total).min(100) as u8);
                        });
                    }
                },
                || {},
            )
            .await
            .map_err(|error| error.to_string())?
    };
    Ok(Some((candidate, Some((found, bytes.into())))))
}

/// The updater key from the Tauri config, as base64 text.
fn configured_public_key(app: &AppHandle) -> Option<String> {
    app.config()
        .plugins
        .0
        .get("updater")?
        .get("pubkey")?
        .as_str()
        .map(str::to_owned)
}

/// Fetches a bundle published in parts and joins them, within the one deadline a whole bundle's
/// download gets. Each part must be exactly its listed size, so a short or padded part fails
/// before the signature check.
async fn download_parts(
    app: &AppHandle,
    generation: u64,
    parts: &[Part],
) -> Result<Vec<u8>, String> {
    tokio::time::timeout(DOWNLOAD_TIMEOUT, fetch_parts(app, generation, parts))
        .await
        .map_err(|_| "The update download timed out".to_string())?
}

async fn fetch_parts(app: &AppHandle, generation: u64, parts: &[Part]) -> Result<Vec<u8>, String> {
    let total: u64 = parts.iter().map(|part| part.size).sum();
    let client = reqwest::Client::builder()
        .build()
        .map_err(|error| error.to_string())?;
    // Grown as bytes arrive: the sizes come from the unsigned manifest, so nothing is reserved
    // for them up front.
    let mut bytes = Vec::new();
    for part in parts {
        let mut response = client
            .get(part.url.clone())
            .header("User-Agent", "MochiPrep")
            .header("Accept", "application/octet-stream")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.to_string())?;
        let mut received = 0_u64;
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            received = received.saturating_add(chunk.len() as u64);
            if received > part.size {
                return Err(format!("Update part {} is larger than listed", part.url));
            }
            bytes.extend_from_slice(&chunk);
            change(app, generation, |state| {
                state.progress = Some((bytes.len() as u64 * 100 / total).min(100) as u8);
            });
        }
        if received != part.size {
            return Err(format!("Update part {} is incomplete", part.url));
        }
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct PublishedRelease {
    tag_name: String,
    published_at: String,
}

fn release_matches(release: &PublishedRelease, version: &str, since: i64) -> bool {
    release.tag_name.strip_prefix('v') == Some(version)
        && time::OffsetDateTime::parse(
            &release.published_at,
            &time::format_description::well_known::Rfc3339,
        )
        .is_ok_and(|published| published.unix_timestamp() > since)
}

fn manifest_published_since(
    manifest: &serde_json::Value,
    version: &str,
    since: i64,
) -> Result<bool, String> {
    let release = PublishedRelease::deserialize(manifest)
        .map_err(|error| format!("Invalid Stable publication metadata: {error}"))?;
    Ok(release_matches(&release, version, since))
}

async fn published_since(version: &str, since: i64) -> Result<bool, String> {
    let release = reqwest::Client::builder()
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?
        .get(STABLE_RELEASE_API)
        .header("User-Agent", "MochiPrep")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| error.to_string())?
        .json::<PublishedRelease>()
        .await
        .map_err(|error| error.to_string())?;
    Ok(release_matches(&release, version, since))
}

fn this_install() -> InstallKind {
    install_kind(
        std::env::consts::OS,
        std::env::var_os("APPIMAGE").as_deref(),
    )
}

fn new_dev_commit(candidate: Option<&str>, installed: Option<&str>) -> Result<bool, String> {
    let candidate = candidate.ok_or("Dev update has no valid commit SHA")?;
    Ok(Some(candidate) != installed)
}

fn newer_version(current: &semver::Version, candidate: &semver::Version) -> bool {
    candidate.cmp_precedence(current).is_gt()
}

fn effective_channel(selected: UpdateChannel, kind: InstallKind) -> UpdateChannel {
    match kind {
        InstallKind::PackageManaged => UpdateChannel::Stable,
        InstallKind::SelfUpdating => selected,
    }
}

pub fn selected_channel(selected: UpdateChannel) -> UpdateChannel {
    effective_channel(selected, this_install())
}

async fn install_with_confirmation(
    confirmation: impl Future<Output = bool>,
    install: impl AsyncFnOnce() -> Result<(), String>,
    recover: impl AsyncFnOnce(),
) -> Result<bool, String> {
    if !confirmation.await {
        return Ok(false);
    }
    if let Err(error) = install().await {
        recover().await;
        return Err(error);
    }
    Ok(true)
}

/// Both desktop entry points install only the exact candidate the owner selected.
pub async fn apply_update(app: &AppHandle, requested: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let package_managed = this_install() == InstallKind::PackageManaged;
    let (prepared, version) = {
        let settings = lock(&state.settings);
        let mut update = lock(&state.update);
        let Some(candidate) = update
            .install_candidate(Some(requested))
            .filter(|_| settings.check_updates)
        else {
            return Err("This update is no longer ready".into());
        };
        let version = candidate.version.clone();
        if package_managed {
            return app
                .opener()
                .open_url(RELEASES_PAGE, None::<&str>)
                .map_err(|error| error.to_string());
        }
        let Some(prepared) = update.ready.clone() else {
            return Err("This update has not been downloaded".into());
        };
        if !app::begin_stop_flow(app) {
            return Err("The backend is already stopping or restarting".into());
        }
        update.begin_install();
        (prepared, version)
    };
    refresh_menu(app);
    let (installer, bytes) = prepared;
    let result = install_with_confirmation(
        app::confirm_stop(app),
        async || {
            if let Some(interface) = app.get_webview_window(INTERFACE) {
                let _ = interface.destroy();
            }
            state.installing.store(true, Ordering::SeqCst);
            app::stop_backend(app).await;
            installer
                .install(bytes)
                .map_err(|error| format!("Could not install v{version}: {error}"))
        },
        async || {
            state.installing.store(false, Ordering::SeqCst);
            app::start_backend(app).await;
        },
    )
    .await;
    if !matches!(result, Ok(true)) {
        lock(&state.update).restore_ready(result.as_ref().err().cloned());
        app::end_stop_flow(app);
        refresh_menu(app);
        return result.map(|_| ());
    }
    app::mark_quitting(app);
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgejo_channels_use_separate_manifests() {
        let base = "https://code.example.org/api/v1/repos/user/MochiPrep/raw/update-feed/";
        assert_eq!(
            feed_endpoint(base, "stable").unwrap().as_str(),
            "https://code.example.org/api/v1/repos/user/MochiPrep/raw/update-feed/stable/latest.json"
        );
        assert_eq!(
            feed_endpoint(base, "dev").unwrap().as_str(),
            "https://code.example.org/api/v1/repos/user/MochiPrep/raw/update-feed/dev/latest.json"
        );
        assert!(feed_endpoint("http://code.example.org", "dev").is_none());
    }

    fn candidate() -> Candidate {
        Candidate {
            id: "new".into(),
            version: "0.1.2-dev.42".into(),
            commit: None,
        }
    }

    #[test]
    fn installation_requires_a_ready_candidate_matching_the_clicked_offer() {
        let mut state = UpdateState {
            phase: Phase::Downloading,
            candidate: Some(candidate()),
            ..UpdateState::default()
        };
        assert!(state.install_candidate(Some("new")).is_none());
        state.phase = Phase::Ready;
        assert!(state.install_candidate(Some("old")).is_none());
        assert!(state.install_candidate(Some("new")).is_some());
        state.begin_install();
        assert!(state.install_candidate(Some("new")).is_none());
        state.restore_ready(None);
        assert!(state.install_candidate(Some("new")).is_some());
        state.reset();
        assert!(state.install_candidate(Some("new")).is_none());
    }

    #[test]
    fn a_manual_refresh_coalesces_while_checking_or_downloading() {
        for phase in [Phase::Checking, Phase::Downloading, Phase::Ready] {
            let mut state = UpdateState {
                checking: true,
                phase,
                ..UpdateState::default()
            };
            assert_eq!(state.allows_refresh(), Ok(false));
            state.complete_check(Ok(None), false);
            assert_eq!(state.allows_refresh(), Ok(true));
        }
    }

    #[test]
    fn changing_channel_or_disabling_checks_discards_ready_offers_and_old_completions() {
        let mut state = UpdateState::default();
        let generation = state.generation;
        state.complete_check(Ok(Some((candidate(), None))), false);
        assert!(state.install_candidate(Some("new")).is_some());
        state.reset();
        assert!(state.ready.is_none());
        assert!(state.install_candidate(Some("new")).is_none());
        assert!(!state.change(generation, |state| state
            .complete_check(Ok(Some((candidate(), None))), false)));
        assert!(state.install_candidate(Some("new")).is_none());
    }

    #[test]
    fn a_failed_download_or_signature_check_is_never_installable() {
        let mut state = UpdateState {
            checking: true,
            phase: Phase::Downloading,
            candidate: Some(candidate()),
            progress: Some(50),
            ..UpdateState::default()
        };
        state.complete_check(Err("signature verification failed".into()), false);
        assert!(state.can_retry_check());
        assert!(state.install_candidate(Some("new")).is_none());
        assert!(state.progress.is_none());
        assert!(state.ready.is_none());
        assert_eq!(state.allows_refresh(), Ok(true));
    }

    #[test]
    fn same_dev_commit_and_older_versions_are_skipped() {
        assert_eq!(new_dev_commit(Some("same"), Some("same")), Ok(false));
        assert_eq!(new_dev_commit(Some("next"), Some("same")), Ok(true));
        assert!(new_dev_commit(None, Some("same")).is_err());
        let v = |value| semver::Version::parse(value).unwrap();
        assert!(!newer_version(&v("0.1.2-dev.42"), &v("0.1.2-dev.41")));
        assert!(!newer_version(&v("0.1.2"), &v("0.1.2-dev.42")));
        assert!(newer_version(&v("0.1.2-dev.42"), &v("1.0.0")));
    }

    #[test]
    fn a_carried_dev_preference_displays_stable_for_package_installs() {
        assert_eq!(
            effective_channel(UpdateChannel::Dev, InstallKind::PackageManaged),
            UpdateChannel::Stable
        );
    }

    #[tokio::test]
    async fn cancelling_confirmation_skips_backend_work_and_install_failure_recovers() {
        let actions = std::cell::RefCell::new(Vec::new());
        let install = async || {
            actions.borrow_mut().extend(["stop", "install"]);
            Err("installer failed".to_string())
        };
        let recover = async || actions.borrow_mut().push("restart");
        assert_eq!(
            install_with_confirmation(std::future::ready(false), &install, &recover).await,
            Ok(false)
        );
        assert!(actions.borrow().is_empty());
        assert_eq!(
            install_with_confirmation(std::future::ready(true), install, recover).await,
            Err("installer failed".into())
        );
        assert_eq!(*actions.borrow(), ["stop", "install", "restart"]);
    }

    #[test]
    fn configured_updater_requires_a_signed_version_on_every_feed() {
        let app: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let config = tauri_plugin_updater::Config::deserialize(&app["plugins"]["updater"]).unwrap();
        assert!(config.require_signed_version);
    }

    #[test]
    fn forgejo_stable_manifest_uses_the_original_release_date() {
        let since = 1_796_256_000;
        let mut manifest = serde_json::json!({
            "version": "1.0.0",
            "tag_name": "v1.0.0",
            "published_at": "2026-12-03T00:00:01.000Z",
            "pub_date": "2026-12-04T00:00:00Z"
        });
        assert!(manifest_published_since(&manifest, "1.0.0", since).unwrap());
        assert!(!manifest_published_since(&manifest, "1.0.1", since).unwrap());
        assert!(!manifest_published_since(&manifest, "1.0.0", since + 1).unwrap());

        manifest["published_at"] = serde_json::json!("invalid");
        assert!(!manifest_published_since(&manifest, "1.0.0", since).unwrap());
        manifest.as_object_mut().unwrap().remove("published_at");
        assert!(manifest_published_since(&manifest, "1.0.0", since).is_err());
    }

    #[test]
    fn a_stable_return_waits_for_a_matching_release_published_after_the_switch() {
        let release = PublishedRelease {
            tag_name: "v1.0.0".into(),
            published_at: "2026-12-03T00:00:01Z".into(),
        };
        assert!(release_matches(&release, "1.0.0", 1_796_256_000));
        assert!(!release_matches(&release, "1.0.0", 1_796_256_002));
        assert!(!release_matches(&release, "0.1.2", 1_796_256_000));
    }
}
