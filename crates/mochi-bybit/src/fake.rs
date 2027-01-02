//! A small in-memory Bybit for tests: one Unified Trading Account with one-way, isolated linear
//! USDT positions. It checks the key, the signature and the time window of every request, and
//! models orders by `orderLinkId`, conditional orders, attached partial TP/SL legs, executions,
//! closed PnL, the wallet and the instrument list. Market orders fill at once at the price
//! [`FakeBybit::set_price`] last set. Never used outside tests.
//!
//! What it pins is what `docs/EXCHANGES.md` lists as UNCONFIRMED about Bybit: it is a model of
//! the documented behaviour, not a recording of the real exchange.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use mochi_decimal::Dec;
use serde_json::{json, Value};

use crate::client::{
    sign, BoxFuture, BybitClient, BybitEnv, Credentials, HttpReply, HttpRequest, Transport,
};

pub const API_KEY: &str = "bybit-key-abcdef123456";
pub const SECRET_KEY: &str = "bybit-secret-abcdef123456";

const DAY_MS: i64 = 86_400_000;
/// Bybit keeps this many closed orders in `order/realtime`.
const REALTIME_CLOSED_KEPT: usize = 500;
const TAKER_FEE: &str = "0.00055";

/// The credentials the fake accepts.
pub fn credentials() -> Credentials {
    Credentials::new(API_KEY, SECRET_KEY)
}

impl From<Credentials> for BTreeMap<String, zeroize::Zeroizing<String>> {
    /// The Bybit plugin's credential fields, for tests that open a session through the plugin.
    fn from(credentials: Credentials) -> Self {
        [
            ("api_key", credentials.api_key()),
            ("secret_key", credentials.secret_key()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), zeroize::Zeroizing::new(value.to_string())))
        .collect()
    }
}

/// How the next request of a kind goes wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A write is applied, then the answer is lost (a transport error).
    LostAnswer,
    /// The request never reaches Bybit: nothing is applied, a transport error.
    DropRequest,
    /// A write is applied, then Bybit answers HTTP 502 without JSON.
    Http5xx,
    /// 10000 and 10016 apply the write first (a server timeout or error says nothing about it).
    /// Any other code, such as 10002, 10006 or 110001, is answered before anything is applied.
    RetCode(i64),
}

/// One request the fake saw.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: String,
}

#[derive(Clone)]
struct Order {
    order_id: String,
    link_id: String,
    parent: String,
    symbol: String,
    side: String,
    order_type: String,
    price: String,
    qty: Dec,
    status: String,
    avg_price: Dec,
    cum_qty: Dec,
    cum_value: Dec,
    cum_fee: Dec,
    stop_order_type: String,
    create_type: String,
    trigger_price: String,
    trigger_direction: i64,
    take_profit: String,
    stop_loss: String,
    tpsl_mode: String,
    tp_order_type: String,
    sl_order_type: String,
    reduce_only: bool,
    close_on_trigger: bool,
    created: i64,
    updated: i64,
    closed_at: Option<i64>,
}

impl Order {
    fn is_open(&self) -> bool {
        matches!(
            self.status.as_str(),
            "New" | "PartiallyFilled" | "Untriggered"
        )
    }

    fn is_leg(&self) -> bool {
        self.stop_order_type.starts_with("Partial")
    }

    fn json(&self) -> Value {
        let fee_detail = if self.cum_fee.is_zero() {
            json!({})
        } else {
            json!({ "USDT": self.cum_fee.to_fixed() })
        };
        json!({
            "orderId": self.order_id,
            "orderLinkId": self.link_id,
            "parentOrderLinkId": self.parent,
            "symbol": self.symbol,
            "side": self.side,
            "orderType": self.order_type,
            "price": self.price,
            "qty": self.qty.to_fixed(),
            "orderStatus": self.status,
            "avgPrice": if self.cum_qty.is_zero() { String::new() } else { self.avg_price.to_fixed() },
            "cumExecQty": self.cum_qty.to_fixed(),
            "cumExecValue": self.cum_value.to_fixed(),
            "cumFeeDetail": fee_detail,
            "stopOrderType": self.stop_order_type,
            "createType": self.create_type,
            "triggerPrice": self.trigger_price,
            "triggerDirection": self.trigger_direction,
            "takeProfit": self.take_profit,
            "stopLoss": self.stop_loss,
            "reduceOnly": self.reduce_only,
            "closeOnTrigger": self.close_on_trigger,
            "timeInForce": if self.order_type == "Market" { "IOC" } else { "GTC" },
            "positionIdx": 0,
            "createdTime": self.created.to_string(),
            "updatedTime": self.updated.to_string(),
            "rejectReason": "EC_NoError",
        })
    }
}

#[derive(Clone)]
struct Position {
    side: String,
    size: Dec,
    avg: Dec,
    created: i64,
    updated: i64,
    cur_realised: Dec,
}

struct ExecutionRow {
    symbol: String,
    json: Value,
    time: i64,
    seq: i64,
}

struct ClosedRow {
    symbol: String,
    json: Value,
    time: i64,
}

/// What a fill belongs to.
struct FillCtx {
    order_id: String,
    link_id: String,
    order_qty: Dec,
    stop_order_type: String,
    create_type: String,
}

/// The fake's knobs, recorders and state.
pub struct FakeState {
    /// 1 is a Classic account; 3 to 6 are Unified.
    pub uta_status: i64,
    pub margin_mode: String,
    /// Positions are in hedge mode: an order must carry `positionIdx` 1 or 2.
    pub hedge_mode: bool,
    pub read_only: bool,
    /// `ContractTrade: Order` is granted.
    pub can_trade: bool,
    pub withdraw: bool,
    pub transfer: bool,
    /// `parentUid` in `query-api`: "0" for a main account, the main account's uid for a
    /// sub-account's key.
    pub parent_uid: String,
    /// How many closed orders `order/realtime` still lists (Bybit: 500). A test lowers it to reach
    /// `order/history`.
    pub realtime_closed_kept: usize,
    /// Every request fails as an unreachable host does.
    pub down: bool,
    pub next_write_fault: Option<Fault>,
    pub next_read_fault: Option<Fault>,
    /// The key's symbol whitelist: a signed request naming a symbol outside it is refused with
    /// `10029`, as Bybit documents. `None` is a key without one. Whether Bybit also refuses a
    /// signed market-data read is not documented; the fake assumes it does, the cautious case.
    pub symbol_whitelist: Option<Vec<String>>,
    /// Every signed request is refused with this (retCode, retMsg), as Bybit refuses a key used
    /// from an IP outside its allowlist (`10010`).
    pub refuse_signed: Option<(i64, String)>,
    /// Limits `refuse_signed` to signed requests to this path, so a test can let the key check
    /// pass and refuse a later read.
    pub refuse_signed_path: Option<String>,
    /// Caps the size of an instruments page, so a test can force paging.
    pub instruments_page_size: Option<usize>,
    /// Bybit's clock minus the real one.
    pub clock_skew_ms: i64,
    /// The USDT wallet balance (excluding unrealised PnL).
    pub wallet_balance: Dec,
    pub requests: Vec<Recorded>,
    pub instruments: Vec<Value>,
    prices: BTreeMap<String, Dec>,
    leverage: BTreeMap<String, Dec>,
    positions: BTreeMap<String, Position>,
    orders: Vec<Order>,
    executions: Vec<ExecutionRow>,
    closed: Vec<ClosedRow>,
    /// How many of the newest closed-PnL rows are not listed yet: Bybit may be late with one.
    pub closed_rows_late: usize,
    seqs: BTreeMap<String, i64>,
    next_id: u64,
    advanced_ms: i64,
    last_time: i64,
}

fn dec(text: &str) -> Dec {
    Dec::parse(text).unwrap_or_else(|_| Dec::parse("0").expect("zero parses"))
}

fn unix_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

fn instrument(symbol: &str, base: &str, step: &str, min: &str, tick: &str, max_lev: &str) -> Value {
    json!({
        "symbol": symbol,
        "contractType": "LinearPerpetual",
        "status": "Trading",
        "baseCoin": base,
        "quoteCoin": "USDT",
        "settleCoin": "USDT",
        "lotSizeFilter": {
            "qtyStep": step,
            "minOrderQty": min,
            "maxOrderQty": "1000000",
            "maxMktOrderQty": "500000",
            "minNotionalValue": "5",
        },
        "priceFilter": { "minPrice": tick, "maxPrice": "1000000", "tickSize": tick },
        "leverageFilter": { "minLeverage": "1", "maxLeverage": max_lev, "leverageStep": "0.01" },
    })
}

impl FakeState {
    fn new() -> Self {
        let mut prices = BTreeMap::new();
        prices.insert("BTCUSDT".to_string(), dec("75000"));
        prices.insert("ETHUSDT".to_string(), dec("3000"));
        prices.insert("SOLUSDT".to_string(), dec("150"));
        FakeState {
            uta_status: 5,
            margin_mode: "ISOLATED_MARGIN".into(),
            hedge_mode: false,
            read_only: false,
            can_trade: true,
            withdraw: false,
            transfer: false,
            parent_uid: "0".into(),
            realtime_closed_kept: REALTIME_CLOSED_KEPT,
            down: false,
            next_write_fault: None,
            next_read_fault: None,
            symbol_whitelist: None,
            refuse_signed: None,
            refuse_signed_path: None,
            instruments_page_size: None,
            clock_skew_ms: 0,
            wallet_balance: dec("10000"),
            requests: Vec::new(),
            instruments: vec![
                instrument("BTCUSDT", "BTC", "0.001", "0.001", "0.1", "100"),
                instrument("ETHUSDT", "ETH", "0.01", "0.01", "0.01", "100"),
                instrument("SOLUSDT", "SOL", "0.1", "0.1", "0.001", "50"),
            ],
            prices,
            leverage: BTreeMap::new(),
            positions: BTreeMap::new(),
            orders: Vec::new(),
            executions: Vec::new(),
            closed: Vec::new(),
            closed_rows_late: 0,
            seqs: BTreeMap::new(),
            next_id: 1,
            advanced_ms: 0,
            last_time: 0,
        }
    }

    /// Adds a linear perpetual to the instrument list (and a price of 100 if it has none).
    pub fn add_instrument(
        &mut self,
        symbol: &str,
        step: &str,
        min: &str,
        tick: &str,
        max_lev: &str,
    ) {
        let base = symbol.strip_suffix("USDT").unwrap_or(symbol);
        self.instruments
            .push(instrument(symbol, base, step, min, tick, max_lev));
        self.prices
            .entry(symbol.to_string())
            .or_insert_with(|| dec("100"));
    }

    /// Bybit's clock, in ms.
    pub fn now(&self) -> i64 {
        unix_ms() + self.clock_skew_ms + self.advanced_ms
    }

    /// A strictly increasing time for what happens now.
    fn tick(&mut self) -> i64 {
        let now = self.now().max(self.last_time + 1);
        self.last_time = now;
        now
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{:08}", self.next_id);
        self.next_id += 1;
        id
    }

    fn price(&self, symbol: &str) -> Dec {
        self.prices
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| dec("100"))
    }

    fn leverage_of(&self, symbol: &str) -> Dec {
        self.leverage
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| dec("10"))
    }

    fn spec(&self, symbol: &str) -> Option<&Value> {
        self.instruments
            .iter()
            .find(|row| row["symbol"].as_str() == Some(symbol))
    }

    fn unrealised(&self, symbol: &str, position: &Position) -> Dec {
        let diff = self.price(symbol).sub(&position.avg).mul(&position.size);
        if position.side == "Sell" {
            diff.neg()
        } else {
            diff
        }
    }

    fn position_im(&self, symbol: &str, position: &Position) -> Dec {
        position
            .avg
            .mul(&position.size)
            .div(&self.leverage_of(symbol))
            .unwrap_or_else(|_| dec("0"))
    }

    fn totals(&self) -> (Dec, Dec) {
        let mut upl = dec("0");
        let mut im = dec("0");
        for (symbol, position) in &self.positions {
            if position.size.is_zero() {
                continue;
            }
            upl = upl.add(&self.unrealised(symbol, position));
            im = im.add(&self.position_im(symbol, position));
        }
        (upl, im)
    }

    fn available(&self) -> Dec {
        let (upl, im) = self.totals();
        self.wallet_balance.add(&upl).sub(&im)
    }

    // ---- fills ------------------------------------------------------------------------------

    /// Applies one fill to the position, the wallet and the history. Returns (opened, closed).
    fn apply_fill(
        &mut self,
        symbol: &str,
        side: &str,
        qty: &Dec,
        price: &Dec,
        ctx: &FillCtx,
        exec_type: &str,
    ) -> (Dec, Dec) {
        let time = self.tick();
        let fee = price.mul(qty).mul(&dec(TAKER_FEE));
        let mut position = self.positions.get(symbol).cloned().unwrap_or(Position {
            side: String::new(),
            size: dec("0"),
            avg: dec("0"),
            created: time,
            updated: time,
            cur_realised: dec("0"),
        });
        let opposite = !position.size.is_zero() && position.side != side;
        let closed = if opposite {
            qty.min(&position.size)
        } else {
            dec("0")
        };
        let opened = qty.sub(&closed);
        let mut pnl = dec("0");
        if !closed.is_zero() {
            let diff = price.sub(&position.avg).mul(&closed);
            pnl = if position.side == "Sell" {
                diff.neg()
            } else {
                diff
            };
            position.size = position.size.sub(&closed);
            position.cur_realised = position.cur_realised.add(&pnl);
        }
        let entry_avg = position.avg.clone();
        if position.size.is_zero() {
            position.side = String::new();
            position.avg = dec("0");
        }
        if !opened.is_zero() {
            if position.size.is_zero() {
                position.side = side.to_string();
                position.avg = price.clone();
                position.created = time;
                position.cur_realised = dec("0");
            } else {
                let total = position.size.add(&opened);
                position.avg = position
                    .avg
                    .mul(&position.size)
                    .add(&price.mul(&opened))
                    .div(&total)
                    .unwrap_or_else(|_| price.clone());
            }
            position.size = position.size.add(&opened);
        }
        position.updated = time;
        let flat = position.size.is_zero();
        self.positions.insert(symbol.to_string(), position);
        self.wallet_balance = self.wallet_balance.add(&pnl).sub(&fee);

        let seq = {
            let counter = self.seqs.entry(symbol.to_string()).or_insert(0);
            *counter += 1;
            *counter
        };
        let exec_id = self.fresh_id("fake-exec");
        self.executions.push(ExecutionRow {
            symbol: symbol.to_string(),
            time,
            seq,
            json: json!({
                "symbol": symbol,
                "orderId": ctx.order_id,
                "orderLinkId": ctx.link_id,
                "side": side,
                "orderQty": ctx.order_qty.to_fixed(),
                "execId": exec_id,
                "execPrice": price.to_fixed(),
                "execQty": qty.to_fixed(),
                "execFee": fee.to_fixed(),
                "execType": exec_type,
                "execTime": time.to_string(),
                // Bybit's own example of an opening fill writes the key empty, not "0".
                "closedSize": if closed.is_zero() { String::new() } else { closed.to_fixed() },
                "isMaker": false,
                "seq": seq,
                "markPrice": self.price(symbol).to_fixed(),
                "stopOrderType": ctx.stop_order_type,
                "createType": ctx.create_type,
            }),
        });
        if !closed.is_zero() {
            self.closed.push(ClosedRow {
                symbol: symbol.to_string(),
                time,
                json: json!({
                    "symbol": symbol,
                    "orderId": ctx.order_id,
                    "side": side,
                    "qty": closed.to_fixed(),
                    "closedSize": closed.to_fixed(),
                    "avgEntryPrice": entry_avg.to_fixed(),
                    "avgExitPrice": price.to_fixed(),
                    "closedPnl": pnl.sub(&fee).to_fixed(),
                    "leverage": self.leverage_of(symbol).to_fixed(),
                    "openFee": "0",
                    "closeFee": fee.to_fixed(),
                    "createdTime": time.to_string(),
                    "updatedTime": time.to_string(),
                    "execType": exec_type,
                }),
            });
        }
        if flat {
            // A reduce-only order or attached leg has nothing left to reduce.
            let now = self.tick();
            for order in &mut self.orders {
                if order.symbol == symbol
                    && order.is_open()
                    && (order.reduce_only || order.is_leg())
                {
                    order.status = "Deactivated".into();
                    order.updated = now;
                    order.closed_at = Some(now);
                }
            }
        }
        (opened, closed)
    }

    /// Fills `qty` of an open order at `price`, books the order, and creates attached legs.
    fn fill_order(&mut self, index: usize, qty: &Dec, price: &Dec) {
        let order = self.orders[index].clone();
        let ctx = FillCtx {
            order_id: order.order_id.clone(),
            link_id: order.link_id.clone(),
            order_qty: order.qty.clone(),
            stop_order_type: order.stop_order_type.clone(),
            create_type: order.create_type.clone(),
        };
        let (opened, _) = self.apply_fill(&order.symbol, &order.side, qty, price, &ctx, "Trade");
        let time = self.tick();
        let fee = price.mul(qty).mul(&dec(TAKER_FEE));
        {
            let order = &mut self.orders[index];
            order.cum_qty = order.cum_qty.add(qty);
            order.cum_value = order.cum_value.add(&price.mul(qty));
            order.cum_fee = order.cum_fee.add(&fee);
            order.avg_price = order
                .cum_value
                .div(&order.cum_qty)
                .unwrap_or_else(|_| price.clone());
            order.updated = time;
            if order.cum_qty.gte(&order.qty) {
                order.status = "Filled".into();
                order.closed_at = Some(time);
            } else {
                order.status = "PartiallyFilled".into();
            }
        }
        let attached = !order.take_profit.is_empty() || !order.stop_loss.is_empty();
        if attached && order.tpsl_mode == "Partial" && !opened.is_zero() {
            self.attach_legs(&order, &opened);
        }
    }

    /// Bybit creates attached partial legs on fill, "with the qty you actually fill", with
    /// order link ids of its own (here `fake-leg-*`, never the client's).
    fn attach_legs(&mut self, parent: &Order, qty: &Dec) {
        let closing_side = if parent.side == "Buy" { "Sell" } else { "Buy" };
        let long = parent.side == "Buy";
        let legs = [
            (
                "PartialTakeProfit",
                &parent.take_profit,
                &parent.tp_order_type,
                long,
            ),
            (
                "PartialStopLoss",
                &parent.stop_loss,
                &parent.sl_order_type,
                !long,
            ),
        ];
        for (kind, trigger, order_type, rises) in legs {
            if trigger.is_empty() {
                continue;
            }
            let time = self.tick();
            if let Some(existing) = self.orders.iter_mut().find(|order| {
                order.parent == parent.link_id && order.stop_order_type == kind && order.is_open()
            }) {
                existing.qty = existing.qty.add(qty);
                existing.updated = time;
                continue;
            }
            let order_id = self.fresh_id("fake-leg-order");
            let link_id = self.fresh_id("fake-leg");
            self.orders.push(Order {
                order_id,
                link_id,
                parent: parent.link_id.clone(),
                symbol: parent.symbol.clone(),
                side: closing_side.to_string(),
                order_type: if order_type.is_empty() {
                    "Market".into()
                } else {
                    order_type.clone()
                },
                price: "0".into(),
                qty: qty.clone(),
                status: "Untriggered".into(),
                avg_price: dec("0"),
                cum_qty: dec("0"),
                cum_value: dec("0"),
                cum_fee: dec("0"),
                stop_order_type: kind.to_string(),
                create_type: format!("CreateBy{kind}"),
                trigger_price: trigger.clone(),
                trigger_direction: if rises { 1 } else { 2 },
                take_profit: String::new(),
                stop_loss: String::new(),
                tpsl_mode: String::new(),
                tp_order_type: String::new(),
                sl_order_type: String::new(),
                reduce_only: true,
                close_on_trigger: true,
                created: time,
                updated: time,
                closed_at: None,
            });
        }
    }

    /// Fires every conditional order the price has reached and fills every resting limit order it
    /// has crossed.
    fn evaluate(&mut self, symbol: &str) {
        let price = self.price(symbol);
        let triggered: Vec<usize> = self
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| order.symbol == symbol && order.status == "Untriggered")
            .filter(|(_, order)| {
                let trigger = dec(&order.trigger_price);
                match order.trigger_direction {
                    1 => price.gte(&trigger),
                    _ => price.lte(&trigger),
                }
            })
            .map(|(index, _)| index)
            .collect();
        for index in triggered {
            self.trigger(index, &price);
        }
        let crossed: Vec<usize> = self
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.symbol == symbol
                    && order.order_type == "Limit"
                    && matches!(order.status.as_str(), "New" | "PartiallyFilled")
            })
            .filter(|(_, order)| {
                let limit = dec(&order.price);
                if order.side == "Buy" {
                    price.lte(&limit)
                } else {
                    price.gte(&limit)
                }
            })
            .map(|(index, _)| index)
            .collect();
        for index in crossed {
            let order = &self.orders[index];
            let rest = order.qty.sub(&order.cum_qty);
            let limit = dec(&order.price);
            self.fill_order(index, &rest, &limit);
        }
    }

    fn trigger(&mut self, index: usize, price: &Dec) {
        let time = self.tick();
        let order = self.orders[index].clone();
        self.orders[index].updated = time;
        let reducing = order.reduce_only || order.close_on_trigger || order.is_leg();
        let mut qty = order.qty.sub(&order.cum_qty);
        if reducing {
            let held = self
                .positions
                .get(&order.symbol)
                .filter(|position| position.side != order.side)
                .map(|position| position.size.clone())
                .unwrap_or_else(|| dec("0"));
            qty = qty.min(&held);
        }
        if qty.is_zero() {
            let order = &mut self.orders[index];
            order.status = "Deactivated".into();
            order.closed_at = Some(time);
            return;
        }
        if order.order_type == "Limit" {
            // Triggered: it now rests as an ordinary limit order, filled if it already crosses.
            self.orders[index].status = "New".into();
            return;
        }
        self.orders[index].status = "Triggered".into();
        self.fill_order(index, &qty, price);
    }

    fn open_orders_on(&self, symbol: &str) -> impl Iterator<Item = &Order> {
        let symbol = symbol.to_string();
        self.orders
            .iter()
            .filter(move |order| order.symbol == symbol && order.is_open())
    }
}

/// An error answer: (retCode, retMsg).
type Failure = (i64, String);
/// A success answer: (result, retExtInfo).
type Success = (Value, Value);

fn fail<T>(code: i64, msg: &str) -> Result<T, Failure> {
    Err((code, msg.to_string()))
}

fn envelope(code: i64, msg: &str, result: Value, ext: Value, time: i64) -> HttpReply {
    HttpReply {
        status: 200,
        body: json!({
            "retCode": code,
            "retMsg": msg,
            "result": result,
            "retExtInfo": ext,
            "time": time,
        })
        .to_string()
        .into_bytes(),
    }
}

fn paginate(rows: Vec<Value>, limit: usize, cursor: Option<&String>, extra: Value) -> Value {
    let start = cursor
        .and_then(|cursor| cursor.parse::<usize>().ok())
        .unwrap_or(0);
    let end = (start + limit.max(1)).min(rows.len());
    let slice: Vec<Value> = rows.get(start..end).unwrap_or(&[]).to_vec();
    let next = if end < rows.len() {
        end.to_string()
    } else {
        String::new()
    };
    let mut page = json!({ "category": "linear", "list": slice, "nextPageCursor": next });
    if let (Some(page), Some(extra)) = (page.as_object_mut(), extra.as_object()) {
        page.extend(extra.clone());
    }
    page
}

impl FakeState {
    fn handle(
        &mut self,
        request: &HttpRequest,
        path: &str,
        query: &str,
    ) -> Result<Success, Failure> {
        let body = request.body.clone().unwrap_or_default();
        let payload = if request.method == "POST" {
            body.as_str()
        } else {
            query
        };
        let params: BTreeMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        // Market data is public: Bybit answers it without a key, so no whitelist applies.
        let unsigned_market =
            path.starts_with("/v5/market/") && request.header("X-BAPI-API-KEY").is_none();
        if unsigned_market && request.method == "GET" {
            return match path {
                "/v5/market/instruments-info" => Ok((self.instruments_page(&params), json!({}))),
                _ => fail(10001, "Unknown path or method"),
            };
        }
        if let Some((code, msg)) = &self.refuse_signed {
            if self
                .refuse_signed_path
                .as_deref()
                .is_none_or(|refused| refused == path)
            {
                return fail(*code, msg);
            }
        }
        self.authenticate(request, payload)?;
        self.check_whitelist(&params, &body)?;
        let write = request.method == "POST";
        if write && (self.read_only || !self.can_trade) {
            return fail(10005, "Permission denied for current apikey");
        }
        let json_body = if write {
            serde_json::from_str::<Value>(&body)
                .map_err(|_| (10001, "Request parameter error".to_string()))?
        } else {
            Value::Null
        };
        match (request.method, path) {
            ("GET", "/v5/user/query-api") => Ok((self.query_api(), json!({}))),
            ("GET", "/v5/account/info") => Ok((
                json!({
                    "marginMode": self.margin_mode,
                    "updatedTime": self.now().to_string(),
                    "unifiedMarginStatus": self.uta_status,
                    "dcpStatus": "OFF",
                    "timeWindow": 10,
                    "smpGroup": 0,
                    "isMasterTrader": false,
                    "spotHedgingStatus": "OFF",
                }),
                json!({}),
            )),
            ("GET", "/v5/account/wallet-balance") => Ok((self.wallet_json(), json!({}))),
            ("GET", "/v5/position/list") => self.position_list(&params).map(|r| (r, json!({}))),
            ("GET", "/v5/market/instruments-info") => {
                Ok((self.instruments_page(&params), json!({})))
            }
            ("GET", "/v5/order/realtime") => self.order_list(&params, true).map(|r| (r, json!({}))),
            ("GET", "/v5/order/history") => self.order_list(&params, false).map(|r| (r, json!({}))),
            ("GET", "/v5/execution/list") => self.execution_list(&params).map(|r| (r, json!({}))),
            ("GET", "/v5/position/closed-pnl") => {
                self.closed_pnl_list(&params).map(|r| (r, json!({})))
            }
            ("POST", "/v5/position/set-leverage") => {
                self.set_leverage(&json_body).map(|r| (r, json!({})))
            }
            ("POST", "/v5/order/create") => self.create_order(&json_body).map(|r| (r, json!({}))),
            ("POST", "/v5/order/cancel") => {
                let (symbol, id, by_link) = cancel_target(&json_body);
                self.cancel(&symbol, &id, by_link).map(|r| (r, json!({})))
            }
            ("POST", "/v5/order/cancel-batch") => self.cancel_batch(&json_body),
            _ => fail(10001, "Unknown path or method"),
        }
    }

    fn check_whitelist(
        &self,
        params: &BTreeMap<String, String>,
        body: &str,
    ) -> Result<(), Failure> {
        let Some(whitelist) = &self.symbol_whitelist else {
            return Ok(());
        };
        let from_body = serde_json::from_str::<Value>(body).ok().and_then(|body| {
            body.get("symbol")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        match params.get("symbol").cloned().or(from_body) {
            Some(symbol) if !whitelist.contains(&symbol) => fail(
                10029,
                "The requested symbol is invalid, please check symbol whitelist",
            ),
            _ => Ok(()),
        }
    }

    fn authenticate(&self, request: &HttpRequest, payload: &str) -> Result<(), Failure> {
        let header = |name: &str| request.header(name).unwrap_or("");
        if header("X-BAPI-API-KEY") != API_KEY {
            return fail(10003, "API key is invalid.");
        }
        let timestamp = header("X-BAPI-TIMESTAMP");
        let recv_window = header("X-BAPI-RECV-WINDOW");
        let expected = sign(SECRET_KEY, timestamp, API_KEY, recv_window, payload);
        if header("X-BAPI-SIGN") != expected {
            return fail(10004, "error sign!");
        }
        let (Ok(timestamp), Ok(window)) = (timestamp.parse::<i64>(), recv_window.parse::<i64>())
        else {
            return fail(
                10002,
                "invalid request, please check your server timestamp or recv_window param",
            );
        };
        let now = self.now();
        if timestamp < now - window || timestamp >= now + 1000 {
            return fail(
                10002,
                "invalid request, please check your server timestamp or recv_window param",
            );
        }
        Ok(())
    }

    fn query_api(&self) -> Value {
        let mut wallet: Vec<&str> = Vec::new();
        if self.transfer {
            wallet.push("AccountTransfer");
        }
        if self.withdraw {
            wallet.push("Withdraw");
        }
        json!({
            "id": "1001",
            "note": "fake",
            "apiKey": API_KEY,
            "readOnly": i32::from(self.read_only),
            "secret": "",
            "permissions": {
                "ContractTrade": if self.can_trade { json!(["Order", "Position"]) } else { json!([]) },
                "Spot": [],
                "Wallet": wallet,
                "Options": [],
                "Derivatives": [],
                "Exchange": [],
            },
            "ips": ["*"],
            "userID": 1001,
            "inviterID": 0,
            "vipLevel": "No VIP",
            "mktMakerLevel": "0",
            "affiliateID": 0,
            "rsaPublicKey": "",
            "isMaster": self.parent_uid == "0",
            "parentUid": self.parent_uid,
            "uta": i32::from(self.uta_status > 1),
            "kycLevel": "LEVEL_DEFAULT",
            "expiredAt": "1970-01-01T00:00:00Z",
            "createdAt": "2024-01-01T00:00:00Z",
        })
    }

    fn wallet_json(&self) -> Value {
        let (upl, im) = self.totals();
        let equity = self.wallet_balance.add(&upl);
        let cum_realised = self
            .positions
            .values()
            .fold(dec("0"), |sum, position| sum.add(&position.cur_realised));
        json!({
            "list": [{
                "accountType": "UNIFIED",
                "totalEquity": equity.to_fixed(),
                "totalAvailableBalance": equity.sub(&im).to_fixed(),
                "totalPerpUPL": upl.to_fixed(),
                "coin": [{
                    "coin": "USDT",
                    "equity": equity.to_fixed(),
                    "walletBalance": self.wallet_balance.to_fixed(),
                    "unrealisedPnl": upl.to_fixed(),
                    "cumRealisedPnl": cum_realised.to_fixed(),
                    "totalPositionIM": im.to_fixed(),
                    "totalOrderIM": "0",
                    "locked": "0",
                }],
            }],
        })
    }

    fn position_row(&self, symbol: &str, position: Option<&Position>, idx: i64) -> Value {
        let zero = dec("0");
        let (side, size, avg, created, updated, realised, upl, im) = match position {
            Some(position) if !position.size.is_zero() => (
                position.side.clone(),
                position.size.clone(),
                position.avg.clone(),
                position.created,
                position.updated,
                position.cur_realised.clone(),
                self.unrealised(symbol, position),
                self.position_im(symbol, position),
            ),
            _ => (
                String::new(),
                zero.clone(),
                zero.clone(),
                0,
                0,
                zero.clone(),
                zero.clone(),
                zero.clone(),
            ),
        };
        let leverage = self.leverage_of(symbol);
        let liq = if size.is_zero() {
            String::new()
        } else {
            // Entry moved by the margin per unit: a simple isolated-margin model.
            let move_by = avg.div(&leverage).unwrap_or_else(|_| dec("0"));
            if side == "Buy" {
                avg.sub(&move_by)
            } else {
                avg.add(&move_by)
            }
            .to_fixed()
        };
        json!({
            "positionIdx": idx,
            "symbol": symbol,
            "side": side,
            "size": size.to_fixed(),
            "avgPrice": avg.to_fixed(),
            "positionValue": avg.mul(&size).to_fixed(),
            "positionStatus": "Normal",
            "leverage": leverage.to_fixed(),
            "markPrice": self.price(symbol).to_fixed(),
            "liqPrice": liq,
            "positionIM": im.to_fixed(),
            "takeProfit": "0",
            "stopLoss": "0",
            "trailingStop": "0",
            "unrealisedPnl": upl.to_fixed(),
            "curRealisedPnl": realised.to_fixed(),
            "cumRealisedPnl": realised.to_fixed(),
            "createdTime": created.to_string(),
            "updatedTime": updated.to_string(),
            "seq": self.seqs.get(symbol).copied().unwrap_or(0),
        })
    }

    fn position_list(&self, params: &BTreeMap<String, String>) -> Result<Value, Failure> {
        let limit = params
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(20)
            .clamp(1, 200);
        let rows: Vec<Value> = if let Some(symbol) = params.get("symbol") {
            if self.spec(symbol).is_none() {
                return fail(10001, "params error: symbol invalid");
            }
            let position = self.positions.get(symbol);
            if self.hedge_mode {
                // Hedge mode: one row per side, even when empty. The fake holds one net
                // position, shown on the side it is on.
                let held = position.filter(|position| !position.size.is_zero());
                let long = held.filter(|position| position.side == "Buy");
                let short = held.filter(|position| position.side == "Sell");
                vec![
                    self.position_row(symbol, long, 1),
                    self.position_row(symbol, short, 2),
                ]
            } else {
                vec![self.position_row(symbol, position, 0)]
            }
        } else if params.get("settleCoin").is_some() {
            self.positions
                .iter()
                .filter(|(_, position)| !position.size.is_zero())
                .map(|(symbol, position)| {
                    let idx = match (self.hedge_mode, position.side.as_str()) {
                        (true, "Buy") => 1,
                        (true, _) => 2,
                        _ => 0,
                    };
                    self.position_row(symbol, Some(position), idx)
                })
                .collect()
        } else {
            return fail(10001, "params error: symbol or settleCoin is required");
        };
        Ok(paginate(rows, limit, params.get("cursor"), json!({})))
    }

    fn instruments_page(&self, params: &BTreeMap<String, String>) -> Value {
        let mut limit = params
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(500)
            .clamp(1, 1000);
        if let Some(cap) = self.instruments_page_size {
            limit = limit.min(cap.max(1));
        }
        let rows: Vec<Value> = self
            .instruments
            .iter()
            .filter(|row| {
                params
                    .get("symbol")
                    .is_none_or(|symbol| row["symbol"] == *symbol)
            })
            .cloned()
            .collect();
        paginate(rows, limit, params.get("cursor"), json!({}))
    }

    fn set_leverage(&mut self, body: &Value) -> Result<Value, Failure> {
        let symbol = body["symbol"].as_str().unwrap_or_default().to_string();
        let Some(spec) = self.spec(&symbol) else {
            return fail(10001, "params error: symbol invalid");
        };
        let max = dec(spec["leverageFilter"]["maxLeverage"]
            .as_str()
            .unwrap_or("1"));
        let buy = body["buyLeverage"].as_str().unwrap_or_default();
        let sell = body["sellLeverage"].as_str().unwrap_or_default();
        if buy != sell || Dec::parse(buy).is_err() {
            return fail(
                10001,
                "params error: buyLeverage and sellLeverage must be equal in one-way mode",
            );
        }
        let wanted = dec(buy);
        if wanted.lt(&dec("1")) || wanted.gt(&max) {
            return fail(110013, "Parameter error: leverage out of range");
        }
        if self.leverage_of(&symbol).eq_value(&wanted) {
            return fail(110043, "leverage not modified");
        }
        self.leverage.insert(symbol, wanted);
        Ok(json!({}))
    }

    fn create_order(&mut self, body: &Value) -> Result<Value, Failure> {
        let text = |key: &str| body[key].as_str().unwrap_or_default().to_string();
        let flag = |key: &str| body[key].as_bool().unwrap_or(false);
        let symbol = text("symbol");
        let Some(spec) = self.spec(&symbol).cloned() else {
            return fail(10001, "params error: symbol invalid");
        };
        if body["category"] != "linear" {
            return fail(10001, "params error: category invalid");
        }
        let side = text("side");
        if side != "Buy" && side != "Sell" {
            return fail(10001, "params error: side invalid");
        }
        let order_type = text("orderType");
        if order_type != "Market" && order_type != "Limit" {
            return fail(10001, "params error: orderType invalid");
        }
        let link_id = text("orderLinkId");
        if link_id.is_empty() {
            return fail(10001, "params error: orderLinkId is required");
        }
        let position_idx = body["positionIdx"].as_i64().unwrap_or(0);
        if (position_idx == 0) == self.hedge_mode {
            return fail(10001, "position idx not match position mode");
        }
        if self.orders.iter().any(|order| order.link_id == link_id) {
            return fail(110072, "OrderLinkedID is duplicate");
        }
        let qty_text = text("qty");
        let Ok(qty) = Dec::parse(&qty_text) else {
            return fail(10001, "params error: qty invalid");
        };
        let step = dec(spec["lotSizeFilter"]["qtyStep"].as_str().unwrap_or("1"));
        let minimum = dec(spec["lotSizeFilter"]["minOrderQty"].as_str().unwrap_or("0"));
        let on_step = qty
            .floor_to_step(&step)
            .is_ok_and(|floored| floored.eq_value(&qty));
        if qty.lt(&minimum) || !on_step {
            return fail(110017, "Order qty has been truncated to zero");
        }
        let price = text("price");
        if order_type == "Limit" && Dec::parse(&price).is_err() {
            return fail(10001, "params error: price is required for a limit order");
        }
        let reduce_only = flag("reduceOnly");
        let take_profit = text("takeProfit");
        let stop_loss = text("stopLoss");
        if reduce_only && (!take_profit.is_empty() || !stop_loss.is_empty()) {
            return fail(
                10001,
                "takeProfit and stopLoss cannot be set when reduceOnly is true",
            );
        }
        let trigger_price = text("triggerPrice");
        let conditional = !trigger_price.is_empty();
        let trigger_direction = body["triggerDirection"].as_i64().unwrap_or(0);
        if conditional && !(trigger_direction == 1 || trigger_direction == 2) {
            return fail(10001, "params error: triggerDirection is required");
        }
        let market = self.price(&symbol);
        // Bybit refuses a conditional order whose trigger the price has already passed, rather
        // than firing it at once.
        if conditional {
            let trigger = dec(&trigger_price);
            if trigger_direction == 1 && trigger.lte(&market) {
                return fail(
                    110092,
                    &format!(
                        "expect Rising, but trigger_price[{trigger_price}] <= current[{}]",
                        market
                    ),
                );
            }
            if trigger_direction == 2 && trigger.gte(&market) {
                return fail(
                    110093,
                    &format!(
                        "expect Falling, but trigger_price[{trigger_price}] >= current[{}]",
                        market
                    ),
                );
            }
        }
        let held = self
            .positions
            .get(&symbol)
            .filter(|position| !position.size.is_zero() && position.side != side)
            .map(|position| position.size.clone())
            .unwrap_or_else(|| dec("0"));
        let mut fill_qty = qty.clone();
        if !conditional && reduce_only {
            if held.is_zero() {
                return fail(110017, "Reduce-only rule not satisfied");
            }
            fill_qty = qty.min(&held);
        }
        if !conditional && !reduce_only {
            let reference = if order_type == "Limit" {
                dec(&price)
            } else {
                market.clone()
            };
            let required = reference
                .mul(&qty)
                .div(&self.leverage_of(&symbol))
                .unwrap_or_else(|_| dec("0"));
            if required.gt(&self.available()) {
                return fail(110007, "Insufficient available balance");
            }
        }
        let time = self.tick();
        let order_id = self.fresh_id("fake-order");
        let index = self.orders.len();
        self.orders.push(Order {
            order_id: order_id.clone(),
            link_id: link_id.clone(),
            parent: String::new(),
            symbol: symbol.clone(),
            side: side.clone(),
            order_type: order_type.clone(),
            price: if order_type == "Limit" {
                price.clone()
            } else {
                "0".into()
            },
            qty: qty.clone(),
            status: if conditional {
                "Untriggered".into()
            } else {
                "New".into()
            },
            avg_price: dec("0"),
            cum_qty: dec("0"),
            cum_value: dec("0"),
            cum_fee: dec("0"),
            stop_order_type: if conditional {
                "Stop".into()
            } else {
                String::new()
            },
            create_type: if conditional {
                "CreateByStopOrder".into()
            } else {
                "CreateByUser".into()
            },
            trigger_price: trigger_price.clone(),
            trigger_direction: if conditional { trigger_direction } else { 0 },
            take_profit,
            stop_loss,
            tpsl_mode: text("tpslMode"),
            tp_order_type: text("tpOrderType"),
            sl_order_type: text("slOrderType"),
            reduce_only,
            close_on_trigger: flag("closeOnTrigger"),
            created: time,
            updated: time,
            closed_at: None,
        });
        if !conditional {
            let limit = dec(&price);
            let crosses = order_type == "Market"
                || (side == "Buy" && market.lte(&limit))
                || (side == "Sell" && market.gte(&limit));
            if crosses {
                self.fill_order(index, &fill_qty, &market);
                if fill_qty.lt(&qty) {
                    // A reduce-only order larger than the position is cut to it.
                    let now = self.tick();
                    let order = &mut self.orders[index];
                    order.status = "Cancelled".into();
                    order.updated = now;
                    order.closed_at = Some(now);
                }
            }
        }
        self.evaluate(&symbol);
        Ok(json!({ "orderId": order_id, "orderLinkId": link_id }))
    }

    fn cancel(&mut self, symbol: &str, id: &str, by_link: bool) -> Result<Value, Failure> {
        let time = self.tick();
        let found = self.orders.iter_mut().find(|order| {
            order.symbol == symbol
                && order.is_open()
                && if by_link {
                    order.link_id == id
                } else {
                    order.order_id == id
                }
        });
        let Some(order) = found else {
            return fail(110001, "Order does not exist");
        };
        order.status = "Cancelled".into();
        order.updated = time;
        order.closed_at = Some(time);
        Ok(json!({ "orderId": order.order_id, "orderLinkId": order.link_id }))
    }

    fn cancel_batch(&mut self, body: &Value) -> Result<Success, Failure> {
        let requests = body["request"].as_array().cloned().unwrap_or_default();
        if requests.len() > 20 {
            return fail(10001, "params error: at most 20 orders per cancel-batch");
        }
        let mut results = Vec::new();
        let mut statuses = Vec::new();
        for request in &requests {
            let (symbol, id, by_link) = cancel_target(request);
            match self.cancel(&symbol, &id, by_link) {
                Ok(row) => {
                    results.push(json!({
                        "category": "linear",
                        "symbol": symbol,
                        "orderId": row["orderId"],
                        "orderLinkId": row["orderLinkId"],
                    }));
                    statuses.push(json!({ "code": 0, "msg": "OK" }));
                }
                Err((code, msg)) => {
                    results.push(json!({
                        "category": "linear",
                        "symbol": symbol,
                        "orderId": "",
                        "orderLinkId": if by_link { id } else { String::new() },
                    }));
                    statuses.push(json!({ "code": code, "msg": msg }));
                }
            }
        }
        Ok((json!({ "list": results }), json!({ "list": statuses })))
    }

    fn require_scope(params: &BTreeMap<String, String>) -> Result<(), Failure> {
        if params.get("category").map(String::as_str) != Some("linear") {
            return fail(10001, "params error: category invalid");
        }
        Ok(())
    }

    fn order_list(
        &self,
        params: &BTreeMap<String, String>,
        realtime: bool,
    ) -> Result<Value, Failure> {
        Self::require_scope(params)?;
        if !["symbol", "settleCoin", "baseCoin"]
            .iter()
            .any(|scope| params.contains_key(*scope))
        {
            return fail(
                10001,
                "params error: symbol, baseCoin or settleCoin is required",
            );
        }
        let now = self.now();
        // Bybit: `openOnly` 0 (the default) lists open orders only, 1 the most recent closed ones
        // it keeps (500); a query by `orderId` or `orderLinkId` ignores it and reads both.
        let by_id = params.contains_key("orderId") || params.contains_key("orderLinkId");
        let closed_only = params.get("openOnly").is_some_and(|flag| flag == "1");
        let mut closed: Vec<&Order> = self
            .orders
            .iter()
            .filter(|order| !order.is_open())
            .collect();
        closed.sort_by_key(|order| std::cmp::Reverse(order.closed_at.unwrap_or(0)));
        let mut visible: Vec<&Order> = if realtime {
            let mut list: Vec<&Order> = Vec::new();
            if by_id || !closed_only {
                list.extend(self.orders.iter().filter(|order| order.is_open()));
            }
            if by_id || closed_only {
                list.extend(closed.into_iter().take(self.realtime_closed_kept));
            }
            list
        } else {
            closed
                .into_iter()
                .filter(|order| {
                    let age = now - order.closed_at.unwrap_or(now);
                    // Orders with fills stay; those without only for the last 24 hours.
                    !order.cum_qty.is_zero() || age <= DAY_MS
                })
                .collect()
        };
        visible.retain(|order| {
            params
                .get("symbol")
                .is_none_or(|symbol| &order.symbol == symbol)
                && params
                    .get("orderLinkId")
                    .is_none_or(|id| &order.link_id == id)
                && params.get("orderId").is_none_or(|id| &order.order_id == id)
                && params
                    .get("orderFilter")
                    .is_none_or(|filter| match filter.as_str() {
                        "Order" => order.trigger_price.is_empty(),
                        "StopOrder" => !order.trigger_price.is_empty() && !order.is_leg(),
                        "tpslOrder" => order.is_leg(),
                        _ => true,
                    })
        });
        visible.sort_by_key(|order| std::cmp::Reverse((order.created, order.order_id.clone())));
        let rows: Vec<Value> = visible.into_iter().map(Order::json).collect();
        let limit = params
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(20)
            .clamp(1, 50);
        Ok(paginate(rows, limit, params.get("cursor"), json!({})))
    }

    /// The `startTime`/`endTime` window of `execution/list` and `closed-pnl`: at most 7 days,
    /// the last 7 days when neither is given.
    fn window(&self, params: &BTreeMap<String, String>) -> Result<(i64, i64), Failure> {
        // Fills made within the same millisecond are stamped a little ahead of the clock.
        let now = self.now().max(self.last_time);
        let start = params.get("startTime").and_then(|v| v.parse::<i64>().ok());
        let end = params.get("endTime").and_then(|v| v.parse::<i64>().ok());
        let (start, end) = match (start, end) {
            (Some(start), Some(end)) => (start, end),
            (Some(start), None) => (start, start + 7 * DAY_MS),
            (None, Some(end)) => (end - 7 * DAY_MS, end),
            (None, None) => (now - 7 * DAY_MS, now),
        };
        if end - start > 7 * DAY_MS {
            return fail(10001, "params error: the time span is more than 7 days");
        }
        Ok((start, end))
    }

    fn execution_list(&self, params: &BTreeMap<String, String>) -> Result<Value, Failure> {
        Self::require_scope(params)?;
        // Bybit: with orderId or orderLinkId, every other parameter is ignored. How far back
        // such a read reaches is not documented; the fake keeps the default 7 days.
        let by_id = params.contains_key("orderId") || params.contains_key("orderLinkId");
        let params = &if by_id {
            params
                .iter()
                .filter(|(name, _)| {
                    matches!(
                        name.as_str(),
                        "category" | "orderId" | "orderLinkId" | "limit" | "cursor"
                    )
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        } else {
            params.clone()
        };
        let (start, end) = self.window(params)?;
        let mut rows: Vec<&ExecutionRow> = self
            .executions
            .iter()
            .filter(|row| {
                row.time >= start
                    && row.time <= end
                    && params
                        .get("symbol")
                        .is_none_or(|symbol| &row.symbol == symbol)
                    && params
                        .get("orderLinkId")
                        .is_none_or(|id| row.json["orderLinkId"] == *id)
                    && params
                        .get("orderId")
                        .is_none_or(|id| row.json["orderId"] == *id)
                    && params
                        .get("execType")
                        .is_none_or(|kind| row.json["execType"] == *kind)
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse((row.time, row.seq)));
        let rows: Vec<Value> = rows.into_iter().map(|row| row.json.clone()).collect();
        let limit = params
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(50)
            .clamp(1, 100);
        Ok(paginate(rows, limit, params.get("cursor"), json!({})))
    }

    fn closed_pnl_list(&self, params: &BTreeMap<String, String>) -> Result<Value, Failure> {
        Self::require_scope(params)?;
        let (start, end) = self.window(params)?;
        let mut rows: Vec<&ClosedRow> = self
            .closed
            .iter()
            .filter(|row| {
                row.time >= start
                    && row.time <= end
                    && params
                        .get("symbol")
                        .is_none_or(|symbol| &row.symbol == symbol)
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.time));
        let rows: Vec<Value> = rows
            .into_iter()
            .skip(self.closed_rows_late)
            .map(|row| row.json.clone())
            .collect();
        let limit = params
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(50)
            .clamp(1, 100);
        Ok(paginate(rows, limit, params.get("cursor"), json!({})))
    }
}

fn cancel_target(body: &Value) -> (String, String, bool) {
    let symbol = body["symbol"].as_str().unwrap_or_default().to_string();
    match body["orderId"].as_str().filter(|id| !id.is_empty()) {
        Some(id) => (symbol, id.to_string(), false),
        None => (
            symbol,
            body["orderLinkId"].as_str().unwrap_or_default().to_string(),
            true,
        ),
    }
}

/// The fake exchange. Share it as an `Arc`; hand [`FakeBybit::transport`] to a client.
pub struct FakeBybit {
    state: Mutex<FakeState>,
}

struct FakeTransport(Arc<FakeBybit>);

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let reply = self.0.handle(&request);
        Box::pin(async move { reply })
    }
}

impl FakeBybit {
    pub fn new() -> Arc<Self> {
        Arc::new(FakeBybit {
            state: Mutex::new(FakeState::new()),
        })
    }

    /// The knobs, recorders and state. Do not hold it across a call to the client.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .expect("the fake's lock is never poisoned")
    }

    pub fn transport(self: &Arc<Self>) -> Arc<dyn Transport> {
        Arc::new(FakeTransport(self.clone()))
    }

    /// A client of the demo environment that talks to this fake.
    pub fn client(self: &Arc<Self>) -> BybitClient {
        BybitClient::new(BybitEnv::Demo, credentials(), Some(self.transport()))
    }

    /// Moves a symbol's price, fires the conditional orders it reaches and fills the resting
    /// limit orders it crosses.
    pub fn set_price(&self, symbol: &str, price: &str) {
        let mut state = self.state();
        state.prices.insert(symbol.to_string(), dec(price));
        state.evaluate(symbol);
    }

    /// Fills `qty` of a resting order at its own price (a partial fill of a limit order).
    pub fn fill_resting(&self, order_link_id: &str, qty: &str) {
        let mut state = self.state();
        let Some(index) = state
            .orders
            .iter()
            .position(|order| order.link_id == order_link_id && order.is_open())
        else {
            return;
        };
        let order = &state.orders[index];
        let price = if order.order_type == "Limit" {
            dec(&order.price)
        } else {
            state.price(&order.symbol)
        };
        let rest = order.qty.sub(&order.cum_qty);
        let qty = dec(qty).min(&rest);
        state.fill_order(index, &qty, &price);
    }

    /// Closes the whole position at the current price as the exchange does, with `exec_type`
    /// `BustTrade` (liquidation) or `AdlTrade`, an empty `orderLinkId` and no client order.
    pub fn system_close(&self, symbol: &str, exec_type: &str) {
        let mut state = self.state();
        let Some(position) = state.positions.get(symbol).cloned() else {
            return;
        };
        if position.size.is_zero() {
            return;
        }
        let side = if position.side == "Buy" {
            "Sell"
        } else {
            "Buy"
        };
        let price = state.price(symbol);
        let order_id = state.fresh_id("fake-system-order");
        let ctx = FillCtx {
            order_id,
            link_id: String::new(),
            order_qty: position.size.clone(),
            stop_order_type: String::new(),
            create_type: if exec_type == "BustTrade" {
                "CreateByLiquidation".into()
            } else {
                "CreateByAdl_PassThrough".into()
            },
        };
        state.apply_fill(symbol, side, &position.size, &price, &ctx, exec_type);
    }

    /// A market order placed outside MochiPrep, filled at once at the current price.
    pub fn outside_trade(&self, symbol: &str, side: &str, qty: &str) {
        let mut state = self.state();
        let price = state.price(symbol);
        let ctx = FillCtx {
            order_id: state.fresh_id("fake-outside-order"),
            link_id: String::new(),
            order_qty: dec(qty),
            stop_order_type: String::new(),
            create_type: "CreateByUser".into(),
        };
        state.apply_fill(symbol, side, &dec(qty), &price, &ctx, "Trade");
    }

    /// Moves Bybit's clock forward, so closed orders age.
    pub fn advance_time(&self, ms: i64) {
        self.state().advanced_ms += ms;
    }

    /// The status of an order by the client's `orderLinkId`.
    pub fn order_status(&self, order_link_id: &str) -> Option<String> {
        self.state()
            .orders
            .iter()
            .find(|order| order.link_id == order_link_id)
            .map(|order| order.status.clone())
    }

    /// The fake's own `orderLinkId`s of the legs attached to an entry.
    pub fn leg_ids(&self, parent_link_id: &str) -> Vec<String> {
        self.state()
            .orders
            .iter()
            .filter(|order| order.parent == parent_link_id)
            .map(|order| order.link_id.clone())
            .collect()
    }

    /// The open position of a symbol: (`Buy`/`Sell`, size), or `None` when flat.
    pub fn position(&self, symbol: &str) -> Option<(String, String)> {
        self.state()
            .positions
            .get(symbol)
            .filter(|position| !position.size.is_zero())
            .map(|position| (position.side.clone(), position.size.to_fixed()))
    }

    /// The number of open orders (conditional ones and legs included) on a symbol.
    pub fn open_order_count(&self, symbol: &str) -> usize {
        self.state().open_orders_on(symbol).count()
    }

    fn handle(&self, request: &HttpRequest) -> Result<HttpReply, String> {
        let mut state = self.state();
        let (path, query) = match request.url.split_once('?') {
            Some((head, query)) => (head, query),
            None => (request.url.as_str(), ""),
        };
        let path = path
            .find("/v5/")
            .map(|at| path[at..].to_string())
            .unwrap_or_default();
        state.requests.push(Recorded {
            method: request.method.to_string(),
            path: path.clone(),
            query: query.to_string(),
            body: request.body.clone().unwrap_or_default(),
        });
        if state.down {
            return Err("fetch failed".into());
        }
        let now = state.now();
        if path == "/v5/market/time" {
            return Ok(envelope(
                0,
                "OK",
                json!({ "timeSecond": (now / 1000).to_string(), "timeNano": (now * 1_000_000).to_string() }),
                json!({}),
                now,
            ));
        }
        let write = request.method == "POST";
        let fault = if write {
            state.next_write_fault.take()
        } else {
            state.next_read_fault.take()
        };
        match &fault {
            Some(Fault::DropRequest) => return Err("fetch failed".into()),
            Some(Fault::RetCode(code)) if !matches!(code, 10000 | 10016) => {
                return Ok(envelope(*code, "injected", json!({}), json!({}), now));
            }
            _ => {}
        }
        let outcome = state.handle(request, &path, query);
        let reply = match outcome {
            Ok((result, ext)) => envelope(0, "OK", result, ext, now),
            Err((code, msg)) => envelope(code, &msg, json!({}), json!({}), now),
        };
        match fault {
            None => Ok(reply),
            Some(Fault::LostAnswer) => Err("fetch failed".into()),
            Some(Fault::Http5xx) => Ok(HttpReply {
                status: 502,
                body: b"<html>Bad Gateway</html>".to_vec(),
            }),
            Some(Fault::RetCode(code)) => Ok(envelope(code, "injected", json!({}), json!({}), now)),
            Some(Fault::DropRequest) => unreachable!("returned above"),
        }
    }
}
