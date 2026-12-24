//! The lines on the wire. The core writes an [`Envelope`] per line to the plugin's stdin; the
//! plugin writes a [`Line`] per line to its stdout.
//!
//! The frames are generic so the integration protocol shares them; the defaults are the exchange
//! protocol's.

use std::collections::BTreeMap;

use mochi_domain::{Environment, FeedStatus, Quote, Timeframe};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::venue::{
    AlgoKind, AttachedRef, RejectKind, VenueCancelAlgo, VenueError, VenuePlaceAlgo, VenuePlaceOrder,
};

/// One request from the core. `id` pairs it with the plugin's [`Reply`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Envelope")]
pub struct Envelope<R = Request> {
    pub id: u64,
    #[serde(flatten)]
    pub request: R,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol_version: u32,
    },
    OpenSession {
        #[schemars(with = "String")]
        environment: Environment,
        credentials: BTreeMap<String, String>,
    },
    CloseSession {
        session: u64,
    },
    Venue {
        session: u64,
        // Boxed only to keep `Request` small; the wire form is the call itself.
        call: Box<VenueCall>,
    },
    FeedStart,
    FeedStop,
    Track {
        symbol: String,
    },
    Untrack {
        symbol: String,
    },
    Candles {
        symbol: String,
        #[schemars(with = "String")]
        timeframe: Timeframe,
        limit: usize,
    },
    ListInstruments {
        fresh: bool,
    },
    HistoryBars {
        symbol: String,
        start: i64,
        minutes: usize,
    },
    /// Sent only to a plugin whose manifest declares `feed.market_summary`.
    MarketSummary,
}

/// One call per async `VenueAdapter` method, with the same parameter names. The sync methods
/// (name, client ids, instrument id, page sizes) are answered from the manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum VenueCall {
    AccountConfig,
    Contract {
        symbol: String,
    },
    Balance,
    Positions,
    PositionsHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
    },
    ExecutionHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    RecentFills {
        symbol: String,
    },
    SetLeverage {
        symbol: String,
        leverage: u32,
    },
    PlaceOrder {
        order: VenuePlaceOrder,
    },
    GetOrder {
        symbol: String,
        client_order_id: String,
    },
    CancelOrder {
        symbol: String,
        client_order_id: String,
    },
    PlaceAlgo {
        algo: VenuePlaceAlgo,
    },
    PendingAlgos {
        kind: AlgoKind,
    },
    GetAlgo {
        client_algo_id: String,
        /// Sent only for an exchange whose attached legs have no client id of their own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attached: Option<AttachedRef>,
    },
    CancelAlgos {
        items: Vec<VenueCancelAlgo>,
    },
}

/// The plugin's answer to the [`Envelope`] with the same `id`. It has no `event` key: a line with
/// one is read as an event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Reply", extend("not" = { "required": ["event"] }))]
pub struct Reply<E = WireError> {
    pub id: u64,
    pub outcome: Outcome<E>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "Outcome")]
pub enum Outcome<E = WireError> {
    Ok(serde_json::Value),
    Err(E),
}

/// A plugin's failure. It converts to and from [`VenueError`], and carries a feed failure's
/// exact text, so the core shows what the exchange said.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireError {
    Rejection {
        code: String,
        message: String,
        display: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reject_kind: Option<RejectKind>,
    },
    Unknown {
        text: String,
    },
    Invalid {
        text: String,
    },
    Feed {
        text: String,
    },
    /// The plugin has no open session `session`: it was never opened, was closed, or its worker
    /// stopped. Nothing was done; the core opens a new session for its next call.
    NoSession {
        session: u64,
    },
}

impl From<VenueError> for WireError {
    fn from(error: VenueError) -> Self {
        match error {
            VenueError::Rejection {
                code,
                message,
                display,
                kind,
            } => WireError::Rejection {
                code,
                message,
                display,
                reject_kind: kind,
            },
            VenueError::Unknown(text) => WireError::Unknown { text },
            VenueError::Invalid(text) => WireError::Invalid { text },
        }
    }
}

/// A feed failure has no `VenueError` form, so it reads as `Unknown` with its text unchanged. A
/// missing session reads as `Invalid`: the call was not run.
impl From<WireError> for VenueError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Rejection {
                code,
                message,
                display,
                reject_kind,
            } => VenueError::Rejection {
                code,
                message,
                display,
                kind: reject_kind,
            },
            WireError::Unknown { text } | WireError::Feed { text } => VenueError::Unknown(text),
            WireError::Invalid { text } => VenueError::Invalid(text),
            WireError::NoSession { session } => {
                VenueError::Invalid(format!("No session {session}"))
            }
        }
    }
}

/// A line the plugin sends without being asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Quote(#[schemars(with = "serde_json::Value")] Quote),
    FeedStatus(#[schemars(with = "serde_json::Value")] FeedStatus),
    /// Progress of the `history_bars` request `id`, so its timeout counts from the last one.
    HistoryProgress {
        id: u64,
        minutes: usize,
    },
    /// The exchange's private stream says session `session`'s orders, positions or balance
    /// changed. It carries nothing else: the core answers it with a full sync over REST, sooner
    /// than its regular one, so what the account holds is still read only one way.
    AccountUpdate {
        session: u64,
    },
}

/// Everything a plugin writes. An object with an `event` key is an [`Event`], any other a
/// [`Reply`] (a `history_progress` event has an `id` too, so `event` decides).
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "Line")]
pub enum Line<V = Event, E = WireError> {
    Reply(Reply<E>),
    Event(V),
}

/// Decodes the chosen variant directly, so a malformed line reports that variant's own error
/// rather than serde's "did not match any variant". The error text can quote the line, which
/// comes from the plugin: redact it before logging.
impl<'de, V, E> Deserialize<'de> for Line<V, E>
where
    V: serde::de::DeserializeOwned,
    E: serde::de::DeserializeOwned,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        let is_event = match &value {
            serde_json::Value::Object(object) => object.contains_key("event"),
            _ => return Err(D::Error::custom("a plugin line must be a JSON object")),
        };
        if is_event {
            V::deserialize(value).map(Line::Event)
        } else {
            Reply::<E>::deserialize(value).map(Line::Reply)
        }
        .map_err(D::Error::custom)
    }
}
