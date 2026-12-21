//! The commands Telegram's menu offers, and reading one from a message's text. MochiPrep reads
//! the arguments; nothing here knows what a command does.

use serde_json::{json, Value};

/// A text in English, Traditional Chinese and Japanese.
type Text = [&'static str; 3];
/// Telegram's language codes for the texts after English: `zh` does not tell Traditional from
/// Simplified, and Traditional is what MochiPrep's owner reads.
const LANGUAGES: [&str; 2] = ["zh", "ja"];

/// Every command, in the order of the menu.
const COMMANDS: &[(&str, Text)] = &[
    (
        "help",
        ["List the commands", "列出所有指令", "コマンドの一覧"],
    ),
    (
        "status",
        [
            "Your accounts and today's result",
            "帳戶與今日損益",
            "口座と本日の損益",
        ],
    ),
    (
        "positions",
        ["Open positions", "目前持倉", "保有中のポジション"],
    ),
    (
        "agents",
        ["Your agents", "你的 Agent", "エージェントの一覧"],
    ),
    (
        "agent",
        [
            "One agent's result and last decisions",
            "單一 Agent 的表現與最近決策",
            "エージェントの成績と最近の判断",
        ],
    ),
    (
        "signals",
        [
            "Suggestions waiting for you",
            "等你決定的建議",
            "確認待ちの提案",
        ],
    ),
    ("chart", ["A candle chart", "K 線圖", "ローソク足チャート"]),
    ("trades", ["The latest fills", "最近的成交", "最近の約定"]),
    (
        "pause",
        ["Pause an agent", "暫停 Agent", "エージェントを一時停止"],
    ),
    (
        "stop_all",
        [
            "Pause every agent now",
            "立即暫停所有 Agent",
            "すべてのエージェントを今すぐ停止",
        ],
    ),
    (
        "disarm",
        [
            "Stop an account from sending real orders",
            "停止帳戶送出真實訂單",
            "口座の実注文を止める",
        ],
    ),
    (
        "dismiss",
        ["Dismiss a suggestion", "略過建議", "提案を却下"],
    ),
    (
        "start",
        [
            "Start an agent (asks first)",
            "啟動 Agent（會先確認）",
            "エージェントを開始（確認あり）",
        ],
    ),
    (
        "resume",
        [
            "Resume a paused agent (asks first)",
            "繼續暫停的 Agent（會先確認）",
            "一時停止中のエージェントを再開（確認あり）",
        ],
    ),
    (
        "close",
        [
            "Close a position (asks first)",
            "平倉（會先確認）",
            "ポジションを決済（確認あり）",
        ],
    ),
    (
        "execute",
        [
            "Execute a suggestion (asks first)",
            "執行建議（會先確認）",
            "提案を実行（確認あり）",
        ],
    ),
    (
        "tell",
        [
            "Send an agent a message",
            "傳訊息給 Agent",
            "エージェントにメッセージを送る",
        ],
    ),
    (
        "mode",
        [
            "Switch an agent between signal and auto",
            "切換 Agent 的 signal 或 auto 模式",
            "エージェントの signal と auto を切り替え",
        ],
    ),
];

/// What MochiPrep lets the owner open to everyone in an allowed group: only commands that read.
const OPENABLE: [&str; 8] = [
    "chart",
    "chart_account",
    "status",
    "positions",
    "agents",
    "agent",
    "signals",
    "trades",
];

/// Whether the command `name` is open to everyone, as far as its name tells. `help` is, when
/// anything is.
pub fn is_open(name: &str, open: &[String]) -> bool {
    let opened = |name: &str| OPENABLE.contains(&name) && open.iter().any(|o| o == name);
    match name {
        "help" => open.iter().any(|o| OPENABLE.contains(&o.as_str())),
        "chart" => opened("chart") || opened("chart_account"),
        _ => opened(name),
    }
}

/// The timeframes a chart takes.
const TIMEFRAMES: [&str; 5] = ["1m", "5m", "15m", "1h", "4h"];

/// The name someone not on the list needs opened for the command `name` typed with `args`, read
/// as MochiPrep reads it: a chart with an account needs `chart_account`.
pub fn open_name(name: &str, args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    if name == "start" && words.is_empty() {
        return "help".into();
    }
    if name == "chart" {
        let after_symbol = words.get(1..).unwrap_or_default();
        let account = match after_symbol.first() {
            Some(word) if TIMEFRAMES.contains(&word.to_ascii_lowercase().as_str()) => {
                &after_symbol[1..]
            }
            _ => after_symbol,
        };
        return if account.is_empty() {
            "chart"
        } else {
            "chart_account"
        }
        .into();
    }
    name.into()
}

/// Whether someone not on the list, in an allowed group, may use `name` typed with `args`.
pub fn may_anyone_use(name: &str, args: &str, open: &[String]) -> bool {
    match open_name(name, args).as_str() {
        "help" => open.iter().any(|o| OPENABLE.contains(&o.as_str())),
        wanted => OPENABLE.contains(&wanted) && open.iter().any(|o| o == wanted),
    }
}

/// Whether someone not on the list may press a button that is worth `value`: one that runs an
/// open command, such as `chart:BTCUSDT 4h`.
pub fn may_anyone_press(value: &str, open: &[String]) -> bool {
    value.split_once(':').is_some_and(|(name, args)| {
        let wanted = open_name(name, args);
        OPENABLE.contains(&wanted.as_str()) && open.contains(&wanted)
    })
}

/// The `setMyCommands` bodies' `commands` for one place: English for everyone, then by language.
pub fn definitions() -> Vec<(Option<&'static str>, Value)> {
    definitions_where(|_| true)
}

/// As [`definitions`], with only the commands `keep` keeps.
pub fn definitions_where(keep: impl Fn(&str) -> bool) -> Vec<(Option<&'static str>, Value)> {
    let list = |at: usize| -> Value {
        COMMANDS
            .iter()
            .filter(|(name, _)| keep(name))
            .map(|(name, text)| json!({ "command": name, "description": text[at] }))
            .collect()
    };
    let mut all = vec![(None, list(0))];
    for (at, language) in LANGUAGES.iter().enumerate() {
        all.push((Some(*language), list(at + 1)));
    }
    all
}

/// The names of every command.
pub fn names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|(name, _)| *name)
}

/// "/close@bot Main BTC long" → ("close", "Main BTC long"). `None` for text that is not a
/// command, one addressed to another bot, or a name of no command.
pub fn read(text: &str, bot_username: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (word, args) = rest.split_at(end);
    let (name, to) = match word.split_once('@') {
        Some((name, to)) => (name, Some(to)),
        None => (word, None),
    };
    if to.is_some_and(|to| !to.eq_ignore_ascii_case(bot_username)) {
        return None;
    }
    if !COMMANDS.iter().any(|(known, _)| *known == name) {
        return None;
    }
    // Only the space after the name goes: a message for an agent keeps its lines.
    let args = args.trim_start_matches([' ', '\t']);
    let args = args.strip_prefix('\n').unwrap_or(args);
    Some((name.to_string(), args.trim_end().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&str; 18] = [
        "help",
        "status",
        "positions",
        "agents",
        "agent",
        "chart",
        "signals",
        "trades",
        "pause",
        "stop_all",
        "disarm",
        "dismiss",
        "resume",
        "start",
        "close",
        "execute",
        "tell",
        "mode",
    ];

    #[test]
    fn every_command_is_defined() {
        let all = definitions();
        let languages: Vec<_> = all.iter().map(|(language, _)| *language).collect();
        assert_eq!(languages, [None, Some("zh"), Some("ja")]);
        for (language, commands) in &all {
            let mut names: Vec<&str> = commands
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["command"].as_str().unwrap())
                .collect();
            names.sort();
            let mut want = ALL.to_vec();
            want.sort();
            assert_eq!(names, want, "{language:?}");
        }
    }

    #[test]
    fn definitions_fit_telegram() {
        for (_, commands) in definitions() {
            for command in commands.as_array().unwrap() {
                let name = command["command"].as_str().unwrap();
                assert!(
                    (1..=32).contains(&name.len())
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "{name}"
                );
                let description = command["description"].as_str().unwrap();
                assert!((1..=256).contains(&description.chars().count()), "{name}");
            }
        }
    }

    #[test]
    fn a_command_and_its_args_are_read() {
        let read = |text| read(text, "MochiBot");
        assert_eq!(
            read("/close Main BTC long"),
            Some(("close".into(), "Main BTC long".into()))
        );
        assert_eq!(
            read("/close@MochiBot  Main"),
            Some(("close".into(), "Main".into()))
        );
        assert_eq!(
            read("/close@mochibot Main"),
            Some(("close".into(), "Main".into()))
        );
        assert_eq!(read("/tell a\nb"), Some(("tell".into(), "a\nb".into())));
        assert_eq!(read("/status"), Some(("status".into(), String::new())));
        assert_eq!(read("/start"), Some(("start".into(), String::new())));
    }

    #[test]
    fn a_command_for_another_bot_is_ignored() {
        assert_eq!(read("/status@OtherBot", "MochiBot"), None);
        assert_eq!(read("/status@OTHERBOT x", "MochiBot"), None);
        assert!(read("/status@MOCHIBOT", "MochiBot").is_some());
    }

    #[test]
    fn an_account_chart_needs_its_own_opening() {
        let open = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        let market = open(&["chart"]);
        assert!(may_anyone_use("chart", "BTCUSDT", &market));
        assert!(may_anyone_use("chart", "BTCUSDT 4H", &market));
        assert!(!may_anyone_use("chart", "BTCUSDT main", &market));
        assert!(!may_anyone_use("chart", "BTCUSDT 1h main", &market));
        assert!(may_anyone_use(
            "chart",
            "BTCUSDT 1h main",
            &open(&["chart_account"])
        ));
        assert!(may_anyone_use("help", "", &market) && may_anyone_use("start", "", &market));
        assert!(!may_anyone_use("start", "momo", &market));
        assert!(!may_anyone_use("help", "", &[]));
        assert!(!may_anyone_use("close", "x", &open(&["close"])));
    }

    #[test]
    fn plain_text_is_not_a_command() {
        for text in [
            "status",
            "/",
            "/unknown",
            "/STATUS",
            " /status",
            "/@MochiBot",
        ] {
            assert_eq!(read(text, "MochiBot"), None, "{text}");
        }
    }
}
