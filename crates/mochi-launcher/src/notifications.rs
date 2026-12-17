//! The system's own notifications, for the backend's alerts. They come from the launcher because
//! on Windows and macOS a notification belongs to an installed app, and that is the launcher.

use mochi_launcher_core::client::{BackendClient, DesktopNote};
use mochi_launcher_core::model::{BackendState, SeenNotes};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;
use std::time::Duration;

use tauri::{AppHandle, Manager};

use crate::app::{lock, AppState};

/// Alerts waiting for the system. Past this, new ones are dropped: a notification service that
/// has stopped answering must not grow memory without bound.
const QUEUE: usize = 16;
/// How long the test button waits for the system to take its notification.
const TEST_WAIT: Duration = Duration::from_secs(10);

/// What the poll remembers between calls.
#[derive(Debug, Default)]
pub struct Shown {
    seen: SeenNotes,
    /// Alerts were seen switched off and nothing has been read since, so what the next read
    /// returns was raised while they were off. Clear at first, so the alerts a backend raises as
    /// it starts (a saved key that cannot reconnect) are shown.
    read_while_off: bool,
}

/// Hands the alerts the running backend raised since the last call to the system. While they are
/// switched off they are still read past, so switching them on does not show old ones.
pub async fn show_new(app: &AppHandle, shown: &mut Shown) {
    let state = app.state::<AppState>();
    if !lock(&state.settings).desktop_notifications {
        shown.read_while_off = true;
    }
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
        .desktop_notes(shown.seen.after(generation))
        .await
    else {
        return;
    };
    if lock(&state.snapshot).generation() != generation {
        return;
    }
    shown.seen.saw(generation, &notes);
    // Read again: the switch may have changed while the request was out.
    let on = lock(&state.settings).desktop_notifications;
    let show = on && !shown.read_while_off;
    shown.read_while_off = !on;
    if !show {
        return;
    }
    let identifier = identifier(app);
    for note in notes {
        queue(identifier.clone(), note);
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
    let identifier = identifier(app);
    // The call waits for the system's notification service, so it stays off the async threads,
    // and the button gives up on a service that does not answer.
    let shown =
        tauri::async_runtime::spawn_blocking(move || show_now(identifier.as_deref(), &note));
    match tokio::time::timeout(TEST_WAIT, shown).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => Err(format!("The system did not show the notification: {error}")),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("The system's notification service did not answer".into()),
    }
}

/// Windows and macOS show a notification under an id the installer registered. A development
/// build has none, so it goes out under the library's default one.
fn identifier(app: &AppHandle) -> Option<String> {
    (!tauri::is_dev()).then(|| app.config().identifier.clone())
}

/// An alert waiting for the system, with the app id to show it under.
type Queued = (Option<String>, DesktopNote);

/// Queues an alert for the thread that shows them, one at a time. A service that hangs holds up
/// only that thread, never the poll that also watches the backend.
fn queue(identifier: Option<String>, note: DesktopNote) {
    static SENDER: OnceLock<Option<SyncSender<Queued>>> = OnceLock::new();
    let sender = SENDER.get_or_init(|| {
        let (sender, receiver) = sync_channel::<Queued>(QUEUE);
        std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                for (identifier, note) in receiver {
                    // A system without a notification service fails every time; the test button
                    // says so.
                    let _ = show_now(identifier.as_deref(), &note);
                }
            })
            .ok()
            .map(|_| sender)
    });
    if let Some(sender) = sender {
        let _ = sender.try_send((identifier, note));
    }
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
