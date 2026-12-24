//! What the trading engine asks of an exchange, in neutral terms.
//!
//! Every row field is an `Option<VenueField>` that keeps the JSON kind of what the exchange sent,
//! because the engine reads the same field in more than one way (Node's `??`, truthiness, a
//! strict "is it a string" check, or a whole-value compare) and each way treats the kinds apart.
//! A field is in one of four states:
//!
//! - `None`: the key was absent.
//! - `Some(VenueField::Null)`: the key was JSON `null`.
//! - `Some(VenueField::Text(t))`: a JSON string, `""` included.
//! - `Some(VenueField::Scalar(t))`: a JSON number or bool, as the text `String(value)` gives
//!   (serde_json's number text, `true`, `false`).
//!
//! Read a field with [`nullish`] (`x ?? fallback`), [`strict`] (`typeof x === 'string'`),
//! [`truthy`] (`x || fallback`), [`js_number`] (`Number(x)`) or [`plain_number`]; compare two
//! fields with `==`, which keeps absent apart from null like comparing two JSON values. Money and
//! quantities stay text; the engine parses them with `Dec` where it needs a number.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use mochi_decimal::Dec;
use mochi_domain::jsnum::js_string_to_number;
use mochi_domain::OrderSide;

/// One present field of an exchange row. See the module doc for the four states. Decoding is
/// strict (see the `Deserialize` impl), because rows come from an untrusted plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(into = "VenueFieldRepr")]
#[schemars(with = "VenueFieldRepr")]
pub enum VenueField {
    Null,
    /// A JSON string.
    Text(String),
    /// A JSON number or bool, as its text.
    Scalar(String),
}

/// The wire form of [`VenueField`]: `{"null":true}`, `{"text":"…"}` or `{"scalar":"…"}`. An absent
/// field is left out of its row, so all four states and the exact number text survive. Only
/// writing goes through it; reading is [`VenueField`]'s own strict `Deserialize`.
#[doc(hidden)]
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum VenueFieldRepr {
    Null { null: bool },
    Text { text: String },
    Scalar { scalar: String },
}

impl From<VenueField> for VenueFieldRepr {
    fn from(field: VenueField) -> Self {
        match field {
            VenueField::Null => VenueFieldRepr::Null { null: true },
            VenueField::Text(text) => VenueFieldRepr::Text { text },
            VenueField::Scalar(scalar) => VenueFieldRepr::Scalar { scalar },
        }
    }
}

/// Exactly one key: `{"null":true}`, `{"text":"…"}` or `{"scalar":"…"}`. `{"null":false}`, an
/// unknown key or a second key is an error, so a malformed row never reads as some other state.
impl<'de> Deserialize<'de> for VenueField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(VenueFieldVisitor)
    }
}

struct VenueFieldVisitor;

const VENUE_FIELD_KEYS: &[&str] = &["null", "text", "scalar"];

impl<'de> serde::de::Visitor<'de> for VenueFieldVisitor {
    type Value = VenueField;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(r#"an object with one key: {"null":true}, {"text":…} or {"scalar":…}"#)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<VenueField, A::Error> {
        use serde::de::Error;
        let Some(key) = map.next_key::<String>()? else {
            return Err(A::Error::invalid_length(0, &self));
        };
        let field = match key.as_str() {
            "null" => match map.next_value::<bool>()? {
                true => VenueField::Null,
                false => return Err(A::Error::custom(r#""null" must be true"#)),
            },
            "text" => VenueField::Text(map.next_value()?),
            "scalar" => VenueField::Scalar(map.next_value()?),
            other => return Err(A::Error::unknown_field(other, VENUE_FIELD_KEYS)),
        };
        if map.next_key::<serde::de::IgnoredAny>()?.is_some() {
            return Err(A::Error::custom("a venue field has exactly one key"));
        }
        Ok(field)
    }
}

/// `x ?? fallback`: absent and null are `None`; a string, number or bool is its text.
pub fn nullish(field: &Option<VenueField>) -> Option<&str> {
    match field {
        Some(VenueField::Text(text) | VenueField::Scalar(text)) => Some(text),
        None | Some(VenueField::Null) => None,
    }
}

/// `x` only when it is a JSON string, like `Value::as_str`. A number or bool never matches.
pub fn strict(field: &Option<VenueField>) -> Option<&str> {
    match field {
        Some(VenueField::Text(text)) => Some(text),
        _ => None,
    }
}

/// `x || fallback`: absent, null, `""`, `0` and `false` are `None`.
pub fn truthy(field: &Option<VenueField>) -> Option<&str> {
    match field {
        Some(VenueField::Text(text)) if !text.is_empty() => Some(text),
        Some(VenueField::Scalar(text)) => {
            let falsy = text == "false" || text.parse::<f64>().is_ok_and(|n| n == 0.0);
            (!falsy).then_some(text.as_str())
        }
        _ => None,
    }
}

/// Node's `Number(x)`: absent is NaN, null is 0, a bool is 0 or 1.
pub fn js_number(field: &Option<VenueField>) -> f64 {
    match field {
        None => f64::NAN,
        Some(VenueField::Null) => 0.0,
        Some(VenueField::Text(text)) => js_string_to_number(text),
        Some(VenueField::Scalar(text)) => match text.as_str() {
            "true" => 1.0,
            "false" => 0.0,
            number => number.parse().unwrap_or(f64::NAN),
        },
    }
}

/// A truthy field that is a plain unsigned decimal (digits, optionally `.` and digits), as fixed
/// text. Anything else is `None`, so exchange text that is not a number never passes on.
pub fn plain_number(field: &Option<VenueField>) -> Option<String> {
    let text = truthy(field)?;
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || fraction.is_some_and(|f| !digits(f)) {
        return None;
    }
    Dec::parse(text).ok().map(|d| d.to_fixed())
}

/// Why an exchange call failed. The texts are the adapter's own (for OKX, the client's).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VenueError {
    /// The exchange answered and refused. Safe to treat as "did not happen".
    #[error("{display}")]
    Rejection {
        code: String,
        message: String,
        /// The text shown and stored for the refusal, e.g. `OKX 51000: Parameter error`.
        display: String,
        /// What the engine must do differently for this refusal, when anything.
        kind: Option<RejectKind>,
    },
    /// No usable answer. The request may or may not have taken effect, so never blindly retry a
    /// write: resolve it by lookup.
    #[error("{0}")]
    Unknown(String),
    /// A request refused before sending, or an answer that could not be read at all.
    #[error("{0}")]
    Invalid(String),
}

/// Refusals the engine treats apart from the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectKind {
    /// The trigger price is already on the wrong side of the market, so the algo would fire at
    /// once. The engine waits for a fresh quote instead of rejecting the leg.
    TriggerWouldFireNow,
    /// The exchange says the order or algo looked up does not exist.
    NotFound,
}

/// The pending-algo lists the engine reads: OKX's `conditional`, `oco` and `move_order_stop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlgoKind {
    Conditional,
    Oco,
    Trailing,
}

/// The algo kinds the engine places. It never places an OCO, so there is none here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VenueAlgoOrderType {
    Conditional,
    Trailing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VenueMarginMode {
    #[default]
    Isolated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VenueOrderType {
    Market,
    Limit,
}

/// What the connect checks need to know about the key and the account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueAccountConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The main account's uid when the key belongs to a sub-account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_uid: Option<String>,
    pub can_withdraw: bool,
    pub can_trade: bool,
    /// Net (one-way) position mode, the only one MochiPrep trades in.
    pub one_way_mode: bool,
    /// The account mode can trade perpetuals.
    pub account_mode_ok: bool,
    /// The key can move funds out of the account without withdrawing (a transfer permission).
    /// The core warns about it and still lets the key connect.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_transfer: bool,
    /// Why `account_mode_ok` is false, when the exchange has more than one reason. The core owns
    /// the refusal text; absent keeps the OKX "Spot mode" text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_mode_issue: Option<AccountModeIssue>,
    /// The exchange has no endpoint that reports this key's permissions (Binance Demo has no
    /// `/sapi`), so `can_withdraw`, `can_transfer` and `can_trade` were not read. Only a demo
    /// environment, whose funds are not real, may answer this; the core warns about it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub permissions_unverified: bool,
}

/// The account-mode problems the core has texts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountModeIssue {
    /// Not a unified trading account.
    NotUnified,
    /// The account-wide margin mode is not isolated.
    NotIsolatedMargin,
    /// Multi-Assets mode, where margin is shared across assets.
    MultiAssets,
    /// Portfolio margin.
    PortfolioMargin,
}

/// Which attached stop-loss or take-profit leg of an entry order to look up, for an exchange
/// whose legs have no client id of their own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedRef {
    pub symbol: String,
    /// The client id of the entry order the leg is attached to.
    pub parent_client_order_id: String,
    /// `sl` or `tp`.
    pub leg: String,
}

/// A contract's size and step as the exchange reports them; an absent field is the empty string.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueContract {
    pub contract_value: String,
    pub lot_size: String,
    /// The highest leverage the exchange allows on the contract, when it reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_leverage: Option<u32>,
    /// The maintenance margin rate as a decimal ratio string, when the exchange reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_margin_rate: Option<String>,
}

/// The USDT balance. OKX: one `details` entry of `account/balance`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueBalance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equity: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrealized_pnl: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_equity: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_balance: Option<VenueField>,
}

/// One open position. Sizes are contracts, signed in one-way mode.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenuePosition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidation_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leverage: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrealized_pnl: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_pnl: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin_mode: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_side: Option<VenueField>,
    /// The last trade that changed the position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<VenueField>,
}

/// One order, as a lookup by client id reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueOrder {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_order_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<VenueField>,
    /// Contracts filled so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filled_size: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_pnl: Option<VenueField>,
    /// The order's last trade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_ms: Option<VenueField>,
}

/// One algo (conditional, OCO or trailing) order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueAlgo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_algo_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_algo_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_type: Option<VenueField>,
    /// Contracts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_trigger_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_order_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_trigger_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_order_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_ratio: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_spread: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_price: Option<VenueField>,
    /// A trailing stop's current trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_trigger_price: Option<VenueField>,
    /// For an attached leg whose exchange gives it no client id: the entry order it hangs from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_client_order_id: Option<VenueField>,
    /// For an attached leg: `sl` or `tp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leg: Option<VenueField>,
}

/// One recent execution on an instrument, manual, liquidation and ADL fills included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueFill {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_order_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_side: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_type: Option<VenueField>,
    /// Contracts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_size: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_ms: Option<VenueField>,
    /// `buy` or `sell`. This and the rest are for an exchange with no closed-position records
    /// (`positions_history` empty): the alert of a close adds them up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<VenueField>,
    /// What this fill realized, before fees: zero when it opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_pnl: Option<VenueField>,
    /// Positive when paid, negative for a rebate. Left out when it was not charged in USDT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee: Option<VenueField>,
}

/// One execution from the account's longer history, paged by bill id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueBill {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bill_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_order_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_side: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_ms: Option<VenueField>,
}

/// One closed or partly closed position.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueClosedPosition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_id: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_pnl: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_type: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin_mode: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_side: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<VenueField>,
    /// `long` or `short`, only to show the row. Without it the core shows `direction`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<VenueField>,
    /// Contracts: the most the position held, or what this row closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_price: Option<VenueField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_price: Option<VenueField>,
    /// PnL before fees and funding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_pnl: Option<VenueField>,
    /// Positive when paid, negative for a rebate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fees_paid: Option<VenueField>,
    /// Positive when paid, negative when received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding_paid: Option<VenueField>,
}

/// One protective leg attached to an entry order. Fields are in the order the engine writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueAttachedAlgo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_algo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_trigger_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_order_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_trigger_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_order_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_spread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_price: Option<String>,
}

/// An order to place. Sizes and prices are decimal strings; the size is contracts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenuePlaceOrder {
    pub symbol: String,
    pub margin_mode: VenueMarginMode,
    #[schemars(with = "String")]
    pub side: OrderSide,
    pub order_type: VenueOrderType,
    pub size: String,
    /// Already in the exchange's form (`VenueAdapter::client_order_id`).
    pub client_order_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduce_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_algos: Option<Vec<VenueAttachedAlgo>>,
}

/// A protective algo order to place. One-way mode is required at connect, so there is no
/// position side.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenuePlaceAlgo {
    pub symbol: String,
    pub margin_mode: VenueMarginMode,
    #[schemars(with = "String")]
    pub side: OrderSide,
    /// Already in the exchange's form (`VenueAdapter::client_algo_id`).
    pub client_algo_id: String,
    pub size: String,
    /// Always true: a protective algo only ever closes.
    pub reduce_only: bool,
    pub order_type: VenueAlgoOrderType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_trigger_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_order_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_trigger_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp_order_price: Option<String>,
    /// Exactly one of `callback_ratio` / `callback_spread` for a trailing stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_spread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_price: Option<String>,
}

/// One algo order to cancel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VenueCancelAlgo {
    pub symbol: String,
    pub exchange_algo_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_display_their_text() {
        let rejection = VenueError::Rejection {
            code: "51000".into(),
            message: "Parameter error".into(),
            display: "OKX 51000: Parameter error".into(),
            kind: None,
        };
        assert_eq!(rejection.to_string(), "OKX 51000: Parameter error");
        assert_eq!(VenueError::Unknown("lost".into()).to_string(), "lost");
        assert_eq!(VenueError::Invalid("bad".into()).to_string(), "bad");
    }

    fn text(t: &str) -> Option<VenueField> {
        Some(VenueField::Text(t.into()))
    }

    fn scalar(t: &str) -> Option<VenueField> {
        Some(VenueField::Scalar(t.into()))
    }

    #[test]
    fn readers_follow_the_js_reads() {
        let null = Some(VenueField::Null);
        assert_eq!(nullish(&None), None);
        assert_eq!(nullish(&null), None);
        assert_eq!(nullish(&text("")), Some(""));
        assert_eq!(nullish(&scalar("7")), Some("7"));

        assert_eq!(strict(&null), None);
        assert_eq!(strict(&text("")), Some(""));
        assert_eq!(strict(&scalar("7")), None);
        assert_eq!(strict(&scalar("true")), None);

        assert_eq!(truthy(&text("")), None);
        assert_eq!(truthy(&text("0")), Some("0"));
        assert_eq!(truthy(&scalar("0")), None);
        assert_eq!(truthy(&scalar("-0.0")), None);
        assert_eq!(truthy(&scalar("false")), None);
        assert_eq!(truthy(&scalar("true")), Some("true"));
        assert_eq!(truthy(&scalar("1.5")), Some("1.5"));
        assert_eq!(truthy(&null), None);

        assert!(js_number(&None).is_nan());
        assert_eq!(js_number(&null), 0.0);
        assert_eq!(js_number(&text("")), 0.0);
        assert_eq!(js_number(&text(" 5 ")), 5.0);
        assert_eq!(js_number(&scalar("true")), 1.0);
        assert_eq!(js_number(&scalar("false")), 0.0);
        assert_eq!(js_number(&scalar("2.5")), 2.5);

        assert_eq!(plain_number(&text("1.50")).as_deref(), Some("1.5"));
        assert_eq!(plain_number(&scalar("3")).as_deref(), Some("3"));
        assert_eq!(plain_number(&text("-1")), None);
        assert_eq!(plain_number(&text("1e3")), None);
        assert_eq!(plain_number(&text("0")), Some("0".into()));
        assert_eq!(plain_number(&scalar("0")), None);
    }

    #[test]
    fn absent_and_null_compare_apart() {
        assert_ne!(None, Some(VenueField::Null));
        assert_ne!(text("7"), scalar("7"));
        assert_eq!(text("7"), text("7"));
    }
}
