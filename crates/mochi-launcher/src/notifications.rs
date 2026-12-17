//! The system's own notifications, for the backend's alerts. They come from the launcher because
//! on Windows and macOS a notification belongs to an installed app, and that is the launcher.

use mochi_launcher_core::client::{BackendClient, DesktopNote};
use mochi_launcher_core::model::{BackendState, SeenNotes};
use tauri::{AppHandle, Manager};

use crate::app::{lock, AppState};

/// Shows the alerts the running backend raised since the last call. While they are switched off
/// they are still read past, so switching them on does not show old ones.
pub async fn show_new(app: &AppHandle, seen: &mut SeenNotes) {
    let state = app.state::<AppState>();
    // Taken first: any state change from here on makes the answer about another process.
    let generation = lock(&state.snapshot).generation();
    if *lock(&state.state) != BackendState::Running {
        return;
    }
    let port = match state.backend.try_lock() {
        Ok(backend) => backend.as_ref().map(|child| child.port()),
        Err(_) => None,
    };
    let Some(port) = port else {
        return;
    };
    let Ok(notes) = BackendClient::new(port)
        .desktop_notes(seen.after(generation))
        .await
    else {
        return;
    };
    if lock(&state.snapshot).generation() != generation {
        return;
    }
    seen.saw(generation, &notes);
    if !lock(&state.settings).desktop_notifications {
        return;
    }
    for note in notes {
        // A system without a notification service fails every time; the test button says so.
        let _ = show(app, note).await;
    }
}

/// Shows the test notification, whether or not alerts are switched on.
pub async fn show_test(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let port = state.backend.lock().await.as_ref().map(|b| b.port());
    let port = port.ok_or("The backend is not running")?;
    let note = BackendClient::new(port)
        .test_note()
        .await
        .map_err(|error| error.to_string())?;
    show(app, note)
        .await
        .map_err(|error| format!("The system did not show the notification: {error}"))
}

async fn show(app: &AppHandle, note: DesktopNote) -> Result<(), String> {
    // Windows and macOS show a notification under an id the installer registered. A development
    // build has none, so it goes out under the library's default one.
    let identifier = (!tauri::is_dev()).then(|| app.config().identifier.clone());
    // The call waits for the system's notification service, so it stays off the async threads.
    tauri::async_runtime::spawn_blocking(move || show_now(identifier.as_deref(), &note))
        .await
        .map_err(|error| error.to_string())?
}

fn show_now(identifier: Option<&str>, note: &DesktopNote) -> Result<(), String> {
    let mut notification = notify_rust::Notification::new();
    notification
        .appname("MochiPrep")
        .summary(&note.title)
        .body(&body(&note.body));
    #[cfg(windows)]
    if let Some(identifier) = identifier {
        notification.app_id(identifier);
    }
    #[cfg(target_os = "macos")]
    if let Some(identifier) = identifier {
        // Fails after the first time, when it is already set.
        let _ = notify_rust::set_application(identifier);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = identifier;
        notification.auto_icon();
    }
    notification
        .show()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Linux notification services may read the text as markup, and it holds names people typed.
#[cfg(target_os = "linux")]
fn body(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(not(target_os = "linux"))]
fn body(text: &str) -> String {
    text.to_string()
}

#[cfg(test)]
mod tests {
    /// Puts real notifications on this computer's screen, so it runs only when asked for. The
    /// second one needs MochiPrep installed.
    #[test]
    #[ignore = "shows real notifications"]
    fn the_system_accepts_a_notification() {
        let note = mochi_launcher_core::client::DesktopNote {
            seq: 0,
            title: "Test notification".into(),
            body: "Account: A & B <x> · Size: 1\nMochiPrep".into(),
        };
        for identifier in [None, Some("io.github.rinnyanneko.mochiprep")] {
            let shown = super::show_now(identifier, &note);
            assert_eq!(shown, Ok(()), "{identifier:?}");
        }
    }
}
