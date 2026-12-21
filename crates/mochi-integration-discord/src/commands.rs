//! The slash commands Discord offers, and what a person filled in as the one line the protocol
//! carries. MochiPrep reads that line; nothing here knows what a command does.

use serde_json::{json, Map, Value};

/// A text in English, then zh-TW, zh-CN and ja.
type Text = [&'static str; 4];
const LOCALES: [&str; 3] = ["zh-TW", "zh-CN", "ja"];

pub struct Choice {
    pub name: &'static str,
    required: bool,
}

const fn must(name: &'static str) -> Choice {
    Choice {
        name,
        required: true,
    }
}
const fn may(name: &'static str) -> Choice {
    Choice {
        name,
        required: false,
    }
}

/// Every command: its name, what it does, and its options in the order they are joined.
const COMMANDS: &[(&str, Text, &[Choice])] = &[
    (
        "help",
        [
            "List the commands",
            "列出所有指令",
            "列出所有指令",
            "コマンドの一覧",
        ],
        &[],
    ),
    (
        "status",
        [
            "Your accounts and today's result",
            "帳戶與今日損益",
            "账户与今日盈亏",
            "口座と本日の損益",
        ],
        &[],
    ),
    (
        "positions",
        [
            "Open positions",
            "目前持倉",
            "当前持仓",
            "保有中のポジション",
        ],
        &[may("account")],
    ),
    (
        "agents",
        [
            "Your agents",
            "你的 Agent",
            "你的 Agent",
            "エージェントの一覧",
        ],
        &[],
    ),
    (
        "agent",
        [
            "One agent's result and last decisions",
            "單一 Agent 的表現與最近決策",
            "单个 Agent 的表现与最近决策",
            "エージェントの成績と最近の判断",
        ],
        &[must("agent")],
    ),
    (
        "signals",
        [
            "Suggestions waiting for you",
            "等你決定的建議",
            "等你决定的建议",
            "確認待ちの提案",
        ],
        &[],
    ),
    (
        "chart",
        ["A candle chart", "K 線圖", "K 线图", "ローソク足チャート"],
        &[must("symbol"), may("timeframe"), may("account")],
    ),
    (
        "trades",
        ["The latest fills", "最近的成交", "最近的成交", "最近の約定"],
        &[may("account")],
    ),
    (
        "pause",
        [
            "Pause an agent",
            "暫停 Agent",
            "暂停 Agent",
            "エージェントを一時停止",
        ],
        &[must("agent")],
    ),
    (
        "stop_all",
        [
            "Pause every agent now",
            "立即暫停所有 Agent",
            "立即暂停所有 Agent",
            "すべてのエージェントを今すぐ停止",
        ],
        &[],
    ),
    (
        "disarm",
        [
            "Stop an account from sending real orders",
            "停止帳戶送出真實訂單",
            "停止账户发送真实订单",
            "口座の実注文を止める",
        ],
        &[must("account")],
    ),
    (
        "dismiss",
        ["Dismiss a suggestion", "略過建議", "忽略建议", "提案を却下"],
        &[must("signal")],
    ),
    (
        "start",
        [
            "Start an agent (asks first)",
            "啟動 Agent（會先確認）",
            "启动 Agent（会先确认）",
            "エージェントを開始（確認あり）",
        ],
        &[must("agent")],
    ),
    (
        "resume",
        [
            "Resume a paused agent (asks first)",
            "繼續暫停的 Agent（會先確認）",
            "继续暂停的 Agent（会先确认）",
            "一時停止中のエージェントを再開（確認あり）",
        ],
        &[must("agent")],
    ),
    (
        "close",
        [
            "Close a position (asks first)",
            "平倉（會先確認）",
            "平仓（会先确认）",
            "ポジションを決済（確認あり）",
        ],
        &[must("account"), must("symbol"), may("side")],
    ),
    (
        "execute",
        [
            "Execute a suggestion (asks first)",
            "執行建議（會先確認）",
            "执行建议（会先确认）",
            "提案を実行（確認あり）",
        ],
        &[must("signal")],
    ),
    (
        "tell",
        [
            "Send an agent a message",
            "傳訊息給 Agent",
            "给 Agent 发消息",
            "エージェントにメッセージを送る",
        ],
        &[must("agent"), must("text")],
    ),
    (
        "mode",
        [
            "Switch an agent between signal and auto",
            "切換 Agent 的 signal 或 auto 模式",
            "切换 Agent 的 signal 或 auto 模式",
            "エージェントの signal と auto を切り替え",
        ],
        &[must("agent"), must("mode")],
    ),
];

/// An option's description, and what it can be when not any text.
fn option(name: &str) -> (Text, &'static [&'static str]) {
    match name {
        "account" => (
            ["The account's name", "帳戶名稱", "账户名称", "口座の名前"],
            &[],
        ),
        "agent" => (
            [
                "The agent's name",
                "Agent 名稱",
                "Agent 名称",
                "エージェントの名前",
            ],
            &[],
        ),
        "symbol" => (
            [
                "Such as BTC or BTCUSDT",
                "例如 BTC 或 BTCUSDT",
                "例如 BTC 或 BTCUSDT",
                "例：BTC、BTCUSDT",
            ],
            &[],
        ),
        "timeframe" => (
            [
                "How long each candle is",
                "每根 K 線的時間",
                "每根 K 线的时间",
                "ローソク足 1 本の時間",
            ],
            &["1m", "5m", "15m", "1h", "4h"],
        ),
        "signal" => (
            [
                "The suggestion's id, from /signals",
                "建議的編號，見 /signals",
                "建议的编号，见 /signals",
                "提案の ID（/signals に表示）",
            ],
            &[],
        ),
        "side" => (
            [
                "Needed only when both sides are open",
                "只有多空都有持倉時才需要",
                "只有多空都有持仓时才需要",
                "両方向を保有しているときだけ必要",
            ],
            &["long", "short"],
        ),
        "mode" => (
            [
                "signal suggests, auto trades by itself",
                "signal 只給建議，auto 會自行交易",
                "signal 只给建议，auto 会自行交易",
                "signal は提案のみ、auto は自動で取引",
            ],
            &["signal", "auto"],
        ),
        _ => (["What to say", "要說的話", "要说的话", "伝える内容"], &[]),
    }
}

/// The options MochiPrep can list what they may be.
const SUGGESTED: [&str; 4] = ["symbol", "agent", "account", "signal"];

/// The option being filled in, and what was typed in it so far, of an autocomplete's `data`.
pub fn focused(data: &Value) -> Option<(String, String, String)> {
    let name = data["name"].as_str()?;
    let option = data["options"]
        .as_array()?
        .iter()
        .find(|option| option["focused"] == true)?;
    let typed = option["value"].as_str().unwrap_or_default();
    Some((
        name.to_string(),
        option["name"].as_str()?.to_string(),
        typed.chars().take(100).collect(),
    ))
}

/// What MochiPrep lets the owner open: only commands that read. Anything else in the list is
/// ignored, so a mistake there cannot let anyone trade.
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

/// Whether the command `name` can be used by someone not on the list, for some of what it takes.
fn is_open(name: &str, open: &[String]) -> bool {
    let has = |wanted: &str| OPENABLE.contains(&wanted) && open.iter().any(|name| name == wanted);
    match name {
        "help" => open.iter().any(|name| OPENABLE.contains(&name.as_str())),
        "chart" => has("chart") || has("chart_account"),
        name => has(name),
    }
}

/// The name MochiPrep opens a command by: a chart with an account is `chart_account`. `args` as
/// [`args`] joins them, where a chart always has its timeframe.
pub fn open_name(name: &str, args: &str) -> String {
    if name == "chart" && args.split_whitespace().count() > 2 {
        return "chart_account".into();
    }
    name.into()
}

/// Whether someone not on the list may use `name` typed with `args`.
pub fn may_anyone_use(name: &str, args: &str, open: &[String]) -> bool {
    match name {
        "help" => open.iter().any(|name| OPENABLE.contains(&name.as_str())),
        name => {
            let wanted = open_name(name, args);
            OPENABLE.contains(&wanted.as_str()) && open.contains(&wanted)
        }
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

/// `target` with the description in every language.
fn described(mut target: Value, text: Text) -> Value {
    target["description"] = text[0].into();
    let others: Map<String, Value> = LOCALES
        .iter()
        .zip(&text[1..])
        .map(|(locale, text)| (locale.to_string(), json!(text)))
        .collect();
    target["description_localizations"] = others.into();
    target
}

/// The body that replaces all the application's global commands. Only a server's administrators
/// see them until the server lets others, but for those the owner opened (`open`, as MochiPrep
/// names them), which everyone sees; MochiPrep checks the sender itself either way.
/// With `suggest`, what MochiPrep can list is suggested while typing.
pub fn definitions(open: &[String], suggest: bool) -> Value {
    let command = |(name, text, options): &(&str, Text, &[Choice])| {
        let options: Vec<Value> = options
            .iter()
            .map(|choice| {
                let mut option = definition(choice);
                if suggest && SUGGESTED.contains(&choice.name) {
                    option["autocomplete"] = true.into();
                }
                option
            })
            .collect();
        let mut command = json!({
            "type": 1,
            "name": name,
            "options": options,
            // In servers and in private chats with the bot.
            "contexts": [0, 1],
            "integration_types": [0],
        });
        if !is_open(name, open) {
            command["default_member_permissions"] = "0".into();
        }
        described(command, *text)
    };
    COMMANDS.iter().map(command).collect()
}

fn definition(choice: &Choice) -> Value {
    let (text, choices) = option(choice.name);
    let mut option = json!({ "type": 3, "name": choice.name, "required": choice.required });
    if !choices.is_empty() {
        option["choices"] = choices
            .iter()
            .map(|choice| json!({ "name": choice, "value": choice }))
            .collect();
    }
    if choice.name == "text" {
        option["max_length"] = 2000.into();
    }
    described(option, text)
}

/// Ends the agent's name in the arguments of `tell`.
const MARK: char = '\u{1f}';

/// The name and the joined options of an interaction's `data`. A chart that names no timeframe
/// gets `timeframe`. `None` for anything but a command defined here, filled in as defined.
pub fn args(data: &Value, timeframe: &str) -> Option<(String, String)> {
    let name = data["name"].as_str()?;
    let (_, _, options) = COMMANDS.iter().find(|command| command.0 == name)?;
    let mut given: Map<String, Value> = Map::new();
    if let Some(list) = data.get("options") {
        for option in list.as_array()? {
            let known = option["name"].as_str()?;
            let value = option["value"].as_str()?;
            if !options.iter().any(|o| o.name == known) || option.get("options").is_some() {
                return None;
            }
            given.insert(known.into(), value.into());
        }
    }
    if name == "tell" {
        // Marked off, the message cannot be taken for more of the agent's name.
        let agent = given.get("agent")?.as_str()?;
        if agent.contains(MARK) {
            return None;
        }
        let text = given.get("text")?.as_str()?;
        return Some((name.into(), format!("{agent}{MARK}{text}")));
    }
    let joined: Vec<&str> = options
        .iter()
        .filter_map(|option| match given.get(option.name) {
            Some(value) => value.as_str(),
            None if option.name == "timeframe" => Some(timeframe),
            None => None,
        })
        .collect();
    Some((name.into(), joined.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_suggest_options_are_typed() {
        let has_autocomplete = |suggest: bool| {
            let all = definitions(&[], suggest);
            let options: Vec<Value> = all
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["options"].as_array().unwrap().clone())
                .collect();
            let suggested: Vec<String> = options
                .iter()
                .filter(|o| o.get("autocomplete") == Some(&json!(true)))
                .map(|o| o["name"].as_str().unwrap().to_string())
                .collect();
            (suggested, options)
        };
        let (none, _) = has_autocomplete(false);
        assert!(none.is_empty());
        let (some, options) = has_autocomplete(true);
        for name in ["symbol", "agent", "account", "signal"] {
            assert!(some.iter().any(|s| s == name), "{name}");
        }
        // Fixed choices stay, and no option has both.
        assert!(options
            .iter()
            .all(|o| o.get("choices").is_none() || o.get("autocomplete").is_none()));
    }

    #[test]
    fn only_open_commands_are_visible_to_everyone() {
        let hidden = |open: &[&str]| -> Vec<String> {
            let open: Vec<String> = open.iter().map(ToString::to_string).collect();
            let all = definitions(&open, false);
            all.as_array()
                .unwrap()
                .iter()
                .filter(|c| c.get("default_member_permissions").is_none())
                .map(|c| c["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(hidden(&[]).is_empty());
        assert_eq!(hidden(&["chart"]), ["help", "chart"]);
        assert_eq!(
            hidden(&["chart_account", "trades"]),
            ["help", "chart", "trades"]
        );
        assert!(hidden(&["close"]).is_empty());
    }

    #[test]
    fn every_command_is_defined() {
        let all = definitions(&[], false);
        let names: Vec<_> = all
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "help",
                "status",
                "positions",
                "agents",
                "agent",
                "signals",
                "chart",
                "trades",
                "pause",
                "stop_all",
                "disarm",
                "dismiss",
                "start",
                "resume",
                "close",
                "execute",
                "tell",
                "mode"
            ]
        );
        for command in all.as_array().unwrap() {
            assert_eq!(command["default_member_permissions"], "0");
            assert_eq!(command["contexts"], json!([0, 1]));
            let options = command["options"].as_array().unwrap();
            let required: Vec<_> = options
                .iter()
                .map(|o| o["required"].as_bool().unwrap())
                .collect();
            assert!(required.is_sorted_by(|a, b| a >= b), "{command}");
        }
    }

    #[test]
    fn definitions_fit_discord() {
        fn check(value: &Value) {
            let name = value["name"].as_str().unwrap();
            assert!((1..=32).contains(&name.len()));
            assert!(
                name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{name}"
            );
            let translations = value["description_localizations"].as_object().unwrap();
            assert_eq!(translations.len(), 3);
            for text in translations.values().chain([&value["description"]]) {
                let length = text.as_str().unwrap().encode_utf16().count();
                assert!((1..=100).contains(&length), "{text}");
            }
        }
        for command in definitions(&[], false).as_array().unwrap() {
            check(command);
            command["options"]
                .as_array()
                .unwrap()
                .iter()
                .for_each(check);
        }
    }

    fn data(name: &str, options: &[(&str, &str)]) -> Value {
        let options: Vec<_> = options
            .iter()
            .map(|(name, value)| json!({ "name": name, "type": 3, "value": value }))
            .collect();
        json!({ "id": "1", "type": 1, "name": name, "options": options })
    }

    fn read(name: &str, options: &[(&str, &str)]) -> Option<String> {
        args(&data(name, options), "4h").map(|(read, args)| {
            assert_eq!(read, name);
            args
        })
    }

    #[test]
    fn options_are_joined_in_order() {
        let close = [
            ("side", "long"),
            ("symbol", "BTCUSDT"),
            ("account", "My Main"),
        ];
        assert_eq!(read("close", &close).unwrap(), "My Main BTCUSDT long");
        assert_eq!(read("close", &close[1..]).unwrap(), "My Main BTCUSDT");
        assert_eq!(read("status", &[]).unwrap(), "");
        let bare = json!({ "name": "status", "type": 1 });
        assert_eq!(args(&bare, "4h").unwrap(), ("status".into(), String::new()));
    }

    /// With an agent "Momo" and an agent "Momo buy", a space would not tell them apart.
    #[test]
    fn a_message_is_marked_off_from_the_agent() {
        let tell = [("agent", "Momo"), ("text", "buy less")];
        assert_eq!(read("tell", &tell).unwrap(), "Momo\u{1f}buy less");
        // The first mark is the one that counts, so the message may have its own.
        let tell = [("agent", "Momo"), ("text", "a\u{1f}b")];
        assert_eq!(read("tell", &tell).unwrap(), "Momo\u{1f}a\u{1f}b");
        // A name may not: cut or changed, it could be another agent's.
        let tell = [("agent", "Mo\u{1f}mo"), ("text", "hi")];
        assert_eq!(read("tell", &tell), None);
    }

    #[test]
    fn a_chart_gets_the_chosen_timeframe() {
        let chart = [("symbol", "BTC"), ("account", "Main")];
        assert_eq!(read("chart", &chart).unwrap(), "BTC 4h Main");
        let chart = [("symbol", "BTC"), ("timeframe", "5m")];
        assert_eq!(read("chart", &chart).unwrap(), "BTC 5m");
    }

    #[test]
    fn an_unknown_option_shape_is_refused() {
        let mut nested = data("agent", &[("agent", "momo")]);
        nested["options"][0]["options"] = json!([]);
        let mut number = data("agent", &[("agent", "momo")]);
        number["options"][0]["value"] = json!(7);
        for bad in [
            nested,
            number,
            data("agent", &[("account", "Main")]),
            data("arm", &[]),
            json!({ "name": "agent", "options": "momo" }),
            json!({}),
        ] {
            assert_eq!(args(&bad, "4h"), None, "{bad}");
        }
    }
}
