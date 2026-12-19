//! Who may ask, and how often. The plugin only says who it was: this decides, for every command
//! and every button.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use mochi_plugin_protocol::integration::Origin;
use mochi_store::IntegrationAccess;

/// Older than this, a command is refused: platforms hand over what was sent during an outage.
const TOO_OLD_MS: i64 = 120_000;
const PER_MINUTE: u32 = 20;
const MINUTE: Duration = Duration::from_secs(60);
/// The most interactions remembered, so one handed over twice runs once. No one is let in past
/// this: hundreds of people would have to write at once.
const REMEMBERED: usize = 10_000;
/// The same for those who are not on the list, whose oldest are forgotten instead: they are only
/// told once less often.
const STRANGERS_REMEMBERED: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Run,
    Denied,
    TooOld,
    SlowDown,
    /// Say nothing: it was answered already, or its sender was just told to slow down.
    Silent,
}

#[derive(Clone, Copy)]
struct Pace {
    since: Instant,
    count: u32,
    /// Those that were too old, so what piled up in an outage leaves room for new ones.
    old: u32,
}

/// One plugin's, kept for as long as the runtime runs.
pub(in crate::runtime::integrations) struct Gate {
    /// When the runtime started, in unix ms. What was sent before may have run in the last run.
    started: i64,
    /// What people on the list were answered, each until this time in unix ms: from then on it
    /// is too old to run, and is refused whenever it comes again.
    answered: HashMap<String, i64>,
    /// Who was denied what.
    denied: VecDeque<(String, String)>,
    /// By user, the listed ones only.
    paces: HashMap<String, Pace>,
    strangers: usize,
    strangers_logged: Option<Instant>,
}

impl Gate {
    pub(super) fn new(started: i64) -> Gate {
        Gate {
            started,
            answered: HashMap::new(),
            denied: VecDeque::new(),
            paces: HashMap::new(),
            strangers: 0,
            strangers_logged: None,
        }
    }

    /// Decides about one interaction, by the owner's list as it is now.
    pub(super) fn enter(
        &mut self,
        access: &IntegrationAccess,
        origin: &Origin,
        now_ms: i64,
        at: Instant,
    ) -> Entry {
        let listed = access.users.iter().any(|user| user.id == origin.user)
            && (origin.private || access.chats.iter().any(|chat| chat.id == origin.chat));
        if !listed {
            let asked = (origin.user.clone(), origin.interaction.clone());
            if self.denied.contains(&asked) {
                return Entry::Silent;
            }
            if self.denied.len() == STRANGERS_REMEMBERED {
                self.denied.pop_front();
            }
            self.denied.push_back(asked);
            self.strangers += 1;
            return Entry::Denied;
        }
        self.answered.retain(|_, until| now_ms <= *until);
        if self.answered.len() >= REMEMBERED || self.answered.contains_key(&origin.interaction) {
            return Entry::Silent;
        }
        let entry = self.pace(origin, now_ms, at);
        if entry != Entry::Silent {
            // The platform's clock may be ahead of this computer's.
            let until = origin.sent_at_ms.max(now_ms).saturating_add(TOO_OLD_MS);
            self.answered.insert(origin.interaction.clone(), until);
        }
        entry
    }

    /// Decides by its age, and by how much its sender asked in this minute.
    fn pace(&mut self, origin: &Origin, now_ms: i64, at: Instant) -> Entry {
        let fresh = Pace {
            since: at,
            count: 0,
            old: 0,
        };
        let pace = self.paces.entry(origin.user.clone()).or_insert(fresh);
        if at.duration_since(pace.since) >= MINUTE {
            *pace = fresh;
        }
        if origin.sent_at_ms < self.started || now_ms.saturating_sub(origin.sent_at_ms) > TOO_OLD_MS
        {
            pace.old = pace.old.saturating_add(1);
            return match pace.old {
                n if n > PER_MINUTE => Entry::Silent,
                _ => Entry::TooOld,
            };
        }
        pace.count = pace.count.saturating_add(1);
        if pace.count > PER_MINUTE {
            return match pace.count {
                n if n == PER_MINUTE + 1 => Entry::SlowDown,
                _ => Entry::Silent,
            };
        }
        Entry::Run
    }

    /// How many strangers asked since this last said so: at most once a minute.
    pub(super) fn strangers_to_log(&mut self, at: Instant) -> Option<usize> {
        let waited = self
            .strangers_logged
            .is_none_or(|logged| at.duration_since(logged) >= MINUTE);
        if self.strangers == 0 || !waited {
            return None;
        }
        self.strangers_logged = Some(at);
        Some(std::mem::take(&mut self.strangers))
    }
}

#[cfg(test)]
mod tests {
    use mochi_store::{IntegrationChat, IntegrationUser};

    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn access() -> IntegrationAccess {
        IntegrationAccess {
            users: vec![IntegrationUser {
                id: "42".into(),
                label: "Me".into(),
                ping: false,
            }],
            chats: vec![IntegrationChat {
                id: "-100".into(),
                label: "Group".into(),
            }],
        }
    }

    fn origin(n: usize) -> Origin {
        Origin {
            interaction: format!("i-{n}"),
            user: "42".into(),
            chat: "42".into(),
            private: true,
            sent_at_ms: NOW,
        }
    }

    struct Door(Gate, Instant);

    impl Door {
        fn new() -> Door {
            Door(Gate::new(NOW - 600_000), Instant::now())
        }

        fn enter(&mut self, origin: &Origin) -> Entry {
            self.0.enter(&access(), origin, NOW, self.1)
        }
    }

    #[test]
    fn a_listed_user_is_let_in_in_private_and_in_a_listed_group() {
        let mut door = Door::new();
        assert_eq!(door.enter(&origin(1)), Entry::Run);
        let group = Origin {
            chat: "-100".into(),
            private: false,
            ..origin(2)
        };
        assert_eq!(door.enter(&group), Entry::Run);
    }

    #[test]
    fn a_listed_user_in_an_unlisted_group_is_denied() {
        let group = Origin {
            chat: "-999".into(),
            private: false,
            ..origin(1)
        };
        assert_eq!(Door::new().enter(&group), Entry::Denied);
    }

    #[test]
    fn a_stranger_is_denied_everywhere() {
        for (chat, private) in [("7", true), ("-100", false)] {
            let stranger = Origin {
                user: "7".into(),
                chat: chat.into(),
                private,
                ..origin(1)
            };
            assert_eq!(Door::new().enter(&stranger), Entry::Denied);
        }
    }

    #[test]
    fn an_old_command_is_refused() {
        let sent = |n, ago| Origin {
            sent_at_ms: NOW - ago,
            ..origin(n)
        };
        let mut door = Door::new();
        assert_eq!(door.enter(&sent(1, 120_001)), Entry::TooOld);
        assert_eq!(door.enter(&sent(2, 120_000)), Entry::Run);
        // This computer's clock may be behind the platform's.
        assert_eq!(door.enter(&sent(3, -30_000)), Entry::Run);
    }

    /// The last run may have run it already, and no longer remembers.
    #[test]
    fn a_command_from_before_the_start_is_refused() {
        let mut gate = Gate::new(NOW - 1000);
        let before = Origin {
            sent_at_ms: NOW - 1001,
            ..origin(1)
        };
        let entry = gate.enter(&access(), &before, NOW, Instant::now());
        assert_eq!(entry, Entry::TooOld);
    }

    #[test]
    fn an_interaction_runs_once() {
        let mut door = Door::new();
        assert_eq!(door.enter(&origin(1)), Entry::Run);
        assert_eq!(door.enter(&origin(1)), Entry::Silent);
        // A stranger who guesses the id learns nothing from it.
        let stranger = Origin {
            user: "7".into(),
            ..origin(1)
        };
        assert_eq!(door.enter(&stranger), Entry::Denied);
    }

    /// The platform may hand over the same message again, whatever became of it.
    #[test]
    fn a_refusal_is_said_once() {
        let mut door = Door::new();
        let old = Origin {
            sent_at_ms: NOW - 120_001,
            ..origin(1)
        };
        assert_eq!(door.enter(&old), Entry::TooOld);
        assert_eq!(door.enter(&old), Entry::Silent);
        let stranger = Origin {
            user: "7".into(),
            ..origin(2)
        };
        assert_eq!(door.enter(&stranger), Entry::Denied);
        assert_eq!(door.enter(&stranger), Entry::Silent);
        assert_eq!(door.0.strangers_to_log(door.1), Some(1));
        // Not even a listed user's own message, when a stranger named its id first.
        assert_eq!(door.enter(&origin(2)), Entry::Run);
        for n in 3..22 {
            assert_eq!(door.enter(&origin(n)), Entry::Run);
        }
        assert_eq!(door.enter(&origin(22)), Entry::SlowDown);
        door.1 += MINUTE;
        assert_eq!(door.enter(&origin(22)), Entry::Silent);
    }

    #[test]
    fn an_interaction_is_remembered_until_it_is_too_old_to_run() {
        let (mut gate, mut at) = (Gate::new(NOW - 600_000), Instant::now());
        let ahead = Origin {
            sent_at_ms: NOW + 30_000,
            ..origin(0)
        };
        assert_eq!(gate.enter(&access(), &ahead, NOW, at), Entry::Run);
        // More than a thousand others, by many people.
        let mut access = access();
        for n in 1..=1500 {
            let user = format!("u{n}");
            access.users.push(IntegrationUser {
                id: user.clone(),
                label: String::new(),
                ping: false,
            });
            let other = Origin { user, ..origin(n) };
            assert_eq!(gate.enter(&access, &other, NOW, at), Entry::Run);
        }
        at += MINUTE * 2;
        let later = NOW + 150_000;
        assert_eq!(gate.enter(&access, &ahead, later, at), Entry::Silent);
        assert_eq!(gate.enter(&access, &ahead, later + 1, at), Entry::TooOld);
        assert_eq!(gate.answered.len(), 1);
    }

    #[test]
    fn the_21st_in_a_minute_is_told_once() {
        let mut door = Door::new();
        for n in 0..20 {
            assert_eq!(door.enter(&origin(n)), Entry::Run);
        }
        assert_eq!(door.enter(&origin(20)), Entry::SlowDown);
        assert_eq!(door.enter(&origin(21)), Entry::Silent);
        door.1 += MINUTE;
        assert_eq!(door.enter(&origin(22)), Entry::Run);
    }

    /// After an outage the platform hands over what piled up: a fresh `stop_all` still runs.
    #[test]
    fn old_commands_leave_room_for_new_ones() {
        let mut door = Door::new();
        let old = |n| Origin {
            sent_at_ms: NOW - 120_001,
            ..origin(n)
        };
        for n in 0..20 {
            assert_eq!(door.enter(&old(n)), Entry::TooOld);
        }
        assert_eq!(door.enter(&old(20)), Entry::Silent);
        assert_eq!(door.enter(&origin(21)), Entry::Run);
    }

    #[test]
    fn strangers_are_counted_once_a_minute() {
        let mut door = Door::new();
        let stranger = Origin {
            user: "7".into(),
            ..origin(1)
        };
        assert_eq!(door.0.strangers_to_log(door.1), None);
        door.enter(&stranger);
        assert_eq!(door.0.strangers_to_log(door.1), Some(1));
        for n in 2..4 {
            door.enter(&Origin {
                user: "7".into(),
                ..origin(n)
            });
        }
        assert_eq!(door.0.strangers_to_log(door.1), None);
        door.1 += MINUTE;
        assert_eq!(door.0.strangers_to_log(door.1), Some(2));
    }
}
