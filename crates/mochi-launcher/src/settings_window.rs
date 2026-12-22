//! The Settings window: the backend's port, starting MochiPrep at login, and update checks.

use mochi_launcher_core::settings::{self, validate_port, LauncherSettings, UpdateChannel};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::app::{self, lock, AppState};
use crate::updater;

pub const SETTINGS: &str = "settings";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    port: u16,
    autostart: bool,
    check_updates: bool,
    desktop_notifications: bool,
    update_channel: UpdateChannel,
    /// What runs now, which `update_channel` is not until its version is installed.
    installed_channel: UpdateChannel,
    dev_available: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsChanges {
    port: Option<String>,
    autostart: Option<bool>,
    check_updates: Option<bool>,
    desktop_notifications: Option<bool>,
    update_channel: Option<UpdateChannel>,
}

impl SettingsChanges {
    fn apply(&self, current: &LauncherSettings) -> Result<(LauncherSettings, bool), String> {
        let current_port = current.port.to_string();
        let (mut next, port_changed) = apply_settings(
            current,
            self.port.as_deref().unwrap_or(&current_port),
            self.autostart.unwrap_or(current.autostart),
            self.check_updates.unwrap_or(current.check_updates),
        )?;
        next.desktop_notifications = self
            .desktop_notifications
            .unwrap_or(current.desktop_notifications);
        next.update_channel = self.update_channel.unwrap_or(current.update_channel);
        Ok((next, port_changed))
    }
}

/// Validates the form and returns the settings to save, plus whether the port changed (which
/// needs a backend restart to take effect). A bad port leaves the settings as they are.
pub fn apply_settings(
    current: &LauncherSettings,
    port: &str,
    autostart: bool,
    check_updates: bool,
) -> Result<(LauncherSettings, bool), String> {
    let port = validate_port(port)?;
    let next = LauncherSettings {
        port,
        autostart,
        check_updates,
        ..current.clone()
    };
    Ok((next, port != current.port))
}

/// Opens Settings, or focuses it if open.
pub fn open_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(SETTINGS) {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, SETTINGS, WebviewUrl::App("settings.html".into()))
        .title("MochiPrep: Settings")
        .inner_size(460.0, 360.0)
        .resizable(false)
        .center()
        .build();
    if let Err(error) = built {
        app::show_error(
            app,
            "Cannot open Settings",
            &format!("MochiPrep cannot open the Settings window: {error}"),
        );
    }
}

#[tauri::command]
pub fn get_settings(app: AppHandle) -> SettingsView {
    let settings = lock(&app.state::<AppState>().settings).clone();
    SettingsView {
        port: settings.port,
        autostart: settings.autostart,
        check_updates: settings.check_updates,
        desktop_notifications: settings.desktop_notifications,
        update_channel: updater::selected_channel(settings.update_channel),
        installed_channel: updater::installed_channel(&app),
        dev_available: updater::can_select_dev(),
    }
}

/// Saves the fields edited in this window. A stale form cannot overwrite other settings.
#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    changes: SettingsChanges,
) -> Result<SettingsView, String> {
    save(app, changes)
}

pub fn save(app: AppHandle, changes: SettingsChanges) -> Result<SettingsView, String> {
    let (port_changed, new_port) = {
        let state = app.state::<AppState>();
        let mut current = lock(&state.settings);
        let (mut next, port_changed) = changes.apply(&current)?;
        let switched = current.update_channel != next.update_channel;
        let update_changed = switched || current.check_updates != next.check_updates;
        let mut update = lock(&state.update);
        if update_changed && update.is_installing() {
            return Err("Wait for the current update installation".into());
        }
        if switched {
            next.waiting_for_stable_since = waiting_since(
                next.update_channel,
                updater::installed_channel(&app),
                updater::can_select_dev(),
                updater::now,
            )?;
        }
        let persist = || {
            settings::save_settings(&state.settings_path, &next).map_err(|error| error.to_string())
        };
        if let Some(autostart) = changes.autostart {
            let launcher = app.autolaunch();
            let was_enabled = launcher.is_enabled().unwrap_or(current.autostart);
            set_login_item_then_save(
                was_enabled,
                autostart,
                |enabled| {
                    (if enabled {
                        launcher.enable()
                    } else {
                        launcher.disable()
                    })
                    .map_err(|error| error.to_string())
                },
                persist,
            )?;
        } else {
            persist().map_err(|error| format!("Cannot save the settings: {error}"))?;
        }
        let new_port = next.port;
        *current = next;
        if update_changed {
            update.reset();
            state.update_wake.notify_one();
        }
        (port_changed, new_port)
    };
    if port_changed {
        ask_restart(&app, new_port);
    }
    crate::tray::refresh_menu(&app);
    Ok(get_settings(app))
}

fn waiting_since(
    selected: UpdateChannel,
    installed: UpdateChannel,
    dev_available: bool,
    now: impl FnOnce() -> Result<i64, String>,
) -> Result<Option<i64>, String> {
    match (selected, installed) {
        (UpdateChannel::Dev, _) if !dev_available => {
            Err("Dev updates are unavailable for this installation".into())
        }
        (UpdateChannel::Stable, UpdateChannel::Dev) => now().map(Some),
        _ => Ok(None),
    }
}

/// Sets the login item, then saves the file; if the save fails the login item is put back as it
/// was, so the system never starts MochiPrep at login against what the settings say. The save
/// error is the one reported, with a failed rollback added to it.
fn set_login_item_then_save(
    was_enabled: bool,
    enabled: bool,
    mut set_login_item: impl FnMut(bool) -> Result<(), String>,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    set_login_item(enabled).map_err(|error| format!("Cannot change starting at login: {error}"))?;
    let Err(error) = save() else {
        return Ok(());
    };
    let saved = format!("Cannot save the settings: {error}");
    if was_enabled == enabled {
        return Err(saved);
    }
    match set_login_item(was_enabled) {
        Ok(()) => Err(saved),
        Err(rollback) => Err(format!(
            "{saved}. Starting at login could not be put back either: {rollback}"
        )),
    }
}

fn ask_restart(app: &AppHandle, port: u16) {
    let handle = app.clone();
    app.dialog()
        .message(format!("Restart the backend now to use port {port}?"))
        .title("Port changed")
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::YesNo)
        .show(move |yes| {
            if yes {
                // The same Restart as the tray's, so a running agent or an armed real account
                // still asks before the backend stops.
                tauri::async_runtime::spawn(async move { app::restart(&handle).await });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current() -> LauncherSettings {
        LauncherSettings {
            accepted_terms_version: Some(1),
            port: 8787,
            autostart: false,
            import_offered: true,
            check_updates: true,
            ..LauncherSettings::default()
        }
    }

    #[test]
    fn editing_only_the_port_preserves_the_current_update_choices() {
        let current = LauncherSettings {
            check_updates: false,
            update_channel: UpdateChannel::Stable,
            waiting_for_stable_since: Some(42),
            ..current()
        };
        let changes: SettingsChanges = serde_json::from_str(r#"{"port":"8899"}"#).unwrap();
        let (saved, port_changed) = changes.apply(&current).unwrap();
        assert!(port_changed);
        assert_eq!(
            saved,
            LauncherSettings {
                port: 8899,
                ..current
            }
        );
    }

    #[test]
    fn turning_desktop_notifications_off_changes_nothing_else() {
        let changes: SettingsChanges =
            serde_json::from_str(r#"{"desktopNotifications":false}"#).unwrap();
        assert_eq!(
            changes.apply(&current()),
            Ok((
                LauncherSettings {
                    desktop_notifications: false,
                    ..current()
                },
                false
            ))
        );
    }

    #[test]
    fn only_a_return_from_an_installed_dev_build_records_a_wait() {
        use UpdateChannel::{Dev, Stable};
        assert_eq!(waiting_since(Stable, Dev, true, || Ok(42)), Ok(Some(42)));
        assert_eq!(
            waiting_since(Dev, Dev, true, || panic!("clock unused")),
            Ok(None)
        );
        assert_eq!(
            waiting_since(Stable, Stable, true, || panic!("clock unused")),
            Ok(None)
        );
        assert!(waiting_since(Dev, Stable, false, || panic!("clock unused")).is_err());
    }

    #[test]
    fn a_failed_save_puts_the_login_item_back() {
        let mut calls = Vec::new();
        let result = set_login_item_then_save(
            false,
            true,
            |enabled| {
                calls.push(enabled);
                Ok(())
            },
            || Err("disk full".to_string()),
        );
        assert_eq!(
            result,
            Err("Cannot save the settings: disk full".to_string())
        );
        assert_eq!(calls, vec![true, false]);
    }

    #[test]
    fn a_failed_rollback_is_reported_with_the_save_error() {
        let mut calls = 0;
        let result = set_login_item_then_save(
            true,
            false,
            |_| {
                calls += 1;
                if calls == 1 {
                    Ok(())
                } else {
                    Err("denied".to_string())
                }
            },
            || Err("disk full".to_string()),
        );
        assert_eq!(
            result,
            Err("Cannot save the settings: disk full. Starting at login could not be put back either: denied".to_string())
        );
    }

    #[test]
    fn a_successful_save_keeps_the_new_login_item() {
        let mut calls = Vec::new();
        let result = set_login_item_then_save(
            false,
            true,
            |enabled| {
                calls.push(enabled);
                Ok(())
            },
            || Ok(()),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(calls, vec![true]);
    }

    #[test]
    fn a_bad_port_is_the_validation_error() {
        let expected = validate_port("80").unwrap_err();
        assert_eq!(apply_settings(&current(), "80", true, true), Err(expected));
        assert_eq!(
            apply_settings(&current(), "x", false, true),
            Err(validate_port("x").unwrap_err())
        );
    }

    #[test]
    fn the_same_port_is_not_a_change() {
        let (next, changed) = apply_settings(&current(), " 8787 ", true, true).unwrap();
        assert!(!changed);
        assert_eq!(
            next,
            LauncherSettings {
                autostart: true,
                ..current()
            }
        );
    }

    #[test]
    fn turning_update_checks_off_is_saved_and_is_not_a_port_change() {
        let (next, changed) = apply_settings(&current(), "8787", false, false).unwrap();
        assert!(!changed);
        assert_eq!(
            next,
            LauncherSettings {
                check_updates: false,
                ..current()
            }
        );
    }

    #[test]
    fn a_new_port_is_a_change_and_keeps_the_rest() {
        let (next, changed) = apply_settings(&current(), "8977", false, true).unwrap();
        assert!(changed);
        assert_eq!(
            next,
            LauncherSettings {
                port: 8977,
                ..current()
            }
        );
    }
}
