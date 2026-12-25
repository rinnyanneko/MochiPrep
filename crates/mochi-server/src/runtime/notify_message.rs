//! What an outside notification says and how each service shows it: a Discord embed, or a card
//! for an integration plugin. The position words and colours are the ones the owner sees in the app. They are kept
//! there, in the browser, which hands over a copy because nothing is open when a message is sent.

use mochi_decimal::Dec;
use mochi_domain::time::iso_string;
use mochi_domain::PositionSide;
use mochi_exchange::engine::{CloseKind, DroppedExit, ExitLeg, PositionClose};
use mochi_plugin_protocol::integration::{Button, Card, CardField};
use serde::{Deserialize, Serialize};

use super::notify::PositionSeen;

/// Discord's limits for an embed. Discord refuses a longer message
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

/// The fixed words of one part of the app in every language, one text a row: a language left out
/// does not compile.
macro_rules! word_table {
    ($($(#[$doc:meta])* $name:ident: $en:literal, $zh_hant:literal, $zh_hans:literal, $ja:literal;)*) => {
        pub(super) struct Words {
            $($(#[$doc])* pub(super) $name: &'static str,)*
        }
        static EN: Words = Words { $($name: $en,)* };
        static ZH_HANT: Words = Words { $($name: $zh_hant,)* };
        static ZH_HANS: Words = Words { $($name: $zh_hans,)* };
        static JA: Words = Words { $($name: $ja,)* };

        pub(super) fn words(language: Language) -> &'static Words {
            match language {
                Language::En => &EN,
                Language::ZhHant => &ZH_HANT,
                Language::ZhHans => &ZH_HANS,
                Language::Ja => &JA,
            }
        }
    };
}
pub(super) use word_table;

word_table! {
    account:
        "Account",
        "帳戶",
        "账户",
        "口座";
    exchange:
        "Exchange",
        "交易所",
        "交易所",
        "取引所";
    agent:
        "Agent",
        "代理",
        "代理",
        "エージェント";
    side:
        "Side",
        "方向",
        "方向",
        "売買";
    size:
        "Size",
        "數量",
        "数量",
        "数量";
    entry:
        "Entry price",
        "開倉價",
        "开仓价",
        "建値";
    exit:
        "Exit price",
        "平倉價",
        "平仓价",
        "決済価格";
    mark:
        "Mark price",
        "標記價格",
        "标记价格",
        "マーク価格";
    leverage:
        "Leverage",
        "槓桿",
        "杠杆",
        "レバレッジ";
    max_size:
        "Max size",
        "最大數量",
        "最大数量",
        "最大数量";
    net_pnl:
        "Realized PnL (after fees)",
        "已實現損益（已扣手續費）",
        "已实现盈亏（已扣手续费）",
        "実現損益（手数料控除後）";
    gross_pnl:
        "Realized PnL (before fees)",
        "已實現損益（未扣手續費）",
        "已实现盈亏（未扣手续费）",
        "実現損益（手数料控除前）";
    fees:
        "Fees",
        "手續費",
        "手续费",
        "手数料";
    /// Beside `gross_pnl`: only what the closing fills cost.
    closing_fee:
        "Closing fee",
        "平倉手續費",
        "平仓手续费",
        "決済手数料";
    funding:
        "Funding",
        "資金費用",
        "资金费用",
        "資金調達料";
    held:
        "Held",
        "持倉時間",
        "持仓时间",
        "保有時間";
    /// The units of a time, each after its number.
    days:
        "d",
        " 天",
        " 天",
        "日";
    hours:
        "h",
        " 小時",
        " 小时",
        "時間";
    minutes:
        "m",
        " 分",
        " 分",
        "分";
    result:
        "Result",
        "結果",
        "结果",
        "結果";
    liquidated:
        "Liquidated",
        "已強平",
        "已强平",
        "強制決済";
    deleveraged:
        "Auto-deleveraged",
        "自動減倉",
        "自动减仓",
        "自動デレバレッジ";
    no_result:
        "Could not get the realized PnL from {}.",
        "無法從 {} 取得已實現損益。",
        "无法从 {} 取得已实现盈亏。",
        "{} から実現損益を取得できませんでした。";
    changed:
        "{} position changed",
        "{} 倉位變更",
        "{} 仓位变更",
        "{} ポジション変更";
    exit_not_placed:
        "{}: exit not placed",
        "{}：出場單未掛上",
        "{}：出场单未挂上",
        "{}：決済注文を出せませんでした";
    exits:
        "Exits",
        "出場單",
        "出场单",
        "決済注文";
    take_profit:
        "Take profit",
        "停利",
        "止盈",
        "利確";
    /// One of several has its number after it.
    trailing_stop:
        "Trailing stop",
        "移動停損",
        "移动止损",
        "トレーリングストップ";
    stop_loss:
        "Stop loss",
        "停損",
        "止损",
        "損切り";
    exit_hint:
        "MochiPrep will not send it again. If you still want it, set it on the position by hand.",
        "MochiPrep 不會再送出。如果還需要，請在這個倉位上手動設定。",
        "MochiPrep 不会再发送。如果还需要，请在这个仓位上手动设置。",
        "MochiPrep は再送しません。必要な場合は、このポジションに手動で設定してください。";
    agent_paused:
        "Agent paused",
        "代理已暫停",
        "代理已暂停",
        "エージェントを一時停止しました";
    lost_sync:
        "Lost sync with {}",
        "與 {} 失去同步",
        "与 {} 失去同步",
        "{} との同期が切れました";
    all_paused:
        "This account's agents are paused.",
        "此帳戶的代理已暫停。",
        "此账户的代理已暂停。",
        "この口座のエージェントは一時停止中です。";
    no_reconnect:
        "Could not reconnect to {}",
        "無法重新連線到 {}",
        "无法重新连接到 {}",
        "{} に再接続できませんでした";
    test:
        "Test notification",
        "測試通知",
        "测试通知",
        "テスト通知";
    test_note:
        "MochiPrep's notifications will arrive here.",
        "MochiPrep 的通知會送到這裡。",
        "MochiPrep 的通知会发送到这里。",
        "MochiPrep の通知はここに届きます。";
    signal_new:
        "New suggestion",
        "新建議",
        "新建议",
        "新しい提案";
    execute:
        "Execute",
        "執行",
        "执行",
        "実行";
    dismiss:
        "Dismiss",
        "略過",
        "忽略",
        "見送る";
    symbol:
        "Pair",
        "交易對",
        "交易对",
        "銘柄";
    action:
        "Action",
        "動作",
        "动作",
        "アクション";
    expires:
        "Expires",
        "到期",
        "到期",
        "期限";
    ip_refused:
        "{} refused the key's IP address",
        "{} 因 IP 拒絕了金鑰",
        "{} 因 IP 拒绝了密钥",
        "{} がキーの IP アドレスを拒否しました";
    ip:
        "IP",
        "IP",
        "IP",
        "IP";
    ip_hint:
        "Add this IP to the API key's IP allowlist on {}, then reconnect.",
        "請把這個 IP 加入 {} API 金鑰的 IP 白名單，然後重新連線。",
        "请把这个 IP 加入 {} API 密钥的 IP 白名单，然后重新连接。",
        "この IP を {} の API キーの IP 許可リストに追加してから、再接続してください。";
    ip_hint_binance:
        "This code also covers a wrong key or a missing permission.",
        "這個代碼也可能代表金鑰錯誤或缺少權限。",
        "这个代码也可能代表密钥错误或缺少权限。",
        "このコードはキーの誤りや権限不足の場合にも返されます。";
    ip_looked_up:
        "This computer's public IP (looked up)",
        "這台電腦的公網 IP（查詢所得）",
        "这台电脑的公网 IP（查询所得）",
        "このコンピューターの公開 IP（照会結果）";
    ip_hint_looked_up:
        "{} did not name the refused IP. If it is the one looked up here, add it to the key's IP allowlist on {}, then reconnect.",
        "{} 沒有說明拒絕的是哪個 IP。請先確認這裡查到的 IP 就是它看到的位址，再加入 {} API 金鑰的 IP 白名單，然後重新連線。",
        "{} 没有说明拒绝的是哪个 IP。请先确认这里查到的 IP 就是它看到的地址，再加入 {} API 密钥的 IP 白名单，然后重新连接。",
        "{} は拒否した IP を示していません。ここで照会した IP が取引所から見えたアドレスであることを確認してから、{} の API キーの IP 許可リストに追加し、再接続してください。";
}

impl Words {
    /// What is known of a closed position beside its size: what the last sync saw that a close
    /// does not change, and what the exchange reported about the close.
    fn closed_fields(
        &self,
        was: &PositionSeen,
        close: Option<&PositionClose>,
        fields: &mut Vec<(&'static str, String)>,
    ) {
        if let Some(most) = close.and_then(|close| close.max_quantity.as_deref()) {
            fields.push((self.max_size, grouped(most)));
        }
        fields.push((self.entry, grouped(&was.entry_price)));
        if let Some(exit) = close.and_then(|close| close.exit_price.as_deref()) {
            fields.push((self.exit, grouped(exit)));
        }
        if was.leverage > 0 {
            fields.push((self.leverage, format!("{}x", was.leverage)));
        }
        let Some(close) = close else {
            return;
        };
        if let Some(fees) = &close.fees_paid {
            let name = if close.after_fees {
                self.fees
            } else {
                self.closing_fee
            };
            fields.push((name, usdt(fees)));
        }
        // Signed as the app shows it: what was received is a gain.
        if let Some(funding) = close.funding_paid.as_deref().and_then(negated) {
            fields.push((self.funding, gain(&funding)));
        }
        if let Some(held) = close.held_ms {
            fields.push((self.held, self.duration(held)));
        }
    }

    /// The two largest units: `3d 4h`, `2h 15m`, `8m`.
    fn duration(&self, ms: i64) -> String {
        let minutes = ms / 60_000;
        let parts = match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
            (0, 0, 0) => return format!("< 1{}", self.minutes),
            (0, 0, m) => vec![(m, self.minutes)],
            (0, h, m) => vec![(h, self.hours), (m, self.minutes)],
            (d, h, _) => vec![(d, self.days), (h, self.hours)],
        };
        parts
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, unit)| format!("{count}{unit}"))
            .collect::<Vec<_>>()
            .join(" ")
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
        was: PositionSeen,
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
    /// A plugin's service may have no coloured bar, so a mark says how urgent a message is.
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
    /// `close` is what the exchange says the position that ended made. It leads the fields: a
    /// desktop notification shows only the first few.
    pub(super) fn position(
        words: &Wording,
        account: &str,
        exchange: &str,
        symbol: &str,
        change: &PositionChange,
        close: Option<&PositionClose>,
        at: i64,
    ) -> Self {
        let w = self::words(words.locale);
        let mut fields = Vec::new();
        if let Some(close) = close {
            let name = if close.after_fees {
                w.net_pnl
            } else {
                w.gross_pnl
            };
            fields.push((name, gain(&close.pnl)));
            match close.kind {
                CloseKind::Ordinary => {}
                CloseKind::Liquidated => fields.push((w.result, w.liquidated.into())),
                CloseKind::AutoDeleveraged => fields.push((w.result, w.deleveraged.into())),
            }
        }
        fields.push((w.account, account.to_string()));
        fields.push((w.exchange, exchange.to_string()));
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
                w.closed_fields(was, close, &mut fields);
                (GREY, "🏁", format!("{} {symbol}", words.close(was.side)))
            }
            PositionChange::Flipped { was, now } => {
                fields.push((w.size, grouped(&now.quantity)));
                (
                    words.side_color(now.side),
                    "🔁",
                    format!(
                        "{} → {} {symbol}",
                        words.close(was.side),
                        words.open(now.side)
                    ),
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
        // A closed position's last synced mark is not its exit: it is left out, not guessed.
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
        let ended = matches!(
            change,
            PositionChange::Closed(_) | PositionChange::Flipped { .. }
        );
        Message {
            color,
            mark,
            title,
            fields,
            note: (ended && close.is_none()).then(|| w.no_result.replace("{}", exchange)),
            at,
            signal: None,
        }
    }

    /// The `exits` that came with one entry and were given up for the same reason, which `dropped`
    /// has. `stop_loss` is the fixed stop still in force, when one is known.
    pub(super) fn exits_dropped(
        words: &Wording,
        (account, exchange): (&str, &str),
        dropped: &DroppedExit,
        exits: &[ExitLeg],
        stop_loss: Option<&str>,
        at: i64,
    ) -> Self {
        let w = self::words(words.locale);
        let names: Vec<String> = exits
            .iter()
            .map(|exit| match exit {
                ExitLeg::TakeProfit => w.take_profit.to_owned(),
                ExitLeg::TrailingStop => w.trailing_stop.to_owned(),
                ExitLeg::TrailingStage(stage) => format!("{} {stage}", w.trailing_stop),
            })
            .collect();
        let mut fields = vec![
            (w.exits, names.join(", ")),
            (w.side, words.side(dropped.side).to_string()),
        ];
        // It tells the entry from another on the pair.
        if let Some(price) = &dropped.entry_price {
            fields.push((w.entry, grouped(price)));
        }
        if let Some(stop) = stop_loss {
            fields.push((w.stop_loss, grouped(stop)));
        }
        fields.push((w.account, account.to_string()));
        fields.push((w.exchange, exchange.to_string()));
        Message {
            color: ORANGE,
            mark: "⚠️",
            title: w.exit_not_placed.replace("{}", &dropped.symbol),
            fields,
            note: Some(format!("{}\n{}", w.exit_hint, dropped.reason)),
            at,
            signal: None,
        }
    }

    pub(super) fn agent_paused(words: &Wording, agent: &str, reason: &str, at: i64) -> Self {
        let w = self::words(words.locale);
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
        let w = self::words(words.locale);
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
        let w = self::words(words.locale);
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
        let w = self::words(words.locale);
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
        let w = self::words(words.locale);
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
        let w = self::words(words.locale);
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

    pub(super) fn at(&self) -> i64 {
        self.at
    }

    /// An entry of the RSS feed: its title, and a line for each field and the reason. As text; the
    /// feed escapes it.
    pub(super) fn entry(&self) -> (String, String) {
        let mut lines: Vec<_> = self
            .filled()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        lines.extend(self.note());
        (
            format!("{} {}", self.mark, truncate(&self.title, TITLE_MAX)),
            lines.join("\n"),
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

fn negated(amount: &str) -> Option<String> {
    Some(Dec::parse(amount).ok()?.neg().to_fixed())
}

/// An amount in USDT to four places, since a small trade's fees and funding are less than a cent.
/// One smaller than that is shown in full rather than as nothing.
fn usdt(amount: &str) -> String {
    let shown = Dec::parse(amount).map_or_else(
        |_| amount.to_string(),
        |amount| {
            let rounded = amount.to_decimal_places(4);
            if rounded.is_zero() {
                amount.to_fixed()
            } else {
                rounded.to_fixed()
            }
        },
    );
    format!("{} USDT", grouped(&shown))
}

/// [`usdt`], a gain with its `+`.
fn gain(amount: &str) -> String {
    let gained = Dec::parse(amount).is_ok_and(|a| !a.is_zero() && !a.is_negative());
    format!("{}{}", if gained { "+" } else { "" }, usdt(amount))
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
            result: None,
        }
    }

    #[test]
    fn a_desktop_notification_is_short_and_printable() {
        let change = PositionChange::Opened(seen(PositionSide::Long, "0.50"));
        let message = Message::position(
            &Wording::default(),
            "Main",
            "OKX",
            "BTCUSDT",
            &change,
            None,
            0,
        );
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
        let body =
            Message::position(&chinese(), "grid_1", "OKX", "BTCUSDT", &change, None, 0).discord();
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
    fn a_close_without_a_result_says_so_and_guesses_nothing() {
        let words = Wording::default();
        let closed = PositionChange::Closed(seen(PositionSide::Short, "2"));
        let text = Message::position(&words, "Main", "OKX", "ETHUSDT", &closed, None, 0).plain();
        assert_eq!(
            text,
            "CLOSE SHORT ETHUSDT\nAccount: Main\nExchange: OKX\nSize: 2\n\
             Entry price: 64,200.5\nLeverage: 10x\nCould not get the realized PnL from OKX."
        );
    }

    fn made(pnl: &str) -> PositionClose {
        PositionClose {
            pnl: pnl.into(),
            after_fees: true,
            exit_price: Some("65000".into()),
            fees_paid: Some("0.5".into()),
            funding_paid: Some("0.00001".into()),
            max_quantity: None,
            held_ms: Some(3 * 86_400_000 + 4 * 3_600_000 + 59 * 60_000),
            kind: CloseKind::Ordinary,
        }
    }

    #[test]
    fn a_close_leads_with_what_it_made() {
        let closed = PositionChange::Closed(seen(PositionSide::Long, "0.5"));
        let mut close = made("-1234.56789");
        close.max_quantity = Some("1.5".into());
        close.kind = CloseKind::Liquidated;
        let message = |words: &Wording, close: &PositionClose| {
            Message::position(words, "Main", "OKX", "BTCUSDT", &closed, Some(close), 0).plain()
        };
        assert_eq!(
            message(&chinese(), &close),
            "平多 BTCUSDT\n已實現損益（已扣手續費）: -1,234.5679 USDT\n結果: 已強平\n\
             帳戶: Main\n交易所: OKX\n數量: 0.5\n最大數量: 1.5\n開倉價: 64,200.5\n平倉價: 65,000\n\
             槓桿: 10x\n手續費: 0.5 USDT\n資金費用: -0.00001 USDT\n持倉時間: 3 天 4 小時"
        );
        // Before fees, and with nothing the exchange left out.
        let bare = PositionClose {
            pnl: "2".into(),
            after_fees: false,
            exit_price: None,
            fees_paid: Some("0.03".into()),
            funding_paid: None,
            max_quantity: None,
            held_ms: None,
            kind: CloseKind::AutoDeleveraged,
        };
        assert_eq!(
            message(&Wording::default(), &bare),
            "CLOSE LONG BTCUSDT\nRealized PnL (before fees): +2 USDT\nResult: Auto-deleveraged\n\
             Account: Main\nExchange: OKX\nSize: 0.5\nEntry price: 64,200.5\nLeverage: 10x\n\
             Closing fee: 0.03 USDT"
        );
    }

    #[test]
    fn a_dropped_exit_says_what_is_left_and_what_to_do() {
        let exits = [ExitLeg::TakeProfit, ExitLeg::TrailingStage(3)];
        let message = |words: &Wording, exits: &[ExitLeg], stop: Option<&str>| {
            let dropped = DroppedExit {
                symbol: "BTCUSDT".into(),
                side: PositionSide::Short,
                entry_price: stop.map(|_| "63000".into()),
                exit: exits[0],
                reason: "too small".into(),
            };
            Message::exits_dropped(words, ("Main", "OKX"), &dropped, exits, stop, 0).plain()
        };
        assert_eq!(
            message(&chinese(), &exits, Some("64200.5")),
            "BTCUSDT：出場單未掛上\n出場單: 停利, 移動停損 3\n方向: 做空\n開倉價: 63,000\n停損: 64,200.5\n\
             帳戶: Main\n交易所: OKX\n\
             MochiPrep 不會再送出。如果還需要，請在這個倉位上手動設定。\ntoo small"
        );
        // Neither price is known: they are left out rather than called none.
        assert_eq!(
            message(&Wording::default(), &[ExitLeg::TrailingStop], None),
            "BTCUSDT: exit not placed\nExits: Trailing stop\nSide: SHORT\nAccount: Main\n\
             Exchange: OKX\nMochiPrep will not send it again. If you still want it, set it on \
             the position by hand.\ntoo small"
        );
    }

    #[test]
    fn a_flip_names_both_sides_and_what_the_first_made() {
        let flipped = PositionChange::Flipped {
            was: seen(PositionSide::Long, "1"),
            now: seen(PositionSide::Short, "4"),
        };
        let message = |close: Option<&PositionClose>| {
            let words = Wording::default();
            Message::position(&words, "Main", "OKX", "SOLUSDT", &flipped, close, 0).plain()
        };
        let text = message(Some(&made("3")));
        assert!(
            text.starts_with(
                "CLOSE LONG → OPEN SHORT SOLUSDT\nRealized PnL (after fees): +3 USDT\nAccount: Main\n"
            ),
            "{text}"
        );
        // The rest is about the position there is now.
        assert!(text.contains("\nSize: 4\n") && !text.contains("Exit price"));
        assert!(message(None).ends_with("\nCould not get the realized PnL from OKX."));
    }

    #[test]
    fn times_and_small_amounts_stay_readable() {
        let words = super::words(Language::En);
        for (ms, text) in [
            (0, "< 1m"),
            (59_999, "< 1m"),
            (480_000, "8m"),
            (8_100_000, "2h 15m"),
            (7_200_000, "2h"),
            (86_400_000, "1d"),
            (90_000_000, "1d 1h"),
        ] {
            assert_eq!(words.duration(ms), text, "{ms}");
        }
        for (amount, text) in [
            ("0", "0 USDT"),
            ("12.3", "+12.3 USDT"),
            ("-0.00004", "-0.00004 USDT"),
            ("1500.00006", "+1,500.0001 USDT"),
            ("n/a", "n/a USDT"),
        ] {
            assert_eq!(gain(amount), text);
        }
    }

    /// Discord refuses the whole message past these, so the longest one must still fit.
    #[test]
    fn the_longest_texts_fit_discord() {
        let long = "_".repeat(9000);
        let message = Message::sync_lost(&Wording::default(), &long, &long, &long, 0);
        let embed = &message.discord()["embeds"][0];
        let chars = |v: &serde_json::Value| v.as_str().unwrap().chars().count();
        assert!(chars(&embed["title"]) <= 256);
        assert!(chars(&embed["description"]) <= 4096);
        assert!(chars(&embed["fields"][0]["value"]) <= 1024);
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
