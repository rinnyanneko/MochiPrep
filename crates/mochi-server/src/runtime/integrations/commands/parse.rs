//! What a command asks for, read against the accounts, agents and suggestions there are: the
//! only commands chat has, and nothing outside this table.

use mochi_domain::{PositionSide, Timeframe};
use mochi_plugin_protocol::integration::Scope;
use serde_json::json;

/// Every command: its name, what to type after it, and the permission it needs.
pub(super) const TABLE: &[(&str, &str, Scope)] = &[
    ("status", "", Scope::Read),
    ("positions", "[account]", Scope::Read),
    ("agents", "", Scope::Read),
    ("agent", "<agent>", Scope::Read),
    ("signals", "", Scope::Read),
    ("chart", "<symbol> [timeframe] [account]", Scope::Read),
    ("trades", "[account]", Scope::Read),
    ("pause", "<agent>", Scope::Act),
    ("stop_all", "", Scope::Act),
    ("disarm", "<account>", Scope::Act),
    ("dismiss", "<signal>", Scope::Act),
    ("start", "<agent>", Scope::ActConfirmed),
    ("resume", "<agent>", Scope::ActConfirmed),
    (
        "close",
        "<account> <symbol> [long|short]",
        Scope::ActConfirmed,
    ),
    ("execute", "<signal>", Scope::ActConfirmed),
    ("tell", "<agent> <text>", Scope::Instruct),
    ("mode", "<agent> signal|auto", Scope::Settings),
];

/// The fewest characters of a suggestion's id that name it.
const SIGNAL_PREFIX_MIN: usize = 6;
pub(super) const SIGNAL_PREFIX: &str = "dec_";

/// Something a command can name.
#[derive(Clone, Debug)]
pub(super) struct Named {
    pub(super) id: String,
    pub(super) name: String,
    /// What tells it from another with the same name.
    pub(super) detail: String,
}

/// What there is now.
#[derive(Debug, Default)]
pub(super) struct Known {
    pub(super) accounts: Vec<Named>,
    pub(super) agents: Vec<Named>,
    /// The suggestions waiting for the owner.
    pub(super) signals: Vec<Named>,
}

/// A command with what it names found: ids, never the names typed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Command {
    Status,
    Positions {
        account: Option<String>,
    },
    Agents,
    Agent {
        agent: String,
    },
    Signals,
    Chart {
        symbol: String,
        timeframe: Timeframe,
        account: Option<String>,
    },
    Trades {
        account: Option<String>,
    },
    Pause {
        agent: String,
    },
    StopAll,
    Disarm {
        account: String,
    },
    Dismiss {
        signal: String,
    },
    Start {
        agent: String,
    },
    Resume {
        agent: String,
    },
    Close {
        account: String,
        /// As typed, in capitals: matched against the positions there are.
        symbol: String,
        side: Option<PositionSide>,
    },
    Execute {
        signal: String,
    },
    Tell {
        agent: String,
        text: String,
    },
    Mode {
        agent: String,
        auto: bool,
    },
}

impl Command {
    pub(super) fn scope(&self) -> Scope {
        match self {
            Command::Status
            | Command::Positions { .. }
            | Command::Agents
            | Command::Agent { .. }
            | Command::Signals
            | Command::Chart { .. }
            | Command::Trades { .. } => Scope::Read,
            Command::Pause { .. }
            | Command::StopAll
            | Command::Disarm { .. }
            | Command::Dismiss { .. } => Scope::Act,
            Command::Start { .. }
            | Command::Resume { .. }
            | Command::Close { .. }
            | Command::Execute { .. } => Scope::ActConfirmed,
            Command::Tell { .. } => Scope::Instruct,
            Command::Mode { .. } => Scope::Settings,
        }
    }
}

impl Command {
    /// The name of [`mochi_store::OPENABLE`] someone not on the list needs for it, if any.
    pub(super) fn open_name(&self) -> Option<&'static str> {
        Some(match self {
            Command::Status => "status",
            Command::Positions { .. } => "positions",
            Command::Agents => "agents",
            Command::Agent { .. } => "agent",
            Command::Signals => "signals",
            Command::Chart { account: None, .. } => "chart",
            Command::Chart { .. } => "chart_account",
            Command::Trades { .. } => "trades",
            _ => return None,
        })
    }
}

/// The name of [`mochi_store::OPENABLE`] (or `help`) someone not on the list needs for the
/// command `name` typed with `args`, by its text alone.
pub(super) fn open_name(name: &str, args: &str) -> Option<&'static str> {
    let args = args.trim();
    if name.eq_ignore_ascii_case("help") || (name.eq_ignore_ascii_case("start") && args.is_empty())
    {
        return Some("help");
    }
    let (name, _, _) = row(name)?;
    if *name == "chart" {
        let (_, rest) = first_word(args);
        let (word, after) = first_word(rest);
        let account = if timeframe(word).is_some() {
            after
        } else {
            rest
        };
        return Some(if account.is_empty() {
            "chart"
        } else {
            "chart_account"
        });
    }
    mochi_store::OPENABLE
        .iter()
        .copied()
        .find(|open| open == name)
}

/// What kind of thing a command names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Account,
    Agent,
    Signal,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Misread {
    /// Something is missing or not one of the words it can be: show how it is typed.
    Usage,
    NotFound {
        kind: Kind,
        text: String,
    },
    Ambiguous {
        kind: Kind,
        choices: Vec<String>,
    },
}

/// The row of [`TABLE`] called `name`, however it is written.
pub(super) fn row(name: &str) -> Option<&'static (&'static str, &'static str, Scope)> {
    let name = name.trim().to_ascii_lowercase().replace('-', "_");
    TABLE.iter().find(|row| row.0 == name)
}

/// Reads `args` for the command `name`, a name of [`TABLE`].
pub(super) fn parse(name: &str, args: &str, known: &Known) -> Result<Command, Misread> {
    let args = args.trim();
    let agent = || find(Kind::Agent, &known.agents, args);
    let account = || find(Kind::Account, &known.accounts, args);
    let nothing = |command| {
        if args.is_empty() {
            Ok(command)
        } else {
            Err(Misread::Usage)
        }
    };
    match name {
        "status" => nothing(Command::Status),
        "agents" => nothing(Command::Agents),
        "signals" => nothing(Command::Signals),
        "stop_all" => nothing(Command::StopAll),
        "positions" => Ok(Command::Positions {
            account: (!args.is_empty()).then(account).transpose()?,
        }),
        "trades" => Ok(Command::Trades {
            account: (!args.is_empty()).then(account).transpose()?,
        }),
        "agent" => Ok(Command::Agent { agent: agent()? }),
        "pause" => Ok(Command::Pause { agent: agent()? }),
        "start" => Ok(Command::Start { agent: agent()? }),
        "resume" => Ok(Command::Resume { agent: agent()? }),
        "disarm" => Ok(Command::Disarm {
            account: account()?,
        }),
        "dismiss" => Ok(Command::Dismiss {
            signal: signal(args, known)?,
        }),
        "execute" => Ok(Command::Execute {
            signal: signal(args, known)?,
        }),
        "chart" => chart(args, known),
        "close" => close(args, known),
        "tell" => tell(args, known),
        "mode" => {
            let (agent, mode) = last_word(args).ok_or(Misread::Usage)?;
            let auto = match mode.to_ascii_lowercase().as_str() {
                "auto" => true,
                "signal" => false,
                _ => return Err(Misread::Usage),
            };
            let agent = find(Kind::Agent, &known.agents, agent)?;
            Ok(Command::Mode { agent, auto })
        }
        _ => Err(Misread::Usage),
    }
}

fn chart(args: &str, known: &Known) -> Result<Command, Misread> {
    let (symbol, rest) = first_word(args);
    if symbol.is_empty() {
        return Err(Misread::Usage);
    }
    let (word, after) = first_word(rest);
    let (timeframe, account) = match timeframe(word) {
        Some(timeframe) => (timeframe, after),
        None => (Timeframe::H1, rest),
    };
    Ok(Command::Chart {
        symbol: symbol.to_uppercase(),
        timeframe,
        account: (!account.is_empty())
            .then(|| find(Kind::Account, &known.accounts, account))
            .transpose()?,
    })
}

fn close(args: &str, known: &Known) -> Result<Command, Misread> {
    let (mut rest, mut symbol) = last_word(args).ok_or(Misread::Usage)?;
    let side = match symbol.to_ascii_lowercase().as_str() {
        "long" => Some(PositionSide::Long),
        "short" => Some(PositionSide::Short),
        _ => None,
    };
    if side.is_some() {
        (rest, symbol) = last_word(rest).ok_or(Misread::Usage)?;
    }
    Ok(Command::Close {
        account: find(Kind::Account, &known.accounts, rest)?,
        symbol: symbol.to_uppercase(),
        side,
    })
}

/// Ends the agent's name in the arguments of `tell`, from a plugin that asked for it apart.
const MARK: char = '\u{1f}';

/// The agent before a [`MARK`], or else the one whose name, the longest that fits, starts `args`;
/// the rest is for it, as typed.
fn tell(args: &str, known: &Known) -> Result<Command, Misread> {
    if let Some((agent, text)) = args.split_once(MARK) {
        let agent = find(Kind::Agent, &known.agents, agent.trim())?;
        let text = text.trim();
        if text.is_empty() {
            return Err(Misread::Usage);
        }
        return Ok(Command::Tell {
            agent,
            text: text.to_string(),
        });
    }
    let mut best: Option<(usize, Vec<&Named>)> = None;
    for agent in &known.agents {
        for called in [&agent.name, &agent.id] {
            let Some(length) = starts_with_name(args, called) else {
                continue;
            };
            match &mut best {
                Some((longest, _)) if *longest > length => {}
                Some((longest, agents)) if *longest == length => {
                    if !agents.iter().any(|other| other.id == agent.id) {
                        agents.push(agent);
                    }
                }
                _ => best = Some((length, vec![agent])),
            }
        }
    }
    let Some((length, agents)) = best else {
        let (text, _) = first_word(args);
        return match text {
            "" => Err(Misread::Usage),
            text => Err(Misread::NotFound {
                kind: Kind::Agent,
                text: text.to_string(),
            }),
        };
    };
    let [agent] = agents[..] else {
        return Err(ambiguous(Kind::Agent, agents));
    };
    let text = args[length..].trim();
    if text.is_empty() {
        return Err(Misread::Usage);
    }
    Ok(Command::Tell {
        agent: agent.id.clone(),
        text: text.to_string(),
    })
}

/// How many bytes of `text` are `name`, whatever the case, when a space or the end follows.
fn starts_with_name(text: &str, name: &str) -> Option<usize> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut rest = text.char_indices();
    for wanted in name.chars() {
        let (_, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
    }
    match rest.next() {
        None => Some(text.len()),
        Some((at, next)) => next.is_whitespace().then_some(at),
    }
}

fn signal(text: &str, known: &Known) -> Result<String, Misread> {
    let text = text.to_ascii_lowercase();
    let typed = text.strip_prefix(SIGNAL_PREFIX).unwrap_or(&text);
    if typed.is_empty() {
        return Err(Misread::Usage);
    }
    let short = |id: &str| id.strip_prefix(SIGNAL_PREFIX).unwrap_or(id).to_string();
    let found = known.signals.iter().filter(|signal| {
        let id = short(&signal.id).to_ascii_lowercase();
        id == typed || (typed.len() >= SIGNAL_PREFIX_MIN && id.starts_with(typed))
    });
    only(Kind::Signal, found.collect(), &text)
}

/// The one called `text`: by id, or else by name, whatever the case.
fn find(kind: Kind, all: &[Named], text: &str) -> Result<String, Misread> {
    if text.is_empty() {
        return Err(Misread::Usage);
    }
    if let Some(same) = all.iter().find(|named| named.id == text) {
        return Ok(same.id.clone());
    }
    let wanted = text.to_lowercase();
    let found = all
        .iter()
        .filter(|named| named.name.trim().to_lowercase() == wanted);
    only(kind, found.collect(), text)
}

fn only(kind: Kind, found: Vec<&Named>, text: &str) -> Result<String, Misread> {
    match found[..] {
        [] => Err(Misread::NotFound {
            kind,
            text: text.to_string(),
        }),
        [one] => Ok(one.id.clone()),
        _ => Err(ambiguous(kind, found)),
    }
}

fn ambiguous(kind: Kind, found: Vec<&Named>) -> Misread {
    Misread::Ambiguous {
        kind,
        choices: found
            .into_iter()
            .map(|named| format!("{} ({}): {}", named.name, named.detail, named.id))
            .collect(),
    }
}

fn timeframe(word: &str) -> Option<Timeframe> {
    serde_json::from_value(json!(word.to_ascii_lowercase())).ok()
}

fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

/// Everything before the last word, and the last word.
fn last_word(text: &str) -> Option<(&str, &str)> {
    let (rest, word) = text.trim().rsplit_once(char::is_whitespace)?;
    Some((rest.trim(), word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: &str, name: &str, detail: &str) -> Named {
        Named {
            id: id.into(),
            name: name.into(),
            detail: detail.into(),
        }
    }

    fn known() -> Known {
        Known {
            accounts: vec![
                named("acc_1", "Main OKX", "Live"),
                named("acc_2", "Paper", "Paper"),
            ],
            agents: vec![
                named("agent_1", "Bot", "Main OKX"),
                named("agent_2", "Bot 2", "Paper"),
            ],
            signals: vec![
                named("dec_aaaaaa11-0000", "LONG BTCUSDT", "Bot"),
                named("dec_aaaaaa22-0000", "SHORT BTCUSDT", "Bot 2"),
            ],
        }
    }

    fn read(line: &str) -> Result<Command, Misread> {
        let (name, args) = first_word(line);
        let (name, ..) = row(name).expect(name);
        parse(name, args, &known())
    }

    #[test]
    fn every_command_in_the_table_parses() {
        let account = || "acc_1".to_string();
        let agent = || "agent_1".to_string();
        let signal = || "dec_aaaaaa11-0000".to_string();
        let lines = [
            ("status", Command::Status),
            ("positions", Command::Positions { account: None }),
            ("trades", Command::Trades { account: None }),
            (
                "positions main okx",
                Command::Positions {
                    account: Some(account()),
                },
            ),
            ("agents", Command::Agents),
            ("agent BOT", Command::Agent { agent: agent() }),
            ("signals", Command::Signals),
            (
                "chart btc",
                Command::Chart {
                    symbol: "BTC".into(),
                    timeframe: Timeframe::H1,
                    account: None,
                },
            ),
            (
                "chart BTCUSDT 15M Main OKX",
                Command::Chart {
                    symbol: "BTCUSDT".into(),
                    timeframe: Timeframe::M15,
                    account: Some(account()),
                },
            ),
            ("pause bot", Command::Pause { agent: agent() }),
            ("Stop-All", Command::StopAll),
            ("disarm main okx", Command::Disarm { account: account() }),
            ("dismiss AAAAAA11", Command::Dismiss { signal: signal() }),
            ("start agent_1", Command::Start { agent: agent() }),
            ("resume bot", Command::Resume { agent: agent() }),
            (
                "close Main OKX btcusdt LONG",
                Command::Close {
                    account: account(),
                    symbol: "BTCUSDT".into(),
                    side: Some(PositionSide::Long),
                },
            ),
            (
                "close main okx BTC",
                Command::Close {
                    account: account(),
                    symbol: "BTC".into(),
                    side: None,
                },
            ),
            (
                "execute dec_aaaaaa11-0000",
                Command::Execute { signal: signal() },
            ),
            (
                "tell bot be careful",
                Command::Tell {
                    agent: agent(),
                    text: "be careful".into(),
                },
            ),
            (
                "mode bot 2 auto",
                Command::Mode {
                    agent: "agent_2".into(),
                    auto: true,
                },
            ),
        ];
        for (line, command) in &lines {
            assert_eq!(read(line).as_ref(), Ok(command), "{line}");
        }
        for (name, _, scope) in TABLE {
            let of_it = lines
                .iter()
                .filter(|(line, _)| row(first_word(line).0).unwrap().0 == *name);
            let scopes: Vec<_> = of_it.map(|(_, command)| command.scope()).collect();
            assert!(!scopes.is_empty(), "{name} is not read here");
            assert!(scopes.iter().all(|s| s == scope), "{name}");
        }
    }

    #[test]
    fn an_open_name_is_read_from_the_text() {
        assert_eq!(open_name("chart", "BTC"), Some("chart"));
        assert_eq!(open_name("chart", "BTC 4h"), Some("chart"));
        assert_eq!(open_name("chart", "BTC 4h Main"), Some("chart_account"));
        assert_eq!(open_name("chart", "BTC Main"), Some("chart_account"));
        assert_eq!(open_name("TRADES", "main"), Some("trades"));
        assert_eq!(open_name("start", ""), Some("help"));
        assert_eq!(open_name("start", "bot"), None);
        assert_eq!(open_name("close", "Main BTC"), None);
    }

    #[test]
    fn the_longest_agent_name_wins() {
        let told = |line: &str| match read(line) {
            Ok(Command::Tell { agent, text }) => (agent, text),
            other => panic!("{line}: {other:?}"),
        };
        assert_eq!(told("tell Bot 2 hi"), ("agent_2".into(), "hi".into()));
        assert_eq!(told("tell Bot 22 hi"), ("agent_1".into(), "22 hi".into()));
        // A new line ends the name.
        assert_eq!(told("tell Bot\n2 hi"), ("agent_1".into(), "2 hi".into()));
        assert!(matches!(
            read("tell Botty hi"),
            Err(Misread::NotFound { .. })
        ));
    }

    /// What a plugin asked for apart stays apart, whatever the other agents are called.
    #[test]
    fn a_marked_agent_is_taken_whole() {
        let known = Known {
            agents: vec![
                named("agent_1", "Bot", ""),
                named("agent_2", "Bot\n2", ""),
                named("agent_3", "Bot two", ""),
            ],
            ..Known::default()
        };
        let tell = |args: &str| match parse("tell", args, &known) {
            Ok(Command::Tell { agent, text }) => (agent, text),
            other => panic!("{args:?}: {other:?}"),
        };
        for (args, agent, text) in [
            ("bot\u{1f}2 hi", "agent_1", "2 hi"),
            ("Bot\n2\u{1f}hi", "agent_2", "hi"),
            ("Bot\u{1f} two\nhi ", "agent_1", "two\nhi"),
            ("agent_3\u{1f}hi", "agent_3", "hi"),
        ] {
            assert_eq!(tell(args), (agent.into(), text.into()), "{args:?}");
        }
        // A mistyped name never reaches the agent called like its first word.
        assert!(matches!(
            parse("tell", "Bot tow\u{1f}hi", &known),
            Err(Misread::NotFound { .. })
        ));
        for empty in ["Bot\u{1f} ", "\u{1f}hi"] {
            assert!(matches!(parse("tell", empty, &known), Err(Misread::Usage)));
        }
    }

    #[test]
    fn a_tell_keeps_its_lines() {
        let Ok(Command::Tell { text, .. }) = read("tell bot\n buy  less\nand wait ") else {
            panic!()
        };
        assert_eq!(text, "buy  less\nand wait");
        assert_eq!(read("tell bot"), Err(Misread::Usage));
    }

    #[test]
    fn two_agents_with_one_name_are_refused_with_choices() {
        let mut known = known();
        known.agents.push(named("agent_3", "bot", "Paper"));
        for (name, args) in [("pause", "bot"), ("tell", "bot hi")] {
            let Err(Misread::Ambiguous { kind, choices }) = parse(name, args, &known) else {
                panic!("{name}")
            };
            assert_eq!(kind, Kind::Agent);
            assert_eq!(choices, ["Bot (Main OKX): agent_1", "bot (Paper): agent_3"]);
        }
        let by_id = parse("pause", "agent_3", &known);
        assert_eq!(
            by_id,
            Ok(Command::Pause {
                agent: "agent_3".into()
            })
        );
    }

    #[test]
    fn a_short_signal_id_must_be_unique_and_long_enough() {
        assert!(matches!(
            read("execute aaaaaa"),
            Err(Misread::Ambiguous { .. })
        ));
        assert!(matches!(
            read("execute aaaaa"),
            Err(Misread::NotFound { .. })
        ));
        assert!(matches!(
            read("execute bbbbbb"),
            Err(Misread::NotFound { .. })
        ));
        assert!(read("execute aaaaaa1").is_ok());
    }

    #[test]
    fn nothing_outside_the_table_parses() {
        for name in [
            "arm",
            "unlock",
            "connect",
            "limits",
            "keys",
            "exec",
            "",
            "status ;arm",
        ] {
            assert!(row(name).is_none(), "{name}");
        }
        for line in ["status now", "stop_all please", "mode bot arm", "mode auto"] {
            assert_eq!(read(line), Err(Misread::Usage), "{line}");
        }
    }
}
