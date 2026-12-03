//! Downloads signed updates in the background. Installation starts only from a desktop action.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_launcher_core::settings::UpdateChannel;
use mochi_launcher_core::update::{
    install_kind, InstallKind, UpdateOffer, CHECK_INTERVAL, RELEASES_PAGE,
};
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

fn dev_source() -> Option<(Url, &'static str)> {
    let base = option_env!("MOCHIPREP_DEV_UPDATER_BASE")?;
    let key = option_env!("MOCHIPREP_DEV_UPDATER_PUBKEY")?.trim();
    let url = Url::parse(&format!("{}/dev/latest.json", base.trim_end_matches('/'))).ok()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && !key.is_empty())
    .then_some((url, key))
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
    if update.is_installing() {
        return Err("An update is installing".into());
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
            let channel = if this_install() == InstallKind::PackageManaged {
                UpdateChannel::Stable
            } else {
                settings.update_channel
            };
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
    if update.generation != generation || update.is_installing() {
        return false;
    }
    f(&mut update);
    true
}

async fn check(app: &AppHandle, channel: UpdateChannel, since: Option<i64>, generation: u64) {
    if !change(app, generation, |state| {
        if state.phase != Phase::Ready {
            state.phase = Phase::Checking;
        }
        state.error = None;
    }) {
        return;
    }
    let result = find_and_download(app, channel, since, generation).await;
    change(app, generation, |state| {
        state.progress = None;
        match result {
            Ok(Some((candidate, ready))) => {
                state.candidate = Some(candidate);
                state.ready = ready;
                state.phase = Phase::Ready;
            }
            Ok(None) => {
                state.candidate = None;
                state.ready = None;
                state.phase = if since.is_some() {
                    Phase::WaitingForStable
                } else {
                    Phase::Idle
                };
            }
            Err(error) if state.phase == Phase::Ready => state.error = Some(error),
            Err(error) => {
                state.candidate = None;
                state.ready = None;
                state.phase = Phase::Error;
                state.error = Some(error);
            }
        }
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
        .version_comparator(|current, remote| remote.version.cmp_precedence(&current).is_gt());
    if channel == UpdateChannel::Dev {
        let (endpoint, key) = dev_source().ok_or("Dev updates are unavailable in this build")?;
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
    if channel == UpdateChannel::Dev {
        let sha = commit
            .as_deref()
            .ok_or("Dev update has no valid commit SHA")?;
        if Some(sha) == build_commit() {
            return Ok(None);
        }
        found = updater
            .restore_update(found.raw_json)
            .map_err(|error| error.to_string())?
            .ok_or("Dev update is no longer eligible")?;
    }
    if let Some(since) = since {
        if !published_since(&found.version, since).await? {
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
    let bytes = found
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
        .map_err(|error| error.to_string())?;
    Ok(Some((candidate, Some((found, bytes.into())))))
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
        update.phase = Phase::Installing;
        (prepared, version)
    };
    refresh_menu(app);
    if !app::confirm_stop(app).await {
        app::end_stop_flow(app);
        lock(&state.update).phase = Phase::Ready;
        refresh_menu(app);
        return Ok(());
    }
    if let Some(interface) = app.get_webview_window(INTERFACE) {
        let _ = interface.destroy();
    }
    state.installing.store(true, Ordering::SeqCst);
    app::stop_backend(app).await;
    let (installer, bytes) = prepared;
    if let Err(error) = installer.install(bytes) {
        state.installing.store(false, Ordering::SeqCst);
        app::start_backend(app).await;
        app::end_stop_flow(app);
        let message = format!("Could not install v{version}: {error}");
        {
            let mut update = lock(&state.update);
            update.phase = Phase::Ready;
            update.error = Some(message.clone());
        }
        refresh_menu(app);
        return Err(message);
    }
    app::mark_quitting(app);
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_requires_a_ready_candidate_matching_the_clicked_offer() {
        let mut state = UpdateState {
            phase: Phase::Downloading,
            candidate: Some(Candidate {
                id: "new".into(),
                version: "0.1.2-dev.42".into(),
                commit: None,
            }),
            ..UpdateState::default()
        };
        assert!(state.install_candidate(Some("new")).is_none());
        state.phase = Phase::Ready;
        assert!(state.install_candidate(Some("old")).is_none());
        assert!(state.install_candidate(Some("new")).is_some());
        state.reset();
        assert!(state.install_candidate(Some("new")).is_none());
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
