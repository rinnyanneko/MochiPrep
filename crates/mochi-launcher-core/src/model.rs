//! What the tray shows and when quitting needs a confirmation. Pure functions so the rules are
//! testable without a window.

use crate::client::DesktopNote;
use crate::update::{update_label, UpdateOffer};

pub const CONFIRM_TITLE: &str = "Stop MochiPrep's backend?";
pub const CONFIRM_TEXT: &str = "Running agents will stop and real accounts will be disarmed. Open positions and their stop orders stay on OKX.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendState {
    Starting,
    Running,
    Stopped,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendSnapshot {
    pub agents_running: usize,
    pub armed_live_accounts: Vec<String>,
}

/// The tray's last snapshot, tagged with the backend state it was read under. A poll's request
/// can outlive a restart; its answer then describes the old process and must not replace what
/// the new one reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotSlot {
    generation: u64,
    snapshot: Option<BackendSnapshot>,
}

impl SnapshotSlot {
    pub fn snapshot(&self) -> Option<&BackendSnapshot> {
        self.snapshot.as_ref()
    }

    /// Taken before a request; `store` accepts the answer only while it is still current.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Every backend state change forgets the snapshot and outdates requests still out.
    pub fn reset(&mut self) {
        self.generation += 1;
        self.snapshot = None;
    }

    /// Stores an answer read under `generation`. Returns whether the stored snapshot changed;
    /// an answer from an earlier generation is dropped and changes nothing.
    pub fn store(&mut self, generation: u64, snapshot: Option<BackendSnapshot>) -> bool {
        if generation != self.generation || self.snapshot == snapshot {
            return false;
        }
        self.snapshot = snapshot;
        true
    }
}

/// The last alert read from the backend, tagged with the backend state it was read under. A new
/// backend counts its alerts from 1 again, so under another state everything is unseen.
#[derive(Debug, Default)]
pub struct SeenNotes {
    generation: u64,
    last: u64,
}

impl SeenNotes {
    pub fn after(&self, generation: u64) -> u64 {
        if self.generation == generation {
            self.last
        } else {
            0
        }
    }

    pub fn saw(&mut self, generation: u64, notes: &[DesktopNote]) {
        let newest = notes.iter().map(|note| note.seq).max().unwrap_or(0);
        self.last = self.after(generation).max(newest);
        self.generation = generation;
    }
}

/// An unreadable snapshot with a live process counts as "maybe armed": better a needless prompt
/// than silently disarming real accounts. The state is not consulted: a live process is what
/// matters, whatever the launcher believes about it.
pub fn needs_confirmation(
    _state: &BackendState,
    process_alive: bool,
    snapshot: Option<&BackendSnapshot>,
) -> bool {
    if !process_alive {
        return false;
    }
    match snapshot {
        Some(s) => s.agents_running > 0 || !s.armed_live_accounts.is_empty(),
        None => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub status_label: String,
    pub armed_label: Option<String>,
    pub can_open_interface: bool,
    pub can_disarm_all: bool,
    /// Only when a check found a newer release; there is no item otherwise.
    pub update_label: Option<String>,
}

pub fn menu_model(
    state: &BackendState,
    snapshot: Option<&BackendSnapshot>,
    update: Option<&UpdateOffer>,
) -> MenuModel {
    let status_label = match state {
        BackendState::Starting => "Backend: Starting".to_string(),
        BackendState::Running => "Backend: Running".to_string(),
        BackendState::Stopped => "Backend: Stopped".to_string(),
        BackendState::Error(msg) => format!("Backend: Error: {msg}"),
    };
    let armed = match (state, snapshot) {
        (BackendState::Running, Some(s)) => s.armed_live_accounts.len(),
        _ => 0,
    };
    let running = *state == BackendState::Running;
    MenuModel {
        status_label,
        armed_label: (armed > 0).then(|| format!("Real account armed ({armed})")),
        can_open_interface: running,
        // An unreadable snapshot (say `/api/agents` fails) says nothing about the accounts, and
        // disarming works without it and is always safe, so it stays available then.
        can_disarm_all: running && (snapshot.is_none() || armed > 0),
        update_label: update.map(update_label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{InstallKind, UpdateOffer};

    fn snap(agents: usize, armed: &[&str]) -> BackendSnapshot {
        BackendSnapshot {
            agents_running: agents,
            armed_live_accounts: armed.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_new_backend_starts_its_alerts_over() {
        let note = |seq| DesktopNote {
            seq,
            title: String::new(),
            body: String::new(),
        };
        let mut seen = SeenNotes::default();
        assert_eq!(seen.after(1), 0);
        seen.saw(1, &[note(1), note(2)]);
        assert_eq!(seen.after(1), 2);
        seen.saw(1, &[]);
        assert_eq!(seen.after(1), 2);
        assert_eq!(seen.after(2), 0);
        seen.saw(2, &[]);
        assert_eq!(seen.after(2), 0);
    }

    #[test]
    fn a_snapshot_from_before_a_state_change_is_dropped() {
        let mut slot = SnapshotSlot::default();
        let before_restart = slot.generation();
        // The restart: Stopped, then Starting, then Running, each a reset.
        slot.reset();
        slot.reset();
        slot.reset();
        let current = slot.generation();
        assert!(!slot.store(before_restart, Some(snap(1, &["old"]))));
        assert_eq!(slot.snapshot(), None);
        assert!(slot.store(current, Some(snap(0, &[]))));
        assert_eq!(slot.snapshot(), Some(&snap(0, &[])));
        // The same answer again is no change, so the menu is not rebuilt.
        assert!(!slot.store(current, Some(snap(0, &[]))));
    }

    #[test]
    fn quit_needs_confirmation_when_an_agent_runs() {
        assert!(needs_confirmation(
            &BackendState::Running,
            true,
            Some(&snap(1, &[]))
        ));
    }

    #[test]
    fn quit_needs_confirmation_when_a_live_account_is_armed() {
        assert!(needs_confirmation(
            &BackendState::Running,
            true,
            Some(&snap(0, &["a"]))
        ));
    }

    #[test]
    fn no_confirmation_when_idle() {
        assert!(!needs_confirmation(
            &BackendState::Running,
            true,
            Some(&snap(0, &[]))
        ));
    }

    #[test]
    fn confirms_when_state_is_unknown_but_process_alive() {
        assert!(needs_confirmation(&BackendState::Running, true, None));
    }

    #[test]
    fn no_confirmation_when_backend_stopped() {
        assert!(!needs_confirmation(&BackendState::Stopped, false, None));
        assert!(!needs_confirmation(
            &BackendState::Error("x".into()),
            false,
            None
        ));
    }

    #[test]
    fn running_menu_with_armed_accounts() {
        let m = menu_model(&BackendState::Running, Some(&snap(0, &["a", "b"])), None);
        assert_eq!(m.status_label, "Backend: Running");
        assert_eq!(m.armed_label, Some("Real account armed (2)".to_string()));
        assert!(m.can_open_interface);
        assert!(m.can_disarm_all);
    }

    #[test]
    fn running_menu_without_armed_accounts() {
        let m = menu_model(&BackendState::Running, Some(&snap(0, &[])), None);
        assert_eq!(m.armed_label, None);
        assert!(!m.can_disarm_all);
    }

    #[test]
    fn running_menu_with_an_unreadable_snapshot_keeps_disarm_all() {
        let m = menu_model(&BackendState::Running, None, None);
        assert_eq!(m.armed_label, None);
        assert!(m.can_disarm_all);
        // Quit still asks, as an unknown state may hide an armed account.
        assert!(needs_confirmation(&BackendState::Running, true, None));
    }

    #[test]
    fn error_menu_names_the_problem() {
        let m = menu_model(
            &BackendState::Error("port 8787 is in use".into()),
            None,
            None,
        );
        assert_eq!(m.status_label, "Backend: Error: port 8787 is in use");
        assert!(!m.can_open_interface);
        assert!(!m.can_disarm_all);
    }

    #[test]
    fn the_update_label_shows_only_with_an_offer() {
        let offer = UpdateOffer {
            version: "0.2.0".to_string(),
            kind: InstallKind::SelfUpdating,
        };
        let with = menu_model(&BackendState::Running, None, Some(&offer));
        assert_eq!(with.update_label, Some("Update to v0.2.0".to_string()));
        // An update is offered whatever the backend state, even while it is in error.
        let errored = menu_model(&BackendState::Error("x".into()), None, Some(&offer));
        assert_eq!(errored.update_label, Some("Update to v0.2.0".to_string()));
        assert_eq!(
            menu_model(&BackendState::Running, None, None).update_label,
            None
        );
    }

    #[test]
    fn starting_and_stopped_labels() {
        assert_eq!(
            menu_model(&BackendState::Starting, None, None).status_label,
            "Backend: Starting"
        );
        assert!(!menu_model(&BackendState::Starting, None, None).can_disarm_all);
        assert!(!menu_model(&BackendState::Stopped, None, None).can_disarm_all);
        assert_eq!(
            menu_model(&BackendState::Stopped, None, None).status_label,
            "Backend: Stopped"
        );
    }
}
