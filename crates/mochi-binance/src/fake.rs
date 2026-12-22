//! A small in-memory Binance for tests: one USDⓈ-M futures account in one-way mode, with a margin
//! type and leverage per pair. It checks the key, the signature over the exact bytes sent and the
//! time window of every signed request, and models orders by `clientOrderId`, conditional (algo)
//! orders by `clientAlgoId`, fills with trade ids, liquidation and ADL closes, the wallet, the
//! leverage brackets and the symbol list. Market orders fill at once at the price
//! [`FakeBinance::set_price`] last set; algos and resting limit orders react to that price. Never
//! used outside tests.
//!
//! What it pins is what `docs/EXCHANGES.md` lists as UNCONFIRMED about Binance: it is a model of
//! the documented behaviour, not a recording of the real exchange. Where Binance documents
//! nothing (the client id of the order an algo places, whether a reduce-only algo outlives its
//! position), the fake takes the case that makes the adapter rely on the least.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use mochi_decimal::Dec;
use serde_json::{json, Value};

use crate::client::{
    sign, BinanceClient, BinanceEnv, BoxFuture, Credentials, HttpReply, HttpRequest, Transport,
    OUTCOME_UNKNOWN,
};

pub const API_KEY: &str = "binance-key-abcdef123456";
pub const SECRET_KEY: &str = "binance-secret-abcdef123456";
/// The account's uid, as `GET /api/v3/account` answers it.
pub const UID: i64 = 100_200_300;
/// Binance's cap on algo orders across all symbols.
pub const ALGO_LIMIT: usize = 200;

const DAY_MS: i64 = 86_400_000;
const TAKER_FEE: &str = "0.0005";
const MAKER_FEE: &str = "0.0002";
const FUTURES_HOSTS: [&str; 2] = ["fapi.binance.com", "demo-fapi.binance.com"];
const SPOT_HOSTS: [&str; 2] = ["api.binance.com", "demo-api.binance.com"];

/// The credentials the fake accepts.
pub fn credentials() -> Credentials {
    Credentials::new(API_KEY, SECRET_KEY)
}

impl From<Credentials> for BTreeMap<String, zeroize::Zeroizing<String>> {
    /// The Binance plugin's credential fields, for tests that open a session through the plugin.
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
    /// The request never reaches Binance: nothing is applied, a transport error.
    DropRequest,
    /// A write is applied, then Binance answers HTTP 502 without JSON.
    Http5xx,
    /// HTTP 408 before anything is applied.
    Http408,
    /// `-1007`, `-1006`, `-1000` and `-1001` apply the write first (Binance says the execution
    /// status is unknown). `-1008` is answered with HTTP 503, and any other code with HTTP 400,
    /// before anything is applied.
    Code(i64),
    /// A rate limit (429) or an IP ban (418) with `-1003`, before anything is applied.
    RateLimited(u16),
}

/// One request the fake saw.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub host: String,
    pub path: String,
    pub query: String,
    pub body: String,
}

fn dec(text: &str) -> Dec {
    Dec::parse(text).unwrap_or_else(|_| zero())
}

fn zero() -> Dec {
    Dec::parse("0").expect("zero parses")
}

fn abs(value: &Dec) -> Dec {
    if value.is_negative() {
        value.neg()
    } else {
        value.clone()
    }
}

fn unix_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

#[derive(Clone)]
struct Order {
    order_id: i64,
    client_id: String,
    symbol: String,
    side: String,
    order_type: String,
    time_in_force: String,
    /// 0 for a market order.
    price: Dec,
    orig_qty: Dec,
    executed: Dec,
    cum_quote: Dec,
    status: String,
    reduce_only: bool,
    time: i64,
    update: i64,
}

impl Order {
    fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "NEW" | "PARTIALLY_FILLED")
    }

    /// Binance's lookup rule: a cancelled or expired order without fills is forgotten 3 days
    /// after it was placed, and every order after 90 days.
    fn visible(&self, now: i64) -> bool {
        let age = now - self.time;
        let unfilled_end = matches!(
            self.status.as_str(),
            "CANCELED" | "EXPIRED" | "EXPIRED_IN_MATCH" | "REJECTED"
        ) && self.executed.is_zero();
        age <= 90 * DAY_MS && !(unfilled_end && age > 3 * DAY_MS)
    }

    fn json(&self) -> Value {
        let avg = if self.executed.is_zero() {
            zero()
        } else {
            self.cum_quote
                .div(&self.executed)
                .unwrap_or_else(|_| self.price.clone())
        };
        json!({
            "orderId": self.order_id,
            "symbol": self.symbol,
            "status": self.status,
            "clientOrderId": self.client_id,
            "price": self.price.to_fixed(),
            "avgPrice": avg.to_fixed(),
            "origQty": self.orig_qty.to_fixed(),
            "executedQty": self.executed.to_fixed(),
            "cumQty": self.executed.to_fixed(),
            "cumQuote": self.cum_quote.to_fixed(),
            "timeInForce": self.time_in_force,
            "type": self.order_type,
            "reduceOnly": self.reduce_only,
            "closePosition": false,
            "side": self.side,
            "positionSide": "BOTH",
            "stopPrice": "0",
            "workingType": "CONTRACT_PRICE",
            "priceProtect": false,
            "origType": self.order_type,
            "priceMatch": "NONE",
            "selfTradePreventionMode": "EXPIRE_MAKER",
            "goodTillDate": 0,
            "time": self.time,
            "updateTime": self.update,
        })
    }
}

#[derive(Clone)]
struct Algo {
    algo_id: i64,
    client_id: String,
    symbol: String,
    side: String,
    order_type: String,
    quantity: Dec,
    trigger_price: Option<Dec>,
    activate_price: Option<Dec>,
    /// Percent.
    callback_rate: Option<Dec>,
    working_type: String,
    reduce_only: bool,
    status: String,
    actual_order_id: Option<i64>,
    actual_qty: Dec,
    actual_price: Dec,
    create: i64,
    update: i64,
    trigger_time: i64,
    /// Trailing: the activation price has been reached, and the best price since.
    activated: bool,
    extreme: Option<Dec>,
}

impl Algo {
    /// The order lookup rule, where "without fills" is an algo that never placed a filled order.
    fn visible(&self, now: i64) -> bool {
        let age = now - self.create;
        let unfilled_end = matches!(self.status.as_str(), "CANCELED" | "EXPIRED" | "REJECTED")
            && self.actual_qty.is_zero();
        age <= 90 * DAY_MS && !(unfilled_end && age > 3 * DAY_MS)
    }

    fn json(&self) -> Value {
        let text = |value: &Option<Dec>| value.as_ref().map(Dec::to_fixed).unwrap_or_default();
        json!({
            "algoId": self.algo_id,
            "clientAlgoId": self.client_id,
            "algoType": "CONDITIONAL",
            "orderType": self.order_type,
            "symbol": self.symbol,
            "side": self.side,
            "positionSide": "BOTH",
            "timeInForce": "GTC",
            "quantity": self.quantity.to_fixed(),
            "algoStatus": self.status,
            "actualOrderId": self.actual_order_id.map(|id| id.to_string()).unwrap_or_default(),
            "actualPrice": if self.actual_qty.is_zero() { String::new() } else { self.actual_price.to_fixed() },
            "actualType": if self.actual_order_id.is_some() { "MARKET" } else { "" },
            "actualQty": self.actual_qty.to_fixed(),
            "triggerPrice": self.trigger_price.as_ref().map(Dec::to_fixed).unwrap_or_else(|| "0".into()),
            "price": "0",
            "activatePrice": text(&self.activate_price),
            "callbackRate": text(&self.callback_rate),
            "icebergQuantity": null,
            "tpOrderType": "",
            "selfTradePreventionMode": "EXPIRE_MAKER",
            "workingType": self.working_type,
            "priceMatch": "NONE",
            "closePosition": false,
            "priceProtect": false,
            "reduceOnly": self.reduce_only,
            "createTime": self.create,
            "updateTime": self.update,
            "triggerTime": self.trigger_time,
            "goodTillDate": 0,
        })
    }
}

#[derive(Clone)]
struct Position {
    /// Signed: negative is short.
    amt: Dec,
    entry: Dec,
    update: i64,
}

struct TradeRow {
    id: i64,
    order_id: i64,
    symbol: String,
    side: String,
    price: Dec,
    qty: Dec,
    realized: Dec,
    commission: Dec,
    maker: bool,
    time: i64,
}

impl TradeRow {
    fn json(&self) -> Value {
        json!({
            "buyer": self.side == "BUY",
            "commission": self.commission.to_fixed(),
            "commissionAsset": "USDT",
            "id": self.id,
            "maker": self.maker,
            "orderId": self.order_id,
            "price": self.price.to_fixed(),
            "qty": self.qty.to_fixed(),
            "quoteQty": self.price.mul(&self.qty).to_fixed(),
            "realizedPnl": self.realized.to_fixed(),
            "side": self.side,
            "positionSide": "BOTH",
            "symbol": self.symbol,
            "time": self.time,
        })
    }
}

/// The fake's knobs, recorders and state.
pub struct FakeState {
    /// Hedge mode (`dualSidePosition`): an order without `positionSide` LONG or SHORT is refused.
    pub hedge_mode: bool,
    /// Multi-Assets Mode: every pair is cross, and isolated is refused.
    pub multi_assets: bool,
    /// `isPortfolioMarginRetailEnabled` in `/sapi/v1/account/info`.
    pub portfolio_margin: bool,
    /// `enableWithdrawals` of the key.
    pub withdraw: bool,
    /// `enableInternalTransfer` of the key.
    pub internal_transfer: bool,
    /// `permitsUniversalTransfer` of the key.
    pub universal_transfer: bool,
    /// `enableFutures` of the key. Without it every futures write is refused with `-2015`.
    pub futures: bool,
    /// The spot host answers `/sapi` with 404, whichever environment's host is called. On Demo
    /// this is the expected case (Binance documents `/sapi` only on `api.binance.com`); on Live it
    /// lets a test check that a missing permission read is refused there.
    pub sapi_missing: bool,
    /// The uid `GET /api/v3/account` answers; 0 leaves the field out.
    pub uid: i64,
    /// Every request fails as an unreachable host does.
    pub down: bool,
    /// Every signed request is refused with this (code, msg), as Binance refuses a key used from
    /// an IP outside its allowlist (`-2015`, naming the request's IP).
    pub refuse_signed: Option<(i64, String)>,
    pub next_write_fault: Option<Fault>,
    pub next_read_fault: Option<Fault>,
    /// The next algo is refused with `-2021` whatever the price.
    pub next_algo_would_fire: bool,
    /// `userTrades` leaves out the account's newest this many trades, as if Binance's trade list
    /// lagged behind its positions.
    pub hide_newest_trades: usize,
    /// Binance's clock minus the real one.
    pub clock_skew_ms: i64,
    /// The USDT wallet balance (realised PnL and fees included, unrealised PnL not).
    pub wallet_balance: Dec,
    /// When the wallet last changed: Binance's `updateTime` on the balance row.
    pub wallet_update: i64,
    /// `notionalCoef` on every bracket answer; `None` leaves it out.
    pub notional_coef: Option<String>,
    pub requests: Vec<Recorded>,
    /// `exchangeInfo` symbols.
    pub symbols: Vec<Value>,
    /// `fundingInfo` rows.
    pub funding: Vec<Value>,
    /// Bracket tiers per symbol, lowest first.
    pub brackets: BTreeMap<String, Vec<Value>>,
    prices: BTreeMap<String, Dec>,
    leverage: BTreeMap<String, u32>,
    margin_types: BTreeMap<String, String>,
    positions: BTreeMap<String, Position>,
    orders: Vec<Order>,
    algos: Vec<Algo>,
    trades: Vec<TradeRow>,
    next_id: i64,
    advanced_ms: i64,
    last_time: i64,
    /// Runs once, right after the next request to this path is answered (see
    /// [`FakeBinance::after_answer`]).
    after_answer: Option<(String, AfterAnswer)>,
}

/// Something that happens on the exchange between two of the adapter's reads.
type AfterAnswer = Box<dyn FnOnce(&FakeBinance) + Send>;

fn symbol_spec(
    symbol: &str,
    base: &str,
    quote: &str,
    contract: &str,
    tick: &str,
    step: &str,
    min_qty: &str,
) -> Value {
    json!({
        "symbol": symbol,
        "pair": format!("{base}{quote}"),
        "contractType": contract,
        "deliveryDate": 4133404800000_i64,
        "onboardDate": 1569398400000_i64,
        "status": "TRADING",
        "baseAsset": base,
        "quoteAsset": quote,
        "marginAsset": quote,
        "pricePrecision": 2,
        "quantityPrecision": 3,
        "underlyingType": "COIN",
        "triggerProtect": "0.0500",
        "filters": [
            { "filterType": "PRICE_FILTER", "minPrice": tick, "maxPrice": "4529764", "tickSize": tick },
            { "filterType": "LOT_SIZE", "minQty": min_qty, "maxQty": "1000", "stepSize": step },
            { "filterType": "MARKET_LOT_SIZE", "minQty": min_qty, "maxQty": "120", "stepSize": step },
            { "filterType": "MAX_NUM_ORDERS", "limit": 200 },
            { "filterType": "MAX_NUM_ALGO_ORDERS", "limit": 10 },
            { "filterType": "MIN_NOTIONAL", "notional": "100" },
            { "filterType": "PERCENT_PRICE", "multiplierUp": "1.0500", "multiplierDown": "0.9500", "multiplierDecimal": "4" },
        ],
        "orderTypes": ["LIMIT", "MARKET", "STOP", "STOP_MARKET", "TAKE_PROFIT", "TAKE_PROFIT_MARKET", "TRAILING_STOP_MARKET"],
        "timeInForce": ["GTC", "IOC", "FOK", "GTX", "GTD"],
    })
}

/// Bracket tiers as Binance writes them: leverage and bounds as JSON numbers. The ratios are `f64`
/// only because Binance sends them as JSON floats; the client must read them back as decimal text.
fn tiers(rows: &[(i64, i64, i64, f64, f64)]) -> Vec<Value> {
    rows.iter()
        .enumerate()
        .map(|(index, (leverage, floor, cap, mmr, cum))| {
            json!({
                "bracket": index + 1,
                "initialLeverage": leverage,
                "notionalCap": cap,
                "notionalFloor": floor,
                "maintMarginRatio": mmr,
                "cum": cum,
            })
        })
        .collect()
}

impl FakeState {
    fn new() -> Self {
        let mut prices = BTreeMap::new();
        prices.insert("BTCUSDT".to_string(), dec("75000"));
        prices.insert("ETHUSDT".to_string(), dec("3000"));
        prices.insert("SOLUSDT".to_string(), dec("150"));
        let mut brackets = BTreeMap::new();
        brackets.insert(
            "BTCUSDT".to_string(),
            tiers(&[
                (125, 0, 50_000, 0.004, 0.0),
                (100, 50_000, 600_000, 0.005, 50.0),
                (75, 600_000, 3_000_000, 0.0065, 950.0),
            ]),
        );
        brackets.insert(
            "ETHUSDT".to_string(),
            tiers(&[
                (100, 0, 50_000, 0.005, 0.0),
                (75, 50_000, 500_000, 0.0065, 75.0),
            ]),
        );
        brackets.insert(
            "SOLUSDT".to_string(),
            tiers(&[
                (75, 0, 10_000, 0.0065, 0.0),
                (50, 10_000, 100_000, 0.01, 35.0),
            ]),
        );
        FakeState {
            hedge_mode: false,
            multi_assets: false,
            portfolio_margin: false,
            withdraw: false,
            internal_transfer: false,
            universal_transfer: false,
            futures: true,
            sapi_missing: false,
            uid: UID,
            down: false,
            refuse_signed: None,
            next_write_fault: None,
            next_read_fault: None,
            next_algo_would_fire: false,
            hide_newest_trades: 0,
            clock_skew_ms: 0,
            wallet_balance: dec("10000"),
            wallet_update: unix_ms(),
            notional_coef: None,
            requests: Vec::new(),
            symbols: vec![
                symbol_spec(
                    "BTCUSDT",
                    "BTC",
                    "USDT",
                    "PERPETUAL",
                    "0.10",
                    "0.001",
                    "0.001",
                ),
                symbol_spec(
                    "ETHUSDT",
                    "ETH",
                    "USDT",
                    "PERPETUAL",
                    "0.01",
                    "0.001",
                    "0.001",
                ),
                symbol_spec("SOLUSDT", "SOL", "USDT", "PERPETUAL", "0.0100", "1", "1"),
                // Listed by Binance but not a USDT perpetual: the adapter must skip both.
                symbol_spec(
                    "BTCUSDT_261225",
                    "BTC",
                    "USDT",
                    "CURRENT_QUARTER",
                    "0.10",
                    "0.001",
                    "0.001",
                ),
                symbol_spec(
                    "BTCUSDC",
                    "BTC",
                    "USDC",
                    "PERPETUAL",
                    "0.10",
                    "0.001",
                    "0.001",
                ),
            ],
            funding: vec![json!({
                "symbol": "SOLUSDT",
                "adjustedFundingRateCap": "0.02000000",
                "adjustedFundingRateFloor": "-0.02000000",
                "fundingIntervalHours": 4,
                "disclaimer": false,
            })],
            brackets,
            prices,
            leverage: BTreeMap::new(),
            margin_types: BTreeMap::new(),
            positions: BTreeMap::new(),
            orders: Vec::new(),
            algos: Vec::new(),
            trades: Vec::new(),
            next_id: 1,
            advanced_ms: 0,
            last_time: 0,
            after_answer: None,
        }
    }

    /// Adds a USDT perpetual (and a price of 100 and one bracket tier of 20x if it has none).
    pub fn add_symbol(&mut self, symbol: &str, tick: &str, step: &str, min_qty: &str) {
        let base = symbol.strip_suffix("USDT").unwrap_or(symbol);
        self.symbols.push(symbol_spec(
            symbol,
            base,
            "USDT",
            "PERPETUAL",
            tick,
            step,
            min_qty,
        ));
        self.prices
            .entry(symbol.to_string())
            .or_insert_with(|| dec("100"));
        self.brackets
            .entry(symbol.to_string())
            .or_insert_with(|| tiers(&[(20, 0, 5_000, 0.025, 0.0)]));
    }

    /// Binance's clock, in ms.
    pub fn now(&self) -> i64 {
        unix_ms() + self.clock_skew_ms + self.advanced_ms
    }

    /// A strictly increasing time for what happens now.
    fn tick(&mut self) -> i64 {
        let now = self.now().max(self.last_time + 1);
        self.last_time = now;
        now
    }

    /// One counter for orders, algos and trades, so no two ids collide even across kinds.
    fn fresh_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn price(&self, symbol: &str) -> Dec {
        self.prices
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| dec("100"))
    }

    fn spec(&self, symbol: &str) -> Option<&Value> {
        self.symbols
            .iter()
            .find(|row| row["symbol"].as_str() == Some(symbol))
    }

    fn filter(&self, symbol: &str, kind: &str, key: &str) -> Dec {
        self.spec(symbol)
            .and_then(|spec| spec["filters"].as_array())
            .and_then(|filters| filters.iter().find(|f| f["filterType"] == kind))
            .and_then(|filter| filter[key].as_str())
            .map(dec)
            .unwrap_or_else(zero)
    }

    fn max_leverage(&self, symbol: &str) -> u32 {
        self.brackets
            .get(symbol)
            .and_then(|tiers| tiers.first())
            .and_then(|tier| tier["initialLeverage"].as_u64())
            .and_then(|leverage| u32::try_from(leverage).ok())
            .unwrap_or(20)
    }

    fn leverage_of(&self, symbol: &str) -> u32 {
        self.leverage.get(symbol).copied().unwrap_or(20)
    }

    /// Binance's default for a pair never set is cross; Multi-Assets Mode forces it.
    fn margin_type_of(&self, symbol: &str) -> String {
        if self.multi_assets {
            return "CROSSED".into();
        }
        self.margin_types
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| "CROSSED".into())
    }

    fn amount(&self, symbol: &str) -> Dec {
        self.positions
            .get(symbol)
            .map(|position| position.amt.clone())
            .unwrap_or_else(zero)
    }

    fn unrealised(&self, symbol: &str, position: &Position) -> Dec {
        self.price(symbol).sub(&position.entry).mul(&position.amt)
    }

    fn initial_margin(&self, symbol: &str, position: &Position) -> Dec {
        abs(&position.amt)
            .mul(&self.price(symbol))
            .div(&dec(&self.leverage_of(symbol).to_string()))
            .unwrap_or_else(|_| zero())
    }

    fn totals(&self) -> (Dec, Dec) {
        let mut upl = zero();
        let mut im = zero();
        for (symbol, position) in &self.positions {
            if position.amt.is_zero() {
                continue;
            }
            upl = upl.add(&self.unrealised(symbol, position));
            im = im.add(&self.initial_margin(symbol, position));
        }
        (upl, im)
    }

    fn available(&self) -> Dec {
        let (upl, im) = self.totals();
        self.wallet_balance.add(&upl).sub(&im)
    }

    // ---- fills ------------------------------------------------------------------------------

    /// Applies one fill to the position and the wallet and records the trade.
    fn apply_fill(
        &mut self,
        order_id: i64,
        symbol: &str,
        side: &str,
        qty: &Dec,
        price: &Dec,
        maker: bool,
    ) {
        let time = self.tick();
        let fee_rate = dec(if maker { MAKER_FEE } else { TAKER_FEE });
        let commission = price.mul(qty).mul(&fee_rate);
        let signed = if side == "BUY" {
            qty.clone()
        } else {
            qty.neg()
        };
        let mut position = self.positions.get(symbol).cloned().unwrap_or(Position {
            amt: zero(),
            entry: zero(),
            update: time,
        });
        let mut realized = zero();
        let same_way = position.amt.is_zero() || position.amt.is_negative() == signed.is_negative();
        if same_way {
            let held = abs(&position.amt);
            let total = held.add(qty);
            position.entry = position
                .entry
                .mul(&held)
                .add(&price.mul(qty))
                .div(&total)
                .unwrap_or_else(|_| price.clone());
            position.amt = position.amt.add(&signed);
        } else {
            let held = abs(&position.amt);
            let closed = qty.min(&held);
            let per_unit = price.sub(&position.entry);
            realized = if position.amt.is_negative() {
                per_unit.mul(&closed).neg()
            } else {
                per_unit.mul(&closed)
            };
            position.amt = position.amt.add(&signed);
            if position.amt.is_zero() {
                position.entry = zero();
            } else if qty.gt(&held) {
                // Flipped through zero: the rest opened at this price.
                position.entry = price.clone();
            }
        }
        position.update = time;
        self.positions.insert(symbol.to_string(), position);
        self.wallet_balance = self.wallet_balance.add(&realized).sub(&commission);
        self.wallet_update = time;
        let id = self.fresh_id();
        self.trades.push(TradeRow {
            id,
            order_id,
            symbol: symbol.to_string(),
            side: side.to_string(),
            price: price.clone(),
            qty: qty.clone(),
            realized,
            commission,
            maker,
            time,
        });
    }

    /// Fills `qty` of the order at `index` and books it on the order.
    fn fill_order(&mut self, index: usize, qty: &Dec, price: &Dec, maker: bool) {
        let order = self.orders[index].clone();
        self.apply_fill(
            order.order_id,
            &order.symbol,
            &order.side,
            qty,
            price,
            maker,
        );
        let time = self.tick();
        let order = &mut self.orders[index];
        order.executed = order.executed.add(qty);
        order.cum_quote = order.cum_quote.add(&price.mul(qty));
        order.update = time;
        order.status = if order.executed.gte(&order.orig_qty) {
            "FILLED".into()
        } else {
            "PARTIALLY_FILLED".into()
        };
    }

    /// What a reduce-only order on `side` may still fill: the opposite position's size.
    fn reducible(&self, symbol: &str, side: &str) -> Dec {
        let amt = self.amount(symbol);
        let opposite = if side == "BUY" {
            amt.is_negative()
        } else {
            !amt.is_negative() && !amt.is_zero()
        };
        if opposite {
            abs(&amt)
        } else {
            zero()
        }
    }

    /// Places an order the exchange itself makes (an algo's market order, a liquidation, an
    /// ADL close) and fills what it can at the current price. Returns its id and fill.
    fn system_order(
        &mut self,
        symbol: &str,
        side: &str,
        qty: &Dec,
        client_id: &str,
        order_type: &str,
        reduce_only: bool,
    ) -> (i64, Dec) {
        let time = self.tick();
        let order_id = self.fresh_id();
        let index = self.orders.len();
        self.orders.push(Order {
            order_id,
            client_id: client_id.to_string(),
            symbol: symbol.to_string(),
            side: side.to_string(),
            order_type: order_type.to_string(),
            time_in_force: if order_type == "LIMIT" { "IOC" } else { "GTC" }.into(),
            price: if order_type == "LIMIT" {
                self.price(symbol)
            } else {
                zero()
            },
            orig_qty: qty.clone(),
            executed: zero(),
            cum_quote: zero(),
            status: "NEW".into(),
            reduce_only,
            time,
            update: time,
        });
        let fill = if reduce_only {
            qty.min(&self.reducible(symbol, side))
        } else {
            qty.clone()
        };
        if !fill.is_zero() {
            let price = self.price(symbol);
            self.fill_order(index, &fill, &price, false);
        }
        if fill.lt(qty) {
            let order = &mut self.orders[index];
            order.status = "EXPIRED".into();
        }
        (order_id, fill)
    }

    /// Fires every algo the price has reached and fills every resting limit order it crosses.
    fn evaluate(&mut self, symbol: &str) {
        let price = self.price(symbol);
        for index in 0..self.algos.len() {
            if self.algos[index].symbol != symbol || self.algos[index].status != "NEW" {
                continue;
            }
            if self.algo_fires(index, &price) {
                self.fire(index);
            }
        }
        let crossed: Vec<usize> = self
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.symbol == symbol && order.order_type == "LIMIT" && order.is_open()
            })
            .filter(|(_, order)| {
                if order.side == "BUY" {
                    price.lte(&order.price)
                } else {
                    price.gte(&order.price)
                }
            })
            .map(|(index, _)| index)
            .collect();
        for index in crossed {
            self.fill_resting_at(index, None);
        }
    }

    /// Fills a resting limit order at its own price, up to `qty` (the rest when `None`). A
    /// reduce-only one fills no more than the position and expires once nothing is left to
    /// reduce, so its remainder can never fill against a position opened later.
    fn fill_resting_at(&mut self, index: usize, qty: Option<&Dec>) {
        let order = self.orders[index].clone();
        let rest = order.orig_qty.sub(&order.executed);
        let mut fill = qty.map(|qty| qty.min(&rest)).unwrap_or(rest);
        if order.reduce_only {
            fill = fill.min(&self.reducible(&order.symbol, &order.side));
        }
        if !fill.is_zero() {
            let price = if order.order_type == "LIMIT" {
                order.price.clone()
            } else {
                self.price(&order.symbol)
            };
            self.fill_order(index, &fill, &price, true);
        }
        let exhausted = self.reducible(&order.symbol, &order.side).is_zero();
        if order.reduce_only && self.orders[index].is_open() && exhausted {
            let time = self.tick();
            let order = &mut self.orders[index];
            order.status = "EXPIRED".into();
            order.update = time;
        }
    }

    /// Whether the algo at `index` fires at `price`, updating a trailing stop's state.
    fn algo_fires(&mut self, index: usize, price: &Dec) -> bool {
        let algo = &mut self.algos[index];
        let buy = algo.side == "BUY";
        match algo.order_type.as_str() {
            "STOP_MARKET" => {
                let trigger = algo.trigger_price.clone().unwrap_or_else(zero);
                if buy {
                    price.gte(&trigger)
                } else {
                    price.lte(&trigger)
                }
            }
            "TAKE_PROFIT_MARKET" => {
                let trigger = algo.trigger_price.clone().unwrap_or_else(zero);
                if buy {
                    price.lte(&trigger)
                } else {
                    price.gte(&trigger)
                }
            }
            "TRAILING_STOP_MARKET" => {
                if !algo.activated {
                    let reached = match &algo.activate_price {
                        None => true,
                        Some(activate) if buy => price.lte(activate),
                        Some(activate) => price.gte(activate),
                    };
                    if !reached {
                        return false;
                    }
                    algo.activated = true;
                    algo.extreme = Some(price.clone());
                    return false;
                }
                let extreme = algo.extreme.clone().unwrap_or_else(|| price.clone());
                let extreme = if buy {
                    extreme.min(price)
                } else {
                    extreme.max(price)
                };
                algo.extreme = Some(extreme.clone());
                let rate = algo
                    .callback_rate
                    .clone()
                    .unwrap_or_else(zero)
                    .div(&dec("100"))
                    .unwrap_or_else(|_| zero());
                let one = dec("1");
                if buy {
                    price.gte(&extreme.mul(&one.add(&rate)))
                } else {
                    price.lte(&extreme.mul(&one.sub(&rate)))
                }
            }
            _ => false,
        }
    }

    /// The algo places its market order: reduce-only, so it fills no more than the position.
    /// The order's client id is the fake's own (`algo-<algoId>`): Binance does not document it,
    /// so the adapter must follow `actualOrderId` instead.
    fn fire(&mut self, index: usize) {
        let algo = self.algos[index].clone();
        let (order_id, filled) = self.system_order(
            &algo.symbol,
            &algo.side,
            &algo.quantity,
            &format!("algo-{}", algo.algo_id),
            "MARKET",
            algo.reduce_only,
        );
        let time = self.tick();
        let price = self.price(&algo.symbol);
        let algo = &mut self.algos[index];
        algo.status = "FINISHED".into();
        algo.actual_order_id = Some(order_id);
        algo.actual_qty = filled;
        algo.actual_price = price;
        algo.trigger_time = time;
        algo.update = time;
    }

    fn open_algo_count(&self) -> usize {
        self.algos
            .iter()
            .filter(|algo| algo.status == "NEW")
            .count()
    }
}

/// An error answer: (HTTP status, code, msg).
type Failure = (u16, i64, String);

fn fail<T>(code: i64, msg: &str) -> Result<T, Failure> {
    let status = match code {
        -2015 => 401,
        -1008 => 503,
        _ => 400,
    };
    Err((status, code, msg.to_string()))
}

fn reply(status: u16, body: &Value) -> HttpReply {
    HttpReply {
        status,
        body: body.to_string().into_bytes(),
    }
}

fn error_reply(status: u16, code: i64, msg: &str) -> HttpReply {
    reply(status, &json!({ "code": code, "msg": msg }))
}

fn missing(name: &str) -> Failure {
    (
        400,
        -1102,
        format!("Mandatory parameter '{name}' was not sent, was empty/null, or malformed."),
    )
}

type Params = BTreeMap<String, String>;

fn param<'a>(params: &'a Params, name: &str) -> Result<&'a str, Failure> {
    params
        .get(name)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| missing(name))
}

/// `text` without its `signature` parameter, and the signature. The parameters left keep their
/// bytes and order, so the rest is exactly what was signed.
fn split_signature(text: &str) -> (String, Option<String>) {
    let mut signature = None;
    let kept: Vec<&str> = text
        .split('&')
        .filter(|part| match part.strip_prefix("signature=") {
            Some(value) => {
                signature = Some(value.to_string());
                false
            }
            None => !part.is_empty(),
        })
        .collect();
    (kept.join("&"), signature)
}

impl FakeState {
    fn handle(
        &mut self,
        request: &HttpRequest,
        host: &str,
        path: &str,
        query: &str,
    ) -> Result<Value, Failure> {
        let body = request.body.clone().unwrap_or_default();
        let (query_signed, query_signature) = split_signature(query);
        let (body_signed, body_signature) = split_signature(&body);
        let params: Params = url::form_urlencoded::parse(query_signed.as_bytes())
            .chain(url::form_urlencoded::parse(body_signed.as_bytes()))
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let method = request.method;
        // Public market data: no key, no signature.
        match (method, path) {
            ("GET", "/fapi/v1/time") => return Ok(json!({ "serverTime": self.now() })),
            ("GET", "/fapi/v1/exchangeInfo") => {
                return Ok(json!({
                    "timezone": "UTC",
                    "serverTime": self.now(),
                    "futuresType": "U_MARGINED",
                    "rateLimits": [],
                    "exchangeFilters": [],
                    "assets": [],
                    "symbols": self.symbols,
                }))
            }
            ("GET", "/fapi/v1/fundingInfo") => return Ok(Value::Array(self.funding.clone())),
            _ => {}
        }
        if let Some((code, msg)) = &self.refuse_signed {
            return fail(*code, msg);
        }
        if request.header("X-MBX-APIKEY") != Some(API_KEY) {
            return fail(-2015, "Invalid API-key, IP, or permissions for action.");
        }
        let Some(signature) = query_signature.or(body_signature) else {
            return Err(missing("signature"));
        };
        if signature != sign(SECRET_KEY, &format!("{query_signed}{body_signed}")) {
            return fail(-1022, "Signature for this request is not valid.");
        }
        let timestamp = param(&params, "timestamp")?
            .parse::<i64>()
            .map_err(|_| missing("timestamp"))?;
        let window = params
            .get("recvWindow")
            .and_then(|window| window.parse::<i64>().ok())
            .unwrap_or(5000);
        let now = self.now();
        if window > 60_000 || timestamp >= now + 1000 || now - timestamp > window {
            return fail(
                -1021,
                "Timestamp for this request is outside of the recvWindow.",
            );
        }
        let write = method != "GET";
        if write && !self.futures && FUTURES_HOSTS.contains(&host) {
            return fail(-2015, "Invalid API-key, IP, or permissions for action.");
        }
        match (method, path) {
            ("GET", "/sapi/v1/account/apiRestrictions") => Ok(json!({
                "ipRestrict": false,
                "createTime": 1_700_000_000_000_i64,
                "enableReading": true,
                "enableWithdrawals": self.withdraw,
                "enableInternalTransfer": self.internal_transfer,
                "enableMargin": false,
                "enableFutures": self.futures,
                "permitsUniversalTransfer": self.universal_transfer,
                "enableVanillaOptions": false,
                "enableFixApiTrade": false,
                "enableFixReadOnly": false,
                "enableSpotAndMarginTrading": false,
                "enablePortfolioMarginTrading": self.portfolio_margin,
            })),
            ("GET", "/sapi/v1/account/info") => Ok(json!({
                "vipLevel": 0,
                "isMarginEnabled": true,
                "isFutureEnabled": true,
                "isOptionsEnabled": false,
                "isPortfolioMarginRetailEnabled": self.portfolio_margin,
            })),
            ("GET", "/api/v3/account") => {
                let mut account = json!({
                    "makerCommission": 10,
                    "takerCommission": 10,
                    "canTrade": true,
                    "canWithdraw": self.withdraw,
                    "canDeposit": true,
                    "updateTime": now,
                    "accountType": "SPOT",
                    "balances": [],
                    "permissions": ["SPOT"],
                });
                if self.uid != 0 {
                    account["uid"] = json!(self.uid);
                }
                Ok(account)
            }
            ("GET", "/fapi/v1/positionSide/dual") => {
                Ok(json!({ "dualSidePosition": self.hedge_mode }))
            }
            ("GET", "/fapi/v1/multiAssetsMargin") => {
                Ok(json!({ "multiAssetsMargin": self.multi_assets }))
            }
            ("GET", "/fapi/v1/symbolConfig") => self.symbol_config(&params),
            ("GET", "/fapi/v1/leverageBracket") => self.leverage_bracket(&params),
            ("POST", "/fapi/v1/marginType") => self.set_margin_type(&params),
            ("POST", "/fapi/v1/leverage") => self.set_leverage(&params),
            ("POST", "/fapi/v1/order") => self.new_order(&params),
            ("GET", "/fapi/v1/order") => {
                let index = self.find_order(&params)?;
                Ok(self.orders[index].json())
            }
            ("DELETE", "/fapi/v1/order") => self.cancel_order(&params),
            ("GET", "/fapi/v1/openOrders") => Ok(Value::Array(
                self.orders
                    .iter()
                    .filter(|order| order.is_open())
                    .filter(|order| {
                        params
                            .get("symbol")
                            .is_none_or(|symbol| &order.symbol == symbol)
                    })
                    .map(Order::json)
                    .collect(),
            )),
            ("POST", "/fapi/v1/algoOrder") => self.new_algo(&params),
            ("GET", "/fapi/v1/algoOrder") => {
                let index = self.find_algo(&params)?;
                Ok(self.algos[index].json())
            }
            ("DELETE", "/fapi/v1/algoOrder") => self.cancel_algo(&params),
            ("GET", "/fapi/v1/openAlgoOrders") => Ok(Value::Array(
                self.algos
                    .iter()
                    .filter(|algo| algo.status == "NEW")
                    .filter(|algo| {
                        params
                            .get("symbol")
                            .is_none_or(|symbol| &algo.symbol == symbol)
                    })
                    .map(Algo::json)
                    .collect(),
            )),
            ("GET", "/fapi/v1/userTrades") => self.user_trades(&params),
            ("GET", "/fapi/v3/positionRisk") => Ok(self.position_risk(&params)),
            ("GET", "/fapi/v3/balance") => Ok(self.balance_rows()),
            _ => Err((404, -1, "Not found".into())),
        }
    }

    fn require_symbol(&self, params: &Params) -> Result<String, Failure> {
        let symbol = param(params, "symbol")?;
        if self.spec(symbol).is_none() {
            return fail(-1121, "Invalid symbol.");
        }
        Ok(symbol.to_string())
    }

    fn symbol_config(&self, params: &Params) -> Result<Value, Failure> {
        let symbols: Vec<String> = match params.get("symbol") {
            Some(_) => vec![self.require_symbol(params)?],
            None => self
                .symbols
                .iter()
                .filter_map(|row| row["symbol"].as_str().map(str::to_string))
                .collect(),
        };
        Ok(Value::Array(
            symbols
                .iter()
                .map(|symbol| {
                    json!({
                        "symbol": symbol,
                        "marginType": self.margin_type_of(symbol),
                        "isAutoAddMargin": false,
                        "leverage": self.leverage_of(symbol),
                        "maxNotionalValue": "1000000",
                    })
                })
                .collect(),
        ))
    }

    fn leverage_bracket(&self, params: &Params) -> Result<Value, Failure> {
        let symbols: Vec<String> = match params.get("symbol") {
            Some(_) => vec![self.require_symbol(params)?],
            None => self.brackets.keys().cloned().collect(),
        };
        Ok(Value::Array(
            symbols
                .iter()
                .map(|symbol| {
                    let mut row = json!({
                        "symbol": symbol,
                        "brackets": self.brackets.get(symbol).cloned().unwrap_or_default(),
                    });
                    if let Some(coef) = &self.notional_coef {
                        row["notionalCoef"] = json!(coef.parse::<f64>().unwrap_or(1.0));
                    }
                    row
                })
                .collect(),
        ))
    }

    fn has_open_on(&self, symbol: &str) -> bool {
        self.orders
            .iter()
            .any(|order| order.symbol == symbol && order.is_open())
            || self
                .algos
                .iter()
                .any(|algo| algo.symbol == symbol && algo.status == "NEW")
    }

    fn set_margin_type(&mut self, params: &Params) -> Result<Value, Failure> {
        let symbol = self.require_symbol(params)?;
        let wanted = param(params, "marginType")?.to_string();
        if wanted != "ISOLATED" && wanted != "CROSSED" {
            return fail(-1116, "Invalid marginType.");
        }
        if self.multi_assets && wanted == "ISOLATED" {
            return fail(
                -4168,
                "Unable to adjust to isolated-margin mode under the Multi-Assets mode.",
            );
        }
        if self.margin_type_of(&symbol) == wanted {
            return fail(-4046, "No need to change margin type.");
        }
        if self.has_open_on(&symbol) {
            return fail(
                -4047,
                "Margin type cannot be changed if there exists open orders.",
            );
        }
        if !self.amount(&symbol).is_zero() {
            return fail(
                -4048,
                "Margin type cannot be changed if there exists position.",
            );
        }
        self.margin_types.insert(symbol, wanted);
        Ok(json!({ "code": 200, "msg": "success" }))
    }

    fn set_leverage(&mut self, params: &Params) -> Result<Value, Failure> {
        let symbol = self.require_symbol(params)?;
        let text = param(params, "leverage")?;
        let leverage: u32 = text.parse().map_err(|_| missing("leverage"))?;
        if leverage < 1 || leverage > self.max_leverage(&symbol) {
            return fail(-4028, &format!("Leverage {leverage} is not valid"));
        }
        let isolated = self.margin_type_of(&symbol) == "ISOLATED";
        if isolated && !self.amount(&symbol).is_zero() && leverage < self.leverage_of(&symbol) {
            return fail(
                -4161,
                "Leverage reduction is not supported in Isolated Margin Mode with open positions.",
            );
        }
        self.leverage.insert(symbol.clone(), leverage);
        Ok(json!({ "leverage": leverage, "maxNotionalValue": "1000000", "symbol": symbol }))
    }

    /// The checks every order and algo shares: one-way mode, and a quantity on the lot step and
    /// within the lot bounds. A market order (and an algo, which places one) is held to
    /// `MARKET_LOT_SIZE`, a limit order to `LOT_SIZE`.
    fn check_quantity(&self, symbol: &str, params: &Params, market: bool) -> Result<Dec, Failure> {
        let lot = if market {
            "MARKET_LOT_SIZE"
        } else {
            "LOT_SIZE"
        };
        if self.hedge_mode
            || params
                .get("positionSide")
                .is_some_and(|side| side != "BOTH")
        {
            return fail(
                -4061,
                "Order's position side does not match user's setting.",
            );
        }
        let Ok(quantity) = Dec::parse(param(params, "quantity")?) else {
            return Err(missing("quantity"));
        };
        if !quantity.gt(&zero()) {
            return fail(-4003, "Quantity less than or equal to zero.");
        }
        let step = self.filter(symbol, lot, "stepSize");
        let on_step = quantity
            .floor_to_step(&step)
            .is_ok_and(|floored| floored.eq_value(&quantity));
        if !on_step {
            return fail(
                -1111,
                "Precision is over the maximum defined for this asset.",
            );
        }
        if quantity.lt(&self.filter(symbol, lot, "minQty")) {
            return fail(-4004, "Quantity less than min quantity.");
        }
        let max = self.filter(symbol, lot, "maxQty");
        if max.gt(&zero()) && quantity.gt(&max) {
            return fail(-4005, "Quantity greater than max quantity.");
        }
        Ok(quantity)
    }

    fn side(params: &Params) -> Result<String, Failure> {
        match param(params, "side")? {
            side @ ("BUY" | "SELL") => Ok(side.to_string()),
            _ => fail(-1117, "Invalid side."),
        }
    }

    fn new_order(&mut self, params: &Params) -> Result<Value, Failure> {
        let symbol = self.require_symbol(params)?;
        let side = Self::side(params)?;
        let order_type = param(params, "type")?.to_string();
        if order_type != "MARKET" && order_type != "LIMIT" {
            // Conditional types moved to the algo endpoint on 2025-12-09.
            return fail(
                -4120,
                "Order type not supported for this endpoint. Please use the Algo Order API endpoints instead.",
            );
        }
        let quantity = self.check_quantity(&symbol, params, order_type == "MARKET")?;
        let client_id = param(params, "newClientOrderId")?.to_string();
        if self.orders.iter().any(|order| order.client_id == client_id) {
            return fail(-4116, "ClientOrderId is duplicated.");
        }
        let reduce_only = params.get("reduceOnly").is_some_and(|flag| flag == "true");
        let price = if order_type == "LIMIT" {
            let Ok(price) = Dec::parse(param(params, "price")?) else {
                return Err(missing("price"));
            };
            let tick = self.filter(&symbol, "PRICE_FILTER", "tickSize");
            if !price
                .floor_to_step(&tick)
                .is_ok_and(|floored| floored.eq_value(&price))
            {
                return fail(-4014, "Price not increased by tick size.");
            }
            if param(params, "timeInForce")? != "GTC" {
                return fail(-1115, "Invalid timeInForce.");
            }
            price
        } else {
            if params.contains_key("price") {
                return fail(-1106, "Parameter 'price' sent when not required.");
            }
            zero()
        };
        let market = self.price(&symbol);
        if reduce_only && order_type == "MARKET" && self.reducible(&symbol, &side).is_zero() {
            return fail(-2022, "ReduceOnly Order is rejected.");
        }
        if !reduce_only {
            let reference = if order_type == "LIMIT" {
                price.clone()
            } else {
                market.clone()
            };
            let required = reference
                .mul(&quantity)
                .div(&dec(&self.leverage_of(&symbol).to_string()))
                .unwrap_or_else(|_| zero());
            if required.gt(&self.available()) {
                return fail(-2019, "Margin is insufficient.");
            }
        }
        let time = self.tick();
        let order_id = self.fresh_id();
        let index = self.orders.len();
        self.orders.push(Order {
            order_id,
            client_id,
            symbol: symbol.clone(),
            side: side.clone(),
            order_type: order_type.clone(),
            time_in_force: "GTC".into(),
            price: price.clone(),
            orig_qty: quantity.clone(),
            executed: zero(),
            cum_quote: zero(),
            status: "NEW".into(),
            reduce_only,
            time,
            update: time,
        });
        if order_type == "MARKET" {
            let fill = if reduce_only {
                quantity.min(&self.reducible(&symbol, &side))
            } else {
                quantity.clone()
            };
            self.fill_order(index, &fill, &market, false);
            if fill.lt(&quantity) {
                // A reduce-only order larger than the position: the rest expires.
                self.orders[index].status = "EXPIRED".into();
            }
        } else {
            let crosses = if side == "BUY" {
                market.lte(&price)
            } else {
                market.gte(&price)
            };
            if crosses {
                // A marketable limit order takes at the market price.
                let mut fill = quantity.clone();
                if reduce_only {
                    fill = fill.min(&self.reducible(&symbol, &side));
                }
                if !fill.is_zero() {
                    self.fill_order(index, &fill, &market, false);
                }
            }
        }
        self.evaluate(&symbol);
        Ok(self.orders[index].json())
    }

    fn find_order(&self, params: &Params) -> Result<usize, Failure> {
        let symbol = self.require_symbol(params)?;
        let now = self.now();
        let by_id = params.get("orderId").and_then(|id| id.parse::<i64>().ok());
        let by_client = params.get("origClientOrderId");
        if by_id.is_none() && by_client.is_none() {
            return Err(missing("orderId"));
        }
        // The fake refuses every reused client id (`new_order`), stricter than Binance, which only
        // refuses a duplicate among open orders: then a lookup by client id is never ambiguous.
        self.orders
            .iter()
            .rposition(|order| {
                order.symbol == symbol
                    && match (by_id, by_client) {
                        (Some(id), _) => order.order_id == id,
                        (None, Some(client)) => &order.client_id == client,
                        (None, None) => false,
                    }
            })
            .filter(|index| self.orders[*index].visible(now))
            .ok_or_else(|| (400, -2013, "Order does not exist.".to_string()))
    }

    fn cancel_order(&mut self, params: &Params) -> Result<Value, Failure> {
        let index = match self.find_order(params) {
            Ok(index) if self.orders[index].is_open() => index,
            Ok(_) | Err((_, -2013, _)) => return fail(-2011, "Unknown order sent."),
            Err(other) => return Err(other),
        };
        let time = self.tick();
        let order = &mut self.orders[index];
        order.status = "CANCELED".into();
        order.update = time;
        Ok(order.json())
    }

    fn new_algo(&mut self, params: &Params) -> Result<Value, Failure> {
        if param(params, "algoType")? != "CONDITIONAL" {
            return fail(-1116, "Invalid algoType.");
        }
        let symbol = self.require_symbol(params)?;
        let side = Self::side(params)?;
        let order_type = param(params, "type")?.to_string();
        if ![
            "STOP_MARKET",
            "TAKE_PROFIT_MARKET",
            "STOP",
            "TAKE_PROFIT",
            "TRAILING_STOP_MARKET",
        ]
        .contains(&order_type.as_str())
        {
            return fail(-1116, "Invalid orderType.");
        }
        if order_type == "STOP" || order_type == "TAKE_PROFIT" {
            // The fake models the market kinds the adapter sends.
            return fail(-1116, "Invalid orderType.");
        }
        let quantity = self.check_quantity(&symbol, params, true)?;
        let client_id = param(params, "clientAlgoId")?.to_string();
        // Binance holds clientAlgoId unique among open algos only, so an id may come back after
        // its algo ended; a lookup by it then finds the newest.
        if self
            .algos
            .iter()
            .any(|algo| algo.client_id == client_id && algo.status == "NEW")
        {
            return fail(-4116, "ClientOrderId is duplicated.");
        }
        let working_type = params
            .get("workingType")
            .cloned()
            .unwrap_or_else(|| "CONTRACT_PRICE".into());
        if working_type != "CONTRACT_PRICE" && working_type != "MARK_PRICE" {
            return fail(-1116, "Invalid workingType.");
        }
        if self.open_algo_count() >= ALGO_LIMIT {
            return fail(-4045, "Reach max stop order limit.");
        }
        let price_of = |name: &str| -> Result<Option<Dec>, Failure> {
            match params.get(name) {
                None => Ok(None),
                Some(text) => Dec::parse(text).map(Some).map_err(|_| missing(name)),
            }
        };
        let trigger_price = price_of("triggerPrice")?;
        let activate_price = price_of("activatePrice")?;
        let callback_rate = price_of("callbackRate")?;
        let market = self.price(&symbol);
        let buy = side == "BUY";
        let would_fire = || (-2021, "Order would immediately trigger.");
        if self.next_algo_would_fire {
            self.next_algo_would_fire = false;
            let (code, msg) = would_fire();
            return fail(code, msg);
        }
        if order_type == "TRAILING_STOP_MARKET" {
            let Some(rate) = &callback_rate else {
                return Err(missing("callbackRate"));
            };
            // Binance documents 0.1 to 20.
            if rate.lt(&dec("0.1")) || rate.gt(&dec("20")) {
                return fail(-4044, "The callback rate is invalid.");
            }
            if let Some(activate) = &activate_price {
                let passed = if buy {
                    activate.gte(&market)
                } else {
                    activate.lte(&market)
                };
                if passed {
                    let (code, msg) = would_fire();
                    return fail(code, msg);
                }
            }
        } else {
            let Some(trigger) = &trigger_price else {
                return Err(missing("triggerPrice"));
            };
            let stop = order_type == "STOP_MARKET";
            // A buy stop fires at or above its trigger, a sell stop at or below; take profit the
            // other way round. A trigger the price is already past would fire at once.
            let passed = match (stop, buy) {
                (true, true) | (false, false) => trigger.lte(&market),
                (true, false) | (false, true) => trigger.gte(&market),
            };
            if passed {
                let (code, msg) = would_fire();
                return fail(code, msg);
            }
        }
        let time = self.tick();
        let algo_id = self.fresh_id();
        let activated = order_type == "TRAILING_STOP_MARKET" && activate_price.is_none();
        self.algos.push(Algo {
            algo_id,
            client_id,
            symbol,
            side,
            order_type,
            quantity,
            trigger_price,
            activate_price,
            callback_rate,
            working_type,
            reduce_only: params.get("reduceOnly").is_some_and(|flag| flag == "true"),
            status: "NEW".into(),
            actual_order_id: None,
            actual_qty: zero(),
            actual_price: zero(),
            create: time,
            update: time,
            trigger_time: 0,
            activated,
            extreme: activated.then(|| market.clone()),
        });
        Ok(self.algos.last().expect("just pushed").json())
    }

    fn find_algo(&self, params: &Params) -> Result<usize, Failure> {
        let now = self.now();
        let by_id = params.get("algoId").and_then(|id| id.parse::<i64>().ok());
        let by_client = params.get("clientAlgoId");
        if by_id.is_none() && by_client.is_none() {
            return Err(missing("algoId"));
        }
        self.algos
            .iter()
            .rposition(|algo| match (by_id, by_client) {
                (Some(id), _) => algo.algo_id == id,
                (None, Some(client)) => &algo.client_id == client,
                (None, None) => false,
            })
            .filter(|index| self.algos[*index].visible(now))
            .ok_or_else(|| (400, -2013, "Order does not exist.".to_string()))
    }

    fn cancel_algo(&mut self, params: &Params) -> Result<Value, Failure> {
        let index = match self.find_algo(params) {
            Ok(index) if self.algos[index].status == "NEW" => index,
            Ok(_) | Err((_, -2013, _)) => return fail(-2011, "Unknown order sent."),
            Err(other) => return Err(other),
        };
        let time = self.tick();
        let algo = &mut self.algos[index];
        algo.status = "CANCELED".into();
        algo.update = time;
        Ok(json!({
            "algoId": algo.algo_id,
            "clientAlgoId": algo.client_id,
            "code": "200",
            "msg": "success",
        }))
    }

    /// `userTrades`: one symbol, a window of at most 7 days (the last 7 when none is given) or
    /// `fromId`, never both, and nothing older than 90 days. Oldest first.
    fn user_trades(&self, params: &Params) -> Result<Value, Failure> {
        let symbol = self.require_symbol(params)?;
        // Fills made within the same millisecond are stamped a little ahead of the clock.
        let now = self.now().max(self.last_time);
        let parse = |name: &str| params.get(name).and_then(|v| v.parse::<i64>().ok());
        let (start, end, from_id) = (parse("startTime"), parse("endTime"), parse("fromId"));
        if from_id.is_some() && (start.is_some() || end.is_some()) {
            return fail(-1128, "Combination of optional parameters invalid.");
        }
        let limit = parse("limit").unwrap_or(500).clamp(1, 1000);
        let order_id = parse("orderId");
        let oldest = now - 90 * DAY_MS;
        let mut newest: Vec<i64> = self.trades.iter().map(|trade| trade.id).collect();
        newest.sort_unstable_by(|a, b| b.cmp(a));
        newest.truncate(self.hide_newest_trades);
        let mut rows: Vec<&TradeRow> = self
            .trades
            .iter()
            .filter(|trade| !newest.contains(&trade.id))
            .filter(|trade| trade.symbol == symbol && trade.time >= oldest)
            .filter(|trade| order_id.is_none_or(|id| trade.order_id == id))
            .collect();
        if let Some(from_id) = from_id {
            rows.retain(|trade| trade.id >= from_id);
        } else {
            let (start, end) = match (start, end) {
                (Some(start), Some(end)) => (start, end),
                (Some(start), None) => (start, start + 7 * DAY_MS),
                (None, Some(end)) => (end - 7 * DAY_MS, end),
                (None, None) => (now - 7 * DAY_MS, now),
            };
            if end - start > 7 * DAY_MS {
                return fail(-1127, "More than 7 days between startTime and endTime.");
            }
            rows.retain(|trade| trade.time >= start && trade.time <= end);
        }
        rows.sort_by_key(|trade| trade.id);
        let limit = usize::try_from(limit).unwrap_or(500);
        Ok(Value::Array(
            rows.into_iter().take(limit).map(TradeRow::json).collect(),
        ))
    }

    /// `positionRisk` v3: pairs with a position or an open order.
    fn position_risk(&self, params: &Params) -> Value {
        let mut symbols: Vec<String> = self
            .positions
            .iter()
            .filter(|(_, position)| !position.amt.is_zero())
            .map(|(symbol, _)| symbol.clone())
            .collect();
        for symbol in self
            .orders
            .iter()
            .filter(|order| order.is_open())
            .map(|order| &order.symbol)
        {
            if !symbols.contains(symbol) {
                symbols.push(symbol.clone());
            }
        }
        symbols.sort();
        Value::Array(
            symbols
                .iter()
                .filter(|symbol| params.get("symbol").is_none_or(|wanted| wanted == *symbol))
                .map(|symbol| self.position_row(symbol))
                .collect(),
        )
    }

    fn position_row(&self, symbol: &str) -> Value {
        let position = self.positions.get(symbol).cloned().unwrap_or(Position {
            amt: zero(),
            entry: zero(),
            update: 0,
        });
        let mark = self.price(symbol);
        let upl = self.unrealised(symbol, &position);
        let im = self.initial_margin(symbol, &position);
        let isolated = self.margin_type_of(symbol) == "ISOLATED";
        let liquidation = if position.amt.is_zero() {
            zero()
        } else {
            // Entry moved by the margin per unit: a simple isolated-margin model.
            let leverage = dec(&self.leverage_of(symbol).to_string());
            let move_by = position.entry.div(&leverage).unwrap_or_else(|_| zero());
            if position.amt.is_negative() {
                position.entry.add(&move_by)
            } else {
                position.entry.sub(&move_by)
            }
        };
        let (isolated_margin, isolated_wallet) = if isolated {
            (im.add(&upl), im.clone())
        } else {
            (zero(), zero())
        };
        json!({
            "symbol": symbol,
            "positionSide": "BOTH",
            "positionAmt": position.amt.to_fixed(),
            "entryPrice": position.entry.to_fixed(),
            "breakEvenPrice": position.entry.to_fixed(),
            "markPrice": mark.to_fixed(),
            "unRealizedProfit": upl.to_fixed(),
            "liquidationPrice": liquidation.to_fixed(),
            "isolatedMargin": isolated_margin.to_fixed(),
            "notional": position.amt.mul(&mark).to_fixed(),
            "marginAsset": "USDT",
            "isolatedWallet": isolated_wallet.to_fixed(),
            "initialMargin": im.to_fixed(),
            "maintMargin": "0",
            "positionInitialMargin": im.to_fixed(),
            "openOrderInitialMargin": "0",
            "adl": 1,
            "bidNotional": "0",
            "askNotional": "0",
            "updateTime": position.update,
        })
    }

    fn balance_rows(&self) -> Value {
        let (upl, _) = self.totals();
        let available = self.available();
        let now = self.now();
        json!([{
            "accountAlias": "fake",
            "asset": "USDT",
            "balance": self.wallet_balance.to_fixed(),
            "crossWalletBalance": self.wallet_balance.to_fixed(),
            "crossUnPnl": upl.to_fixed(),
            "availableBalance": available.to_fixed(),
            "maxWithdrawAmount": available.to_fixed(),
            "marginAvailable": true,
            "updateTime": self.wallet_update,
        }, {
            "accountAlias": "fake",
            "asset": "BNB",
            "balance": "0",
            "crossWalletBalance": "0",
            "crossUnPnl": "0",
            "availableBalance": "0",
            "maxWithdrawAmount": "0",
            "marginAvailable": true,
            "updateTime": now,
        }])
    }
}

/// The fake exchange. Share it as an `Arc`; hand [`FakeBinance::transport`] to a client.
pub struct FakeBinance {
    state: Mutex<FakeState>,
}

struct FakeTransport(Arc<FakeBinance>);

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let reply = self.0.handle(&request);
        Box::pin(async move { reply })
    }
}

impl FakeBinance {
    pub fn new() -> Arc<Self> {
        Arc::new(FakeBinance {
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

    /// A client of the Demo environment that talks to this fake.
    pub fn client(self: &Arc<Self>) -> BinanceClient {
        BinanceClient::new(BinanceEnv::Demo, credentials(), Some(self.transport()))
    }

    /// Moves a symbol's last price, fires the algos it reaches and fills the resting limit
    /// orders it crosses.
    pub fn set_price(&self, symbol: &str, price: &str) {
        let mut state = self.state();
        state.prices.insert(symbol.to_string(), dec(price));
        state.evaluate(symbol);
    }

    /// Fills `qty` of an open order at its own price (a partial fill of a limit order).
    pub fn fill_resting(&self, client_order_id: &str, qty: &str) {
        let mut state = self.state();
        let Some(index) = state
            .orders
            .iter()
            .position(|order| order.client_id == client_order_id && order.is_open())
        else {
            return;
        };
        state.fill_resting_at(index, Some(&dec(qty)));
    }

    /// Opens a position on a pair held in cross margin, as a trade made outside MochiPrep (on
    /// Binance's own site, with a `web_` client id) would: the case where isolated margin cannot
    /// be set (`-4048`).
    pub fn cross_position(&self, symbol: &str, side: &str, qty: &str) {
        let mut state = self.state();
        state
            .margin_types
            .insert(symbol.to_string(), "CROSSED".into());
        let client_id = format!("web_{}", state.next_id);
        state.system_order(symbol, side, &dec(qty), &client_id, "MARKET", false);
    }

    /// A market order placed outside MochiPrep (on Binance's own site, a `web_` client id),
    /// filled at once at the current price; the pair's margin type is left as it is.
    pub fn outside_trade(&self, symbol: &str, side: &str, qty: &str) {
        let mut state = self.state();
        let client_id = format!("web_{}", state.next_id);
        state.system_order(symbol, side, &dec(qty), &client_id, "MARKET", false);
    }

    /// Sets a pair's margin type directly (`ISOLATED` or `CROSSED`).
    pub fn set_margin_type(&self, symbol: &str, margin_type: &str) {
        self.state()
            .margin_types
            .insert(symbol.to_string(), margin_type.to_string());
    }

    /// Closes the whole position at the current price as a liquidation does: an IOC limit order
    /// of Binance's own, `clientOrderId` `autoclose-<time>`.
    pub fn liquidate(&self, symbol: &str) {
        let mut state = self.state();
        let now = state.now();
        state.system_close(symbol, &format!("autoclose-{now}"));
    }

    /// Closes part of a position as a tiered liquidation does: an IOC limit order of Binance's
    /// own, `clientOrderId` `autoclose-<time>`, reduce-only. The rest of the position stays.
    pub fn liquidate_partly(&self, symbol: &str, qty: &str) {
        let mut state = self.state();
        let amount = state.amount(symbol);
        if amount.is_zero() {
            return;
        }
        let side = if amount.is_negative() { "BUY" } else { "SELL" };
        let client_id = format!("autoclose-{}", state.now());
        state.system_order(symbol, side, &dec(qty), &client_id, "LIMIT", true);
    }

    /// Closes the whole position as auto-deleveraging does, `clientOrderId` `adl_autoclose`
    /// (UNCONFIRMED: the prefix is the documented part).
    pub fn auto_deleverage(&self, symbol: &str) {
        self.state().system_close(symbol, "adl_autoclose");
    }

    /// Moves Binance's clock forward, so orders age past the 3- and 90-day lookup rules.
    pub fn advance_time(&self, ms: i64) {
        self.state().advanced_ms += ms;
    }

    /// The status of the latest order of a client id.
    pub fn order_status(&self, client_order_id: &str) -> Option<String> {
        self.state()
            .orders
            .iter()
            .rev()
            .find(|order| order.client_id == client_order_id)
            .map(|order| order.status.clone())
    }

    /// The status of an algo by its client id.
    pub fn algo_status(&self, client_algo_id: &str) -> Option<String> {
        self.state()
            .algos
            .iter()
            .rev()
            .find(|algo| algo.client_id == client_algo_id)
            .map(|algo| algo.status.clone())
    }

    /// The signed position amount of a pair, or `None` when flat.
    pub fn position(&self, symbol: &str) -> Option<String> {
        let state = self.state();
        let amount = state.amount(symbol);
        (!amount.is_zero()).then(|| amount.to_fixed())
    }

    pub fn margin_type(&self, symbol: &str) -> String {
        self.state().margin_type_of(symbol)
    }

    pub fn leverage(&self, symbol: &str) -> u32 {
        self.state().leverage_of(symbol)
    }

    /// Open orders and algos waiting to trigger, on one pair.
    pub fn open_count(&self, symbol: &str) -> (usize, usize) {
        let state = self.state();
        (
            state
                .orders
                .iter()
                .filter(|order| order.symbol == symbol && order.is_open())
                .count(),
            state
                .algos
                .iter()
                .filter(|algo| algo.symbol == symbol && algo.status == "NEW")
                .count(),
        )
    }

    /// Runs `then` once, right after the next request to `path` is answered and before any
    /// other: a fill or a price move that lands between two reads of the adapter.
    pub fn after_answer(&self, path: &str, then: impl FnOnce(&FakeBinance) + Send + 'static) {
        self.state().after_answer = Some((path.to_string(), Box::new(then)));
    }

    fn handle(&self, request: &HttpRequest) -> Result<HttpReply, String> {
        let reply = self.answer(request);
        let path = request
            .url
            .split('?')
            .next()
            .unwrap_or_default()
            .to_string();
        let then = {
            let mut state = self.state();
            match state.after_answer.take() {
                Some((wanted, then)) if path.ends_with(&wanted) => Some(then),
                other => {
                    state.after_answer = other;
                    None
                }
            }
        };
        if let Some(then) = then {
            then(self);
        }
        reply
    }

    fn answer(&self, request: &HttpRequest) -> Result<HttpReply, String> {
        let mut state = self.state();
        let (head, query) = match request.url.split_once('?') {
            Some((head, query)) => (head, query),
            None => (request.url.as_str(), ""),
        };
        let without_scheme = head.split_once("://").map_or(head, |(_, rest)| rest);
        let (host, path) = match without_scheme.find('/') {
            Some(at) => (&without_scheme[..at], &without_scheme[at..]),
            None => (without_scheme, "/"),
        };
        state.requests.push(Recorded {
            method: request.method.to_string(),
            host: host.to_string(),
            path: path.to_string(),
            query: query.to_string(),
            body: request.body.clone().unwrap_or_default(),
        });
        if state.down {
            return Err("fetch failed".into());
        }
        let not_found = || HttpReply {
            status: 404,
            body: b"<html><body><h1>404 Not Found</h1></body></html>".to_vec(),
        };
        // Each path lives on one host: a request sent to the other one finds nothing.
        let on_spot = path.starts_with("/sapi/") || path.starts_with("/api/");
        let right_host = if on_spot {
            SPOT_HOSTS.contains(&host)
        } else {
            path.starts_with("/fapi/") && FUTURES_HOSTS.contains(&host)
        };
        if !right_host || (state.sapi_missing && path.starts_with("/sapi/")) {
            return Ok(not_found());
        }
        let write = request.method != "GET";
        let fault = if write {
            state.next_write_fault.take()
        } else {
            state.next_read_fault.take()
        };
        match &fault {
            Some(Fault::DropRequest) => return Err("fetch failed".into()),
            Some(Fault::Http408) => {
                return Ok(HttpReply {
                    status: 408,
                    body: Vec::new(),
                })
            }
            Some(Fault::RateLimited(status)) => {
                return Ok(error_reply(
                    *status,
                    -1003,
                    "Too many requests; current limit is 2400 requests per minute.",
                ))
            }
            Some(Fault::Code(code)) if !OUTCOME_UNKNOWN.contains(code) => {
                let status = if *code == -1008 { 503 } else { 400 };
                return Ok(error_reply(status, *code, "injected"));
            }
            _ => {}
        }
        let answer = match state.handle(request, host, path, query) {
            Ok(body) => reply(200, &body),
            Err((404, _, _)) => not_found(),
            Err((status, code, msg)) => error_reply(status, code, &msg),
        };
        match fault {
            None => Ok(answer),
            Some(Fault::LostAnswer) => Err("fetch failed".into()),
            Some(Fault::Http5xx) => Ok(HttpReply {
                status: 502,
                body: b"<html>Bad Gateway</html>".to_vec(),
            }),
            Some(Fault::Code(code)) => Ok(error_reply(
                400,
                code,
                "Timeout waiting for response from backend server. Send status unknown; execution status unknown.",
            )),
            Some(Fault::DropRequest | Fault::Http408 | Fault::RateLimited(_)) => {
                unreachable!("returned above")
            }
        }
    }
}

impl FakeState {
    /// Closes a whole position with an order of Binance's own under `client_id`.
    fn system_close(&mut self, symbol: &str, client_id: &str) {
        let amount = self.amount(symbol);
        if amount.is_zero() {
            return;
        }
        let side = if amount.is_negative() { "BUY" } else { "SELL" };
        self.system_order(symbol, side, &abs(&amount), client_id, "LIMIT", true);
    }
}
