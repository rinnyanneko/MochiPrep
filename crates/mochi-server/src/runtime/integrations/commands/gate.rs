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
/// What one person not on the list may ask in a minute, and all of them together.
const OPEN_PER_MINUTE: u32 = 5;
const OPEN_TOGETHER: u32 = 30;
/// The people not on the list whose pace is kept: past this, they wait for the minute to end.
const OPEN_PACES_MAX: usize = 1000;
/// Suggestions a person may ask for in a minute: a platform asks on every key.
const SUGGEST_PER_MINUTE: u32 = 120;

/// Whether the owner's list lets `origin`'s sender in, there.
pub(super) fn is_listed(access: &IntegrationAccess, origin: &Origin) -> bool {
    access.users.iter().any(|user| user.id == origin.user)
        && (origin.private || access.chats.iter().any(|chat| chat.id == origin.chat))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Run,
    /// Someone not on the list, asking for an open command in a listed chat.
    Open,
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
    /// By user, those not on the list who asked for an open command.
    open_paces: HashMap<String, Pace>,
    /// Who of those was answered what, as `answered`: by user too, so an id one of them gives
    /// can never silence a listed person's command.
    open_answered: HashMap<(String, String), i64>,
    /// All of them together, in this minute.
    open_together: Pace,
    open_asked: usize,
    open_logged: Option<Instant>,
    /// By user, the suggestions asked for in this minute.
    suggested: HashMap<String, Pace>,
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
            open_paces: HashMap::new(),
            open_answered: HashMap::new(),
            open_together: Pace {
                since: Instant::now(),
                count: 0,
                old: 0,
            },
            open_asked: 0,
            open_logged: None,
            suggested: HashMap::new(),
        }
    }

    /// Decides about one interaction, by the owner's list as it is now. `open` is the name of
    /// [`mochi_store::OPENABLE`] it needs from someone not on the list (`help` for the command
    /// list), if it is one at all.
    pub(super) fn enter(
        &mut self,
        access: &IntegrationAccess,
        origin: &Origin,
        open: Option<&str>,
        now_ms: i64,
        at: Instant,
    ) -> Entry {
        let chat_listed = access.chats.iter().any(|chat| chat.id == origin.chat);
        let listed = is_listed(access, origin);
        let opened = open.is_some_and(|name| match name {
            "help" => !access.open.is_empty(),
            name => access.open.iter().any(|open| open == name),
        });
        if !listed && opened && chat_listed && !origin.private {
            return self.enter_open(origin, now_ms, at);
        }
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
        // They may have been put on the list since it was answered.
        let asked = (origin.user.clone(), origin.interaction.clone());
        if self.answered.len() >= REMEMBERED
            || self.answered.contains_key(&origin.interaction)
            || self
                .open_answered
                .get(&asked)
                .is_some_and(|until| now_ms <= *until)
        {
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

    /// Someone not on the list asking for an open command: never named in a refusal, and
    /// limited apart from the list, so they cannot use up its minute.
    fn enter_open(&mut self, origin: &Origin, now_ms: i64, at: Instant) -> Entry {
        if origin.sent_at_ms < self.started || now_ms.saturating_sub(origin.sent_at_ms) > TOO_OLD_MS
        {
            return Entry::Silent;
        }
        self.open_answered.retain(|_, until| now_ms <= *until);
        let asked = (origin.user.clone(), origin.interaction.clone());
        // They may have been taken off the list since it was answered.
        if self.open_answered.len() >= STRANGERS_REMEMBERED
            || self.open_answered.contains_key(&asked)
            || self
                .answered
                .get(&origin.interaction)
                .is_some_and(|until| now_ms <= *until)
        {
            return Entry::Silent;
        }
        let fresh = Pace {
            since: at,
            count: 0,
            old: 0,
        };
        if at.duration_since(self.open_together.since) >= MINUTE {
            self.open_together = fresh;
        }
        if self.open_paces.len() >= OPEN_PACES_MAX {
            self.open_paces
                .retain(|_, pace| at.duration_since(pace.since) < MINUTE);
        }
        if self.open_paces.len() >= OPEN_PACES_MAX && !self.open_paces.contains_key(&origin.user) {
            return Entry::Silent;
        }
        let pace = self.open_paces.entry(origin.user.clone()).or_insert(fresh);
        if at.duration_since(pace.since) >= MINUTE {
            *pace = fresh;
        }
        pace.count = pace.count.saturating_add(1);
        let entry = match pace.count {
            n if n <= OPEN_PER_MINUTE && self.open_together.count < OPEN_TOGETHER => {
                self.open_together.count += 1;
                Entry::Open
            }
            n if n <= OPEN_PER_MINUTE => Entry::Silent,
            n if n == OPEN_PER_MINUTE + 1 => Entry::SlowDown,
            _ => Entry::Silent,
        };
        if entry != Entry::Silent {
            self.open_asked += 1;
            let until = origin.sent_at_ms.max(now_ms).saturating_add(TOO_OLD_MS);
            self.open_answered.insert(asked, until);
        }
        entry
    }

    /// Whether `origin` may be offered choices for something that needs `open` from someone not
    /// on the list. Apart from commands: never logged, never using up a command's minute.
    pub(super) fn suggest(
        &mut self,
        access: &IntegrationAccess,
        origin: &Origin,
        open: Option<&str>,
        at: Instant,
    ) -> bool {
        let listed = is_listed(access, origin);
        let opened = open.is_some_and(|name| access.open.iter().any(|open| open == name));
        let in_chat = !origin.private && access.chats.iter().any(|chat| chat.id == origin.chat);
        if !listed && !(opened && in_chat) {
            return false;
        }
        if self.suggested.len() >= OPEN_PACES_MAX {
            self.suggested
                .retain(|_, pace| at.duration_since(pace.since) < MINUTE);
        }
        // The list's own, at most 50, are always kept.
        if !listed
            && self.suggested.len() >= OPEN_PACES_MAX
            && !self.suggested.contains_key(&origin.user)
        {
            return false;
        }
        let fresh = Pace {
            since: at,
            count: 0,
            old: 0,
        };
        let pace = self.suggested.entry(origin.user.clone()).or_insert(fresh);
        if at.duration_since(pace.since) >= MINUTE {
            *pace = fresh;
        }
        pace.count = pace.count.saturating_add(1);
        pace.count <= SUGGEST_PER_MINUTE
    }

    /// How many open commands people not on the list were answered since this last said so: at
    /// most once a minute.
    pub(super) fn open_to_log(&mut self, at: Instant) -> Option<usize> {
        let waited = self
            .open_logged
            .is_none_or(|logged| at.duration_since(logged) >= MINUTE);
        if self.open_asked == 0 || !waited {
            return None;
        }
        self.open_logged = Some(at);
        Some(std::mem::take(&mut self.open_asked))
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
            open: vec!["chart".into()],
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
            self.0.enter(&access(), origin, None, NOW, self.1)
        }

        /// What `origin` gets asking for something that needs `open` from someone not listed.
        fn ask(&mut self, origin: &Origin, open: &str) -> Entry {
            self.0.enter(&access(), origin, Some(open), NOW, self.1)
        }
    }

    /// Someone not on the list, writing in `chat`.
    fn stranger(n: usize, chat: &str, private: bool) -> Origin {
        Origin {
            user: format!("7{}", n % 100),
            chat: chat.into(),
            private,
            ..origin(n)
        }
    }

    #[test]
    fn an_open_command_is_run_for_anyone_in_a_listed_group() {
        let mut door = Door::new();
        assert_eq!(door.ask(&stranger(1, "-100", false), "chart"), Entry::Open);
        // Help is open whenever anything is.
        assert_eq!(door.ask(&stranger(2, "-100", false), "help"), Entry::Open);
        // Someone on the list is let in as before.
        let listed = Origin {
            chat: "-100".into(),
            private: false,
            ..origin(3)
        };
        assert_eq!(door.ask(&listed, "chart"), Entry::Run);
    }

    #[test]
    fn an_open_command_is_denied_in_private_and_unlisted_groups() {
        let mut door = Door::new();
        assert_eq!(door.ask(&stranger(1, "71", true), "chart"), Entry::Denied);
        assert_eq!(
            door.ask(&stranger(2, "-999", false), "chart"),
            Entry::Denied
        );
    }

    #[test]
    fn a_closed_command_still_needs_the_list() {
        let mut door = Door::new();
        assert_eq!(
            door.ask(&stranger(1, "-100", false), "status"),
            Entry::Denied
        );
        assert_eq!(door.enter(&stranger(2, "-100", false)), Entry::Denied);
        let mut closed = Gate::new(NOW - 600_000);
        let nothing = IntegrationAccess {
            open: Vec::new(),
            ..access()
        };
        let help = closed.enter(
            &nothing,
            &stranger(3, "-100", false),
            Some("help"),
            NOW,
            door.1,
        );
        assert_eq!(help, Entry::Denied);
    }

    #[test]
    fn an_account_chart_needs_its_own_opening() {
        let mut door = Door::new();
        let asked = stranger(1, "-100", false);
        assert_eq!(door.ask(&asked, "chart_account"), Entry::Denied);
        let mut gate = Gate::new(NOW - 600_000);
        let both = IntegrationAccess {
            open: vec!["chart".into(), "chart_account".into()],
            ..access()
        };
        let entry = gate.enter(
            &both,
            &stranger(2, "-100", false),
            Some("chart_account"),
            NOW,
            door.1,
        );
        assert_eq!(entry, Entry::Open);
    }

    #[test]
    fn a_press_always_needs_the_list() {
        // A press of Execute, Confirm or a pause needs no open name, so it needs the list.
        let mut door = Door::new();
        assert_eq!(door.enter(&stranger(1, "-100", false)), Entry::Denied);
        // One that runs an open read is let in.
        assert_eq!(door.ask(&stranger(2, "-100", false), "chart"), Entry::Open);
    }

    #[test]
    fn people_not_listed_are_limited_each_and_together() {
        let mut door = Door::new();
        let one = |n| Origin {
            user: "77".into(),
            ..stranger(n, "-100", false)
        };
        for n in 0..5 {
            assert_eq!(door.ask(&one(n), "chart"), Entry::Open);
        }
        assert_eq!(door.ask(&one(5), "chart"), Entry::SlowDown);
        assert_eq!(door.ask(&one(6), "chart"), Entry::Silent);
        // 25 more from others: 30 in all this minute, then nothing more for anyone not listed.
        for n in 10..35 {
            let other = Origin {
                user: format!("8{n}"),
                ..stranger(n, "-100", false)
            };
            assert_eq!(door.ask(&other, "chart"), Entry::Open, "{n}");
        }
        let late = Origin {
            user: "999".into(),
            ..stranger(40, "-100", false)
        };
        assert_eq!(door.ask(&late, "chart"), Entry::Silent);
        // The list is not held up by them.
        assert_eq!(door.enter(&origin(41)), Entry::Run);
        // Counted, for the log, without naming anyone.
        assert_eq!(door.0.open_to_log(door.1), Some(31));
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
        let entry = gate.enter(&access(), &before, None, NOW, Instant::now());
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
    fn a_strangers_open_command_never_silences_a_listed_one() {
        let mut door = Door::new();
        assert_eq!(door.ask(&stranger(5, "-100", false), "chart"), Entry::Open);
        assert_eq!(door.enter(&origin(5)), Entry::Run);
    }

    #[test]
    fn a_change_of_the_list_runs_nothing_again() {
        let asked = Origin {
            chat: "-100".into(),
            private: false,
            ..origin(5)
        };
        let listed = access();
        let mut unlisted = access();
        unlisted.users.clear();
        for (first, then, ran) in [
            (&unlisted, &listed, Entry::Open),
            (&listed, &unlisted, Entry::Run),
        ] {
            let mut door = Door::new();
            let open = Some("chart");
            assert_eq!(door.0.enter(first, &asked, open, NOW, door.1), ran);
            let again = door.0.enter(then, &asked, open, NOW, door.1);
            assert_eq!(again, Entry::Silent);
        }
    }

    #[test]
    fn strangers_suggesting_never_shut_out_the_list() {
        let mut door = Door::new();
        for n in 0..OPEN_PACES_MAX {
            let asking = Origin {
                user: format!("9{n}"),
                ..stranger(n, "-100", false)
            };
            assert!(door.0.suggest(&access(), &asking, Some("chart"), door.1));
        }
        assert!(door.0.suggest(&access(), &origin(1), None, door.1));
    }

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
        assert_eq!(gate.enter(&access(), &ahead, None, NOW, at), Entry::Run);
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
            assert_eq!(gate.enter(&access, &other, None, NOW, at), Entry::Run);
        }
        at += MINUTE * 2;
        let later = NOW + 150_000;
        assert_eq!(gate.enter(&access, &ahead, None, later, at), Entry::Silent);
        assert_eq!(
            gate.enter(&access, &ahead, None, later + 1, at),
            Entry::TooOld
        );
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
