//! Outside notifications: a Discord webhook or a Telegram bot the owner sets up, told when agents
//! pause, a sync is lost, a reconnect fails, or an exchange position opens, changes or closes. The
//! in-app toasts only reach someone looking at the page; these reach a phone. The same messages are
//! kept a while for the desktop launcher, which shows them as the system's own notifications.
//!
//! A channel's config holds a secret (the webhook URL, the bot token), so it is stored as an AI
//! key is: plaintext while no master password is set, only sealed once one is, and in memory only
//! after an unlock. The reasons in a message are redacted by its caller, as the toasts are, and it
//! never carries a channel's own config. Each channel sends from its own task and queue, so nothing holds up the
//! runtime and a slow or failing channel only delays or loses its own messages.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_decimal::Dec;
use mochi_domain::{PositionSide, PositionView, VaultStatus};
use mochi_store::{get_setting, set_setting};
use mochi_vault::{open, seal, DataKey};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::integrations::PluginDestination;
use super::notify_message::{Message, PositionChange, Wording};
use super::notify_routing::{Delivery, EventRoute, NotifyRouting, NOTIFY_ROUTING_SETTING};
use super::{unix_ms, Runtime};
use crate::error::ApiError;

/// Which events the owner wanted sent, before routing replaced these switches. Read only: it is
/// what an owner who never saved a routing gets (see `notify_routing`).
pub const NOTIFY_EVENTS_SETTING: &str = "notifications.events";
/// The app's language, position words and colours, for the messages (English until it sends them).
pub const NOTIFY_WORDING_SETTING: &str = "notifications.wording";
pub const DISCORD: &str = "discord";
pub const TELEGRAM: &str = "telegram";
/// Messages waiting to be sent, per channel. Past this, that channel's new ones are dropped: a
/// channel that cannot keep up must not grow memory without bound.
const QUEUE: usize = 64;
/// Desktop notifications kept for the launcher, which asks every few seconds.
const DESKTOP_KEPT: usize = 64;
/// Discord asks clients to identify themselves, and its edge may refuse a request without a
/// User-Agent; reqwest sends none of its own.
const USER_AGENT: &str = concat!("MochiPrep/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
const TELEGRAM_API: &str = "https://api.telegram.org";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    AgentPaused,
    SyncLost,
    ReconnectFailed,
    PositionChanged,
    SignalNew,
    IpRefused,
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

/// One channel's config, as stored (JSON) and as sent to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Names the channel only: the webhook URL and bot token are secrets, and a `{:?}` in a log or an
/// error must not print them.
impl std::fmt::Debug for ChannelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChannelConfig({})", self.channel())
    }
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
    /// The saved Telegram chat is a private one: a ping there rings instead of mentioning.
    pub telegram_private: bool,
    pub routing: NotifyRouting,
    /// A master password is set and not unlocked: saved channels cannot be read, so nothing is
    /// sent and none can be saved until it is.
    pub locked: bool,
    /// Channels saved but not readable even unlocked (a damaged row): nothing is sent to them,
    /// and they must be removed before the master password can be turned off.
    pub unreadable: Vec<&'static str>,
    /// Where the integration plugins can post.
    pub plugins: Vec<PluginDestination>,
}

/// A message on its way to one channel, as configured when it was queued.
struct Outgoing {
    channel: ChannelConfig,
    message: Message,
    delivery: Delivery,
    /// The user ids a ping mentions, for this channel's platform.
    pings: Vec<String>,
}

/// Replaces the HTTP sender, for tests: records `(channel, text)` instead of posting.
pub type TestSink = Arc<Mutex<Vec<(String, String)>>>;

/// A notification for the launcher to show, in the owner's words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DesktopNote {
    /// Counts from 1 since this backend started.
    pub seq: u64,
    pub title: String,
    pub body: String,
}

#[derive(Default)]
pub(super) struct Notifier {
    desktop: VecDeque<DesktopNote>,
    desktop_seq: u64,
    channels: BTreeMap<&'static str, ChannelConfig>,
    /// One sending task per channel, started on its first message.
    senders: BTreeMap<&'static str, mpsc::Sender<Outgoing>>,
    test_sink: Option<TestSink>,
}

impl Notifier {
    fn keep_for_desktop(&mut self, message: &Message) {
        self.desktop_seq += 1;
        if self.desktop.len() == DESKTOP_KEPT {
            self.desktop.pop_front();
        }
        self.desktop
            .push_back(desktop_note(self.desktop_seq, message));
    }

    fn queue(&mut self, message: &Message, route: &EventRoute, routing: &NotifyRouting) {
        if route.desktop == Delivery::On {
            self.keep_for_desktop(message);
        }
        let channels: Vec<_> = self
            .channels
            .values()
            .filter_map(|channel| {
                let (delivery, pings) = match channel {
                    ChannelConfig::Discord { .. } => (route.discord, &routing.ping_discord),
                    ChannelConfig::Telegram { .. } => (route.telegram, &routing.ping_telegram),
                };
                (delivery != Delivery::Off).then(|| (channel.clone(), delivery, pings.clone()))
            })
            .collect();
        if channels.is_empty() {
            return;
        }
        if let Some(sink) = &self.test_sink {
            let mut sink = sink.lock().unwrap_or_else(|e| e.into_inner());
            for (channel, _, _) in &channels {
                sink.push((channel.channel().to_string(), message.plain()));
            }
            return;
        }
        for (channel, delivery, pings) in channels {
            let name = channel.channel();
            let sender = self.senders.entry(name).or_insert_with(spawn_sender);
            let outgoing = Outgoing {
                channel,
                message: message.clone(),
                delivery,
                pings,
            };
            if sender.try_send(outgoing).is_err() {
                tracing::warn!(
                    channel = name,
                    "notification queue full; a notification was dropped"
                );
            }
        }
    }
}

fn desktop_note(seq: u64, message: &Message) -> DesktopNote {
    let (title, body) = message.desktop();
    DesktopNote { seq, title, body }
}

pub(super) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .use_preconfigured_tls((*mochi_market::news::tls_config()).clone())
        .no_proxy()
        .user_agent(USER_AGENT)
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
        while let Some(Outgoing {
            channel,
            message,
            delivery,
            pings,
        }) = receiver.recv().await
        {
            if let Err(reason) = deliver(&client, &channel, &message, delivery, &pings).await {
                tracing::warn!(channel = channel.channel(), %reason, "could not send a notification");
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
    message: &Message,
    delivery: Delivery,
    pings: &[String],
) -> Result<(), String> {
    let (url, body) = request_for(channel, message, delivery, pings);
    post(client, url, &body).await
}

/// Where a message to `channel` goes, and what is posted. A ping mentions exactly `pings`, or,
/// in a private Telegram chat, rings where an ordinary message arrives silently.
fn request_for(
    channel: &ChannelConfig,
    message: &Message,
    delivery: Delivery,
    pings: &[String],
) -> (String, serde_json::Value) {
    let ping = delivery == Delivery::Ping;
    match channel {
        ChannelConfig::Discord { url } => {
            let mut body = message.discord();
            if ping && !pings.is_empty() {
                let mentions: Vec<String> = pings.iter().map(|id| format!("<@{id}>")).collect();
                body["content"] = mentions.join(" ").into();
                // Names in the card stay unable to ping: only the listed users are allowed.
                body["allowed_mentions"] = serde_json::json!({ "parse": [], "users": pings });
            }
            (url.clone(), body)
        }
        ChannelConfig::Telegram { token, chat_id } => {
            let mut text = message.telegram_html();
            let private = telegram_private(chat_id);
            if ping && !private && !pings.is_empty() {
                let mentions: Vec<String> = pings
                    .iter()
                    .map(|id| format!("<a href=\"tg://user?id={id}\">🔔</a>"))
                    .collect();
                text = format!("{}\n{text}", mentions.join(" "));
            }
            let mut body = serde_json::json!({
                "chat_id": chat_id,
                "text": text,
                "parse_mode": "HTML",
                "disable_web_page_preview": true,
            });
            if private {
                body["disable_notification"] = (!ping).into();
            }
            (format!("{TELEGRAM_API}/bot{token}/sendMessage"), body)
        }
    }
}

/// The POST itself, apart from the channel's address so a test can aim it at a local server.
async fn post(
    client: &reqwest::Client,
    url: String,
    body: &serde_json::Value,
) -> Result<(), String> {
    let request = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    match request.send().await {
        Ok(response) if response.status().is_success() => {
            // Telegram answers `{"ok":false,...}` for a message it did not send; Discord's 204
            // has no body.
            let body = response.text().await.unwrap_or_default();
            let refused = serde_json::from_str::<serde_json::Value>(&body)
                .is_ok_and(|v| v.get("ok") == Some(&serde_json::Value::Bool(false)));
            if refused {
                Err("the service refused the message".into())
            } else {
                Ok(())
            }
        }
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

/// An open position as last synced, with what a message shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PositionSeen {
    pub(super) side: PositionSide,
    pub(super) quantity: String,
    pub(super) entry_price: String,
    pub(super) mark_price: Option<String>,
    pub(super) leverage: u32,
}

/// An exchange account's open positions by symbol.
pub(super) type PositionsSeen = BTreeMap<String, PositionSeen>;

pub(super) fn positions_seen(positions: &[PositionView]) -> PositionsSeen {
    positions
        .iter()
        .filter(|p| Dec::parse(&p.position.quantity).is_ok_and(|q| !q.is_zero()))
        .map(|p| {
            (
                p.position.symbol.clone(),
                PositionSeen {
                    side: p.position.side,
                    quantity: p.position.quantity.clone(),
                    entry_price: p.position.entry_price.clone(),
                    mark_price: p.mark_price.clone(),
                    leverage: p.position.leverage,
                },
            )
        })
        .collect()
}

fn same_size(a: &str, b: &str) -> bool {
    match (Dec::parse(a), Dec::parse(b)) {
        (Ok(a), Ok(b)) => a.eq_value(&b),
        _ => a == b,
    }
}

/// What changed between two syncs, one per symbol, in symbol order. It cannot tell an agent's
/// fill from a stop, a take-profit, a liquidation or a trade made by hand, so it says only what
/// happened to the position. A price that moved is no change.
pub(super) fn position_changes(
    before: &PositionsSeen,
    after: &PositionsSeen,
) -> Vec<(String, PositionChange)> {
    let symbols: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    symbols
        .into_iter()
        .filter_map(|symbol| {
            let change = match (before.get(symbol), after.get(symbol)) {
                (None, Some(now)) => PositionChange::Opened(now.clone()),
                (Some(was), None) => PositionChange::Closed(was.clone()),
                (Some(was), Some(now)) if was.side != now.side => PositionChange::Flipped {
                    was: was.side,
                    now: now.clone(),
                },
                (Some(was), Some(now)) if !same_size(&was.quantity, &now.quantity) => {
                    PositionChange::Resized {
                        was: was.quantity.clone(),
                        now: now.clone(),
                    }
                }
                _ => return None,
            };
            Some((symbol.clone(), change))
        })
        .collect()
}

/// A private chat's id is the person's own id, a positive number; groups and channels have
/// negative ids, and `@name` is a public channel.
pub(super) fn telegram_private(chat_id: &str) -> bool {
    chat_id.parse::<i64>().is_ok_and(|id| id > 0)
}

fn notification_context(channel: &str) -> String {
    format!("notification-channel:{channel}")
}

/// A stored config, checked again as when it was saved: the database file is not trusted to
/// hold only what this code wrote.
fn parse_config(channel: &str, text: &str) -> Option<ChannelConfig> {
    let config: ChannelConfig = serde_json::from_str(text).ok()?;
    (config.channel() == channel)
        .then_some(config)?
        .validate()
        .ok()
}

impl Runtime {
    /// Keeps a message for the desktop and sends it to every configured channel if the owner wants `kind`. `build` gets the
    /// words to write it in, and the time.
    pub(super) fn notify(
        &mut self,
        kind: NotifyKind,
        build: impl FnOnce(&Wording, i64) -> Message,
    ) {
        let routing = self.notify_routing();
        let route = routing.route(kind);
        if route.is_off() {
            return;
        }
        let message = build(&self.notify_wording(), unix_ms());
        self.notifier.queue(&message, route, &routing);
        self.notify_integrations(&message, &route.plugins);
    }

    /// The stored words, checked as when they were saved, or English.
    pub fn notify_wording(&self) -> Wording {
        self.saved_wording().unwrap_or_default()
    }

    fn saved_wording(&self) -> Option<Wording> {
        get_setting::<Wording>(self.connection(), NOTIFY_WORDING_SETTING)
            .ok()
            .flatten()
            .filter(Wording::is_valid)
    }

    /// Keeps the words and colours the app shows. With `only_if_unset` (a page that just opened,
    /// rather than a choice just made), words already kept stay: a second browser in another
    /// language must not change them by being opened.
    pub fn set_notify_wording(
        &mut self,
        wording: Wording,
        only_if_unset: bool,
    ) -> Result<(), ApiError> {
        if !wording.is_valid() {
            return Err(ApiError::bad_request(
                "The notification words or colours are not usable",
            ));
        }
        if only_if_unset && self.saved_wording().is_some() {
            return Ok(());
        }
        set_setting(self.connection(), NOTIFY_WORDING_SETTING, &wording)
            .map_err(|e| self.api_error(e))
    }

    /// The saved routing, or what the old event switches stand for. A stored routing is checked
    /// again (the database file is not trusted to hold only what this code wrote), but never
    /// against the Telegram chat: changing or locking the chat must not reset the owner's choices
    /// (see [`NotifyRouting::from_stored`]).
    pub fn notify_routing(&self) -> NotifyRouting {
        get_setting::<serde_json::Value>(self.connection(), NOTIFY_ROUTING_SETTING)
            .ok()
            .flatten()
            .and_then(NotifyRouting::from_stored)
            .unwrap_or_else(|| {
                let legacy = get_setting::<NotifyEvents>(self.connection(), NOTIFY_EVENTS_SETTING)
                    .ok()
                    .flatten();
                NotifyRouting::from_legacy_for(legacy, self.telegram_chat_private())
            })
    }

    pub fn set_notify_routing(&mut self, routing: NotifyRouting) -> Result<(), ApiError> {
        // Ids are needed only to ping a Telegram group. Without a Telegram chat a ping there goes
        // nowhere, and must not block saving the rest.
        let telegram_group =
            self.notifier.channels.contains_key(TELEGRAM) && !self.telegram_chat_private();
        let routing = routing.validate(!telegram_group)?;
        let saved = self.notify_routing();
        for (route, saved) in routing.routes().into_iter().zip(saved.routes()) {
            self.check_plugin_routes(&route.plugins, &saved.plugins)?;
        }
        set_setting(self.connection(), NOTIFY_ROUTING_SETTING, &routing)
            .map_err(|e| self.api_error(e))
    }

    /// Drops the saved routes to a removed plugin, so one installed later under the same id
    /// starts with none.
    pub(super) fn forget_plugin_routes(&self, plugin: &str) -> Result<(), ApiError> {
        let stored = get_setting::<serde_json::Value>(self.connection(), NOTIFY_ROUTING_SETTING)
            .ok()
            .flatten()
            .and_then(NotifyRouting::from_stored);
        let Some(routing) = stored else {
            return Ok(());
        };
        let kept = routing.clone().without_plugin(plugin);
        if kept == routing {
            return Ok(());
        }
        set_setting(self.connection(), NOTIFY_ROUTING_SETTING, &kept).map_err(|e| self.api_error(e))
    }

    /// The agent-paused event, for tests.
    #[cfg(feature = "test-seams")]
    pub fn notify_agent_paused(&mut self, agent: &str, reason: &str) {
        self.notify(NotifyKind::AgentPaused, |words, at| {
            Message::agent_paused(words, agent, reason, at)
        });
    }

    /// Whether the saved Telegram chat is a private chat with one person.
    fn telegram_chat_private(&self) -> bool {
        match self.notifier.channels.get(TELEGRAM) {
            Some(ChannelConfig::Telegram { chat_id, .. }) => telegram_private(chat_id),
            _ => false,
        }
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

    /// Every sealed channel, opened, for an unlock. One that fails to open is skipped and
    /// reported, so a damaged row never blocks the unlock.
    pub(super) fn open_sealed_channels(&self, data_key: &DataKey) -> Vec<ChannelConfig> {
        let (opened, failed) = self.try_open_sealed_channels(data_key);
        for channel in failed {
            tracing::warn!(%channel, "could not open a sealed notification channel");
        }
        opened
    }

    /// Every sealed channel, opened, for turning the password off. Turning it off deletes the
    /// sealed rows, so one that cannot be opened refuses it instead of being lost unseen, as a
    /// sealed AI key does.
    pub(super) fn open_all_sealed_channels(
        &self,
        data_key: &DataKey,
    ) -> Result<Vec<ChannelConfig>, ApiError> {
        let (opened, failed) = self.try_open_sealed_channels(data_key);
        match failed.first() {
            None => Ok(opened),
            Some(channel) => Err(ApiError::bad_request(format!(
                "The saved {channel} notification channel could not be opened. Delete it in \
                 Settings > Notifications before turning the master password off."
            ))),
        }
    }

    /// The channels that opened, and the names of those that did not (a read error counts as
    /// none opened, with the failure reported).
    fn try_open_sealed_channels(&self, data_key: &DataKey) -> (Vec<ChannelConfig>, Vec<String>) {
        let sealed = match mochi_store::sealed_notification_channels(self.connection()) {
            Ok(rows) => rows,
            Err(error) => {
                // A value that cannot even be read: every saved channel counts as unopened.
                tracing::warn!(%error, "could not read sealed notification channels");
                // If even the names cannot be read, one marker still refuses turning the
                // password off: unreadable storage must never pass for no channels.
                let names = mochi_store::saved_notification_channel_names(self.connection())
                    .ok()
                    .filter(|names| !names.is_empty())
                    .unwrap_or_else(|| vec!["notification".into()]);
                return (Vec::new(), names);
            }
        };
        let mut opened = Vec::new();
        let mut failed = Vec::new();
        for (channel, value) in sealed {
            let text = open(data_key, &value, &notification_context(&channel)).ok();
            match text.as_deref().and_then(|t| parse_config(&channel, t)) {
                Some(config) => opened.push(config),
                None => failed.push(channel),
            }
        }
        (opened, failed)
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
        // Every saved row counts as set up, read or not, so one that cannot be read can still
        // be seen and removed.
        let saved = mochi_store::saved_notification_channel_names(self.connection())
            .map_err(|e| self.api_error(e))?;
        let set_up = |channel: &str| {
            self.notifier.channels.contains_key(channel) || saved.iter().any(|c| c == channel)
        };
        let (discord, telegram) = (set_up(DISCORD), set_up(TELEGRAM));
        let unreadable = [(DISCORD, discord), (TELEGRAM, telegram)]
            .into_iter()
            .filter(|(channel, set)| {
                !locked && *set && !self.notifier.channels.contains_key(channel)
            })
            .map(|(channel, _)| channel)
            .collect();
        let telegram_chat_id = match self.notifier.channels.get(TELEGRAM) {
            Some(ChannelConfig::Telegram { chat_id, .. }) => Some(chat_id.clone()),
            _ => None,
        };
        Ok(NotificationSettings {
            discord,
            telegram,
            telegram_chat_id,
            telegram_private: self.telegram_chat_private(),
            routing: self.notify_routing(),
            locked,
            unreadable,
            plugins: self.plugin_destinations()?,
        })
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

    /// The kept desktop notifications after `after`, oldest first. Reading removes none, so a
    /// reader that missed an answer can ask again.
    pub fn desktop_notes(&self, after: u64) -> Vec<DesktopNote> {
        self.notifier
            .desktop
            .iter()
            .filter(|note| note.seq > after)
            .cloned()
            .collect()
    }

    /// The test notification, for the launcher to show at once. It is not kept.
    pub fn desktop_test_note(&self) -> DesktopNote {
        desktop_note(0, &Message::test(&self.notify_wording(), unix_ms()))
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

    /// Where an HTTP request's headers end.
    const HEAD_END: &str = "\r\n\r\n";

    /// One HTTP request read off a local socket, answered with `status` and no body.
    async fn serve_once(status: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        serve_once_with(status, "").await
    }

    /// One HTTP request read off a local socket, answered with `status` and `body`.
    async fn serve_once_with(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).to_string();
                if n == 0 {
                    break;
                }
                if let Some(end) = text.find(HEAD_END) {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if seen.len() >= end + HEAD_END.len() + length {
                        break;
                    }
                }
            }
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&seen).to_string()
        });
        (url, server)
    }

    #[test]
    fn the_desktop_keeps_only_the_latest_notes() {
        let mut notifier = Notifier::default();
        for n in 0..DESKTOP_KEPT + 3 {
            let name = format!("agent {n}");
            let routing = NotifyRouting::from_legacy(None);
            notifier.queue(
                &Message::agent_paused(&Wording::default(), &name, "", 0),
                &routing.agent_paused,
                &routing,
            );
        }
        assert_eq!(notifier.desktop.len(), DESKTOP_KEPT);
        assert_eq!(notifier.desktop.front().unwrap().seq, 4);
        assert_eq!(
            notifier.desktop.back().unwrap().seq,
            DESKTOP_KEPT as u64 + 3
        );
    }

    #[tokio::test]
    async fn a_post_identifies_itself_and_sends_json() {
        let (url, server) = serve_once("204 No Content").await;
        let channel = ChannelConfig::Discord {
            url: "https://discord.com/api/webhooks/1/abc".into(),
        };
        let message = Message::agent_paused(&Wording::default(), "Scout", "no key", 0);
        let (_, body) = request_for(&channel, &message, Delivery::On, &[]);
        assert_eq!(post(&client(), url, &body).await, Ok(()));
        let request = server.await.unwrap();
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains(&format!("user-agent: {}", USER_AGENT.to_ascii_lowercase())));
        assert!(lower.contains("content-type: application/json"));
        let json = &request[request.find(HEAD_END).unwrap() + HEAD_END.len()..];
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(json["embeds"][0]["title"], "Agent paused");
        assert_eq!(json["allowed_mentions"]["parse"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_refused_post_names_only_the_status() {
        let (url, server) = serve_once("403 Forbidden").await;
        let error = post(&client(), url.clone(), &serde_json::json!({}))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(error, "HTTP 403");
        assert!(!error.contains(&url));
    }

    #[tokio::test]
    async fn an_ok_false_answer_is_a_failure() {
        let (url, server) = serve_once_with("200 OK", r#"{"ok":false,"error_code":400}"#).await;
        let error = post(&client(), url, &serde_json::json!({}))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(error, "the service refused the message");
        let (url, server) = serve_once_with("200 OK", r#"{"ok":true,"result":{}}"#).await;
        assert_eq!(post(&client(), url, &serde_json::json!({})).await, Ok(()));
        server.await.unwrap();
    }

    #[test]
    fn telegram_posts_to_its_bot_and_debug_hides_secrets() {
        let channel = ChannelConfig::Telegram {
            token: "123:secret-token".into(),
            chat_id: "-100".into(),
        };
        let (url, body) = request_for(
            &channel,
            &Message::test(&Wording::default(), 0),
            Delivery::On,
            &[],
        );
        assert_eq!(
            url,
            "https://api.telegram.org/bot123:secret-token/sendMessage"
        );
        assert_eq!(body["chat_id"], "-100");
        assert_eq!(body["parse_mode"], "HTML");
        assert_eq!(format!("{channel:?}"), "ChannelConfig(telegram)");
        let discord = ChannelConfig::Discord {
            url: "https://discord.com/api/webhooks/1/abc".into(),
        };
        assert!(!format!("{discord:?}").contains("webhooks"));
    }

    /// A stored config is checked again on load: a row edited to point elsewhere is ignored.
    #[test]
    fn stored_configs_are_validated_again() {
        let elsewhere = r#"{"url":"https://example.com/api/webhooks/1/abc"}"#;
        assert_eq!(parse_config(DISCORD, elsewhere), None);
        let good = r#"{"url":"https://discord.com/api/webhooks/1/abc"}"#;
        assert!(parse_config(DISCORD, good).is_some());
    }

    fn position(side: PositionSide, quantity: &str, mark: &str) -> PositionSeen {
        PositionSeen {
            side,
            quantity: quantity.into(),
            entry_price: "100".into(),
            mark_price: Some(mark.into()),
            leverage: 5,
        }
    }

    #[test]
    fn position_changes_name_opens_closes_flips_and_resizes() {
        use PositionSide::{Long, Short};
        let seen = |entries: Vec<(&str, PositionSeen)>| -> PositionsSeen {
            entries.into_iter().map(|(s, p)| (s.into(), p)).collect()
        };
        let before = seen(vec![
            ("BTCUSDT", position(Long, "0.5", "100")),
            ("ETHUSDT", position(Short, "2", "100")),
            ("SOLUSDT", position(Long, "10", "100")),
            ("XRPUSDT", position(Long, "100", "100")),
        ]);
        let after = seen(vec![
            // The same size written differently, at another price: no change.
            ("BTCUSDT", position(Long, "0.50", "101")),
            ("DOGEUSDT", position(Short, "300", "100")),
            ("SOLUSDT", position(Short, "4", "100")),
            ("XRPUSDT", position(Long, "60", "100")),
        ]);
        let expected = [
            (
                "DOGEUSDT",
                PositionChange::Opened(position(Short, "300", "100")),
            ),
            (
                "ETHUSDT",
                PositionChange::Closed(position(Short, "2", "100")),
            ),
            (
                "SOLUSDT",
                PositionChange::Flipped {
                    was: Long,
                    now: position(Short, "4", "100"),
                },
            ),
            (
                "XRPUSDT",
                PositionChange::Resized {
                    was: "100".into(),
                    now: position(Long, "60", "100"),
                },
            ),
        ];
        assert_eq!(
            position_changes(&before, &after),
            expected.map(|(symbol, change)| (symbol.to_string(), change))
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
            token: "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            chat_id: "5".into(),
        };
        let text = serde_json::to_string(&telegram).unwrap();
        assert_eq!(
            text,
            r#"{"token":"1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","chatId":"5"}"#
        );
        assert_eq!(parse_config(TELEGRAM, &text), Some(telegram));
    }

    const TOKEN: &str = "123456:ABCdefGHIjklMNOpqrSTUvwxYZ0123456_-";

    #[test]
    fn discord_ping_keeps_parse_empty() {
        let ch = ChannelConfig::Discord {
            url: "https://discord.com/api/webhooks/1/abc".into(),
        };
        let msg = Message::agent_paused(&Wording::default(), "@everyone <@999>", "x", 0);
        let (_, body) = request_for(&ch, &msg, Delivery::Ping, &["111".into(), "222".into()]);
        assert_eq!(body["content"], "<@111> <@222>");
        assert_eq!(
            body["allowed_mentions"],
            serde_json::json!({ "parse": [], "users": ["111", "222"] })
        );
        let (_, plain) = request_for(&ch, &msg, Delivery::On, &["111".into()]);
        assert!(plain.get("content").is_none());
        assert_eq!(
            plain["allowed_mentions"],
            serde_json::json!({ "parse": [] })
        );
    }

    #[test]
    fn telegram_private_chat_on_is_silent_and_ping_rings() {
        let ch = ChannelConfig::Telegram {
            token: TOKEN.into(),
            chat_id: "123456".into(),
        };
        let msg = Message::test(&Wording::default(), 0);
        let (_, on) = request_for(&ch, &msg, Delivery::On, &[]);
        assert_eq!(on["disable_notification"], true);
        let (_, ping) = request_for(&ch, &msg, Delivery::Ping, &[]);
        assert_eq!(ping["disable_notification"], false);
    }

    #[test]
    fn telegram_group_ping_mentions_by_id() {
        let ch = ChannelConfig::Telegram {
            token: TOKEN.into(),
            chat_id: "-1001234".into(),
        };
        let msg = Message::test(&Wording::default(), 0);
        let (_, ping) = request_for(&ch, &msg, Delivery::Ping, &["42".into()]);
        assert!(ping["text"]
            .as_str()
            .unwrap()
            .starts_with("<a href=\"tg://user?id=42\">🔔</a>"));
        let (_, on) = request_for(&ch, &msg, Delivery::On, &["42".into()]);
        assert!(!on["text"].as_str().unwrap().contains("tg://user"));
        assert!(on.get("disable_notification").is_none());
    }

    #[test]
    fn telegram_group_ids_are_not_private() {
        for id in ["-5", "-1001234", "@my_channel", "0"] {
            assert!(!telegram_private(id), "{id}");
        }
        assert!(telegram_private("123456"));
    }
}
