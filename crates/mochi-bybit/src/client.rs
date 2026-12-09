//! The signed Bybit V5 REST client. One method per endpoint the adapter needs. Amounts stay
//! strings end to end: Bybit sends every number as a string, and rows are parsed into structs of
//! `String` fields, never `f64`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use mochi_exchange::venue::{RejectKind, VenueError};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use zeroize::Zeroizing;

pub use mochi_exchange::venue::BoxFuture;

pub const BYBIT_LIVE: &str = "https://api.bybit.com";
pub const BYBIT_DEMO: &str = "https://api-demo.bybit.com";
/// Bybit says demo public data is mainnet's, so both environments read these.
pub const PUBLIC_REST: &str = "https://api.bybit.com";
pub const PUBLIC_WS_LINEAR: &str = "wss://stream.bybit.com/v5/public/linear";
pub const RECV_WINDOW: &str = "5000";
pub const CATEGORY: &str = "linear";
/// Bybit's `retCode` for "Order does not exist".
pub const ORDER_NOT_FOUND: i64 = 110001;
/// Bybit's `retCode`s for a conditional order whose trigger the price has already passed:
/// `110092` (expected rising) and `110093` (expected falling). Nothing was accepted, as with
/// OKX's codes for the same refusal.
pub const TRIGGER_WOULD_FIRE_NOW: [i64; 2] = [110092, 110093];
/// "Leverage not modified": the leverage already is what was asked for, which is success.
pub const LEVERAGE_NOT_MODIFIED: i64 = 110043;
/// The most orders one `cancel-batch` takes for linear.
pub const CANCEL_BATCH_MAX: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BybitEnv {
    Demo,
    Live,
}

impl BybitEnv {
    pub fn rest_base(self) -> &'static str {
        match self {
            BybitEnv::Demo => BYBIT_DEMO,
            BybitEnv::Live => BYBIT_LIVE,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            BybitEnv::Demo => "BYBIT_DEMO",
            BybitEnv::Live => "BYBIT_LIVE",
        }
    }
}

/// A Bybit API key. Both values are wiped when dropped and never show in `Debug`.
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
pub enum BybitError {
    /// Bybit answered and refused. Safe to treat as "did not happen".
    #[error("Bybit {code}: {msg}")]
    Rejection { code: i64, msg: String },
    /// No usable answer. The request may or may not have taken effect, so never resend a write:
    /// look it up.
    #[error("{0}")]
    Unknown(String),
    /// Refused before sending: the request was never signed or sent.
    #[error("{0}")]
    Invalid(String),
}

impl BybitError {
    /// Bybit says the order looked up does not exist (`110001`).
    pub fn is_not_found(&self) -> bool {
        matches!(self, BybitError::Rejection { code, .. } if *code == ORDER_NOT_FOUND)
    }
}

impl From<BybitError> for VenueError {
    fn from(error: BybitError) -> Self {
        match error {
            BybitError::Rejection { code, msg } => {
                let display = BybitError::Rejection {
                    code,
                    msg: msg.clone(),
                }
                .to_string();
                VenueError::Rejection {
                    code: code.to_string(),
                    message: msg,
                    display,
                    kind: if TRIGGER_WOULD_FIRE_NOW.contains(&code) {
                        Some(RejectKind::TriggerWouldFireNow)
                    } else {
                        (code == ORDER_NOT_FOUND).then_some(RejectKind::NotFound)
                    },
                }
            }
            BybitError::Unknown(text) => VenueError::Unknown(text),
            BybitError::Invalid(text) => VenueError::Invalid(text),
        }
    }
}

// ---- transport ------------------------------------------------------------------------------

/// The signed-request transport is shared with every exchange client (`mochi_exchange::http`), so
/// the TLS, proxy, redirect and deadline settings live in one place.
pub use mochi_exchange::http::{HttpReply, HttpRequest, NetTransport, Transport, TIMEOUT_MS};

// ---- signing --------------------------------------------------------------------------------

/// Lowercase hex HMAC-SHA256(secret, timestamp + api_key + recv_window + payload), where payload
/// is the query string of a GET or the raw JSON body of a POST.
pub fn sign(
    secret_key: &str,
    timestamp: &str,
    api_key: &str,
    recv_window: &str,
    payload: &str,
) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .expect("HMAC takes a key of any length");
    mac.update(timestamp.as_bytes());
    mac.update(api_key.as_bytes());
    mac.update(recv_window.as_bytes());
    mac.update(payload.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ---- rows -----------------------------------------------------------------------------------

/// A field as text: strings as they are, numbers and bools as `to_string`, anything else empty.
fn txt(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn int(row: &Value, key: &str) -> i64 {
    match row.get(key) {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn flag(row: &Value, key: &str) -> bool {
    match row.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
        Some(Value::String(text)) => text == "1" || text == "true",
        _ => false,
    }
}

/// One page of a cursor-paged list. An empty `next_page_cursor` is the last page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub list: Vec<T>,
    pub next_page_cursor: String,
}

/// A successful answer without a `list` array is unreadable, never an empty list: an empty list
/// would read as "no such order" or "no positions".
fn page<T>(result: &Value, parse: impl Fn(&Value) -> T) -> Result<Page<T>, BybitError> {
    let Some(rows) = result.get("list").and_then(Value::as_array) else {
        return Err(BybitError::Unknown(
            "Bybit answered without a readable list".into(),
        ));
    };
    Ok(Page {
        list: rows.iter().map(&parse).collect(),
        next_page_cursor: txt(result, "nextPageCursor"),
    })
}

/// An integer field when it is one (a number or a numeric string), `None` otherwise.
fn int_strict(row: &Value, key: &str) -> Option<i64> {
    match row.get(key) {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `GET /v5/user/query-api`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyInfo {
    pub read_only: bool,
    /// Group (`ContractTrade`, `Wallet`, ...) to the permissions held in it.
    pub permissions: BTreeMap<String, Vec<String>>,
    pub user_id: String,
    pub parent_uid: String,
    pub is_master: bool,
    pub uta: bool,
    pub expired_at: String,
}

impl ApiKeyInfo {
    fn parse(result: &Value) -> Self {
        let permissions = result
            .get("permissions")
            .and_then(Value::as_object)
            .map(|groups| {
                groups
                    .iter()
                    .map(|(group, list)| {
                        let held = list
                            .as_array()
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|item| item.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (group.clone(), held)
                    })
                    .collect()
            })
            .unwrap_or_default();
        ApiKeyInfo {
            read_only: flag(result, "readOnly"),
            permissions,
            user_id: txt(result, "userID"),
            parent_uid: txt(result, "parentUid"),
            is_master: flag(result, "isMaster"),
            uta: flag(result, "uta"),
            expired_at: txt(result, "expiredAt"),
        }
    }

    fn has(&self, group: &str, permission: &str) -> bool {
        self.permissions
            .get(group)
            .is_some_and(|held| held.iter().any(|name| name == permission))
    }

    /// May place orders: not read-only, and `ContractTrade: Order`.
    pub fn can_trade(&self) -> bool {
        !self.read_only && self.has("ContractTrade", "Order")
    }

    pub fn can_withdraw(&self) -> bool {
        self.has("Wallet", "Withdraw")
    }

    /// Any of the three permissions that move funds between accounts.
    pub fn can_transfer(&self) -> bool {
        [
            "AccountTransfer",
            "SubMemberTransfer",
            "SubMemberTransferList",
        ]
        .iter()
        .any(|permission| self.has("Wallet", permission))
    }
}

/// `GET /v5/account/info`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfo {
    /// 1 Classic, 3 UTA 1.0, 4 UTA 1.0 pro, 5 UTA 2.0, 6 UTA 2.0 pro.
    pub unified_margin_status: i64,
    /// `ISOLATED_MARGIN`, `REGULAR_MARGIN` or `PORTFOLIO_MARGIN`.
    pub margin_mode: String,
}

impl AccountInfo {
    pub fn is_unified(&self) -> bool {
        matches!(self.unified_margin_status, 3..=6)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoinBalance {
    pub coin: String,
    pub equity: String,
    pub wallet_balance: String,
    pub unrealised_pnl: String,
    pub cum_realised_pnl: String,
    pub total_position_im: String,
    pub total_order_im: String,
    pub locked: String,
}

/// `GET /v5/account/wallet-balance` for the one account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalletBalance {
    pub total_equity: String,
    pub total_available_balance: String,
    pub total_perp_upl: String,
    pub coins: Vec<CoinBalance>,
}

impl WalletBalance {
    pub fn coin(&self, name: &str) -> Option<&CoinBalance> {
        self.coins.iter().find(|coin| coin.coin == name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PositionRow {
    /// 0 one-way, 1 and 2 hedge; `None` when missing or not a number.
    pub position_idx: Option<i64>,
    pub symbol: String,
    /// `Buy`, `Sell`, or empty when there is no position.
    pub side: String,
    pub size: String,
    pub avg_price: String,
    pub position_value: String,
    pub position_status: String,
    pub leverage: String,
    pub mark_price: String,
    pub liq_price: String,
    pub position_im: String,
    /// The position's own TP/SL and trailing settings. Parsed for completeness; the adapter does
    /// not read them, since the engine's position view has no field for protection.
    pub take_profit: String,
    pub stop_loss: String,
    pub trailing_stop: String,
    pub unrealised_pnl: String,
    pub cur_realised_pnl: String,
    pub cum_realised_pnl: String,
    pub created_time: String,
    pub updated_time: String,
    pub seq: String,
}

impl PositionRow {
    fn parse(row: &Value) -> Self {
        PositionRow {
            position_idx: int_strict(row, "positionIdx"),
            symbol: txt(row, "symbol"),
            side: txt(row, "side"),
            size: txt(row, "size"),
            avg_price: txt(row, "avgPrice"),
            position_value: txt(row, "positionValue"),
            position_status: txt(row, "positionStatus"),
            leverage: txt(row, "leverage"),
            mark_price: txt(row, "markPrice"),
            liq_price: txt(row, "liqPrice"),
            position_im: txt(row, "positionIM"),
            take_profit: txt(row, "takeProfit"),
            stop_loss: txt(row, "stopLoss"),
            trailing_stop: txt(row, "trailingStop"),
            unrealised_pnl: txt(row, "unrealisedPnl"),
            cur_realised_pnl: txt(row, "curRealisedPnl"),
            cum_realised_pnl: txt(row, "cumRealisedPnl"),
            created_time: txt(row, "createdTime"),
            updated_time: txt(row, "updatedTime"),
            seq: txt(row, "seq"),
        }
    }
}

/// What `positions` asks for: one symbol (which answers even at size 0) or every position that
/// settles in a coin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionTarget<'a> {
    Symbol(&'a str),
    SettleCoin(&'a str),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instrument {
    pub symbol: String,
    pub contract_type: String,
    pub status: String,
    pub base_coin: String,
    pub quote_coin: String,
    pub settle_coin: String,
    pub qty_step: String,
    pub min_order_qty: String,
    pub max_order_qty: String,
    pub max_mkt_order_qty: String,
    pub min_notional_value: String,
    pub min_price: String,
    pub max_price: String,
    pub tick_size: String,
    pub min_leverage: String,
    pub max_leverage: String,
    pub leverage_step: String,
}

impl Instrument {
    fn parse(row: &Value) -> Self {
        let lot = row.get("lotSizeFilter").cloned().unwrap_or(Value::Null);
        let price = row.get("priceFilter").cloned().unwrap_or(Value::Null);
        let leverage = row.get("leverageFilter").cloned().unwrap_or(Value::Null);
        Instrument {
            symbol: txt(row, "symbol"),
            contract_type: txt(row, "contractType"),
            status: txt(row, "status"),
            base_coin: txt(row, "baseCoin"),
            quote_coin: txt(row, "quoteCoin"),
            settle_coin: txt(row, "settleCoin"),
            qty_step: txt(&lot, "qtyStep"),
            min_order_qty: txt(&lot, "minOrderQty"),
            max_order_qty: txt(&lot, "maxOrderQty"),
            max_mkt_order_qty: txt(&lot, "maxMktOrderQty"),
            min_notional_value: txt(&lot, "minNotionalValue"),
            min_price: txt(&price, "minPrice"),
            max_price: txt(&price, "maxPrice"),
            tick_size: txt(&price, "tickSize"),
            min_leverage: txt(&leverage, "minLeverage"),
            max_leverage: txt(&leverage, "maxLeverage"),
            leverage_step: txt(&leverage, "leverageStep"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderRow {
    pub order_id: String,
    pub order_link_id: String,
    /// Set on an attached take-profit or stop-loss leg: the entry's `orderLinkId`.
    pub parent_order_link_id: String,
    pub symbol: String,
    pub side: String,
    pub order_type: String,
    pub price: String,
    pub qty: String,
    pub order_status: String,
    /// Empty when nothing has filled.
    pub avg_price: String,
    pub cum_exec_qty: String,
    pub cum_exec_value: String,
    /// `{"USDT": "0.1"}`: strings only.
    pub cum_fee_detail: Value,
    pub stop_order_type: String,
    pub create_type: String,
    pub trigger_price: String,
    pub trigger_direction: i64,
    pub take_profit: String,
    pub stop_loss: String,
    pub reduce_only: bool,
    pub close_on_trigger: bool,
    pub created_time: String,
    pub updated_time: String,
    pub reject_reason: String,
}

impl OrderRow {
    fn parse(row: &Value) -> Self {
        OrderRow {
            order_id: txt(row, "orderId"),
            order_link_id: txt(row, "orderLinkId"),
            parent_order_link_id: txt(row, "parentOrderLinkId"),
            symbol: txt(row, "symbol"),
            side: txt(row, "side"),
            order_type: txt(row, "orderType"),
            price: txt(row, "price"),
            qty: txt(row, "qty"),
            order_status: txt(row, "orderStatus"),
            avg_price: txt(row, "avgPrice"),
            cum_exec_qty: txt(row, "cumExecQty"),
            cum_exec_value: txt(row, "cumExecValue"),
            cum_fee_detail: row.get("cumFeeDetail").cloned().unwrap_or(Value::Null),
            stop_order_type: txt(row, "stopOrderType"),
            create_type: txt(row, "createType"),
            trigger_price: txt(row, "triggerPrice"),
            trigger_direction: int(row, "triggerDirection"),
            take_profit: txt(row, "takeProfit"),
            stop_loss: txt(row, "stopLoss"),
            reduce_only: flag(row, "reduceOnly"),
            close_on_trigger: flag(row, "closeOnTrigger"),
            created_time: txt(row, "createdTime"),
            updated_time: txt(row, "updatedTime"),
            reject_reason: txt(row, "rejectReason"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Execution {
    pub symbol: String,
    pub order_id: String,
    pub order_link_id: String,
    pub side: String,
    pub order_qty: String,
    pub exec_id: String,
    pub exec_price: String,
    pub exec_qty: String,
    pub exec_fee: String,
    /// `Trade`, `AdlTrade`, `Funding`, `BustTrade`, `Delivery`, `Settle`, ...
    pub exec_type: String,
    /// Milliseconds.
    pub exec_time: String,
    /// `None` when the row has no `closedSize` key at all. Bybit's own example of an opening fill
    /// writes the key as `""`, so present-but-empty is kept apart from absent.
    pub closed_size: Option<String>,
    pub is_maker: bool,
    /// A sequence per symbol.
    pub seq: String,
    pub mark_price: String,
    pub stop_order_type: String,
    pub create_type: String,
}

impl Execution {
    fn parse(row: &Value) -> Self {
        Execution {
            symbol: txt(row, "symbol"),
            order_id: txt(row, "orderId"),
            order_link_id: txt(row, "orderLinkId"),
            side: txt(row, "side"),
            order_qty: txt(row, "orderQty"),
            exec_id: txt(row, "execId"),
            exec_price: txt(row, "execPrice"),
            exec_qty: txt(row, "execQty"),
            exec_fee: txt(row, "execFee"),
            exec_type: txt(row, "execType"),
            exec_time: txt(row, "execTime"),
            // Only a string or a number is a size; null or anything else is no evidence, so a
            // closing fill sent that way gets no subtype rather than reading as an opening one.
            closed_size: row
                .get("closedSize")
                .filter(|value| value.is_string() || value.is_number())
                .map(|_| txt(row, "closedSize")),
            is_maker: flag(row, "isMaker"),
            seq: txt(row, "seq"),
            mark_price: txt(row, "markPrice"),
            stop_order_type: txt(row, "stopOrderType"),
            create_type: txt(row, "createType"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClosedPnl {
    pub symbol: String,
    pub order_id: String,
    pub side: String,
    pub qty: String,
    pub closed_size: String,
    pub avg_entry_price: String,
    pub avg_exit_price: String,
    pub closed_pnl: String,
    pub leverage: String,
    pub open_fee: String,
    pub close_fee: String,
    pub created_time: String,
    pub updated_time: String,
    pub exec_type: String,
}

impl ClosedPnl {
    fn parse(row: &Value) -> Self {
        ClosedPnl {
            symbol: txt(row, "symbol"),
            order_id: txt(row, "orderId"),
            side: txt(row, "side"),
            qty: txt(row, "qty"),
            closed_size: txt(row, "closedSize"),
            avg_entry_price: txt(row, "avgEntryPrice"),
            avg_exit_price: txt(row, "avgExitPrice"),
            closed_pnl: txt(row, "closedPnl"),
            leverage: txt(row, "leverage"),
            open_fee: txt(row, "openFee"),
            close_fee: txt(row, "closeFee"),
            created_time: txt(row, "createdTime"),
            updated_time: txt(row, "updatedTime"),
            exec_type: txt(row, "execType"),
        }
    }
}

// ---- requests -------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum OrderType {
    Market,
    Limit,
}

/// `POST /v5/order/create` for linear, one-way (`positionIdx` 0 is always sent). Absent options
/// are not sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrder {
    pub symbol: String,
    pub side: Side,
    pub order_type: OrderType,
    pub qty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_in_force: Option<String>,
    pub order_link_id: String,
    pub position_idx: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_on_trigger: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_price: Option<String>,
    /// 1: the market rises to the trigger; 2: it falls to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_direction: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<String>,
    /// `Partial` makes the attached legs separate orders linked by `parentOrderLinkId`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tpsl_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tp_order_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sl_order_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tp_trigger_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sl_trigger_by: Option<String>,
}

impl CreateOrder {
    /// A market order with nothing optional set.
    pub fn market(symbol: &str, side: Side, qty: &str, order_link_id: &str) -> Self {
        CreateOrder {
            symbol: symbol.to_string(),
            side,
            order_type: OrderType::Market,
            qty: qty.to_string(),
            price: None,
            time_in_force: None,
            order_link_id: order_link_id.to_string(),
            position_idx: 0,
            reduce_only: None,
            close_on_trigger: None,
            trigger_price: None,
            trigger_direction: None,
            trigger_by: None,
            take_profit: None,
            stop_loss: None,
            tpsl_mode: None,
            tp_order_type: None,
            sl_order_type: None,
            tp_trigger_by: None,
            sl_trigger_by: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderAck {
    pub order_id: String,
    pub order_link_id: String,
}

/// The filters of `order/realtime` and `order/history`. Linear needs a symbol (or a settle coin).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderQuery {
    pub symbol: Option<String>,
    pub settle_coin: Option<String>,
    pub order_link_id: Option<String>,
    pub order_id: Option<String>,
    /// `realtime` only: 0 (the default) lists open orders only, 1 the most recent closed orders
    /// Bybit keeps (up to 500). Ignored when `orderId` or `orderLinkId` is given.
    pub open_only: Option<u8>,
    /// `realtime` only: `Order`, `StopOrder` or `tpslOrder`.
    pub order_filter: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

impl OrderQuery {
    pub fn by_link_id(symbol: &str, order_link_id: &str) -> Self {
        OrderQuery {
            symbol: Some(symbol.to_string()),
            order_link_id: Some(order_link_id.to_string()),
            ..OrderQuery::default()
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![("category", CATEGORY.to_string())];
        push(&mut params, "symbol", &self.symbol);
        push(&mut params, "settleCoin", &self.settle_coin);
        push(&mut params, "orderLinkId", &self.order_link_id);
        push(&mut params, "orderId", &self.order_id);
        if let Some(open_only) = self.open_only {
            params.push(("openOnly", open_only.to_string()));
        }
        push(&mut params, "orderFilter", &self.order_filter);
        if let Some(limit) = self.limit {
            params.push(("limit", limit.to_string()));
        }
        push(&mut params, "cursor", &self.cursor);
        params
    }
}

/// The filters of `execution/list` and `position/closed-pnl` (the latter has no id filters).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryQuery {
    pub symbol: Option<String>,
    pub order_link_id: Option<String>,
    pub order_id: Option<String>,
    /// Milliseconds. The span between start and end is at most 7 days.
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub exec_type: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

impl HistoryQuery {
    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![("category", CATEGORY.to_string())];
        push(&mut params, "symbol", &self.symbol);
        push(&mut params, "orderLinkId", &self.order_link_id);
        push(&mut params, "orderId", &self.order_id);
        if let Some(start) = self.start_time {
            params.push(("startTime", start.to_string()));
        }
        if let Some(end) = self.end_time {
            params.push(("endTime", end.to_string()));
        }
        push(&mut params, "execType", &self.exec_type);
        if let Some(limit) = self.limit {
            params.push(("limit", limit.to_string()));
        }
        push(&mut params, "cursor", &self.cursor);
        params
    }
}

fn push(params: &mut Vec<(&'static str, String)>, name: &'static str, value: &Option<String>) {
    if let Some(value) = value {
        params.push((name, value.clone()));
    }
}

/// One order of a `cancel-batch`, by Bybit's `orderId` when set (an attached leg has no link id
/// of ours), otherwise by `orderLinkId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelItem {
    pub symbol: String,
    pub order_link_id: String,
    pub order_id: Option<String>,
}

/// One requested order's answer in a `cancel-batch`. `code` is `None` when Bybit's answer held no
/// readable status for it: unknown, so look it up. `Some(0)` is cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelResult {
    pub symbol: String,
    pub order_id: String,
    pub order_link_id: String,
    pub code: Option<i64>,
    pub msg: String,
}

// ---- the client -----------------------------------------------------------------------------

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn unix_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

/// What an answer's envelope held, when `retCode` was 0.
struct Answer {
    result: Value,
    ext_info: Value,
    /// Bybit's own clock, in ms.
    time: Option<i64>,
}

pub struct BybitClient {
    env: BybitEnv,
    credentials: Credentials,
    base: String,
    transport: Arc<dyn Transport>,
    clock: Clock,
    /// Added to the local clock: Bybit's time minus ours, from [`BybitClient::sync_time`].
    offset_ms: AtomicI64,
}

impl fmt::Debug for BybitClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BybitClient")
            .field("env", &self.env)
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl BybitClient {
    /// `transport` is `None` for the real network; tests pass the fake's.
    pub fn new(
        env: BybitEnv,
        credentials: Credentials,
        transport: Option<Arc<dyn Transport>>,
    ) -> Self {
        BybitClient {
            env,
            credentials,
            base: env.rest_base().to_string(),
            transport: transport.unwrap_or_else(|| Arc::new(NetTransport::new())),
            clock: Arc::new(unix_ms),
            offset_ms: AtomicI64::new(0),
        }
    }

    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// The clock that stamps and so signs each request, in Unix milliseconds. Tests fix it.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// The key, for the session's private stream (`private`).
    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    pub fn env(&self) -> BybitEnv {
        self.env
    }

    pub fn time_offset_ms(&self) -> i64 {
        self.offset_ms.load(Ordering::Relaxed)
    }

    pub fn set_time_offset_ms(&self, offset: i64) {
        self.offset_ms.store(offset, Ordering::Relaxed);
    }

    /// Reads Bybit's clock and corrects every later timestamp by the measured offset (Bybit
    /// refuses a timestamp more than the receive window behind its own time).
    pub async fn sync_time(&self) -> Result<i64, BybitError> {
        // Bybit read its clock somewhere between our two readings: take the midpoint.
        let before = (self.clock)();
        let server = self.server_time().await?;
        let after = (self.clock)();
        let offset = server - (before + after) / 2;
        self.set_time_offset_ms(offset);
        Ok(offset)
    }

    /// `GET /v5/market/time`, Bybit's clock in ms. Public: sent unsigned.
    pub async fn server_time(&self) -> Result<i64, BybitError> {
        let request = HttpRequest {
            method: "GET",
            url: format!("{}/v5/market/time", self.base),
            headers: Vec::new(),
            body: None,
        };
        let answer = self.exchange(request, false).await?;
        // A clock reading of 0 would make every later timestamp wrong by decades.
        answer
            .time
            .ok_or_else(|| BybitError::Unknown("Bybit's time answer carried no usable time".into()))
    }

    async fn exchange(&self, request: HttpRequest, write: bool) -> Result<Answer, BybitError> {
        let reply =
            self.transport.send(request).await.map_err(|message| {
                BybitError::Unknown(format!("No answer from Bybit: {message}"))
            })?;
        read_answer(reply, write)
    }

    async fn signed(
        &self,
        method: &'static str,
        path: &str,
        params: &[(&str, String)],
        body: Option<String>,
    ) -> Result<Answer, BybitError> {
        let write = method == "POST";
        let query = encode_query(params);
        let payload = body.as_deref().unwrap_or(&query);
        let timestamp = ((self.clock)() + self.time_offset_ms()).to_string();
        let signature = sign(
            self.credentials.secret_key(),
            &timestamp,
            self.credentials.api_key(),
            RECV_WINDOW,
            payload,
        );
        let mut headers = vec![
            ("X-BAPI-API-KEY", self.credentials.api_key().to_string()),
            ("X-BAPI-TIMESTAMP", timestamp),
            ("X-BAPI-SIGN", signature),
            ("X-BAPI-RECV-WINDOW", RECV_WINDOW.to_string()),
        ];
        if body.is_some() {
            headers.push(("Content-Type", "application/json".to_string()));
        }
        let url = if query.is_empty() {
            format!("{}{path}", self.base)
        } else {
            format!("{}{path}?{query}", self.base)
        };
        // `body` is signed and sent as the same string, so the bytes cannot differ.
        let request = HttpRequest {
            method,
            url,
            headers,
            body,
        };
        self.exchange(request, write).await
    }

    async fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Answer, BybitError> {
        self.signed("GET", path, params, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Result<Answer, BybitError> {
        self.signed("POST", path, &[], Some(body.to_string())).await
    }

    /// `GET /v5/user/query-api`: what this key may do.
    pub async fn query_api(&self) -> Result<ApiKeyInfo, BybitError> {
        let answer = self.get("/v5/user/query-api", &[]).await?;
        Ok(ApiKeyInfo::parse(&answer.result))
    }

    /// `GET /v5/account/info`.
    pub async fn account_info(&self) -> Result<AccountInfo, BybitError> {
        let answer = self.get("/v5/account/info", &[]).await?;
        Ok(AccountInfo {
            unified_margin_status: int(&answer.result, "unifiedMarginStatus"),
            margin_mode: txt(&answer.result, "marginMode"),
        })
    }

    /// `GET /v5/account/wallet-balance`, USDT only.
    pub async fn wallet_balance(&self) -> Result<WalletBalance, BybitError> {
        let answer = self
            .get(
                "/v5/account/wallet-balance",
                &[("accountType", "UNIFIED".into()), ("coin", "USDT".into())],
            )
            .await?;
        // An answer without the account list or its coin list is unreadable, never "no USDT".
        let unreadable = || BybitError::Unknown("Bybit answered without a readable wallet".into());
        let account = answer
            .result
            .get("list")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .cloned()
            .ok_or_else(unreadable)?;
        let coins = account
            .get("coin")
            .and_then(Value::as_array)
            .ok_or_else(unreadable)
            .map(|coins| {
                coins
                    .iter()
                    .map(|coin| CoinBalance {
                        coin: txt(coin, "coin"),
                        equity: txt(coin, "equity"),
                        wallet_balance: txt(coin, "walletBalance"),
                        unrealised_pnl: txt(coin, "unrealisedPnl"),
                        cum_realised_pnl: txt(coin, "cumRealisedPnl"),
                        total_position_im: txt(coin, "totalPositionIM"),
                        total_order_im: txt(coin, "totalOrderIM"),
                        locked: txt(coin, "locked"),
                    })
                    .collect()
            })?;
        Ok(WalletBalance {
            total_equity: txt(&account, "totalEquity"),
            total_available_balance: txt(&account, "totalAvailableBalance"),
            total_perp_upl: txt(&account, "totalPerpUPL"),
            coins,
        })
    }

    /// `GET /v5/position/list`, one page of 200 at most.
    pub async fn positions(
        &self,
        target: PositionTarget<'_>,
        cursor: Option<&str>,
    ) -> Result<Page<PositionRow>, BybitError> {
        let mut params = vec![("category", CATEGORY.to_string())];
        match target {
            PositionTarget::Symbol(symbol) => params.push(("symbol", symbol.to_string())),
            PositionTarget::SettleCoin(coin) => params.push(("settleCoin", coin.to_string())),
        }
        params.push(("limit", "200".into()));
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_string()));
        }
        let answer = self.get("/v5/position/list", &params).await?;
        page(&answer.result, PositionRow::parse)
    }

    /// `GET /v5/market/instruments-info`, one page of up to 1000.
    pub async fn instruments(&self, cursor: Option<&str>) -> Result<Page<Instrument>, BybitError> {
        let mut params = vec![
            ("category", CATEGORY.to_string()),
            ("limit", "1000".to_string()),
        ];
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_string()));
        }
        let answer = self.get("/v5/market/instruments-info", &params).await?;
        page(&answer.result, Instrument::parse)
    }

    /// One linear instrument by symbol; `None` when Bybit does not list it.
    pub async fn instrument(&self, symbol: &str) -> Result<Option<Instrument>, BybitError> {
        let params = [
            ("category", CATEGORY.to_string()),
            ("symbol", symbol.to_string()),
        ];
        let answer = self.get("/v5/market/instruments-info", &params).await?;
        Ok(page(&answer.result, Instrument::parse)?
            .list
            .into_iter()
            .find(|instrument| instrument.symbol == symbol))
    }

    /// [`Self::instrument`] sent unsigned, as the public market endpoint it is: a key restricted
    /// to a symbol whitelist may be refused a signed read of a pair outside it (`10029`), while
    /// the contract itself is public.
    pub async fn instrument_unsigned(
        &self,
        symbol: &str,
    ) -> Result<Option<Instrument>, BybitError> {
        let params = [
            ("category", CATEGORY.to_string()),
            ("symbol", symbol.to_string()),
        ];
        let request = HttpRequest {
            method: "GET",
            url: format!(
                "{}/v5/market/instruments-info?{}",
                self.base,
                encode_query(&params)
            ),
            headers: Vec::new(),
            body: None,
        };
        let answer = self.exchange(request, false).await?;
        Ok(page(&answer.result, Instrument::parse)?
            .list
            .into_iter()
            .find(|instrument| instrument.symbol == symbol))
    }

    /// Every linear instrument: pages until `nextPageCursor` is empty.
    pub async fn all_instruments(&self) -> Result<Vec<Instrument>, BybitError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        // A bound, so a server that never empties the cursor cannot hold the call forever.
        for _ in 0..100 {
            let page = self.instruments(cursor.as_deref()).await?;
            all.extend(page.list);
            if page.next_page_cursor.is_empty() {
                return Ok(all);
            }
            cursor = Some(page.next_page_cursor);
        }
        Err(BybitError::Invalid(
            "Bybit's instrument list did not end".into(),
        ))
    }

    /// `POST /v5/position/set-leverage`, the same leverage on both sides. "Not modified" (110043)
    /// means it already is that, which is success.
    pub async fn set_leverage(&self, symbol: &str, leverage: u32) -> Result<(), BybitError> {
        let leverage = leverage.to_string();
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol,
            "buyLeverage": leverage,
            "sellLeverage": leverage,
        });
        match self.post("/v5/position/set-leverage", body).await {
            Ok(_) => Ok(()),
            Err(BybitError::Rejection { code, .. }) if code == LEVERAGE_NOT_MODIFIED => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `POST /v5/order/create`. Bybit's acknowledgement is asynchronous: a lost answer is
    /// `Unknown`, and the order is found by `orderLinkId`, never resent.
    pub async fn create_order(&self, order: &CreateOrder) -> Result<OrderAck, BybitError> {
        check_link_id(&order.order_link_id)?;
        if order.qty.is_empty() {
            return Err(BybitError::Invalid("An order needs a quantity".into()));
        }
        if order.reduce_only == Some(true)
            && (order.take_profit.is_some() || order.stop_loss.is_some())
        {
            // Bybit: with reduceOnly set, take profit and stop loss cannot be.
            return Err(BybitError::Invalid(
                "A reduce-only order cannot carry a take profit or stop loss".into(),
            ));
        }
        let mut body = Map::new();
        body.insert("category".into(), json!(CATEGORY));
        let Value::Object(fields) = serde_json::to_value(order).expect("an order is plain JSON")
        else {
            unreachable!("a struct serializes to an object");
        };
        body.extend(fields);
        let answer = self.post("/v5/order/create", Value::Object(body)).await?;
        Ok(OrderAck {
            order_id: txt(&answer.result, "orderId"),
            order_link_id: txt(&answer.result, "orderLinkId"),
        })
    }

    /// `GET /v5/order/realtime`: open orders plus the 500 most recent closed ones.
    pub async fn order_realtime(&self, query: &OrderQuery) -> Result<Page<OrderRow>, BybitError> {
        let answer = self.get("/v5/order/realtime", &query.params()).await?;
        page(&answer.result, OrderRow::parse)
    }

    /// `GET /v5/order/history`: the last 7 days (cancelled and rejected orders without fills only
    /// the last 24 hours).
    pub async fn order_history(&self, query: &OrderQuery) -> Result<Page<OrderRow>, BybitError> {
        let answer = self.get("/v5/order/history", &query.params()).await?;
        page(&answer.result, OrderRow::parse)
    }

    /// `POST /v5/order/cancel` by `orderLinkId`. `110001` is a not-found rejection.
    pub async fn cancel_order(&self, symbol: &str, order_link_id: &str) -> Result<(), BybitError> {
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol,
            "orderLinkId": order_link_id,
        });
        self.post("/v5/order/cancel", body).await?;
        Ok(())
    }

    /// `POST /v5/order/cancel-batch`, at most 20 at once. Each order has its own `code`.
    pub async fn cancel_batch(
        &self,
        items: &[CancelItem],
    ) -> Result<Vec<CancelResult>, BybitError> {
        if items.len() > CANCEL_BATCH_MAX {
            return Err(BybitError::Invalid(format!(
                "Bybit cancels at most {CANCEL_BATCH_MAX} orders per call"
            )));
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let request: Vec<Value> = items
            .iter()
            .map(|item| match &item.order_id {
                Some(order_id) => json!({ "symbol": item.symbol, "orderId": order_id }),
                None => json!({ "symbol": item.symbol, "orderLinkId": item.order_link_id }),
            })
            .collect();
        let body = json!({ "category": CATEGORY, "request": request });
        let answer = self.post("/v5/order/cancel-batch", body).await?;
        let results = answer
            .result
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let statuses = answer
            .ext_info
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        // One result per requested order, in request order: an order Bybit did not answer for is
        // not dropped, and a status that is missing or has no numeric code is not read as success.
        Ok(items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let row = results.get(index).cloned().unwrap_or(Value::Null);
                let status = statuses.get(index).cloned().unwrap_or(Value::Null);
                let code = match status.get("code") {
                    Some(Value::Number(number)) => number.as_i64(),
                    Some(Value::String(text)) => text.trim().parse().ok(),
                    _ => None,
                };
                let answered_id = txt(&row, "orderId");
                CancelResult {
                    symbol: item.symbol.clone(),
                    order_id: match (&item.order_id, answered_id.is_empty()) {
                        (Some(asked), true) => asked.clone(),
                        _ => answered_id,
                    },
                    order_link_id: item.order_link_id.clone(),
                    code,
                    msg: txt(&status, "msg"),
                }
            })
            .collect())
    }

    /// `GET /v5/execution/list`, newest first.
    pub async fn executions(&self, query: &HistoryQuery) -> Result<Page<Execution>, BybitError> {
        let answer = self.get("/v5/execution/list", &query.params()).await?;
        page(&answer.result, Execution::parse)
    }

    /// `GET /v5/position/closed-pnl`, newest first.
    pub async fn closed_pnl(&self, query: &HistoryQuery) -> Result<Page<ClosedPnl>, BybitError> {
        let answer = self.get("/v5/position/closed-pnl", &query.params()).await?;
        page(&answer.result, ClosedPnl::parse)
    }
}

/// `orderLinkId`: at most 36 characters of `[A-Za-z0-9_-]`. Checked here so a bad id is never a
/// signed request.
fn check_link_id(id: &str) -> Result<(), BybitError> {
    let valid = !id.is_empty()
        && id.len() <= 36
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(BybitError::Invalid(
            "orderLinkId must be 1 to 36 characters of letters, digits, _ and -".into(),
        ))
    }
}

fn encode_query(params: &[(&str, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in params {
        serializer.append_pair(name, value);
    }
    serializer.finish()
}

/// Reads an answer. A write that gets no usable answer is `Unknown`; so are HTTP 5xx and
/// `retCode` 10000 and 10016, and on a write 10002 (time window) and 10006 (rate limit), since
/// Bybit may or may not have applied it. Any other non-zero `retCode` is a rejection.
fn read_answer(reply: HttpReply, write: bool) -> Result<Answer, BybitError> {
    let status = reply.status;
    let text = String::from_utf8_lossy(&reply.body);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(json) = serde_json::from_str::<Value>(text) else {
        return Err(BybitError::Unknown(format!(
            "Bybit returned HTTP {status} without JSON"
        )));
    };
    if status >= 500 {
        return Err(BybitError::Unknown(format!("Bybit returned HTTP {status}")));
    }
    let Some(code) = json.get("retCode").and_then(Value::as_i64) else {
        return Err(BybitError::Unknown(format!(
            "Bybit returned HTTP {status} without a retCode"
        )));
    };
    if code == 0 {
        return Ok(Answer {
            result: json.get("result").cloned().unwrap_or(Value::Null),
            ext_info: json.get("retExtInfo").cloned().unwrap_or(Value::Null),
            time: json
                .get("time")
                .and_then(Value::as_i64)
                .filter(|time| *time > 0),
        });
    }
    let msg = match json.get("retMsg") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        _ => "Request refused".to_string(),
    };
    let ambiguous = matches!(code, 10000 | 10016) || (write && matches!(code, 10002 | 10006));
    if ambiguous {
        Err(BybitError::Unknown(format!("Bybit {code}: {msg}")))
    } else {
        Err(BybitError::Rejection { code, msg })
    }
}
