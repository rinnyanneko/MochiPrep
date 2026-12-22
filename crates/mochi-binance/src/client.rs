//! The signed Binance USDⓈ-M REST client. One method per endpoint the adapter needs. Amounts stay
//! strings end to end: rows are parsed into structs of `String` fields, never `f64`. Binance
//! writes some amounts as JSON numbers (brackets, leverage); those are read back as the shortest
//! decimal text, never through arithmetic.

use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use mochi_exchange::venue::{RejectKind, VenueError};
use serde_json::{Number, Value};
use sha2::Sha256;
use zeroize::Zeroizing;

pub use mochi_exchange::venue::BoxFuture;

/// The signed-request transport is shared with every exchange client (`mochi_exchange::http`), so
/// the TLS, proxy, redirect and deadline settings live in one place.
pub use mochi_exchange::http::{HttpReply, HttpRequest, NetTransport, Transport, TIMEOUT_MS};

pub const FAPI_LIVE: &str = "https://fapi.binance.com";
pub const FAPI_DEMO: &str = "https://demo-fapi.binance.com";
/// The spot hosts answer the key's permissions (`/sapi`) and the account uid (`/api/v3`), which
/// the futures host has no endpoint for.
pub const SPOT_LIVE: &str = "https://api.binance.com";
pub const SPOT_DEMO: &str = "https://demo-api.binance.com";
/// Public market data for both environments (ruling 10): whether Demo prices match mainnet is
/// on the UNCONFIRMED list.
pub const PUBLIC_REST: &str = FAPI_LIVE;
/// The public WebSocket host; the feed adds `/public/stream` and `/market/stream`.
pub const PUBLIC_WS: &str = "wss://fstream.binance.com";
pub const RECV_WINDOW: &str = "5000";
/// The largest clock offset `sync_time` accepts: a year, in ms.
const MAX_CLOCK_OFFSET_MS: u64 = 365 * 86_400_000;
pub const API_KEY_HEADER: &str = "X-MBX-APIKEY";

/// "Order does not exist.": a lookup of an order or algo Binance does not find.
pub const ORDER_NOT_FOUND: i64 = -2013;
/// "Unknown order sent.": on a cancel, the order is not there to cancel.
pub const CANCEL_UNKNOWN: i64 = -2011;
/// A conditional order whose trigger the price has already passed. Nothing was accepted.
pub const TRIGGER_WOULD_FIRE_NOW: [i64; 2] = [-2021, -4142];
/// "No need to change margin type.": the pair already has the margin type asked for, which is
/// success. (`-4059`, "No need to change position side.", is about the position mode and says
/// nothing about the margin type, so it stays a refusal.)
pub const MARGIN_TYPE_UNCHANGED: i64 = -4046;
/// Binance refuses a stock or commodity order until the account owner has signed its TradFi
/// agreement. MochiPrep never signs it: it says where it is done.
pub const TRADFI_AGREEMENT_UNSIGNED: i64 = -4411;
/// Binance's own words for these say the execution status is unknown (a backend timeout, an
/// internal error, a disconnect), so they never read as a refusal.
pub const OUTCOME_UNKNOWN: [i64; 4] = [-1007, -1006, -1000, -1001];
/// "Server is currently overloaded": on a write it may or may not have been applied.
pub const OVERLOADED: i64 = -1008;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinanceEnv {
    Demo,
    Live,
}

impl BinanceEnv {
    pub fn futures_base(self) -> &'static str {
        match self {
            BinanceEnv::Demo => FAPI_DEMO,
            BinanceEnv::Live => FAPI_LIVE,
        }
    }

    pub fn spot_base(self) -> &'static str {
        match self {
            BinanceEnv::Demo => SPOT_DEMO,
            BinanceEnv::Live => SPOT_LIVE,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            BinanceEnv::Demo => "BINANCE_DEMO",
            BinanceEnv::Live => "BINANCE_LIVE",
        }
    }
}

/// A Binance HMAC API key. Both values are wiped when dropped and never show in `Debug`.
#[derive(Clone)]
pub struct Credentials {
    api_key: Zeroizing<String>,
    secret_key: Zeroizing<String>,
}

impl Credentials {
    pub fn new(api_key: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Credentials {
            api_key: Zeroizing::new(api_key.into()),
            secret_key: Zeroizing::new(secret_key.into()),
        }
    }

    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    pub fn secret_key(&self) -> &str {
        &self.secret_key
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BinanceError {
    /// Binance answered with a negative `code` and refused. Safe to treat as "did not happen".
    /// `kind` is set where the engine acts differently: not found, or a trigger already passed.
    #[error("Binance {code}: {msg}")]
    Rejection {
        code: i64,
        msg: String,
        kind: Option<RejectKind>,
    },
    /// No usable answer. The request may or may not have taken effect, so never resend a write:
    /// look it up.
    #[error("{0}")]
    Unknown(String),
    /// Refused before sending: the request was never signed or sent.
    #[error("{0}")]
    Invalid(String),
    /// A read answered with an HTTP error status and no Binance code. Kept apart so a caller can
    /// tell an endpoint the host does not serve (404: Binance documents `/sapi` only on the live
    /// spot host) from a lost answer. A write never ends here: it is `Unknown`.
    #[error("Binance returned HTTP {status}")]
    Http { status: u16 },
}

impl BinanceError {
    /// Binance says the order or algo looked up, or cancelled, does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            BinanceError::Rejection {
                kind: Some(RejectKind::NotFound),
                ..
            }
        )
    }

    pub fn is_trigger_would_fire(&self) -> bool {
        matches!(
            self,
            BinanceError::Rejection {
                kind: Some(RejectKind::TriggerWouldFireNow),
                ..
            }
        )
    }

    /// The host has no such endpoint: what the Demo spot host may answer for `/sapi`.
    pub fn is_missing_endpoint(&self) -> bool {
        matches!(self, BinanceError::Http { status: 404 })
    }

    fn is_margin_type_unchanged(&self) -> bool {
        matches!(self, BinanceError::Rejection { code, .. } if *code == MARGIN_TYPE_UNCHANGED)
    }
}

impl From<BinanceError> for VenueError {
    fn from(error: BinanceError) -> Self {
        let mut display = error.to_string();
        if matches!(
            error,
            BinanceError::Rejection {
                code: TRADFI_AGREEMENT_UNSIGNED,
                ..
            }
        ) {
            display = format!(
                "{}. Binance trades stock and commodity contracts only once you have signed its TradFi agreement: sign it on Binance yourself, then try again. MochiPrep never signs it for you.",
                display.trim_end_matches('.')
            );
        }
        match error {
            BinanceError::Rejection { code, msg, kind } => VenueError::Rejection {
                code: code.to_string(),
                message: msg,
                display,
                kind,
            },
            BinanceError::Unknown(text) => VenueError::Unknown(text),
            BinanceError::Invalid(text) => VenueError::Invalid(text),
            // Only reads end here; "could not read" is what the engine should make of it.
            BinanceError::Http { .. } => VenueError::Unknown(display),
        }
    }
}

// ---- signing --------------------------------------------------------------------------------

/// Lowercase hex HMAC-SHA256(secret, totalParams), where totalParams is the query string followed
/// by the request body, with no separator, exactly as sent.
pub fn sign(secret_key: &str, total_params: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .expect("HMAC takes a key of any length");
    mac.update(total_params.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn encode_query(params: &[(&str, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in params {
        serializer.append_pair(name, value);
    }
    serializer.finish()
}

// ---- rows -----------------------------------------------------------------------------------

/// A JSON number as decimal text. serde_json prints a float in its shortest round-trip form, which
/// for a decimal literal is the literal itself, except that very small or large values come out
/// with an exponent (`1e-5`); those are written out in full, since `Dec` reads no exponent.
fn number_text(number: &Number) -> String {
    let text = number.to_string();
    if text.contains(['e', 'E']) {
        expand_exponent(&text).unwrap_or(text)
    } else {
        text
    }
}

fn expand_exponent(text: &str) -> Option<String> {
    let (mantissa, exponent) = text.split_once(['e', 'E'])?;
    let exponent: i64 = exponent.parse().ok()?;
    if exponent.abs() > 400 {
        return None;
    }
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let point = i64::try_from(whole.len()).ok()? + exponent;
    let body = if point <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-point).ok()?))
    } else {
        let point = usize::try_from(point).ok()?;
        if point >= digits.len() {
            format!("{digits}{}", "0".repeat(point - digits.len()))
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    };
    Some(if negative { format!("-{body}") } else { body })
}

/// A field as text: strings as they are, numbers as decimal text, bools as `to_string`, anything
/// else empty.
fn txt(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number_text(number),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// An integer field when it is one (a number or a numeric string), `None` otherwise.
fn int_strict(row: &Value, key: &str) -> Option<i64> {
    match row.get(key) {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

fn int(row: &Value, key: &str) -> i64 {
    int_strict(row, key).unwrap_or(0)
}

fn flag(row: &Value, key: &str) -> bool {
    match row.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// A boolean the caller's safety depends on: absent or not a boolean is unreadable, never false.
fn flag_strict(row: &Value, key: &str) -> Result<bool, BinanceError> {
    row.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| BinanceError::Unknown(format!("Binance answered without a readable {key}")))
}

/// A successful answer that is not an array is unreadable, never an empty list: an empty list
/// would read as "no orders" or "no positions".
fn rows<T>(answer: &Value, parse: impl Fn(&Value) -> T) -> Result<Vec<T>, BinanceError> {
    answer
        .as_array()
        .map(|rows| rows.iter().map(parse).collect())
        .ok_or_else(|| BinanceError::Unknown("Binance answered without a readable list".into()))
}

/// Every row of a list answer through a parse that can find the row unreadable.
fn rows_strict<T>(
    answer: &Value,
    parse: impl Fn(&Value) -> Result<T, BinanceError>,
) -> Result<Vec<T>, BinanceError> {
    rows(answer, parse)?.into_iter().collect()
}

/// An order or algo answer without its id or state says nothing about the outcome: reading it as
/// id 0 or an empty state would be a guess, so it is `Unknown`, and a write is looked up.
fn require_identity(row: &Value, id: &str, state: &str) -> Result<(), BinanceError> {
    let has_id = int_strict(row, id).is_some_and(|id| id > 0);
    let has_state = row
        .get(state)
        .and_then(Value::as_str)
        .is_some_and(|state| !state.is_empty());
    if has_id && has_state {
        Ok(())
    } else {
        Err(BinanceError::Unknown(format!(
            "Binance answered without a readable {id} and {state}"
        )))
    }
}

/// `GET /sapi/v1/account/apiRestrictions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiRestrictions {
    pub ip_restrict: bool,
    pub create_time: i64,
    pub enable_reading: bool,
    pub enable_withdrawals: bool,
    pub enable_internal_transfer: bool,
    pub enable_margin: bool,
    pub enable_futures: bool,
    pub permits_universal_transfer: bool,
    pub enable_vanilla_options: bool,
    pub enable_spot_and_margin_trading: bool,
    pub enable_portfolio_margin_trading: bool,
}

impl ApiRestrictions {
    /// The four flags connect decides on must be readable booleans: a missing
    /// `enableWithdrawals` must never pass as "cannot withdraw".
    fn parse(answer: &Value) -> Result<Self, BinanceError> {
        Ok(ApiRestrictions {
            ip_restrict: flag(answer, "ipRestrict"),
            create_time: int(answer, "createTime"),
            enable_reading: flag(answer, "enableReading"),
            enable_withdrawals: flag_strict(answer, "enableWithdrawals")?,
            enable_internal_transfer: flag_strict(answer, "enableInternalTransfer")?,
            enable_margin: flag(answer, "enableMargin"),
            enable_futures: flag_strict(answer, "enableFutures")?,
            permits_universal_transfer: flag_strict(answer, "permitsUniversalTransfer")?,
            enable_vanilla_options: flag(answer, "enableVanillaOptions"),
            enable_spot_and_margin_trading: flag(answer, "enableSpotAndMarginTrading"),
            enable_portfolio_margin_trading: flag(answer, "enablePortfolioMarginTrading"),
        })
    }

    pub fn can_trade(&self) -> bool {
        self.enable_futures
    }

    pub fn can_withdraw(&self) -> bool {
        self.enable_withdrawals
    }

    /// Either permission that moves funds between accounts.
    pub fn can_transfer(&self) -> bool {
        self.enable_internal_transfer || self.permits_universal_transfer
    }
}

/// `GET /sapi/v1/account/info`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpotAccountInfo {
    pub vip_level: i64,
    pub is_margin_enabled: bool,
    pub is_future_enabled: bool,
    pub is_options_enabled: bool,
    pub is_portfolio_margin_retail_enabled: bool,
}

/// `GET /fapi/v1/symbolConfig`: the per-pair margin type and leverage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolConfig {
    pub symbol: String,
    /// `ISOLATED` or `CROSSED`.
    pub margin_type: String,
    pub is_auto_add_margin: bool,
    pub leverage: String,
    pub max_notional_value: String,
}

impl SymbolConfig {
    fn parse(row: &Value) -> Self {
        SymbolConfig {
            symbol: txt(row, "symbol"),
            margin_type: txt(row, "marginType"),
            is_auto_add_margin: flag(row, "isAutoAddMargin"),
            leverage: txt(row, "leverage"),
            max_notional_value: txt(row, "maxNotionalValue"),
        }
    }
}

/// One symbol of `GET /fapi/v1/exchangeInfo`, with the filters the adapter reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolSpec {
    pub symbol: String,
    pub pair: String,
    /// `PERPETUAL`, `CURRENT_QUARTER`, ...
    pub contract_type: String,
    /// `TRADING`, `SETTLING`, ...
    pub status: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub margin_asset: String,
    pub tick_size: String,
    pub min_price: String,
    pub max_price: String,
    pub step_size: String,
    pub min_qty: String,
    pub max_qty: String,
    pub market_step_size: String,
    pub market_min_qty: String,
    pub market_max_qty: String,
    pub min_notional: String,
}

impl SymbolSpec {
    fn parse(row: &Value) -> Self {
        let filter = |kind: &str| -> Value {
            row.get("filters")
                .and_then(Value::as_array)
                .and_then(|filters| {
                    filters
                        .iter()
                        .find(|filter| filter["filterType"].as_str() == Some(kind))
                })
                .cloned()
                .unwrap_or(Value::Null)
        };
        let price = filter("PRICE_FILTER");
        let lot = filter("LOT_SIZE");
        let market = filter("MARKET_LOT_SIZE");
        let notional = filter("MIN_NOTIONAL");
        SymbolSpec {
            symbol: txt(row, "symbol"),
            pair: txt(row, "pair"),
            contract_type: txt(row, "contractType"),
            status: txt(row, "status"),
            base_asset: txt(row, "baseAsset"),
            quote_asset: txt(row, "quoteAsset"),
            margin_asset: txt(row, "marginAsset"),
            tick_size: txt(&price, "tickSize"),
            min_price: txt(&price, "minPrice"),
            max_price: txt(&price, "maxPrice"),
            step_size: txt(&lot, "stepSize"),
            min_qty: txt(&lot, "minQty"),
            max_qty: txt(&lot, "maxQty"),
            market_step_size: txt(&market, "stepSize"),
            market_min_qty: txt(&market, "minQty"),
            market_max_qty: txt(&market, "maxQty"),
            min_notional: txt(&notional, "notional"),
        }
    }
}

/// One notional tier of `GET /fapi/v1/leverageBracket`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bracket {
    pub bracket: i64,
    /// The most leverage allowed in this tier.
    pub initial_leverage: i64,
    pub notional_cap: String,
    pub notional_floor: String,
    pub maint_margin_ratio: String,
    pub cum: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolBrackets {
    pub symbol: String,
    /// The account's multiple of the default tiers; empty when Binance sends none.
    pub notional_coef: String,
    /// Lowest tier first, as Binance lists them.
    pub brackets: Vec<Bracket>,
}

impl SymbolBrackets {
    fn parse(row: &Value) -> Self {
        let brackets = row
            .get("brackets")
            .and_then(Value::as_array)
            .map(|tiers| {
                tiers
                    .iter()
                    .map(|tier| Bracket {
                        bracket: int(tier, "bracket"),
                        initial_leverage: int(tier, "initialLeverage"),
                        notional_cap: txt(tier, "notionalCap"),
                        notional_floor: txt(tier, "notionalFloor"),
                        maint_margin_ratio: txt(tier, "maintMarginRatio"),
                        cum: txt(tier, "cum"),
                    })
                    .collect()
            })
            .unwrap_or_default();
        SymbolBrackets {
            symbol: txt(row, "symbol"),
            notional_coef: txt(row, "notionalCoef"),
            brackets,
        }
    }
}

/// One row of `GET /fapi/v1/fundingInfo`: only symbols whose funding was adjusted are listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FundingInfo {
    pub symbol: String,
    pub adjusted_funding_rate_cap: String,
    pub adjusted_funding_rate_floor: String,
    pub funding_interval_hours: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeverageAck {
    pub symbol: String,
    pub leverage: i64,
    pub max_notional_value: String,
}

/// An order, as `POST`, `GET` and `DELETE /fapi/v1/order` and `openOrders` answer it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderRow {
    pub order_id: i64,
    pub client_order_id: String,
    pub symbol: String,
    /// `NEW`, `PARTIALLY_FILLED`, `FILLED`, `CANCELED`, `EXPIRED`, `EXPIRED_IN_MATCH`,
    /// `REJECTED`.
    pub status: String,
    pub side: String,
    pub order_type: String,
    pub orig_type: String,
    pub price: String,
    pub avg_price: String,
    pub orig_qty: String,
    pub executed_qty: String,
    pub cum_quote: String,
    pub time_in_force: String,
    pub reduce_only: bool,
    pub close_position: bool,
    pub position_side: String,
    pub stop_price: String,
    pub working_type: String,
    /// Milliseconds; a `POST` answer carries only `updateTime`.
    pub time: i64,
    pub update_time: i64,
}

impl OrderRow {
    fn parse_strict(row: &Value) -> Result<Self, BinanceError> {
        require_identity(row, "orderId", "status")?;
        Ok(Self::parse(row))
    }

    fn parse(row: &Value) -> Self {
        OrderRow {
            order_id: int(row, "orderId"),
            client_order_id: txt(row, "clientOrderId"),
            symbol: txt(row, "symbol"),
            status: txt(row, "status"),
            side: txt(row, "side"),
            order_type: txt(row, "type"),
            orig_type: txt(row, "origType"),
            price: txt(row, "price"),
            avg_price: txt(row, "avgPrice"),
            orig_qty: txt(row, "origQty"),
            executed_qty: txt(row, "executedQty"),
            cum_quote: txt(row, "cumQuote"),
            time_in_force: txt(row, "timeInForce"),
            reduce_only: flag(row, "reduceOnly"),
            close_position: flag(row, "closePosition"),
            position_side: txt(row, "positionSide"),
            stop_price: txt(row, "stopPrice"),
            working_type: txt(row, "workingType"),
            time: int(row, "time"),
            update_time: int(row, "updateTime"),
        }
    }
}

/// A conditional (algo) order, as `/fapi/v1/algoOrder` and `openAlgoOrders` answer it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlgoRow {
    pub algo_id: i64,
    pub client_algo_id: String,
    pub algo_type: String,
    pub order_type: String,
    pub symbol: String,
    pub side: String,
    pub position_side: String,
    pub quantity: String,
    /// `NEW`, `TRIGGERING`, `TRIGGERED`, `FINISHED`, `CANCELED`, `EXPIRED`, `REJECTED`.
    pub algo_status: String,
    /// The order placed when the algo fired; empty before.
    pub actual_order_id: String,
    pub actual_price: String,
    pub actual_qty: String,
    pub trigger_price: String,
    pub price: String,
    pub activate_price: String,
    pub callback_rate: String,
    pub working_type: String,
    pub reduce_only: bool,
    pub close_position: bool,
    pub price_protect: bool,
    pub create_time: i64,
    pub update_time: i64,
    pub trigger_time: i64,
}

impl AlgoRow {
    fn parse_strict(row: &Value) -> Result<Self, BinanceError> {
        require_identity(row, "algoId", "algoStatus")?;
        Ok(Self::parse(row))
    }

    fn parse(row: &Value) -> Self {
        AlgoRow {
            algo_id: int(row, "algoId"),
            client_algo_id: txt(row, "clientAlgoId"),
            algo_type: txt(row, "algoType"),
            order_type: txt(row, "orderType"),
            symbol: txt(row, "symbol"),
            side: txt(row, "side"),
            position_side: txt(row, "positionSide"),
            quantity: txt(row, "quantity"),
            algo_status: txt(row, "algoStatus"),
            actual_order_id: txt(row, "actualOrderId"),
            actual_price: txt(row, "actualPrice"),
            actual_qty: txt(row, "actualQty"),
            trigger_price: txt(row, "triggerPrice"),
            price: txt(row, "price"),
            activate_price: txt(row, "activatePrice"),
            callback_rate: txt(row, "callbackRate"),
            working_type: txt(row, "workingType"),
            reduce_only: flag(row, "reduceOnly"),
            close_position: flag(row, "closePosition"),
            price_protect: flag(row, "priceProtect"),
            create_time: int(row, "createTime"),
            update_time: int(row, "updateTime"),
            trigger_time: int(row, "triggerTime"),
        }
    }
}

/// One fill of `GET /fapi/v1/userTrades`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trade {
    pub id: i64,
    pub order_id: i64,
    pub symbol: String,
    pub side: String,
    pub position_side: String,
    pub price: String,
    pub qty: String,
    pub quote_qty: String,
    pub realized_pnl: String,
    pub commission: String,
    pub commission_asset: String,
    pub buyer: bool,
    pub maker: bool,
    /// Milliseconds.
    pub time: i64,
}

impl Trade {
    fn parse(row: &Value) -> Self {
        Trade {
            id: int(row, "id"),
            order_id: int(row, "orderId"),
            symbol: txt(row, "symbol"),
            side: txt(row, "side"),
            position_side: txt(row, "positionSide"),
            price: txt(row, "price"),
            qty: txt(row, "qty"),
            quote_qty: txt(row, "quoteQty"),
            realized_pnl: txt(row, "realizedPnl"),
            commission: txt(row, "commission"),
            commission_asset: txt(row, "commissionAsset"),
            buyer: flag(row, "buyer"),
            maker: flag(row, "maker"),
            time: int(row, "time"),
        }
    }
}

/// One row of `GET /fapi/v3/positionRisk`. It carries no margin type: that is
/// [`SymbolConfig::margin_type`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PositionRisk {
    pub symbol: String,
    /// `BOTH` in one-way mode.
    pub position_side: String,
    /// Signed: negative is short.
    pub position_amt: String,
    pub entry_price: String,
    pub break_even_price: String,
    pub mark_price: String,
    pub un_realized_profit: String,
    pub liquidation_price: String,
    pub isolated_margin: String,
    pub notional: String,
    pub margin_asset: String,
    pub isolated_wallet: String,
    pub initial_margin: String,
    pub maint_margin: String,
    pub position_initial_margin: String,
    pub open_order_initial_margin: String,
    pub adl: i64,
    pub update_time: i64,
}

impl PositionRisk {
    fn parse(row: &Value) -> Self {
        PositionRisk {
            symbol: txt(row, "symbol"),
            position_side: txt(row, "positionSide"),
            position_amt: txt(row, "positionAmt"),
            entry_price: txt(row, "entryPrice"),
            break_even_price: txt(row, "breakEvenPrice"),
            mark_price: txt(row, "markPrice"),
            un_realized_profit: txt(row, "unRealizedProfit"),
            liquidation_price: txt(row, "liquidationPrice"),
            isolated_margin: txt(row, "isolatedMargin"),
            notional: txt(row, "notional"),
            margin_asset: txt(row, "marginAsset"),
            isolated_wallet: txt(row, "isolatedWallet"),
            initial_margin: txt(row, "initialMargin"),
            maint_margin: txt(row, "maintMargin"),
            position_initial_margin: txt(row, "positionInitialMargin"),
            open_order_initial_margin: txt(row, "openOrderInitialMargin"),
            adl: int(row, "adl"),
            update_time: int(row, "updateTime"),
        }
    }
}

/// One asset of `GET /fapi/v3/balance`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssetBalance {
    pub asset: String,
    pub balance: String,
    pub cross_wallet_balance: String,
    pub cross_un_pnl: String,
    pub available_balance: String,
    pub max_withdraw_amount: String,
    pub margin_available: bool,
    pub update_time: i64,
}

impl AssetBalance {
    fn parse(row: &Value) -> Self {
        AssetBalance {
            asset: txt(row, "asset"),
            balance: txt(row, "balance"),
            cross_wallet_balance: txt(row, "crossWalletBalance"),
            cross_un_pnl: txt(row, "crossUnPnl"),
            available_balance: txt(row, "availableBalance"),
            max_withdraw_amount: txt(row, "maxWithdrawAmount"),
            margin_available: flag(row, "marginAvailable"),
            update_time: int(row, "updateTime"),
        }
    }
}

// ---- requests -------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderType {
    Market,
    Limit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginType {
    Isolated,
    Crossed,
}

impl MarginType {
    pub fn as_str(self) -> &'static str {
        match self {
            MarginType::Isolated => "ISOLATED",
            MarginType::Crossed => "CROSSED",
        }
    }
}

/// `POST /fapi/v1/order` in one-way mode: `positionSide` is left at Binance's `BOTH`. A limit
/// order rests `GTC`. The answer is asked for as `RESULT`, so a market order's fill shows in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewOrder {
    pub symbol: String,
    pub side: Side,
    pub order_type: OrderType,
    pub quantity: String,
    /// Required for a limit order, never sent with a market one.
    pub price: Option<String>,
    pub reduce_only: bool,
    pub new_client_order_id: String,
}

impl NewOrder {
    pub fn market(symbol: &str, side: Side, quantity: &str, client_id: &str) -> Self {
        NewOrder {
            symbol: symbol.to_string(),
            side,
            order_type: OrderType::Market,
            quantity: quantity.to_string(),
            price: None,
            reduce_only: false,
            new_client_order_id: client_id.to_string(),
        }
    }

    pub fn limit(symbol: &str, side: Side, quantity: &str, price: &str, client_id: &str) -> Self {
        NewOrder {
            order_type: OrderType::Limit,
            price: Some(price.to_string()),
            ..NewOrder::market(symbol, side, quantity, client_id)
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("symbol", self.symbol.clone()),
            ("side", self.side.as_str().to_string()),
        ];
        match self.order_type {
            OrderType::Market => params.push(("type", "MARKET".into())),
            OrderType::Limit => {
                params.push(("type", "LIMIT".into()));
                params.push(("timeInForce", "GTC".into()));
            }
        }
        params.push(("quantity", self.quantity.clone()));
        if let Some(price) = &self.price {
            params.push(("price", price.clone()));
        }
        if self.reduce_only {
            params.push(("reduceOnly", "true".into()));
        }
        params.push(("newClientOrderId", self.new_client_order_id.clone()));
        params.push(("newOrderRespType", "RESULT".into()));
        params
    }
}

/// The conditional kinds the adapter sends (ruling 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlgoOrderType {
    StopMarket,
    TakeProfitMarket,
    TrailingStopMarket,
}

impl AlgoOrderType {
    pub fn as_str(self) -> &'static str {
        match self {
            AlgoOrderType::StopMarket => "STOP_MARKET",
            AlgoOrderType::TakeProfitMarket => "TAKE_PROFIT_MARKET",
            AlgoOrderType::TrailingStopMarket => "TRAILING_STOP_MARKET",
        }
    }
}

/// `POST /fapi/v1/algoOrder` with `algoType=CONDITIONAL`, as ruling 4 fixes it: always
/// `reduceOnly=true` with an explicit quantity (never `closePosition`), triggered by the last
/// price (`CONTRACT_PRICE`), `priceProtect` left at its default (false).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAlgo {
    pub symbol: String,
    pub side: Side,
    pub order_type: AlgoOrderType,
    pub quantity: String,
    /// Stop and take profit: the trigger. Not sent for a trailing stop.
    pub trigger_price: Option<String>,
    /// Trailing: where the trailing starts; absent starts it at once.
    pub activate_price: Option<String>,
    /// Trailing: the callback in percent (Binance's unit), e.g. `1` for 1%.
    pub callback_rate: Option<String>,
    pub client_algo_id: String,
}

impl NewAlgo {
    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("algoType", "CONDITIONAL".to_string()),
            ("symbol", self.symbol.clone()),
            ("side", self.side.as_str().to_string()),
            ("type", self.order_type.as_str().to_string()),
            ("quantity", self.quantity.clone()),
        ];
        if let Some(trigger) = &self.trigger_price {
            params.push(("triggerPrice", trigger.clone()));
        }
        if let Some(activate) = &self.activate_price {
            params.push(("activatePrice", activate.clone()));
        }
        if let Some(rate) = &self.callback_rate {
            params.push(("callbackRate", rate.clone()));
        }
        params.push(("workingType", "CONTRACT_PRICE".into()));
        params.push(("reduceOnly", "true".into()));
        params.push(("clientAlgoId", self.client_algo_id.clone()));
        params
    }
}

/// An order by Binance's id or by the client's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderRef<'a> {
    Id(i64),
    Client(&'a str),
}

/// Which fills `user_trades` reads. Binance refuses `fromId` together with a time window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeRange {
    /// Milliseconds, at most 7 days apart.
    Window { start: i64, end: i64 },
    /// Trades with `id >= from_id`, oldest first.
    FromId(i64),
}

// ---- the client -----------------------------------------------------------------------------

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn unix_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    Futures,
    Spot,
}

pub struct BinanceClient {
    env: BinanceEnv,
    credentials: Credentials,
    futures_base: String,
    spot_base: String,
    transport: Arc<dyn Transport>,
    clock: Clock,
    /// Added to the local clock: Binance's time minus ours, from [`BinanceClient::sync_time`].
    offset_ms: AtomicI64,
}

impl fmt::Debug for BinanceClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BinanceClient")
            .field("env", &self.env)
            .field("futures_base", &self.futures_base)
            .field("spot_base", &self.spot_base)
            .finish_non_exhaustive()
    }
}

impl BinanceClient {
    /// `transport` is `None` for the real network; tests pass the fake's.
    pub fn new(
        env: BinanceEnv,
        credentials: Credentials,
        transport: Option<Arc<dyn Transport>>,
    ) -> Self {
        BinanceClient {
            env,
            credentials,
            futures_base: env.futures_base().to_string(),
            spot_base: env.spot_base().to_string(),
            transport: transport.unwrap_or_else(|| Arc::new(NetTransport::new())),
            clock: Arc::new(unix_ms),
            offset_ms: AtomicI64::new(0),
        }
    }

    pub fn with_base_urls(mut self, futures: impl Into<String>, spot: impl Into<String>) -> Self {
        self.futures_base = futures.into();
        self.spot_base = spot.into();
        self
    }

    /// The clock that stamps and so signs each request, in Unix milliseconds. Tests fix it.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn env(&self) -> BinanceEnv {
        self.env
    }

    pub fn time_offset_ms(&self) -> i64 {
        self.offset_ms.load(Ordering::Relaxed)
    }

    pub fn set_time_offset_ms(&self, offset: i64) {
        self.offset_ms.store(offset, Ordering::Relaxed);
    }

    /// Reads Binance's clock and corrects every later timestamp by the measured offset (Binance
    /// refuses a timestamp ahead of its own clock or more than the receive window behind it).
    pub async fn sync_time(&self) -> Result<i64, BinanceError> {
        // Binance read its clock somewhere between our two readings: take the midpoint.
        let before = (self.clock)();
        let server = self.server_time().await?;
        let after = (self.clock)();
        // Checked throughout: a sample that cannot be represented, or that puts Binance's clock
        // a year or more from ours (no real clock is that far off, and such an offset could
        // overflow a later timestamp), is refused and the offset in use is kept.
        let unusable =
            || BinanceError::Unknown("Binance's time answer is not a usable time".into());
        let midpoint = before
            .checked_add(after.checked_sub(before).ok_or_else(unusable)? / 2)
            .ok_or_else(unusable)?;
        let offset = server
            .checked_sub(midpoint)
            .filter(|offset| offset.unsigned_abs() < MAX_CLOCK_OFFSET_MS)
            .ok_or_else(unusable)?;
        self.set_time_offset_ms(offset);
        Ok(offset)
    }

    fn base(&self, host: Host) -> &str {
        match host {
            Host::Futures => &self.futures_base,
            Host::Spot => &self.spot_base,
        }
    }

    async fn exchange(&self, request: HttpRequest) -> Result<Value, BinanceError> {
        let method = request.method;
        let reply = self.transport.send(request).await.map_err(|message| {
            BinanceError::Unknown(format!("No answer from Binance: {message}"))
        })?;
        read_answer(reply, method)
    }

    /// An unsigned market-data read on the futures host.
    async fn public(&self, path: &str, params: &[(&str, String)]) -> Result<Value, BinanceError> {
        let query = encode_query(params);
        let url = if query.is_empty() {
            format!("{}{path}", self.futures_base)
        } else {
            format!("{}{path}?{query}", self.futures_base)
        };
        self.exchange(HttpRequest {
            method: "GET",
            url,
            headers: Vec::new(),
            body: None,
        })
        .await
    }

    /// A signed request. `recvWindow` and `timestamp` are added, and the signature over exactly
    /// the bytes sent is appended last. A `GET` or `DELETE` carries everything in the query; a
    /// `POST` carries it as a form body with an empty query, so totalParams is the body alone.
    async fn signed(
        &self,
        method: &'static str,
        host: Host,
        path: &str,
        mut params: Vec<(&'static str, String)>,
    ) -> Result<Value, BinanceError> {
        // Refused before signing: a timestamp that does not fit is never wrapped and sent.
        let timestamp = (self.clock)()
            .checked_add(self.time_offset_ms())
            .filter(|timestamp| *timestamp > 0)
            .ok_or_else(|| {
                BinanceError::Invalid("The request time cannot be represented".into())
            })?;
        params.push(("recvWindow", RECV_WINDOW.to_string()));
        params.push(("timestamp", timestamp.to_string()));
        let total_params = encode_query(&params);
        let signature = sign(self.credentials.secret_key(), &total_params);
        let signed = format!("{total_params}&signature={signature}");
        let base = self.base(host);
        let mut headers = vec![(API_KEY_HEADER, self.credentials.api_key().to_string())];
        let (url, body) = if method == "POST" {
            headers.push((
                "Content-Type",
                "application/x-www-form-urlencoded".to_string(),
            ));
            (format!("{base}{path}"), Some(signed))
        } else {
            (format!("{base}{path}?{signed}"), None)
        };
        self.exchange(HttpRequest {
            method,
            url,
            headers,
            body,
        })
        .await
    }

    async fn get(
        &self,
        host: Host,
        path: &str,
        params: Vec<(&'static str, String)>,
    ) -> Result<Value, BinanceError> {
        self.signed("GET", host, path, params).await
    }

    async fn fapi_get(
        &self,
        path: &str,
        params: Vec<(&'static str, String)>,
    ) -> Result<Value, BinanceError> {
        self.get(Host::Futures, path, params).await
    }

    /// `POST` or `PUT /fapi/v1/listenKey`, sent with the API key header only and unsigned, as
    /// Binance documents it. The key it returns lets a reader see the account's updates on the
    /// user-data stream and nothing more.
    async fn listen_key_call(&self, method: &'static str) -> Result<Value, BinanceError> {
        self.exchange(HttpRequest {
            method,
            url: format!("{}/fapi/v1/listenKey", self.futures_base),
            headers: vec![(API_KEY_HEADER, self.credentials.api_key().to_string())],
            body: None,
        })
        .await
    }

    /// A listen key for the account's user-data stream (Binance returns the same one while it
    /// lives).
    pub async fn listen_key(&self) -> Result<String, BinanceError> {
        listen_key_in(&self.listen_key_call("POST").await?)
    }

    /// Keeps the account's listen key alive for another 60 minutes, and returns the key Binance
    /// extended: once the old one has lapsed, that can be a different key.
    pub async fn keep_listen_key(&self) -> Result<String, BinanceError> {
        listen_key_in(&self.listen_key_call("PUT").await?)
    }

    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    // ---- clock and key ----------------------------------------------------------------------

    /// `GET /fapi/v1/time`, Binance's clock in ms. Public: sent unsigned.
    pub async fn server_time(&self) -> Result<i64, BinanceError> {
        let answer = self.public("/fapi/v1/time", &[]).await?;
        // A clock reading of 0 would make every later timestamp wrong by decades.
        int_strict(&answer, "serverTime")
            .filter(|time| *time > 0)
            .ok_or_else(|| {
                BinanceError::Unknown("Binance's time answer carried no usable time".into())
            })
    }

    /// `GET /sapi/v1/account/apiRestrictions` on the spot host: what this key may do.
    pub async fn api_restrictions(&self) -> Result<ApiRestrictions, BinanceError> {
        let answer = self
            .get(Host::Spot, "/sapi/v1/account/apiRestrictions", Vec::new())
            .await?;
        ApiRestrictions::parse(&answer)
    }

    /// `GET /api/v3/account` on the spot host, for its `uid`: Binance futures has no uid field.
    /// A missing or zero uid is unreadable, never empty, so two accounts can never merge.
    pub async fn spot_account_uid(&self) -> Result<String, BinanceError> {
        let answer = self
            .get(
                Host::Spot,
                "/api/v3/account",
                vec![("omitZeroBalances", "true".into())],
            )
            .await?;
        int_strict(&answer, "uid")
            .filter(|uid| *uid > 0)
            .map(|uid| uid.to_string())
            .ok_or_else(|| BinanceError::Unknown("Binance answered without a readable uid".into()))
    }

    /// `GET /sapi/v1/account/info` on the spot host: whether Portfolio Margin is on. Connect
    /// refuses a Portfolio Margin account, so a missing flag is unreadable, never "off".
    pub async fn account_info_pm(&self) -> Result<SpotAccountInfo, BinanceError> {
        let answer = self
            .get(Host::Spot, "/sapi/v1/account/info", Vec::new())
            .await?;
        if !answer.is_object() {
            return Err(BinanceError::Unknown(
                "Binance answered without readable account info".into(),
            ));
        }
        Ok(SpotAccountInfo {
            vip_level: int(&answer, "vipLevel"),
            is_margin_enabled: flag(&answer, "isMarginEnabled"),
            is_future_enabled: flag(&answer, "isFutureEnabled"),
            is_options_enabled: flag(&answer, "isOptionsEnabled"),
            is_portfolio_margin_retail_enabled: flag_strict(
                &answer,
                "isPortfolioMarginRetailEnabled",
            )?,
        })
    }

    // ---- account modes ----------------------------------------------------------------------

    /// `GET /fapi/v1/positionSide/dual`: true is hedge mode.
    pub async fn position_mode(&self) -> Result<bool, BinanceError> {
        let answer = self
            .fapi_get("/fapi/v1/positionSide/dual", Vec::new())
            .await?;
        flag_strict(&answer, "dualSidePosition")
    }

    /// `GET /fapi/v1/multiAssetsMargin`: true is Multi-Assets Mode.
    pub async fn multi_assets(&self) -> Result<bool, BinanceError> {
        let answer = self
            .fapi_get("/fapi/v1/multiAssetsMargin", Vec::new())
            .await?;
        flag_strict(&answer, "multiAssetsMargin")
    }

    /// `GET /fapi/v1/symbolConfig`: one pair, or every pair when `symbol` is `None`.
    pub async fn symbol_config(
        &self,
        symbol: Option<&str>,
    ) -> Result<Vec<SymbolConfig>, BinanceError> {
        let params = symbol
            .map(|symbol| vec![("symbol", symbol.to_string())])
            .unwrap_or_default();
        let answer = self.fapi_get("/fapi/v1/symbolConfig", params).await?;
        rows(&answer, SymbolConfig::parse)
    }

    // ---- specs ------------------------------------------------------------------------------

    /// `GET /fapi/v1/exchangeInfo`, every symbol. Public: sent unsigned.
    pub async fn exchange_info(&self) -> Result<Vec<SymbolSpec>, BinanceError> {
        let answer = self.public("/fapi/v1/exchangeInfo", &[]).await?;
        let symbols = answer.get("symbols").cloned().unwrap_or(Value::Null);
        rows(&symbols, SymbolSpec::parse)
    }

    /// `GET /fapi/v1/leverageBracket`: per account (`notionalCoef`), so signed.
    pub async fn leverage_bracket(
        &self,
        symbol: Option<&str>,
    ) -> Result<Vec<SymbolBrackets>, BinanceError> {
        let params = symbol
            .map(|symbol| vec![("symbol", symbol.to_string())])
            .unwrap_or_default();
        let answer = self.fapi_get("/fapi/v1/leverageBracket", params).await?;
        // With a symbol Binance may answer the one object rather than a list of one.
        if answer.is_object() {
            return Ok(vec![SymbolBrackets::parse(&answer)]);
        }
        rows(&answer, SymbolBrackets::parse)
    }

    /// `GET /fapi/v1/fundingInfo`: only the symbols whose funding was adjusted. Public.
    pub async fn funding_info(&self) -> Result<Vec<FundingInfo>, BinanceError> {
        let answer = self.public("/fapi/v1/fundingInfo", &[]).await?;
        rows(&answer, |row| FundingInfo {
            symbol: txt(row, "symbol"),
            adjusted_funding_rate_cap: txt(row, "adjustedFundingRateCap"),
            adjusted_funding_rate_floor: txt(row, "adjustedFundingRateFloor"),
            funding_interval_hours: int(row, "fundingIntervalHours"),
        })
    }

    // ---- settings ---------------------------------------------------------------------------

    /// `POST /fapi/v1/marginType`. "No need to change" (`-4046`) means it already is, which is
    /// success; `-4047` (open orders) and `-4048` (a position) stay refusals.
    pub async fn set_margin_type(
        &self,
        symbol: &str,
        margin_type: MarginType,
    ) -> Result<(), BinanceError> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("marginType", margin_type.as_str().to_string()),
        ];
        match self
            .signed("POST", Host::Futures, "/fapi/v1/marginType", params)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.is_margin_type_unchanged() => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `POST /fapi/v1/leverage`.
    pub async fn set_leverage(
        &self,
        symbol: &str,
        leverage: u32,
    ) -> Result<LeverageAck, BinanceError> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("leverage", leverage.to_string()),
        ];
        let answer = self
            .signed("POST", Host::Futures, "/fapi/v1/leverage", params)
            .await?;
        let ack = LeverageAck {
            symbol: txt(&answer, "symbol"),
            leverage: int(&answer, "leverage"),
            max_notional_value: txt(&answer, "maxNotionalValue"),
        };
        // An answer that does not confirm this pair at this leverage confirms nothing: the
        // setting may or may not have been applied, so it is looked at again, never assumed.
        if ack.symbol != symbol || ack.leverage != i64::from(leverage) {
            return Err(BinanceError::Unknown(
                "Binance answered the leverage change without confirming it".into(),
            ));
        }
        Ok(ack)
    }

    // ---- orders -----------------------------------------------------------------------------

    /// `POST /fapi/v1/order`. A lost answer is `Unknown`: the order is found by its client id,
    /// never resent.
    pub async fn new_order(&self, order: &NewOrder) -> Result<OrderRow, BinanceError> {
        check_client_id(&order.new_client_order_id, "newClientOrderId")?;
        if order.quantity.is_empty() {
            return Err(BinanceError::Invalid("An order needs a quantity".into()));
        }
        if (order.order_type == OrderType::Limit) != order.price.is_some() {
            return Err(BinanceError::Invalid(
                "A limit order needs a price, and a market order takes none".into(),
            ));
        }
        let answer = self
            .signed("POST", Host::Futures, "/fapi/v1/order", order.params())
            .await?;
        OrderRow::parse_strict(&answer)
    }

    /// `GET /fapi/v1/order`. `-2013` is a not-found rejection: Binance forgets a cancelled or
    /// expired order without fills after 3 days, and every order after 90.
    pub async fn query_order(
        &self,
        symbol: &str,
        order: OrderRef<'_>,
    ) -> Result<OrderRow, BinanceError> {
        let params = order_params(symbol, order)?;
        let answer = self.fapi_get("/fapi/v1/order", params).await?;
        OrderRow::parse_strict(&answer)
    }

    /// `DELETE /fapi/v1/order`. `-2011` (unknown order) is a not-found rejection.
    pub async fn cancel_order(
        &self,
        symbol: &str,
        order: OrderRef<'_>,
    ) -> Result<OrderRow, BinanceError> {
        let params = order_params(symbol, order)?;
        let answer = self
            .signed("DELETE", Host::Futures, "/fapi/v1/order", params)
            .await?;
        OrderRow::parse_strict(&answer)
    }

    /// `GET /fapi/v1/openOrders`: one pair, or every pair when `symbol` is `None`.
    pub async fn open_orders(&self, symbol: Option<&str>) -> Result<Vec<OrderRow>, BinanceError> {
        let params = symbol
            .map(|symbol| vec![("symbol", symbol.to_string())])
            .unwrap_or_default();
        let answer = self.fapi_get("/fapi/v1/openOrders", params).await?;
        rows_strict(&answer, OrderRow::parse_strict)
    }

    // ---- algos ------------------------------------------------------------------------------

    /// `POST /fapi/v1/algoOrder`. `-2021` and `-4142` (the trigger has already passed) are
    /// trigger-would-fire rejections.
    pub async fn new_algo(&self, algo: &NewAlgo) -> Result<AlgoRow, BinanceError> {
        check_client_id(&algo.client_algo_id, "clientAlgoId")?;
        if algo.quantity.is_empty() {
            return Err(BinanceError::Invalid(
                "An algo order needs a quantity".into(),
            ));
        }
        let trailing = algo.order_type == AlgoOrderType::TrailingStopMarket;
        if trailing != algo.callback_rate.is_some() || trailing == algo.trigger_price.is_some() {
            return Err(BinanceError::Invalid(
                "A trailing stop needs a callback rate and no trigger; a stop or take profit a trigger".into(),
            ));
        }
        let answer = self
            .signed("POST", Host::Futures, "/fapi/v1/algoOrder", algo.params())
            .await?;
        AlgoRow::parse_strict(&answer)
    }

    /// `GET /fapi/v1/algoOrder`, with the same not-found rule as an order.
    pub async fn query_algo(&self, algo: OrderRef<'_>) -> Result<AlgoRow, BinanceError> {
        let params = algo_params(algo)?;
        let answer = self.fapi_get("/fapi/v1/algoOrder", params).await?;
        AlgoRow::parse_strict(&answer)
    }

    /// `GET /fapi/v1/openAlgoOrders`: algos not yet triggered.
    pub async fn open_algos(&self, symbol: Option<&str>) -> Result<Vec<AlgoRow>, BinanceError> {
        let mut params = vec![("algoType", "CONDITIONAL".to_string())];
        if let Some(symbol) = symbol {
            params.push(("symbol", symbol.to_string()));
        }
        let answer = self.fapi_get("/fapi/v1/openAlgoOrders", params).await?;
        rows_strict(&answer, AlgoRow::parse_strict)
    }

    /// `DELETE /fapi/v1/algoOrder`. `-2011` (unknown order) is a not-found rejection. Success
    /// is only an answer that names the algo asked for and, when it carries a code, code 200;
    /// any other answer is `Unknown`, and the caller looks the algo up.
    pub async fn cancel_algo(&self, algo: OrderRef<'_>) -> Result<(), BinanceError> {
        let params = algo_params(algo)?;
        let answer = self
            .signed("DELETE", Host::Futures, "/fapi/v1/algoOrder", params)
            .await?;
        let named = match algo {
            OrderRef::Id(id) => int_strict(&answer, "algoId") == Some(id),
            OrderRef::Client(id) => answer.get("clientAlgoId").and_then(Value::as_str) == Some(id),
        };
        let code_ok = answer
            .get("code")
            .is_none_or(|_| int_strict(&answer, "code") == Some(200));
        if named && code_ok {
            Ok(())
        } else {
            Err(BinanceError::Unknown(
                "Binance answered the algo cancel without confirming it".into(),
            ))
        }
    }

    // ---- account ----------------------------------------------------------------------------

    /// `GET /fapi/v1/userTrades` for one pair (Binance requires it), up to `limit` (≤ 1000).
    pub async fn user_trades(
        &self,
        symbol: &str,
        range: TradeRange,
        limit: u32,
    ) -> Result<Vec<Trade>, BinanceError> {
        let mut params = vec![("symbol", symbol.to_string())];
        match range {
            TradeRange::Window { start, end } => {
                params.push(("startTime", start.to_string()));
                params.push(("endTime", end.to_string()));
            }
            TradeRange::FromId(id) => params.push(("fromId", id.to_string())),
        }
        params.push(("limit", limit.clamp(1, 1000).to_string()));
        let answer = self.fapi_get("/fapi/v1/userTrades", params).await?;
        rows(&answer, Trade::parse)
    }

    /// `GET /fapi/v3/positionRisk`: pairs with a position or an open order.
    pub async fn position_risk(
        &self,
        symbol: Option<&str>,
    ) -> Result<Vec<PositionRisk>, BinanceError> {
        let params = symbol
            .map(|symbol| vec![("symbol", symbol.to_string())])
            .unwrap_or_default();
        let answer = self.fapi_get("/fapi/v3/positionRisk", params).await?;
        rows(&answer, PositionRisk::parse)
    }

    /// `GET /fapi/v3/balance`: every asset of the futures wallet.
    pub async fn balance(&self) -> Result<Vec<AssetBalance>, BinanceError> {
        let answer = self.fapi_get("/fapi/v3/balance", Vec::new()).await?;
        rows(&answer, AssetBalance::parse)
    }
}

fn order_params(
    symbol: &str,
    order: OrderRef<'_>,
) -> Result<Vec<(&'static str, String)>, BinanceError> {
    let mut params = vec![("symbol", symbol.to_string())];
    match order {
        OrderRef::Id(id) => params.push(("orderId", id.to_string())),
        OrderRef::Client(id) => {
            check_client_id(id, "origClientOrderId")?;
            params.push(("origClientOrderId", id.to_string()));
        }
    }
    Ok(params)
}

fn algo_params(algo: OrderRef<'_>) -> Result<Vec<(&'static str, String)>, BinanceError> {
    match algo {
        OrderRef::Id(id) => Ok(vec![("algoId", id.to_string())]),
        OrderRef::Client(id) => {
            check_client_id(id, "clientAlgoId")?;
            Ok(vec![("clientAlgoId", id.to_string())])
        }
    }
}

/// Binance's client ids: `^[\.A-Z\:/a-z0-9_-]{1,36}$`. Checked here so a bad id is never a
/// signed request.
fn check_client_id(id: &str, name: &str) -> Result<(), BinanceError> {
    let valid = !id.is_empty()
        && id.len() <= 36
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '/' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(BinanceError::Invalid(format!(
            "{name} must be 1 to 36 characters of letters, digits, '.', ':', '/', _ and -"
        )))
    }
}

/// Reads an answer (ruling 9). `Unknown`, never a refusal: HTTP 5xx and 408, the codes whose
/// execution status Binance calls unknown, an unreadable body, and on a write a rate limit
/// (429, 418) or `-1008` (overload), since Binance may or may not have applied it. Every other
/// negative `code` is a refusal; `-2013` (and `-2011` on a cancel) is a not-found, `-2021` and
/// `-4142` a trigger that would fire now.
fn listen_key_in(answer: &Value) -> Result<String, BinanceError> {
    answer
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .ok_or_else(|| BinanceError::Invalid("Binance sent no listen key".into()))
}

fn read_answer(reply: HttpReply, method: &str) -> Result<Value, BinanceError> {
    let status = reply.status;
    let write = method != "GET";
    if status >= 500 || status == 408 {
        return Err(BinanceError::Unknown(format!(
            "Binance returned HTTP {status}"
        )));
    }
    let text = String::from_utf8_lossy(&reply.body);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let json = serde_json::from_str::<Value>(text).ok();
    // A success can carry a non-negative `code` (`{"code": 200, "msg": "success"}`); only a
    // negative one is an error.
    let code = json
        .as_ref()
        .and_then(|json| int_strict(json, "code"))
        .filter(|code| *code < 0);
    if let Some(code) = code {
        let json = json.as_ref().expect("a code came from the JSON");
        let msg = match json.get("msg") {
            Some(Value::String(text)) if !text.is_empty() => text.clone(),
            _ => "Request refused".to_string(),
        };
        let rate_limited = status == 429 || status == 418 || code == OVERLOADED;
        if OUTCOME_UNKNOWN.contains(&code) || (write && rate_limited) {
            return Err(BinanceError::Unknown(format!("Binance {code}: {msg}")));
        }
        let kind = if code == ORDER_NOT_FOUND || (code == CANCEL_UNKNOWN && method == "DELETE") {
            Some(RejectKind::NotFound)
        } else if TRIGGER_WOULD_FIRE_NOW.contains(&code) {
            Some(RejectKind::TriggerWouldFireNow)
        } else {
            None
        };
        return Err(BinanceError::Rejection { code, msg, kind });
    }
    if !(200..300).contains(&status) {
        return Err(if write {
            BinanceError::Unknown(format!("Binance returned HTTP {status}"))
        } else {
            BinanceError::Http { status }
        });
    }
    json.ok_or_else(|| {
        BinanceError::Unknown(format!("Binance returned HTTP {status} without JSON"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponent_numbers_are_written_out() {
        for (text, plain) in [
            ("1e-5", "0.00001"),
            ("1.5e-5", "0.000015"),
            ("-2.5e-7", "-0.00000025"),
            ("1e21", "1000000000000000000000"),
            ("1.25e2", "125"),
            ("1.255e1", "12.55"),
        ] {
            assert_eq!(expand_exponent(text).as_deref(), Some(plain), "{text}");
        }
        for literal in ["0.0065", "0.00001", "50000", "0.0", "125"] {
            let Value::Number(number) = serde_json::from_str(literal).unwrap() else {
                panic!("{literal} is a number");
            };
            let text = number_text(&number);
            assert!(!text.contains('e'), "{literal} -> {text}");
            assert_eq!(
                mochi_decimal::Dec::parse(&text).unwrap().to_fixed(),
                mochi_decimal::Dec::parse(literal).unwrap().to_fixed()
            );
        }
    }
}
