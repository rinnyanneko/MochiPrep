//! The protocol between MochiPrep and an integration plugin, which carries notifications to a
//! chat platform. It shares the JSON Lines frames of [`crate::messages`] with the exchange
//! protocol and nothing else: its own version, manifest, requests, events and errors.
//!
//! A scope, request or event is added here together with the core code that enforces it, so a
//! plugin can never ask for something this build would not check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::messages::{Envelope, Line, Outcome, Reply};

/// Bumped on any change a plugin built for an older version could not read. Separate from the
/// exchange protocol's version.
pub const INTEGRATION_PROTOCOL_VERSION: u32 = 1;

pub type IntegrationEnvelope = Envelope<IntegrationRequest>;
pub type IntegrationReply = Reply<IntegrationError>;
pub type IntegrationOutcome = Outcome<IntegrationError>;
pub type IntegrationLine = Line<IntegrationEvent, IntegrationError>;

/// Marks a manifest as an integration's. It is required, and an exchange manifest has none, so
/// neither can be read as the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationKind {
    Integration,
}

/// What the owner lets a plugin do.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Receive notification cards for its destinations.
    Notify,
    /// Read accounts, positions, agents and charts.
    Read,
    /// Commands that only lower risk: pause, stop, disarm, dismiss.
    Act,
    /// Commands that move a position or add risk, each confirmed first.
    ActConfirmed,
    /// Message an agent.
    Instruct,
    /// Switch an agent between AUTO and SIGNAL.
    Settings,
}

/// What a [`ConfigField`] holds. Every value is a string on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    #[default]
    Text,
    /// A whole decimal number, such as `-5`.
    Number,
    /// `true` or `false`.
    Toggle,
    /// The `value` of one of the field's options.
    Select,
}

/// One choice of a [`FieldKind::Select`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
}

/// One value the owner fills in, such as a bot token. MochiPrep draws it and checks what is
/// typed; everything in it is shown as plain text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigField {
    pub name: String,
    pub label: String,
    /// Never shown again once saved, and masked in every text from the plugin. Only for text.
    pub secret: bool,
    #[serde(default, rename = "type", skip_serializing_if = "is_default")]
    pub kind: FieldKind,
    /// It may stay empty, and is then left out of `configure` unless it has a default. Only for
    /// text and numbers.
    #[serde(default, skip_serializing_if = "is_default")]
    pub optional: bool,
    /// Sent until the owner chooses. Required for a toggle and a select, not for a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Shown under the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// A heading above this field, for it and those after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// The choices of a select.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<FieldOption>,
    /// The least a number may be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    /// The most a number may be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Language (`zh-Hant`, `zh-Hans`, `ja`) to the English text to its translation.
pub type Translations = BTreeMap<String, BTreeMap<String, String>>;

/// What an integration plugin declares in its `hello` answer, and what its package signs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationManifest {
    pub kind: IntegrationKind,
    /// Lowercase, and never an exchange's id.
    pub id: String,
    pub name: String,
    pub version: String,
    /// [`INTEGRATION_PROTOCOL_VERSION`].
    pub protocol_version: u32,
    pub config_fields: Vec<ConfigField>,
    /// The labels, help, headings and option labels of `config_fields` in other languages. One
    /// without a translation is shown as it is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub translations: Translations,
    /// The hosts the plugin talks to, shown to the owner before they trust it.
    pub domains: Vec<String>,
    pub scopes: BTreeSet<Scope>,
    /// Filled in by the package; the plugin's own `hello` answer leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum IntegrationRequest {
    Hello {
        protocol_version: u32,
        /// What this core can do beyond protocol 1 as it first was, such as
        /// [`FEATURE_SUGGEST`]. An older core sends none.
        #[serde(default)]
        features: Vec<String>,
    },
    /// The owner's config values, and the user ids and chats they allow. Sent after every start
    /// and again whenever the owner changes any of it; it replaces what was sent before.
    Configure {
        config: BTreeMap<String, String>,
        users: Vec<String>,
        chats: Vec<String>,
        /// Commands anyone in a chat of `chats` may use, as MochiPrep names them (`chart` for the
        /// market alone, `chart_account` for a chart that names an account). Relay those from
        /// people not in `users` too: MochiPrep checks them again. A core from before this field
        /// sends none.
        #[serde(default)]
        open: Vec<String>,
    },
    /// Where the plugin can post: a list of [`Destination`].
    Destinations,
    Deliver {
        destination: String,
        delivery: CardDelivery,
        /// Who a ping mentions. Empty for [`CardDelivery::On`].
        users: Vec<String>,
        card: Card,
    },
    /// Answer a `command` or `press`, where it was given.
    Respond {
        /// The [`Origin::interaction`] it answers.
        interaction: String,
        answer: Answer,
    },
    /// Stop cleanly: the plugin answers, then exits.
    Shutdown,
}

/// Config values are secrets, so only their names are shown.
impl fmt::Debug for IntegrationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IntegrationRequest::Hello {
                protocol_version,
                features,
            } => f
                .debug_struct("Hello")
                .field("protocol_version", protocol_version)
                .field("features", features)
                .finish(),
            IntegrationRequest::Configure {
                config,
                users,
                chats,
                open,
            } => f
                .debug_struct("Configure")
                .field("config", &config.keys().collect::<Vec<_>>())
                .field("users", users)
                .field("chats", chats)
                .field("open", open)
                .finish(),
            IntegrationRequest::Destinations => f.write_str("Destinations"),
            IntegrationRequest::Deliver {
                destination,
                delivery,
                users,
                card,
            } => f
                .debug_struct("Deliver")
                .field("destination", destination)
                .field("delivery", delivery)
                .field("users", users)
                .field("card", card)
                .finish(),
            IntegrationRequest::Respond {
                interaction,
                answer,
            } => f
                .debug_struct("Respond")
                .field("interaction", interaction)
                .field("answer", answer)
                .finish(),
            IntegrationRequest::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// How loudly a card is delivered.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum CardDelivery {
    /// Mentions no one; silent in a private chat.
    On,
    /// Mentions the given users in a group or channel; sounds in a private chat.
    Ping,
}

/// One notification, for the plugin to lay out its platform's way. Every text is plain: the
/// plugin escapes it, and must not let a name in it mention anyone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Card {
    /// `0xRRGGBB`.
    pub color: u32,
    /// A mark saying how urgent it is, for a platform without colours.
    pub mark: String,
    pub title: String,
    pub fields: Vec<CardField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Unix milliseconds.
    pub at_ms: i64,
    /// What the reader can press, in order. A plugin that cannot show them
    /// cannot offer the commands that ask first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<Button>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Button {
    pub label: String,
    /// Sent back as it is in a `press`: at most 64 bytes, and opaque to the plugin.
    pub value: String,
}

/// The value may be a confirmation's code.
impl fmt::Debug for Button {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Button")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// What the core says to a `command` or `press`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    Card {
        card: Card,
        /// A PNG, base64.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<String>,
    },
    /// Not someone the owner allows, or not there. Say nothing about why, or nothing at all.
    Denied,
    /// What a `suggest` may be filled in with, best first. At most [`CHOICES_MAX`].
    Choices { choices: Vec<Choice> },
}

/// What the core can do beyond protocol 1 as it first was, named in `hello`.
pub const FEATURE_SUGGEST: &str = "suggest";
pub const CHOICES_MAX: usize = 25;
/// In characters.
pub const CHOICE_NAME_MAX: usize = 100;
/// In bytes.
pub const CHOICE_VALUE_MAX: usize = 100;

/// One thing a command's option can be: `name` is shown, `value` is filled in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Choice {
    pub name: String,
    pub value: String,
}

/// Whether `choices` is within what every platform shows.
pub fn choices_fit(choices: &[Choice]) -> bool {
    choices.len() <= CHOICES_MAX
        && choices.iter().all(|choice| {
            let name = choice.name.chars().count();
            (1..=CHOICE_NAME_MAX).contains(&name)
                && (1..=CHOICE_VALUE_MAX).contains(&choice.value.len())
        })
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Answer::Card { card, image } => f
                .debug_struct("Card")
                .field("card", card)
                .field("image_len", &image.as_ref().map(String::len))
                .finish(),
            Answer::Denied => f.write_str("Denied"),
            Answer::Choices { choices } => f
                .debug_struct("Choices")
                .field("count", &choices.len())
                .finish(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardField {
    pub name: String,
    pub value: String,
}

/// A place the plugin can post to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Destination {
    /// 1 to 64 printable ASCII characters without spaces, the same across restarts.
    pub id: String,
    pub name: String,
    /// A chat with one person.
    pub private: bool,
    /// What it can do. One that cannot post silently in a private chat leaves `on` out.
    pub deliveries: BTreeSet<CardDelivery>,
}

/// Who did something on the platform, where and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Origin {
    /// The plugin's id for it, never used twice: 1 to 128 printable ASCII characters without
    /// spaces. `respond` names it.
    pub interaction: String,
    /// The platform's id of the person, as the platform itself reports it.
    pub user: String,
    pub chat: String,
    /// A chat with that one person.
    pub private: bool,
    /// When the platform says it happened, in Unix milliseconds; not when the plugin read it.
    pub sent_at_ms: i64,
}

/// A line the plugin sends without being asked.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IntegrationEvent {
    /// The plugin's connection to its platform changed.
    Status {
        state: ConnectionState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Someone gave a command. Answered by one `respond`.
    Command {
        #[serde(flatten)]
        origin: Origin,
        /// The command's name, such as `status`.
        name: String,
        /// Everything after the name, as typed.
        #[serde(default)]
        args: String,
    },
    /// Someone pressed a button of a card. Answered by one `respond`.
    Press {
        #[serde(flatten)]
        origin: Origin,
        value: String,
    },
    /// Someone is filling in `option` of the command `name` and has typed `typed`. Answered by
    /// one `respond` with [`Answer::Choices`]. Send it only to a core whose `hello` named
    /// [`FEATURE_SUGGEST`].
    Suggest {
        #[serde(flatten)]
        origin: Origin,
        name: String,
        option: String,
        #[serde(default)]
        typed: String,
    },
}

/// What someone typed, and a confirmation's code, are shown as their lengths only.
impl fmt::Debug for IntegrationEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IntegrationEvent::Status { state, reason } => f
                .debug_struct("Status")
                .field("state", state)
                .field("reason", reason)
                .finish(),
            IntegrationEvent::Command { origin, name, args } => f
                .debug_struct("Command")
                .field("origin", origin)
                .field("name_len", &name.len())
                .field("args_len", &args.len())
                .finish(),
            IntegrationEvent::Press { origin, value } => f
                .debug_struct("Press")
                .field("origin", origin)
                .field("value_len", &value.len())
                .finish(),
            IntegrationEvent::Suggest {
                origin,
                name,
                option,
                typed,
            } => f
                .debug_struct("Suggest")
                .field("origin", origin)
                .field("name", name)
                .field("option", option)
                .field("typed_len", &typed.len())
                .finish(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connected,
    Reconnecting,
    /// The platform refused the config, such as a bad token. The plugin waits for a new one.
    Refused,
}

/// Why a request failed. The text is shown to the owner, so it never holds a config value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntegrationError {
    /// The platform said no.
    Refused { text: String },
    /// It may or may not have been done.
    Unknown { text: String },
    /// The plugin could not use the request; nothing was done.
    Invalid { text: String },
}

impl IntegrationError {
    pub fn text(&self) -> &str {
        match self {
            IntegrationError::Refused { text }
            | IntegrationError::Unknown { text }
            | IntegrationError::Invalid { text } => text,
        }
    }
}
