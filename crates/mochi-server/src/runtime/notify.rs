//! Outside notifications: a Discord webhook or a Telegram bot the owner sets up, told when agents
//! pause, a sync is lost, a reconnect fails, or an exchange position opens, changes or closes. The
//! in-app toasts only reach someone looking at the page; these reach a phone.
//!
//! A channel's config holds a secret (the webhook URL, the bot token), so it is stored as an AI
//! key is: plaintext while no master password is set, only sealed once one is, and in memory only
//! after an unlock. Messages carry the toast texts, which are already redacted, and never a
//! channel's own config. Sending runs on its own task and never holds up the runtime: a slow or
//! failing channel only loses its own messages.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_decimal::Dec;
use mochi_domain::{PositionSide, PositionView, VaultStatus};
use mochi_store::{get_setting, set_setting};
use mochi_vault::{open, seal, DataKey};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::{unix_ms, Runtime};
use crate::error::ApiError;

/// Which events the owner wants sent (all of them until changed).
pub const NOTIFY_EVENTS_SETTING: &str = "notifications.events";
pub const DISCORD: &str = "discord";
pub const TELEGRAM: &str = "telegram";
/// Messages waiting to be sent. Past this, new ones are dropped: a channel that cannot keep up
/// must not grow memory without bound.
const QUEUE: usize = 64;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
/// Discord refuses longer content; Telegram allows 4096.
const DISCORD_MAX: usize = 2000;
const TELEGRAM_MAX: usize = 4096;
const TELEGRAM_API: &str = "https://api.telegram.org";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    AgentPaused,
    SyncLost,
    ReconnectFailed,
    PositionChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyEvents {
    pub agent_paused: bool,
    pub sync_lost: bool,
    pub reconnect_failed: bool,
    pub position_changed: bool,
}

impl Default for NotifyEvents {
    fn default() -> Self {
        NotifyEvents {
            agent_paused: true,
            sync_lost: true,
            reconnect_failed: true,
            position_changed: true,
        }
    }
}

impl NotifyEvents {
    fn wants(&self, kind: NotifyKind) -> bool {
        match kind {
            NotifyKind::AgentPaused => self.agent_paused,
            NotifyKind::SyncLost => self.sync_lost,
            NotifyKind::ReconnectFailed => self.reconnect_failed,
            NotifyKind::PositionChanged => self.position_changed,
        }
    }
}

/// One channel's config, as stored (JSON) and as sent to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChannelConfig {
    Discord {
        url: String,
    },
    Telegram {
        token: String,
        #[serde(rename = "chatId")]
        chat_id: String,
    },
}

impl ChannelConfig {
    pub fn channel(&self) -> &'static str {
        match self {
            ChannelConfig::Discord { .. } => DISCORD,
            ChannelConfig::Telegram { .. } => TELEGRAM,
        }
    }

    /// The values that must never appear in a text leaving the runtime.
    fn secrets(&self) -> Vec<String> {
        match self {
            ChannelConfig::Discord { url } => vec![url.clone()],
            ChannelConfig::Telegram { token, .. } => vec![token.clone()],
        }
    }

    /// Refuses anything but a Discord webhook address, or a Telegram bot token and chat id. Only
    /// those hosts are ever posted to, so a typo cannot send the owner's alerts elsewhere.
    pub fn validate(self) -> Result<Self, ApiError> {
        match self {
            ChannelConfig::Discord { url } => {
                let url = url.trim().to_string();
                let parsed = url::Url::parse(&url).ok();
                let ok = parsed.as_ref().is_some_and(|u| {
                    u.scheme() == "https"
                        && matches!(
                            u.host_str(),
                            Some(
                                "discord.com"
                                    | "discordapp.com"
                                    | "ptb.discord.com"
                                    | "canary.discord.com"
                            )
                        )
                        && u.port().is_none()
                        && u.path().starts_with("/api/webhooks/")
                        && u.username().is_empty()
                        && u.password().is_none()
                });
                if !ok {
                    return Err(ApiError::bad_request(
                        "Enter a Discord webhook URL: https://discord.com/api/webhooks/…",
                    ));
                }
                Ok(ChannelConfig::Discord { url })
            }
            ChannelConfig::Telegram { token, chat_id } => {
                let token = token.trim().to_string();
                let chat_id = chat_id.trim().to_string();
                let token_ok = token.split_once(':').is_some_and(|(id, rest)| {
                    !id.is_empty()
                        && id.bytes().all(|b| b.is_ascii_digit())
                        && rest.len() >= 30
                        && rest
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                });
                if !token_ok {
                    return Err(ApiError::bad_request(
                        "Enter the bot token BotFather gave you, like 123456:ABC…",
                    ));
                }
                let digits = chat_id.strip_prefix('-').unwrap_or(&chat_id);
                let chat_ok = (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                    || (chat_id.len() > 1
                        && chat_id.starts_with('@')
                        && chat_id[1..]
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_'));
                if !chat_ok {
                    return Err(ApiError::bad_request(
                        "Enter a Telegram chat id (a number) or a channel name like @mychannel",
                    ));
                }
                Ok(ChannelConfig::Telegram { token, chat_id })
            }
        }
    }
}

/// What the Settings page sees. Never a secret.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSettings {
    pub discord: bool,
    pub telegram: bool,
    /// The Telegram chat id, which is not a secret, so the owner can see where alerts go.
    pub telegram_chat_id: Option<String>,
    pub events: NotifyEvents,
    /// A master password is set and not unlocked: saved channels cannot be read, so nothing is
    /// sent and none can be saved until it is.
    pub locked: bool,
}

/// A message on its way to each channel configured when it was queued.
struct Outgoing {
    channels: Vec<ChannelConfig>,
    text: String,
}

/// Replaces the HTTP sender, for tests: records `(channel, text)` instead of posting.
pub type TestSink = Arc<Mutex<Vec<(String, String)>>>;

#[derive(Default)]
pub(super) struct Notifier {
    channels: BTreeMap<&'static str, ChannelConfig>,
    sender: Option<mpsc::Sender<Outgoing>>,
    test_sink: Option<TestSink>,
}

impl Notifier {
    fn queue(&mut self, text: String) {
        if self.channels.is_empty() {
            return;
        }
        let channels: Vec<_> = self.channels.values().cloned().collect();
        if let Some(sink) = &self.test_sink {
            let mut sink = sink.lock().unwrap_or_else(|e| e.into_inner());
            for channel in &channels {
                sink.push((channel.channel().to_string(), text.clone()));
            }
            return;
        }
        let sender = self.sender.get_or_insert_with(spawn_sender);
        if sender.try_send(Outgoing { channels, text }).is_err() {
            tracing::warn!("notification queue full; a notification was dropped");
        }
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .use_preconfigured_tls((*mochi_market::news::tls_config()).clone())
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(SEND_TIMEOUT)
        // Both services answer directly; following a redirect could carry the message elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("an HTTP client with a preconfigured TLS config always builds")
}

fn spawn_sender() -> mpsc::Sender<Outgoing> {
    let (sender, mut receiver) = mpsc::channel::<Outgoing>(QUEUE);
    tokio::spawn(async move {
        let client = client();
        while let Some(message) = receiver.recv().await {
            for channel in &message.channels {
                if let Err(reason) = deliver(&client, channel, &message.text).await {
                    tracing::warn!(channel = channel.channel(), %reason, "could not send a notification");
                }
            }
        }
    });
    sender
}

/// Posts one message. The error says only what kind of failure it was: a reqwest error prints
/// its URL, which holds the webhook token or bot token.
pub async fn deliver(
    client: &reqwest::Client,
    channel: &ChannelConfig,
    text: &str,
) -> Result<(), String> {
    let (url, body) = match channel {
        ChannelConfig::Discord { url } => (
            url.clone(),
            serde_json::json!({
                "content": truncate(text, DISCORD_MAX),
                // Agent and account names are typed by people: no @everyone pings from them.
                "allowed_mentions": { "parse": [] },
            }),
        ),
        ChannelConfig::Telegram { token, chat_id } => (
            format!("{TELEGRAM_API}/bot{token}/sendMessage"),
            serde_json::json!({
                "chat_id": chat_id,
                "text": truncate(text, TELEGRAM_MAX),
                "disable_web_page_preview": true,
            }),
        ),
    };
    let request = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    match request.send().await {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => Err(format!("HTTP {}", response.status().as_u16())),
        Err(error) if error.is_timeout() => Err("timed out".into()),
        Err(error) if error.is_connect() => Err("could not connect".into()),
        Err(_) => Err("network error".into()),
    }
}

/// A notifier for a test or route that sends once, outside the queue.
pub fn send_client() -> reqwest::Client {
    client()
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// An exchange account's open positions by symbol: side and size.
pub(super) type PositionsSeen = BTreeMap<String, (PositionSide, String)>;

pub(super) fn positions_seen(positions: &[PositionView]) -> PositionsSeen {
    positions
        .iter()
        .filter(|p| Dec::parse(&p.position.quantity).is_ok_and(|q| !q.is_zero()))
        .map(|p| {
            (
                p.position.symbol.clone(),
                (p.position.side, p.position.quantity.clone()),
            )
        })
        .collect()
}

fn side_text(side: PositionSide) -> &'static str {
    match side {
        PositionSide::Long => "LONG",
        PositionSide::Short => "SHORT",
    }
}

fn same_size(a: &str, b: &str) -> bool {
    match (Dec::parse(a), Dec::parse(b)) {
        (Ok(a), Ok(b)) => a.eq_value(&b),
        _ => a == b,
    }
}

/// What changed between two syncs, one line each, in symbol order. It cannot tell an agent's
/// fill from a stop, a take-profit, a liquidation or a trade made by hand, so it says only what
/// happened to the position.
pub(super) fn position_changes(
    before: &PositionsSeen,
    after: &PositionsSeen,
    account: &str,
    exchange: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    let symbols: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for symbol in symbols {
        match (before.get(symbol), after.get(symbol)) {
            (None, Some((side, size))) => lines.push(format!(
                "{account} ({exchange}): opened {} {symbol}, size {size}",
                side_text(*side)
            )),
            (Some((side, _)), None) => lines.push(format!(
                "{account} ({exchange}): {} {symbol} closed",
                side_text(*side)
            )),
            (Some((was, _)), Some((side, size))) if was != side => lines.push(format!(
                "{account} ({exchange}): {} {symbol} closed, opened {} {symbol}, size {size}",
                side_text(*was),
                side_text(*side)
            )),
            (Some((_, was)), Some((side, size))) if !same_size(was, size) => {
                lines.push(format!(
                    "{account} ({exchange}): {} {symbol} size {was} → {size}",
                    side_text(*side)
                ));
            }
            _ => {}
        }
    }
    lines
}

fn notification_context(channel: &str) -> String {
    format!("notification-channel:{channel}")
}

fn parse_config(channel: &str, text: &str) -> Option<ChannelConfig> {
    let config: ChannelConfig = serde_json::from_str(text).ok()?;
    (config.channel() == channel).then_some(config)
}

impl Runtime {
    /// Sends `text` to every configured channel if the owner wants `kind`. Texts are prefixed so
    /// a shared chat shows where they came from.
    pub(super) fn notify(&mut self, kind: NotifyKind, text: &str) {
        if !self.notify_events().wants(kind) {
            return;
        }
        self.notifier.queue(format!("MochiPrep: {text}"));
    }

    fn notify_events(&self) -> NotifyEvents {
        get_setting::<NotifyEvents>(self.connection(), NOTIFY_EVENTS_SETTING)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// The configured channels' secrets, for redaction.
    pub(super) fn notification_secrets(&self) -> impl Iterator<Item = String> + '_ {
        self.notifier
            .channels
            .values()
            .flat_map(ChannelConfig::secrets)
    }

    /// Loads the plaintext channels at start, when no master password is set.
    pub(super) fn load_plain_notification_channels(
        &mut self,
    ) -> Result<(), mochi_store::StoreError> {
        for (channel, text) in mochi_store::notification_channels(self.connection())? {
            match parse_config(&channel, &text) {
                Some(config) => {
                    self.notifier.channels.insert(config.channel(), config);
                }
                None => tracing::warn!(%channel, "ignored an unreadable notification channel"),
            }
        }
        Ok(())
    }

    /// Every sealed channel, opened, for an unlock or for turning the password off. One that
    /// fails to open is skipped and reported, so a damaged row never blocks the unlock.
    pub(super) fn open_sealed_channels(&self, data_key: &DataKey) -> Vec<ChannelConfig> {
        let sealed = match mochi_store::sealed_notification_channels(self.connection()) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "could not read sealed notification channels");
                return Vec::new();
            }
        };
        sealed
            .into_iter()
            .filter_map(|(channel, value)| {
                let text = open(data_key, &value, &notification_context(&channel)).ok();
                let config = text.as_deref().and_then(|t| parse_config(&channel, t));
                if config.is_none() {
                    tracing::warn!(%channel, "could not open a sealed notification channel");
                }
                config
            })
            .collect()
    }

    /// Seals every plaintext channel, inside the caller's transaction (turning the password on).
    pub(super) fn seal_plain_channels(
        conn: &rusqlite::Connection,
        data_key: &DataKey,
        now: i64,
    ) -> Result<(), mochi_store::StoreError> {
        for (channel, text) in mochi_store::notification_channels(conn)? {
            let sealed = seal(data_key, &text, &notification_context(&channel));
            mochi_store::save_sealed_notification_channel(conn, &channel, &sealed, now)?;
        }
        Ok(())
    }

    /// Writes opened channels back as plaintext, inside the caller's transaction (turning the
    /// password off).
    pub(super) fn unseal_channels(
        conn: &rusqlite::Connection,
        channels: &[ChannelConfig],
        now: i64,
    ) -> Result<(), mochi_store::StoreError> {
        for config in channels {
            let text = serde_json::to_string(config)?;
            mochi_store::save_notification_channel(conn, config.channel(), &text, now)?;
        }
        Ok(())
    }

    pub(super) fn use_notification_channels(&mut self, channels: Vec<ChannelConfig>) {
        self.notifier.channels = channels.into_iter().map(|c| (c.channel(), c)).collect();
    }

    pub fn notification_settings(&self) -> Result<NotificationSettings, ApiError> {
        let locked = self.vault_status()? == VaultStatus::Locked;
        let mut discord = self.notifier.channels.contains_key(DISCORD);
        let mut telegram = self.notifier.channels.contains_key(TELEGRAM);
        if locked {
            // Saved but unreadable until the unlock: still shown as set up.
            let sealed = mochi_store::sealed_notification_channels(self.connection())
                .map_err(|e| self.api_error(e))?;
            discord |= sealed.iter().any(|(c, _)| c == DISCORD);
            telegram |= sealed.iter().any(|(c, _)| c == TELEGRAM);
        }
        let telegram_chat_id = match self.notifier.channels.get(TELEGRAM) {
            Some(ChannelConfig::Telegram { chat_id, .. }) => Some(chat_id.clone()),
            _ => None,
        };
        Ok(NotificationSettings {
            discord,
            telegram,
            telegram_chat_id,
            events: self.notify_events(),
            locked,
        })
    }

    pub fn set_notify_events(&mut self, events: NotifyEvents) -> Result<(), ApiError> {
        set_setting(self.connection(), NOTIFY_EVENTS_SETTING, &events)
            .map_err(|e| self.api_error(e))
    }

    /// Saves a channel, sealed if a master password is set. Refused while it is locked, since the
    /// config could not be sealed under it.
    pub fn save_notification_channel(&mut self, config: ChannelConfig) -> Result<(), ApiError> {
        let config = config.validate()?;
        let now = unix_ms();
        let text = serde_json::to_string(&config).map_err(|e| self.api_error(e))?;
        match self.vault_status()? {
            VaultStatus::Locked => {
                return Err(ApiError::bad_request(
                    "Unlock the master password before saving a notification channel",
                ))
            }
            VaultStatus::Unlocked => {
                let key = self
                    .data_key()
                    .ok_or_else(|| ApiError::bad_request("Unlock the master password first"))?;
                let sealed = seal(key, &text, &notification_context(config.channel()));
                mochi_store::save_sealed_notification_channel(
                    self.connection(),
                    config.channel(),
                    &sealed,
                    now,
                )
                .map_err(|e| self.api_error(e))?;
            }
            VaultStatus::Off => {
                mochi_store::save_notification_channel(
                    self.connection(),
                    config.channel(),
                    &text,
                    now,
                )
                .map_err(|e| self.api_error(e))?;
            }
        }
        self.notifier.channels.insert(config.channel(), config);
        Ok(())
    }

    pub fn delete_notification_channel(&mut self, channel: &str) -> Result<(), ApiError> {
        let channel = match channel {
            DISCORD => DISCORD,
            TELEGRAM => TELEGRAM,
            _ => return Err(ApiError::not_found("No such notification channel")),
        };
        mochi_store::delete_notification_channel(self.connection(), channel)
            .map_err(|e| self.api_error(e))?;
        self.notifier.channels.remove(channel);
        Ok(())
    }

    /// The configured channels, for a test message sent by the route.
    pub fn notification_channels(&self) -> Vec<ChannelConfig> {
        self.notifier.channels.values().cloned().collect()
    }

    /// Records messages instead of sending them. For tests.
    pub fn capture_notifications(&mut self) -> TestSink {
        let sink = TestSink::default();
        self.notifier.test_sink = Some(sink.clone());
        sink
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(entries: &[(&str, PositionSide, &str)]) -> PositionsSeen {
        entries
            .iter()
            .map(|(s, side, q)| (s.to_string(), (*side, q.to_string())))
            .collect()
    }

    #[test]
    fn position_changes_name_opens_closes_flips_and_resizes() {
        let before = seen(&[
            ("BTCUSDT", PositionSide::Long, "0.5"),
            ("ETHUSDT", PositionSide::Short, "2"),
            ("SOLUSDT", PositionSide::Long, "10"),
            ("XRPUSDT", PositionSide::Long, "100"),
        ]);
        let after = seen(&[
            ("BTCUSDT", PositionSide::Long, "0.50"),
            ("DOGEUSDT", PositionSide::Short, "300"),
            ("SOLUSDT", PositionSide::Short, "4"),
            ("XRPUSDT", PositionSide::Long, "60"),
        ]);
        assert_eq!(
            position_changes(&before, &after, "Main", "OKX"),
            vec![
                "Main (OKX): opened SHORT DOGEUSDT, size 300",
                "Main (OKX): SHORT ETHUSDT closed",
                "Main (OKX): LONG SOLUSDT closed, opened SHORT SOLUSDT, size 4",
                "Main (OKX): LONG XRPUSDT size 100 → 60",
            ]
        );
    }

    #[test]
    fn only_discord_webhooks_and_telegram_bots_are_accepted() {
        let discord = |url: &str| ChannelConfig::Discord { url: url.into() }.validate();
        assert!(discord("https://discord.com/api/webhooks/1/abc").is_ok());
        assert!(discord(" https://discordapp.com/api/webhooks/1/abc ").is_ok());
        for bad in [
            "http://discord.com/api/webhooks/1/abc",
            "https://evil.example/api/webhooks/1/abc",
            "https://discord.com.evil.example/api/webhooks/1",
            "https://discord.com/channels/1",
            "https://user:pw@discord.com/api/webhooks/1/abc",
            "https://discord.com:8443/api/webhooks/1/abc",
            "not a url",
        ] {
            assert!(discord(bad).is_err(), "{bad}");
        }
        let token = "123456:ABCdefGHIjklMNOpqrSTUvwxYZ0123456_-";
        let telegram = |token: &str, chat: &str| {
            ChannelConfig::Telegram {
                token: token.into(),
                chat_id: chat.into(),
            }
            .validate()
        };
        assert!(telegram(token, "12345").is_ok());
        assert!(telegram(token, "-100123").is_ok());
        assert!(telegram(token, "@my_channel").is_ok());
        assert!(telegram("123456:short", "1").is_err());
        assert!(telegram("abc:ABCdefGHIjklMNOpqrSTUvwxYZ0123456", "1").is_err());
        assert!(telegram(token, "@").is_err());
        assert!(telegram(token, "12a").is_err());
        assert!(telegram(&format!("{token}/x"), "1").is_err());
    }

    #[test]
    fn stored_configs_round_trip_and_never_cross_channels() {
        let discord = ChannelConfig::Discord {
            url: "https://discord.com/api/webhooks/1/abc".into(),
        };
        let text = serde_json::to_string(&discord).unwrap();
        assert_eq!(parse_config(DISCORD, &text), Some(discord));
        assert_eq!(parse_config(TELEGRAM, &text), None);
        let telegram = ChannelConfig::Telegram {
            token: "1:x".into(),
            chat_id: "5".into(),
        };
        let text = serde_json::to_string(&telegram).unwrap();
        assert_eq!(text, r#"{"token":"1:x","chatId":"5"}"#);
        assert_eq!(parse_config(TELEGRAM, &text), Some(telegram));
    }

    #[test]
    fn long_messages_are_cut_to_the_service_limit() {
        let text = "a".repeat(DISCORD_MAX + 5);
        let cut = truncate(&text, DISCORD_MAX);
        assert_eq!(cut.chars().count(), DISCORD_MAX);
        assert!(cut.ends_with('…'));
        assert_eq!(truncate("short", DISCORD_MAX), "short");
    }
}
