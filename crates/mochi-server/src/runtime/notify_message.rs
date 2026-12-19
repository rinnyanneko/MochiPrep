//! What an outside notification says and how each service shows it: a Discord embed, Telegram
//! HTML, or a card for an integration plugin. The position words and colours are the ones the owner sees in the app. They are kept
//! there, in the browser, which hands over a copy because nothing is open when a message is sent.

use mochi_domain::time::iso_string;
use mochi_domain::PositionSide;
use mochi_plugin_protocol::integration::{Button, Card, CardField};
use serde::{Deserialize, Serialize};

use super::notify::PositionSeen;

/// Discord's limits for an embed, and one for a Telegram line. Discord refuses a longer message
/// outright, so a cut one is the only way it arrives.
const TITLE_MAX: usize = 256;
const VALUE_MAX: usize = 256;
const NOTE_MAX: usize = 1500;
/// A desktop notification shows a few lines at most: this bounds each of its two.
const DESKTOP_NOTE_MAX: usize = 200;
/// A custom term has at most 12 characters; the longest phrase around two of them fits easily.
const WORD_MAX: usize = 60;

const BLUE: u32 = 0x5b_8d_ef;
const ORANGE: u32 = 0xf0_a0_4b;
const RED: u32 = 0xe5_48_4d;
const GREY: u32 = 0x8b_90_99;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-Hant")]
    ZhHant,
    #[serde(rename = "zh-Hans")]
    ZhHans,
    #[serde(rename = "ja")]
    Ja,
}

/// The fixed words of a message, in one language.
struct Words {
    account: &'static str,
    exchange: &'static str,
    agent: &'static str,
    side: &'static str,
    size: &'static str,
    entry: &'static str,
    mark: &'static str,
    leverage: &'static str,
    changed: &'static str,
    agent_paused: &'static str,
    lost_sync: &'static str,
    all_paused: &'static str,
    no_reconnect: &'static str,
    test: &'static str,
    test_note: &'static str,
    signal_new: &'static str,
    execute: &'static str,
    dismiss: &'static str,
    symbol: &'static str,
    action: &'static str,
    expires: &'static str,
    ip_refused: &'static str,
    ip: &'static str,
    ip_hint: &'static str,
    ip_hint_binance: &'static str,
    ip_looked_up: &'static str,
    ip_hint_looked_up: &'static str,
}

impl Language {
    fn words(self) -> Words {
        match self {
            Language::En => Words {
                account: "Account",
                exchange: "Exchange",
                agent: "Agent",
                side: "Side",
                size: "Size",
                entry: "Entry price",
                mark: "Mark price",
                leverage: "Leverage",
                changed: "{} position changed",
                agent_paused: "Agent paused",
                lost_sync: "Lost sync with {}",
                all_paused: "This account's agents are paused.",
                no_reconnect: "Could not reconnect to {}",
                test: "Test notification",
                test_note: "MochiPrep's notifications will arrive here.",
                signal_new: "New suggestion",
                execute: "Execute",
                dismiss: "Dismiss",
                symbol: "Pair",
                action: "Action",
                expires: "Expires",
                ip_refused: "{} refused the key's IP address",
                ip: "IP",
                ip_hint: "Add this IP to the API key's IP allowlist on {}, then reconnect.",
                ip_hint_binance: "This code also covers a wrong key or a missing permission.",
                ip_looked_up: "This computer's public IP (looked up)",
                ip_hint_looked_up: "{} did not name the refused IP. If it is the one looked up here, add it to the key's IP allowlist on {}, then reconnect.",
            },
            Language::ZhHant => Words {
                account: "帳戶",
                exchange: "交易所",
                agent: "代理",
                side: "方向",
                size: "數量",
                entry: "開倉價",
                mark: "標記價格",
                leverage: "槓桿",
                changed: "{} 倉位變更",
                agent_paused: "代理已暫停",
                lost_sync: "與 {} 失去同步",
                all_paused: "此帳戶的代理已暫停。",
                no_reconnect: "無法重新連線到 {}",
                test: "測試通知",
                test_note: "MochiPrep 的通知會送到這裡。",
                signal_new: "新建議",
                execute: "執行",
                dismiss: "略過",
                symbol: "交易對",
                action: "動作",
                expires: "到期",
                ip_refused: "{} 因 IP 拒絕了金鑰",
                ip: "IP",
                ip_hint: "請把這個 IP 加入 {} API 金鑰的 IP 白名單，然後重新連線。",
                ip_hint_binance: "這個代碼也可能代表金鑰錯誤或缺少權限。",
                ip_looked_up: "這台電腦的公網 IP（查詢所得）",
                ip_hint_looked_up: "{} 沒有說明拒絕的是哪個 IP。請先確認這裡查到的 IP 就是它看到的位址，再加入 {} API 金鑰的 IP 白名單，然後重新連線。",
            },
            Language::ZhHans => Words {
                account: "账户",
                exchange: "交易所",
                agent: "代理",
                side: "方向",
                size: "数量",
                entry: "开仓价",
                mark: "标记价格",
                leverage: "杠杆",
                changed: "{} 仓位变更",
                agent_paused: "代理已暂停",
                lost_sync: "与 {} 失去同步",
                all_paused: "此账户的代理已暂停。",
                no_reconnect: "无法重新连接到 {}",
                test: "测试通知",
                test_note: "MochiPrep 的通知会发送到这里。",
                signal_new: "新建议",
                execute: "执行",
                dismiss: "忽略",
                symbol: "交易对",
                action: "动作",
                expires: "到期",
                ip_refused: "{} 因 IP 拒绝了密钥",
                ip: "IP",
                ip_hint: "请把这个 IP 加入 {} API 密钥的 IP 白名单，然后重新连接。",
                ip_hint_binance: "这个代码也可能代表密钥错误或缺少权限。",
                ip_looked_up: "这台电脑的公网 IP（查询所得）",
                ip_hint_looked_up: "{} 没有说明拒绝的是哪个 IP。请先确认这里查到的 IP 就是它看到的地址，再加入 {} API 密钥的 IP 白名单，然后重新连接。",
            },
            Language::Ja => Words {
                account: "口座",
                exchange: "取引所",
                agent: "エージェント",
                side: "売買",
                size: "数量",
                entry: "建値",
                mark: "マーク価格",
                leverage: "レバレッジ",
                changed: "{} ポジション変更",
                agent_paused: "エージェントを一時停止しました",
                lost_sync: "{} との同期が切れました",
                all_paused: "この口座のエージェントは一時停止中です。",
                no_reconnect: "{} に再接続できませんでした",
                test: "テスト通知",
                test_note: "MochiPrep の通知はここに届きます。",
                signal_new: "新しい提案",
                execute: "実行",
                dismiss: "見送る",
                symbol: "銘柄",
                action: "アクション",
                expires: "期限",
                ip_refused: "{} がキーの IP アドレスを拒否しました",
                ip: "IP",
                ip_hint:
                    "この IP を {} の API キーの IP 許可リストに追加してから、再接続してください。",
                ip_hint_binance: "このコードはキーの誤りや権限不足の場合にも返されます。",
                ip_looked_up: "このコンピューターの公開 IP（照会結果）",
                ip_hint_looked_up: "{} は拒否した IP を示していません。ここで照会した IP が取引所から見えたアドレスであることを確認してから、{} の API キーの IP 許可リストに追加し、再接続してください。",
            },
        }
    }
}

/// The owner's language, position words and colours, as the app shows them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Wording {
    pub locale: Language,
    pub long: String,
    pub short: String,
    pub open_long: String,
    pub open_short: String,
    pub close_long: String,
    pub close_short: String,
    /// `#rrggbb`, for longs and shorts.
    pub rise: String,
    pub fall: String,
}

impl Default for Wording {
    fn default() -> Self {
        Wording {
            locale: Language::En,
            long: "LONG".into(),
            short: "SHORT".into(),
            open_long: "OPEN LONG".into(),
            open_short: "OPEN SHORT".into(),
            close_long: "CLOSE LONG".into(),
            close_short: "CLOSE SHORT".into(),
            rise: "#6fd6ae".into(),
            fall: "#f58a9e".into(),
        }
    }
}

pub(super) fn color(hex: &str) -> Option<u32> {
    let digits = hex.strip_prefix('#')?;
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())?
}

impl Wording {
    /// Every word present, short and on one line, and both colours real.
    pub fn is_valid(&self) -> bool {
        [
            &self.long,
            &self.short,
            &self.open_long,
            &self.open_short,
            &self.close_long,
            &self.close_short,
        ]
        .into_iter()
        .all(|word| {
            !word.trim().is_empty()
                && word.chars().count() <= WORD_MAX
                && !word.chars().any(char::is_control)
        }) && color(&self.rise).is_some()
            && color(&self.fall).is_some()
    }

    pub(super) fn side(&self, side: PositionSide) -> &str {
        match side {
            PositionSide::Long => &self.long,
            PositionSide::Short => &self.short,
        }
    }

    fn open(&self, side: PositionSide) -> &str {
        match side {
            PositionSide::Long => &self.open_long,
            PositionSide::Short => &self.open_short,
        }
    }

    fn close(&self, side: PositionSide) -> &str {
        match side {
            PositionSide::Long => &self.close_long,
            PositionSide::Short => &self.close_short,
        }
    }

    fn side_color(&self, side: PositionSide) -> u32 {
        let hex = match side {
            PositionSide::Long => &self.rise,
            PositionSide::Short => &self.fall,
        };
        color(hex).unwrap_or(GREY)
    }
}

/// What happened to one position between two syncs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PositionChange {
    Opened(PositionSeen),
    Closed(PositionSeen),
    Flipped {
        was: PositionSide,
        now: PositionSeen,
    },
    Resized {
        was: String,
        now: PositionSeen,
    },
}

/// One notification, before it is laid out for a service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    color: u32,
    /// Telegram has no coloured bar, so a mark says how urgent a message is.
    mark: &'static str,
    title: String,
    fields: Vec<(&'static str, String)>,
    note: Option<String>,
    at: i64,
    /// The id of the suggestion it is about, which a plugin can put buttons under, and their
    /// labels: Execute, then Dismiss.
    signal: Option<(String, [&'static str; 2])>,
}

/// Where an IP in a refusal card came from. Only the exchange's is known to be the one refused:
/// one looked up here may have taken another route, or been asked after the address changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IpSeen<'a> {
    Exchange(&'a str),
    LookedUp(&'a str),
}

impl Message {
    pub(super) fn position(
        words: &Wording,
        account: &str,
        exchange: &str,
        symbol: &str,
        change: &PositionChange,
        at: i64,
    ) -> Self {
        let w = words.locale.words();
        let mut fields = vec![
            (w.account, account.to_string()),
            (w.exchange, exchange.to_string()),
        ];
        let (color, mark, title) = match change {
            PositionChange::Opened(now) => {
                fields.push((w.size, grouped(&now.quantity)));
                (
                    words.side_color(now.side),
                    "📌",
                    format!("{} {symbol}", words.open(now.side)),
                )
            }
            PositionChange::Closed(was) => {
                fields.push((w.size, grouped(&was.quantity)));
                (GREY, "🏁", format!("{} {symbol}", words.close(was.side)))
            }
            PositionChange::Flipped { was, now } => {
                fields.push((w.size, grouped(&now.quantity)));
                (
                    words.side_color(now.side),
                    "🔁",
                    format!("{} → {} {symbol}", words.close(*was), words.open(now.side)),
                )
            }
            PositionChange::Resized { was, now } => {
                fields.push((w.side, words.side(now.side).to_string()));
                fields.push((
                    w.size,
                    format!("{} → {}", grouped(was), grouped(&now.quantity)),
                ));
                (BLUE, "✏️", w.changed.replace("{}", symbol))
            }
        };
        // A closed position's last synced prices are not its exit: they are left out, not guessed.
        if let PositionChange::Opened(now)
        | PositionChange::Flipped { now, .. }
        | PositionChange::Resized { now, .. } = change
        {
            fields.push((w.entry, grouped(&now.entry_price)));
            if let Some(price) = &now.mark_price {
                fields.push((w.mark, grouped(price)));
            }
            if now.leverage > 0 {
                fields.push((w.leverage, format!("{}x", now.leverage)));
            }
        }
        Message {
            color,
            mark,
            title,
            fields,
            note: None,
            at,
            signal: None,
        }
    }

    pub(super) fn agent_paused(words: &Wording, agent: &str, reason: &str, at: i64) -> Self {
        let w = words.locale.words();
        Message {
            color: ORANGE,
            mark: "⏸️",
            title: w.agent_paused.into(),
            fields: vec![(w.agent, agent.into())],
            note: Some(reason.into()),
            at,
            signal: None,
        }
    }

    pub(super) fn sync_lost(
        words: &Wording,
        account: &str,
        exchange: &str,
        reason: &str,
        at: i64,
    ) -> Self {
        let w = words.locale.words();
        Message {
            color: RED,
            mark: "🚨",
            title: w.lost_sync.replace("{}", exchange),
            fields: vec![(w.account, account.into())],
            note: Some(format!("{}\n{reason}", w.all_paused)),
            at,
            signal: None,
        }
    }

    pub(super) fn reconnect_failed(
        words: &Wording,
        account: &str,
        exchange: &str,
        reason: &str,
        at: i64,
    ) -> Self {
        let w = words.locale.words();
        Message {
            color: RED,
            mark: "🚨",
            title: w.no_reconnect.replace("{}", exchange),
            fields: vec![(w.account, account.into())],
            note: Some(reason.into()),
            at,
            signal: None,
        }
    }

    /// An exchange refused `account`'s key because of the caller's IP, which `ip` names when the
    /// exchange said it or this computer's public IP was looked up. Binance's code for it is shared with a wrong key or permission.
    pub(super) fn ip_refused(
        words: &Wording,
        account: &str,
        exchange: &str,
        ip: Option<IpSeen<'_>>,
        binance: bool,
        at: i64,
    ) -> Self {
        let w = words.locale.words();
        let mut fields = vec![
            (w.account, account.to_string()),
            (w.exchange, exchange.to_string()),
        ];
        let mut note = w.ip_hint.replace("{}", exchange);
        match ip {
            Some(IpSeen::Exchange(ip)) => fields.push((w.ip, ip.to_string())),
            Some(IpSeen::LookedUp(ip)) => {
                fields.push((w.ip_looked_up, ip.to_string()));
                note = w.ip_hint_looked_up.replace("{}", exchange);
            }
            None => {}
        }
        if binance {
            note.push(' ');
            note.push_str(w.ip_hint_binance);
        }
        Message {
            color: RED,
            mark: "🚫",
            title: w.ip_refused.replace("{}", exchange),
            fields,
            note: Some(note),
            at,
            signal: None,
        }
    }

    /// An agent's suggestion waiting for the owner. `expires_at` in unix ms, when it has one.
    pub(super) fn signal_new(
        words: &Wording,
        id: &str,
        agent: &str,
        symbol: &str,
        action: &str,
        expires_at: Option<i64>,
        at: i64,
    ) -> Self {
        let w = words.locale.words();
        let mut fields = vec![
            (w.agent, agent.to_string()),
            (w.symbol, symbol.to_string()),
            (w.action, action.to_string()),
        ];
        if let Some(expires_at) = expires_at {
            fields.push((w.expires, iso_string(expires_at)));
        }
        Message {
            color: BLUE,
            mark: "💡",
            title: w.signal_new.into(),
            fields,
            note: None,
            at,
            signal: Some((id.into(), [w.execute, w.dismiss])),
        }
    }

    pub fn test(words: &Wording, at: i64) -> Self {
        let w = words.locale.words();
        Message {
            color: BLUE,
            mark: "🔔",
            title: w.test.into(),
            fields: Vec::new(),
            note: Some(w.test_note.into()),
            at,
            signal: None,
        }
    }

    fn note(&self) -> Option<String> {
        self.note
            .as_deref()
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(|note| truncate(note, NOTE_MAX))
    }

    /// The fields that say something: Discord refuses an embed with an empty one.
    fn filled(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        self.fields
            .iter()
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(name, value)| (*name, truncate(value, VALUE_MAX)))
    }

    pub(super) fn discord(&self) -> serde_json::Value {
        let fields: Vec<_> = self
            .filled()
            .map(|(name, value)| {
                serde_json::json!({ "name": name, "value": plain_markdown(&value), "inline": true })
            })
            .collect();
        let mut embed = serde_json::json!({
            "color": self.color,
            // Escaping at most doubles a text, so half the limit always fits.
            "title": plain_markdown(&truncate(&self.title, TITLE_MAX / 2)),
            "fields": fields,
            "footer": { "text": "MochiPrep" },
            // Discord shows it in each reader's own time zone.
            "timestamp": iso_string(self.at),
        });
        if let Some(note) = self.note() {
            embed["description"] = plain_markdown(&note).into();
        }
        serde_json::json!({
            "embeds": [embed],
            // Agent and account names are typed by people: no @everyone pings from them.
            "allowed_mentions": { "parse": [] },
        })
    }

    /// As an integration plugin gets it: cut as the others are, and not escaped, which depends
    /// on the platform. A suggestion has a button for each thing `scopes` let its reader do.
    pub(super) fn card(&self, scopes: &[String]) -> Card {
        let mut buttons = Vec::new();
        if let Some((id, [execute, dismiss])) = &self.signal {
            for (label, kind, scope) in [
                (execute, "execute", "act_confirmed"),
                (dismiss, "dismiss", "act"),
            ] {
                if scopes.iter().any(|granted| granted == scope) {
                    buttons.push(Button {
                        label: (*label).into(),
                        value: format!("{kind}:{id}"),
                    });
                }
            }
        }
        Card {
            color: self.color,
            mark: self.mark.into(),
            title: truncate(&self.title, TITLE_MAX / 2),
            fields: self
                .filled()
                .map(|(name, value)| CardField {
                    name: name.into(),
                    value,
                })
                .collect(),
            note: self.note(),
            at_ms: self.at,
            buttons,
        }
    }

    /// Telegram's HTML: a bold title, then a line per field.
    pub(super) fn telegram_html(&self) -> String {
        let mut lines = vec![format!(
            "{} <b>{}</b>",
            self.mark,
            escape_html(&truncate(&self.title, TITLE_MAX))
        )];
        for (name, value) in self.filled() {
            lines.push(format!("{name}: <b>{}</b>", escape_html(&value)));
        }
        if let Some(note) = self.note() {
            lines.push(String::new());
            lines.push(escape_html(&note));
        }
        lines.push(String::new());
        lines.push("<i>MochiPrep</i>".into());
        lines.join("\n")
    }

    /// The title and text of a desktop notification, which has room for a few short lines: the
    /// fields share one, then the reason.
    pub(super) fn desktop(&self) -> (String, String) {
        let fields: Vec<_> = self
            .filled()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        let mut lines = Vec::new();
        if !fields.is_empty() {
            lines.push(truncate(&fields.join(" · "), DESKTOP_NOTE_MAX));
        }
        lines.extend(self.note().map(|note| truncate(&note, DESKTOP_NOTE_MAX)));
        (
            printable(&truncate(&self.title, TITLE_MAX)),
            printable(&lines.join("\n")),
        )
    }

    /// Everything it says, unformatted, for tests.
    pub(super) fn plain(&self) -> String {
        let mut lines = vec![self.title.clone()];
        lines.extend(
            self.filled()
                .map(|(name, value)| format!("{name}: {value}")),
        );
        lines.extend(self.note());
        lines.join("\n")
    }
}

pub(super) fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Without control characters but the line break: Windows takes a notification as XML, where one
/// of them would make the whole notification invalid.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

/// So a name like `grid_bot_1` shows as typed, and a typed link stays text.
fn plain_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '[' | ']' | '<' | '>' | '#'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A decimal with its thousands grouped and no trailing zeros, digit for digit: `64200.50` reads
/// `64,200.5`. Anything else is shown as it came.
pub(super) fn grouped(text: &str) -> String {
    let (sign, digits) = text
        .strip_prefix('-')
        .map_or(("", text), |rest| ("-", rest));
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() || !(whole.bytes().chain(fraction.bytes())).all(|b| b.is_ascii_digit()) {
        return text.to_string();
    }
    let mut out = String::from(sign);
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    let fraction = fraction.trim_end_matches('0');
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An IP the exchange named is the one to allow; one looked up here may not be, and the card
    /// says so instead of presenting it the same way.
    #[test]
    fn ip_refused_says_where_the_ip_came_from() {
        let words = Wording::default();
        let named = Message::ip_refused(
            &words,
            "Main",
            "OKX",
            Some(IpSeen::Exchange("198.51.100.4")),
            false,
            0,
        );
        let (_, body) = named.desktop();
        assert!(body.contains("· IP: 198.51.100.4"), "{body}");
        assert!(
            body.contains("Add this IP to the API key's IP allowlist on OKX"),
            "{body}"
        );
        let looked_up = Message::ip_refused(
            &words,
            "Main",
            "Bybit",
            Some(IpSeen::LookedUp("203.0.113.9")),
            false,
            0,
        );
        let (_, body) = looked_up.desktop();
        assert!(
            body.contains("This computer's public IP (looked up): 203.0.113.9"),
            "{body}"
        );
        assert!(!body.contains("· IP: "), "{body}");
        assert!(body.contains("did not name the refused IP"), "{body}");
        assert!(!body.contains("Add this IP to"), "{body}");
        // The longest card, a Binance refusal with a looked-up IP, keeps its whole note on the
        // desktop in every language.
        for locale in [
            Language::En,
            Language::ZhHant,
            Language::ZhHans,
            Language::Ja,
        ] {
            let words = Wording {
                locale,
                ..Wording::default()
            };
            let message = Message::ip_refused(
                &words,
                "Main",
                "Binance",
                Some(IpSeen::LookedUp("203.0.113.9")),
                true,
                0,
            );
            let note = message.note().unwrap();
            let (_, body) = message.desktop();
            assert!(body.ends_with(&note), "{locale:?}: {body}");
        }
        let (_, body) = Message::ip_refused(&words, "Main", "Bybit", None, false, 0).desktop();
        assert!(
            !body.contains("IP: ") && !body.contains("looked up"),
            "{body}"
        );
    }

    fn seen(side: PositionSide, quantity: &str) -> PositionSeen {
        PositionSeen {
            side,
            quantity: quantity.into(),
            entry_price: "64200.50".into(),
            mark_price: Some("64215".into()),
            leverage: 10,
        }
    }

    #[test]
    fn a_desktop_notification_is_short_and_printable() {
        let change = PositionChange::Opened(seen(PositionSide::Long, "0.50"));
        let message = Message::position(&Wording::default(), "Main", "OKX", "BTCUSDT", &change, 0);
        assert_eq!(
            message.desktop(),
            (
                "OPEN LONG BTCUSDT".into(),
                "Account: Main · Exchange: OKX · Size: 0.5 · Entry price: 64,200.5 · Mark price: 64,215 · Leverage: 10x".into()
            )
        );
        let reason = format!("bad\u{7} {}", "x".repeat(400));
        let (_, body) = Message::agent_paused(&Wording::default(), "Scout", &reason, 0).desktop();
        let (fields, note) = body.split_once('\n').unwrap();
        assert_eq!(fields, "Agent: Scout");
        assert!(note.starts_with("bad x") && note.ends_with('…'), "{note}");
        assert!(note.chars().count() <= DESKTOP_NOTE_MAX);
    }

    fn chinese() -> Wording {
        Wording {
            locale: Language::ZhHant,
            long: "做多".into(),
            short: "做空".into(),
            open_long: "開多".into(),
            open_short: "開空".into(),
            close_long: "平多".into(),
            close_short: "平空".into(),
            rise: "#ff0000".into(),
            fall: "#00ff00".into(),
        }
    }

    #[test]
    fn an_opened_position_is_a_card_in_the_owners_words_and_colours() {
        let change = PositionChange::Opened(seen(PositionSide::Long, "1500.0"));
        let body = Message::position(&chinese(), "grid_1", "OKX", "BTCUSDT", &change, 0).discord();
        let embed = &body["embeds"][0];
        assert_eq!(embed["title"], "開多 BTCUSDT");
        assert_eq!(embed["color"], 0xff_00_00);
        assert_eq!(embed["timestamp"], "1970-01-01T00:00:00.000Z");
        assert!(embed.get("description").is_none());
        let fields: Vec<_> = embed["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["name"].as_str().unwrap(), f["value"].as_str().unwrap()))
            .collect();
        assert_eq!(
            fields,
            [
                ("帳戶", "grid\\_1"),
                ("交易所", "OKX"),
                ("數量", "1,500"),
                ("開倉價", "64,200.5"),
                ("標記價格", "64,215"),
                ("槓桿", "10x"),
            ]
        );
        assert_eq!(body["allowed_mentions"]["parse"], serde_json::json!([]));
    }

    #[test]
    fn a_closed_position_shows_no_price_and_a_flip_names_both_sides() {
        let words = Wording::default();
        let closed = PositionChange::Closed(seen(PositionSide::Short, "2"));
        let text = Message::position(&words, "Main", "OKX", "ETHUSDT", &closed, 0).plain();
        assert_eq!(
            text,
            "CLOSE SHORT ETHUSDT\nAccount: Main\nExchange: OKX\nSize: 2"
        );
        let flipped = PositionChange::Flipped {
            was: PositionSide::Long,
            now: seen(PositionSide::Short, "4"),
        };
        let text = Message::position(&words, "Main", "OKX", "SOLUSDT", &flipped, 0).plain();
        assert!(
            text.starts_with("CLOSE LONG → OPEN SHORT SOLUSDT\n"),
            "{text}"
        );
    }

    #[test]
    fn telegram_text_is_escaped() {
        let message = Message::agent_paused(&Wording::default(), "<b>A&B", "x < y", 0);
        assert_eq!(
            message.telegram_html(),
            "⏸️ <b>Agent paused</b>\nAgent: <b>&lt;b&gt;A&amp;B</b>\n\nx &lt; y\n\n<i>MochiPrep</i>"
        );
    }

    /// Discord refuses the whole message past these, so the longest one must still fit.
    #[test]
    fn the_longest_texts_fit_both_services() {
        let long = "_".repeat(9000);
        let message = Message::sync_lost(&Wording::default(), &long, &long, &long, 0);
        let embed = &message.discord()["embeds"][0];
        let chars = |v: &serde_json::Value| v.as_str().unwrap().chars().count();
        assert!(chars(&embed["title"]) <= 256);
        assert!(chars(&embed["description"]) <= 4096);
        assert!(chars(&embed["fields"][0]["value"]) <= 1024);
        assert!(message.telegram_html().chars().count() <= 4096);
    }

    #[test]
    fn an_empty_value_is_left_out() {
        let message = Message::agent_paused(&Wording::default(), " ", "", 0);
        let embed = &message.discord()["embeds"][0];
        assert_eq!(embed["fields"], serde_json::json!([]));
        assert!(embed.get("description").is_none());
    }

    #[test]
    fn wording_is_checked() {
        assert!(Wording::default().is_valid());
        assert!(chinese().is_valid());
        let with = |edit: fn(&mut Wording)| {
            let mut w = chinese();
            edit(&mut w);
            w.is_valid()
        };
        assert!(!with(|w| w.long = " ".into()));
        assert!(!with(|w| w.open_long = "a\nb".into()));
        assert!(!with(|w| w.short = "a".repeat(WORD_MAX + 1)));
        assert!(!with(|w| w.rise = "red".into()));
        assert!(!with(|w| w.fall = "#+12345".into()));
    }

    #[test]
    fn numbers_are_grouped_digit_for_digit() {
        for (from, to) in [
            ("0.5", "0.5"),
            ("100", "100"),
            ("1000", "1,000"),
            ("1234567.8900", "1,234,567.89"),
            ("-1000.0", "-1,000"),
            ("1e5", "1e5"),
            ("", ""),
        ] {
            assert_eq!(grouped(from), to);
        }
    }
}
