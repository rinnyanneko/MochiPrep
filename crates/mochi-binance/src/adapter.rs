//! `BinanceAdapter`: the exchange-neutral `VenueAdapter` over `BinanceClient`. It translates
//! Binance's words into the vocabulary the engine compares (docs/PLUGIN_PROTOCOL.md, "Values the
//! core reads") and decides nothing itself: every mapping follows the rulings of the Binance plan,
//! and everything Binance does not document is on the Binance UNCONFIRMED list.
//!
//! Binance cannot attach a stop to an entry, so this adapter refuses attached legs; the engine
//! places protection after the fill (ruling 3). Several answers OKX gives at once take more than
//! one read here (a fill's opening or closing side needs its order, an order's last trade needs
//! the pair's trades), so a call may read more than once. It never writes more than once, except
//! `set_leverage`, whose two settings Binance keeps apart, and never resends a write.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mochi_decimal::Dec;
use mochi_domain::{OrderSide, DEFAULT_SYMBOLS};
use mochi_exchange::ids::{to_algo_cl_ord_id, to_cl_ord_id};
use mochi_exchange::venue::{
    AccountModeIssue, AlgoKind, BoxFuture, Capabilities, NativeProtection, VenueAccountConfig,
    VenueAdapter, VenueAlgo, VenueAlgoOrderType, VenueBalance, VenueBill, VenueCancelAlgo,
    VenueClosedPosition, VenueContract, VenueError, VenueField, VenueFill, VenueOrder,
    VenueOrderType, VenuePlaceAlgo, VenuePlaceOrder, VenuePosition,
};

use crate::client::{
    AlgoOrderType, AlgoRow, BinanceClient, BinanceEnv, BinanceError, MarginType, NewAlgo, NewOrder,
    OrderRef, OrderRow, PositionRisk, Side, SymbolSpec, Trade, TradeRange,
};

/// The page sizes the engine pages by. Binance's `userTrades` takes up to 1000 rows, but each
/// row may cost an order lookup (ruling 6), so pages stay at Bybit's 100.
pub const RECENT_FILLS_PAGE: usize = 100;
pub const EXECUTION_HISTORY_PAGE: usize = 100;
pub const POSITIONS_HISTORY_PAGE: usize = 100;

const SETTLE_ASSET: &str = "USDT";
const DAY_MS: i64 = 86_400_000;
/// `userTrades` answers a window of at most 7 days...
const TRADE_WINDOW_MS: i64 = 7 * DAY_MS;
/// ...and keeps 3 months.
const TRADE_RETENTION_MS: i64 = 90 * DAY_MS;
const TRADE_LIMIT: u32 = 1000;
/// A bound on paging inside one window, so an answer that never ends cannot hold a call forever.
/// Reaching it is an error, never a short (and so "complete") answer.
const MAX_PAGES: usize = 20;
/// Binance stamps fills by its own clock, which ours (corrected by `sync_time`) may trail a
/// little: a window that ends "now" reaches this far ahead so the newest fill is never cut.
const CLOCK_SLACK_MS: i64 = 60_000;
/// How long ago a range must have ended before the trade cache keeps it. Binance gives no
/// guarantee of when a fill reaches `userTrades`, so a range is only trusted once it is well
/// past any lag seen in practice; the part since is read every pass anyway (one window), so the
/// margin costs no extra request.
const TRADE_SETTLE_MS: i64 = 10 * 60_000;
/// How long the trade cache is trusted at all. Past it the pair's history is read afresh, so a
/// fill that reached the trade list later than [`TRADE_SETTLE_MS`] still shows within this
/// long, without a reconnect.
const TRADE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
/// How many times a read that came back inconsistent (an order's trades against its filled
/// quantity, the wallet before and after the positions) is made again before it is `Unknown`.
const CONSISTENT_READS: usize = 3;
/// The most trades kept per pair in the session's trade cache; past it the oldest are dropped.
const MAX_CACHED_TRADES: usize = 10_000;
/// How long one `openAlgoOrders` read (weight 40 without a symbol) may answer the other algo
/// kind. The engine asks for the conditional and the trailing list back to back on each sync
/// (every 5 s), so a read is shared within one sync and never across two.
const ALGO_SHARE: Duration = Duration::from_secs(2);
/// How long one `exchangeInfo` read (every pair, weight 1) answers `contract`. A connect checks
/// each pair back to back, so one read serves them all; past this a later check reads afresh.
const EXCHANGE_INFO_SHARE: Duration = Duration::from_secs(60);
/// "Invalid symbol.": a pair Binance does not list, which has no trades to read.
const INVALID_SYMBOL: i64 = -1121;
/// Binance's documented `callbackRate` range for a trailing stop, in percent.
const MIN_CALLBACK_PERCENT: &str = "0.1";
const MAX_CALLBACK_PERCENT: &str = "20";
/// OKX's "market order" price for an algo leg, which the engine compares.
const MARKET_PRICE: &str = "-1";
/// The client id prefixes of the orders Binance places itself to liquidate (`autoclose-`) or
/// auto-deleverage (`adl_autoclose`, UNCONFIRMED) a position.
const LIQUIDATION_PREFIX: &str = "autoclose-";
const ADL_PREFIX: &str = "adl_autoclose";

/// What a fill's order says about it (ruling 6): read once per order id and kept, since neither
/// changes after the order is placed.
#[derive(Clone, Debug)]
struct OrderFacts {
    client_order_id: String,
    reduce_only: bool,
}

impl OrderFacts {
    fn of(row: &OrderRow) -> Self {
        OrderFacts {
            client_order_id: row.client_order_id.clone(),
            reduce_only: row.reduce_only,
        }
    }
}

/// The trades of one pair over `[from, to]`, all of them, oldest first. Only a range that ended
/// more than [`TRADE_SETTLE_MS`] ago is kept: a trade is immutable, and such a range is not
/// expected to gain new ones. The span is dropped after [`TRADE_CACHE_TTL`] (counted from its
/// oldest read), or as soon as a read shows it missed a fill, and is then read afresh.
struct TradeSpan {
    from: i64,
    to: i64,
    trades: Vec<Trade>,
    kept: Instant,
}

/// A position's last ordinary trade, kept while the position row is unchanged.
struct PositionTrade {
    key: (i64, String, String),
    trade_id: Option<i64>,
}

/// One `openAlgoOrders` read, kept for the other algo kind (see [`ALGO_SHARE`]).
struct SharedAlgos {
    at: Instant,
    served: AlgoKind,
    rows: Vec<AlgoRow>,
}

/// Drops the shared algo read when a write ends, however it ends.
struct ForgetAlgosOnDrop<'a>(&'a BinanceAdapter);

impl Drop for ForgetAlgosOnDrop<'_> {
    fn drop(&mut self) {
        self.0.forget_algos();
    }
}

pub struct BinanceAdapter {
    client: BinanceClient,
    /// By (symbol, orderId): Binance's order ids are per pair.
    facts: Mutex<HashMap<(String, i64), OrderFacts>>,
    /// Every pair this session has named: `userTrades` needs a symbol, so the account history
    /// reads each of them (ruling 6).
    symbols: Mutex<BTreeSet<String>>,
    /// Default pairs Binance answered `-1121` for: the history skips them for the session.
    unlisted: Mutex<BTreeSet<String>>,
    /// Per pair, the settled trades already read. `userTrades` weighs 5 and a quiet account's
    /// history walks 13 windows per pair, so without it each history pass (every minute) would
    /// read them all again.
    trades: Mutex<HashMap<String, TradeSpan>>,
    position_trades: Mutex<HashMap<String, PositionTrade>>,
    algos: Mutex<Option<SharedAlgos>>,
    /// The last `exchangeInfo` read and when it was made (see [`EXCHANGE_INFO_SHARE`]).
    exchange_info: Mutex<Option<(Instant, Arc<Vec<SymbolSpec>>)>>,
    /// Counts writes. A shared algo read is kept only if no write began or ended while it was in
    /// flight, so a list missing a just-placed algo is never served.
    writes: AtomicU64,
}

impl BinanceAdapter {
    pub fn new(client: BinanceClient) -> Self {
        BinanceAdapter {
            client,
            facts: Mutex::new(HashMap::new()),
            symbols: Mutex::new(DEFAULT_SYMBOLS.iter().map(|s| s.to_string()).collect()),
            unlisted: Mutex::new(BTreeSet::new()),
            trades: Mutex::new(HashMap::new()),
            position_trades: Mutex::new(HashMap::new()),
            algos: Mutex::new(None),
            exchange_info: Mutex::new(None),
            writes: AtomicU64::new(0),
        }
    }

    /// The client beneath, for the plugin's own calls (time sync) and for tests.
    pub fn client(&self) -> &BinanceClient {
        &self.client
    }

    fn note(&self, symbol: &str) {
        if !symbol.is_empty() {
            self.symbols
                .lock()
                .expect("the symbol set is never poisoned")
                .insert(symbol.to_string());
        }
    }

    fn remember(&self, row: &OrderRow) {
        self.facts
            .lock()
            .expect("the order cache is never poisoned")
            .insert((row.symbol.clone(), row.order_id), OrderFacts::of(row));
    }

    fn known(&self, symbol: &str, order_id: i64) -> Option<OrderFacts> {
        self.facts
            .lock()
            .expect("the order cache is never poisoned")
            .get(&(symbol.to_string(), order_id))
            .cloned()
    }

    /// Binance's clock in ms, as corrected by `sync_time`.
    fn now_ms(&self) -> i64 {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since_epoch.as_millis())
            .unwrap_or(i64::MAX)
            .saturating_add(self.client.time_offset_ms())
    }

    /// Binance's pair list, from a read made within [`EXCHANGE_INFO_SHARE`] or afresh. A failed
    /// read is not kept.
    async fn exchange_info(&self) -> Result<Arc<Vec<SymbolSpec>>, VenueError> {
        let kept = self
            .exchange_info
            .lock()
            .expect("the exchangeInfo read is never poisoned")
            .as_ref()
            .filter(|(at, _)| at.elapsed() < EXCHANGE_INFO_SHARE)
            .map(|(_, specs)| specs.clone());
        if let Some(specs) = kept {
            return Ok(specs);
        }
        let specs = Arc::new(self.client.exchange_info().await?);
        *self
            .exchange_info
            .lock()
            .expect("the exchangeInfo read is never poisoned") =
            Some((Instant::now(), specs.clone()));
        Ok(specs)
    }

    /// A write may change the waiting algos (an order can make one fire): the next list is read.
    /// Called before and after every write.
    fn forget_algos(&self) {
        let mut shared = self.algos.lock().expect("the algo read is never poisoned");
        self.writes.fetch_add(1, Ordering::SeqCst);
        *shared = None;
    }

    /// Keeps a read made for `kind` for the other kind, unless a write happened since `started`
    /// (the write count when the read began).
    fn share_algos(&self, started: u64, kind: AlgoKind, rows: &[AlgoRow]) {
        let mut shared = self.algos.lock().expect("the algo read is never poisoned");
        *shared = (self.writes.load(Ordering::SeqCst) == started).then(|| SharedAlgos {
            at: Instant::now(),
            served: kind,
            rows: rows.to_vec(),
        });
    }

    /// Runs a write with the shared algo read dropped before it is sent and after it ends. The
    /// closing drop is a guard, so it also runs when the write's future is dropped mid-request.
    async fn write<T>(&self, call: impl std::future::Future<Output = T>) -> T {
        self.forget_algos();
        let _forget = ForgetAlgosOnDrop(self);
        call.await
    }

    fn cached_span(&self, symbol: &str) -> Option<(i64, i64)> {
        let mut cache = self
            .trades
            .lock()
            .expect("the trade cache is never poisoned");
        if cache
            .get(symbol)
            .is_some_and(|span| span.kept.elapsed() >= TRADE_CACHE_TTL)
        {
            cache.remove(symbol);
        }
        cache.get(symbol).map(|span| (span.from, span.to))
    }

    /// A read shows a fill made at `at` that the trade list did not give. A fill that recent is
    /// only lagging and is read afresh anyway; an older one may have been cached as absent, so
    /// the pair's cached trades are dropped and read again.
    fn forget_missed(&self, symbol: &str, at: i64) {
        if at <= self.now_ms() - TRADE_SETTLE_MS {
            self.trades
                .lock()
                .expect("the trade cache is never poisoned")
                .remove(symbol);
        }
    }

    fn cached_trades(&self, symbol: &str, from: i64, to: i64) -> Vec<Trade> {
        self.trades
            .lock()
            .expect("the trade cache is never poisoned")
            .get(symbol)
            .map(|span| {
                span.trades
                    .iter()
                    .filter(|trade| trade.time >= from && trade.time <= to)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Keeps the trades of a fully read range `[from, to]`. A range that touches the kept one
    /// joins it; a newer range that does not replaces it, since every read starts from now. Past
    /// [`MAX_CACHED_TRADES`] the oldest whole milliseconds are dropped, so the span never covers
    /// a millisecond it holds only part of.
    fn keep_span(&self, symbol: &str, from: i64, to: i64, read: &[Trade]) {
        if to < from {
            return;
        }
        let inside: Vec<Trade> = read
            .iter()
            .filter(|trade| trade.time >= from && trade.time <= to)
            .cloned()
            .collect();
        let mut cache = self
            .trades
            .lock()
            .expect("the trade cache is never poisoned");
        let span = match cache.remove(symbol) {
            Some(mut span)
                if from <= span.to.saturating_add(1) && to.saturating_add(1) >= span.from =>
            {
                let known: BTreeSet<i64> = span.trades.iter().map(|trade| trade.id).collect();
                span.trades.extend(
                    inside
                        .into_iter()
                        .filter(|trade| !known.contains(&trade.id)),
                );
                span.from = span.from.min(from);
                span.to = span.to.max(to);
                span
            }
            Some(span) if span.to >= to => span,
            _ => TradeSpan {
                from,
                to,
                trades: inside,
                kept: Instant::now(),
            },
        };
        let mut span = span;
        span.trades.sort_by_key(|trade| (trade.time, trade.id));
        if span.trades.len() > MAX_CACHED_TRADES {
            let cut = span.trades[span.trades.len() - MAX_CACHED_TRADES].time;
            span.trades.retain(|trade| trade.time > cut);
            span.from = cut + 1;
        }
        if span.from <= span.to {
            cache.insert(symbol.to_string(), span);
        }
    }
}

// ---- field helpers ------------------------------------------------------------------------------

/// Binance's amounts reach the engine as JSON strings, `""` included.
fn text(value: impl Into<String>) -> Option<VenueField> {
    Some(VenueField::Text(value.into()))
}

fn dec_of(value: &str) -> Option<Dec> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Dec::parse(value).ok()
    }
}

fn zero() -> Dec {
    Dec::parse("0").expect("zero parses")
}

fn unreadable(what: &str) -> VenueError {
    VenueError::Unknown(format!("Binance answered without a readable {what}"))
}

/// A number the engine relies on: absent or not a number is unreadable, never zero.
fn required(value: &str, what: &str) -> Result<Dec, VenueError> {
    dec_of(value).ok_or_else(|| unreadable(what))
}

fn invalid(message: &str) -> VenueError {
    VenueError::Invalid(message.to_string())
}

/// `-1121`: Binance does not list the pair.
fn is_unlisted(error: &BinanceError) -> bool {
    matches!(error, BinanceError::Rejection { code, .. } if *code == INVALID_SYMBOL)
}

// ---- states (ruling 5) --------------------------------------------------------------------------

/// An order's `status` as the engine's order state. A status not listed passes through as Binance
/// wrote it, which the engine reads as still open: never as filled or canceled.
fn order_state(status: &str) -> String {
    match status {
        "NEW" => "live",
        "PARTIALLY_FILLED" => "partially_filled",
        "FILLED" => "filled",
        "CANCELED" | "EXPIRED" | "EXPIRED_IN_MATCH" | "REJECTED" => "canceled",
        other => other,
    }
    .to_string()
}

/// An algo's `algoStatus` as the engine's algo state. Only `live` is alive: an algo that has
/// triggered placed its order and is no longer a protection.
fn algo_state(status: &str) -> String {
    match status {
        "NEW" => "live",
        "TRIGGERING" | "TRIGGERED" | "FINISHED" => "effective",
        "CANCELED" | "EXPIRED" | "REJECTED" => "canceled",
        other => other,
    }
    .to_string()
}

// ---- algos (ruling 4) ---------------------------------------------------------------------------

fn is_trailing(row: &AlgoRow) -> bool {
    row.order_type == AlgoOrderType::TrailingStopMarket.as_str()
}

/// Binance's percent as our ratio (`1.5` → `0.015`).
fn ratio_of(percent: &str) -> Option<String> {
    let hundred = Dec::parse("100").ok()?;
    Some(dec_of(percent)?.div(&hundred).ok()?.to_fixed())
}

/// Our ratio as Binance's percent, refused unless in [0.1, 20] (ruling 4), the range Binance
/// documents: a rate outside it would leave the trailing stop unplaced.
fn callback_percent(ratio: &str) -> Result<String, VenueError> {
    let refused = || invalid("Binance holds a trailing stop's callback from 0.1% to 20%");
    let ratio = dec_of(ratio).ok_or_else(refused)?;
    let percent = ratio.mul(&Dec::parse("100").expect("100 parses"));
    let min = Dec::parse(MIN_CALLBACK_PERCENT).expect("the minimum parses");
    let max = Dec::parse(MAX_CALLBACK_PERCENT).expect("the maximum parses");
    if percent.lt(&min) || percent.gt(&max) {
        return Err(refused());
    }
    Ok(percent.to_fixed())
}

fn algo_of(row: &AlgoRow) -> VenueAlgo {
    let mut algo = VenueAlgo {
        symbol: text(&row.symbol),
        exchange_algo_id: text(row.algo_id.to_string()),
        // Binance keeps the clientAlgoId we send (attached_algo_ids: true), so the engine matches
        // by it alone.
        client_algo_id: text(&row.client_algo_id),
        state: text(algo_state(&row.algo_status)),
        order_type: text(if is_trailing(row) {
            "move_order_stop"
        } else {
            "conditional"
        }),
        size: text(&row.quantity),
        ..VenueAlgo::default()
    };
    // STOP and TAKE_PROFIT are the limit-priced kinds MochiPrep never places; one placed on
    // Binance's site shows with its limit price.
    match row.order_type.as_str() {
        "STOP_MARKET" => {
            algo.sl_trigger_price = text(&row.trigger_price);
            algo.sl_order_price = text(MARKET_PRICE);
        }
        "STOP" => {
            algo.sl_trigger_price = text(&row.trigger_price);
            algo.sl_order_price = text(&row.price);
        }
        "TAKE_PROFIT_MARKET" => {
            algo.tp_trigger_price = text(&row.trigger_price);
            algo.tp_order_price = text(MARKET_PRICE);
        }
        "TAKE_PROFIT" => {
            algo.tp_trigger_price = text(&row.trigger_price);
            algo.tp_order_price = text(&row.price);
        }
        // Binance does not report a trailing stop's moving trigger, so `move_trigger_price`
        // stays absent rather than guessed.
        "TRAILING_STOP_MARKET" => {
            algo.callback_ratio = ratio_of(&row.callback_rate).and_then(text);
            algo.activation_price = dec_of(&row.activate_price)
                .filter(|price| !price.is_zero())
                .map(|_| row.activate_price.clone())
                .and_then(text);
        }
        _ => {}
    }
    algo
}

// ---- fills and ids (ruling 6) -------------------------------------------------------------------

/// A liquidation or ADL order of Binance's own.
fn is_system(client_order_id: &str) -> bool {
    client_order_id.starts_with(LIQUIDATION_PREFIX) || client_order_id.starts_with(ADL_PREFIX)
}

/// An order MochiPrep placed: its client id is ours (`to_cl_ord_id`, 32 lowercase hex).
fn is_ours(client_order_id: &str) -> bool {
    client_order_id.len() == 32
        && client_order_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The trade `id`, or `-id` for a liquidation or ADL fill. Without the order's client id the fill
/// cannot be told apart, so it has none: the engine then records no execution from it.
fn trade_id_of(trade: &Trade, facts: Option<&OrderFacts>) -> Option<String> {
    let facts = facts?;
    Some(
        if is_system(&facts.client_order_id) {
            -trade.id
        } else {
            trade.id
        }
        .to_string(),
    )
}

/// `time * 1000 + id % 1000`, as in Bybit's ruling.
fn bill_id_of(trade: &Trade) -> Option<u64> {
    let time = u64::try_from(trade.time).ok()?;
    let id = u64::try_from(trade.id.rem_euclid(1000)).ok()?;
    time.checked_mul(1000)?.checked_add(id)
}

/// Opening buy 3, opening sell 4, closing sell 5, closing buy 6. Binance has no closed size: a
/// reduce-only order's fill is closing, and our own other order's fill is opening only when it
/// realised exactly nothing. Anything else is no evidence either way.
fn sub_type_of(trade: &Trade, facts: Option<&OrderFacts>) -> Option<VenueField> {
    let facts = facts?;
    let opening = || {
        is_ours(&facts.client_order_id)
            && dec_of(&trade.realized_pnl).is_some_and(|pnl| pnl.is_zero())
    };
    let sub_type = match (facts.reduce_only, trade.side.as_str()) {
        (true, "SELL") => "5",
        (true, "BUY") => "6",
        (false, "BUY") if opening() => "3",
        (false, "SELL") if opening() => "4",
        _ => return None,
    };
    text(sub_type)
}

fn fill_of(trade: &Trade, facts: Option<&OrderFacts>) -> VenueFill {
    VenueFill {
        symbol: text(&trade.symbol),
        exchange_order_id: text(trade.order_id.to_string()),
        client_order_id: facts.and_then(|facts| text(&facts.client_order_id)),
        position_side: text("net"),
        sub_type: sub_type_of(trade, facts),
        fill_size: text(&trade.qty),
        trade_id: trade_id_of(trade, facts).and_then(text),
        fill_ms: text(trade.time.to_string()),
        side: side_word(trade),
        price: text(&trade.price),
        realized_pnl: text(&trade.realized_pnl),
        fee: (trade.commission_asset == SETTLE_ASSET)
            .then(|| text(&trade.commission))
            .flatten(),
    }
}

fn side_word(trade: &Trade) -> Option<VenueField> {
    text(match trade.side.as_str() {
        "BUY" => "buy",
        "SELL" => "sell",
        other => other,
    })
}

fn bill_of(trade: &Trade, facts: Option<&OrderFacts>) -> VenueBill {
    VenueBill {
        bill_id: bill_id_of(trade).map(|id| id.to_string()).and_then(text),
        symbol: text(&trade.symbol),
        exchange_order_id: text(trade.order_id.to_string()),
        position_side: text("net"),
        side: side_word(trade),
        trade_id: trade_id_of(trade, facts).and_then(text),
        fill_ms: text(trade.time.to_string()),
    }
}

/// Newest first, by time and then id.
fn newest_first(trades: &mut [Trade]) {
    trades.sort_by_key(|trade| Reverse((trade.time, trade.id)));
}

// ---- orders -------------------------------------------------------------------------------------

/// What an order's trades add to its row: its fee, its realised PnL and its last trade. A USDT
/// commission or a realised PnL that does not read is unreadable, never left out: the engine would
/// book a missing one as 0.
fn order_of(row: &OrderRow, trades: &[Trade]) -> Result<VenueOrder, VenueError> {
    let facts = OrderFacts::of(row);
    let last = trades.iter().max_by_key(|trade| (trade.time, trade.id));
    let mut fee = Some(zero());
    let mut realized = zero();
    for trade in trades {
        if trade.commission_asset == SETTLE_ASSET {
            let commission = required(&trade.commission, "commission")?;
            fee = fee.map(|sum| sum.add(&commission));
        } else {
            // A commission paid in BNB (the fee discount) is not USDT: the order's fee is then
            // left out rather than summed across assets (on the UNCONFIRMED list).
            fee = None;
        }
        // Binance's realizedPnl is before fees, as OKX's order pnl is.
        realized = realized.add(&required(&trade.realized_pnl, "realised PnL")?);
    }
    let fee = fee.filter(|_| !trades.is_empty());
    let realized = (!trades.is_empty()).then_some(realized);
    Ok(VenueOrder {
        exchange_order_id: text(row.order_id.to_string()),
        state: text(order_state(&row.status)),
        // Kept on a cancel or expiry: such an order may have filled in part.
        filled_size: text(&row.executed_qty),
        average_price: text(&row.avg_price),
        fee: fee.map(|fee| fee.to_fixed()).and_then(text),
        realized_pnl: realized.map(|pnl| pnl.to_fixed()).and_then(text),
        trade_id: last
            .and_then(|trade| trade_id_of(trade, Some(&facts)))
            .and_then(text),
        fill_ms: last.map(|trade| trade.time.to_string()).and_then(text),
    })
}

// ---- requests -----------------------------------------------------------------------------------

fn side_of(side: OrderSide) -> Side {
    match side {
        OrderSide::Buy => Side::Buy,
        OrderSide::Sell => Side::Sell,
    }
}

/// A leg priced as "market" (`-1`) or not priced: Binance's protective algos are market orders.
fn market_priced(price: &Option<String>) -> bool {
    price.as_deref().is_none_or(|price| price == MARKET_PRICE)
}

fn new_order_of(order: VenuePlaceOrder) -> Result<NewOrder, VenueError> {
    if order
        .attached_algos
        .as_ref()
        .is_some_and(|legs| !legs.is_empty())
    {
        // Ruling 3: Binance has no bracket. The engine places protection after the fill.
        return Err(invalid(
            "Binance cannot attach protection to an order; it is placed after the fill",
        ));
    }
    let side = side_of(order.side);
    let mut body = match order.order_type {
        // A market order's price, if any, is not sent: Binance refuses one (`-1106`).
        VenueOrderType::Market => {
            NewOrder::market(&order.symbol, side, &order.size, &order.client_order_id)
        }
        VenueOrderType::Limit => {
            let Some(price) = order.price.filter(|price| !price.is_empty()) else {
                return Err(invalid("A limit order needs a price"));
            };
            NewOrder::limit(
                &order.symbol,
                side,
                &order.size,
                &price,
                &order.client_order_id,
            )
        }
    };
    body.reduce_only = order.reduce_only.unwrap_or(false);
    Ok(body)
}

/// A standalone protective algo (ruling 4): reduce-only with its own quantity.
fn new_algo_of(algo: VenuePlaceAlgo) -> Result<NewAlgo, VenueError> {
    if !algo.reduce_only {
        return Err(invalid("A protective algo only closes"));
    }
    let side = side_of(algo.side);
    let mut body = NewAlgo {
        symbol: algo.symbol,
        side,
        order_type: AlgoOrderType::StopMarket,
        quantity: algo.size,
        trigger_price: None,
        activate_price: None,
        callback_rate: None,
        client_algo_id: algo.client_algo_id,
    };
    match algo.order_type {
        VenueAlgoOrderType::Trailing => {
            if algo.callback_spread.is_some() {
                return Err(invalid(
                    "Binance does not hold trailing stops by price distance",
                ));
            }
            if algo.sl_trigger_price.is_some() || algo.tp_trigger_price.is_some() {
                return Err(invalid("A Binance trailing stop has no trigger price"));
            }
            let Some(ratio) = algo.callback_ratio else {
                return Err(invalid("A trailing stop needs a callback ratio"));
            };
            body.order_type = AlgoOrderType::TrailingStopMarket;
            body.callback_rate = Some(callback_percent(&ratio)?);
            body.activate_price = algo.activation_price.filter(|price| !price.is_empty());
        }
        VenueAlgoOrderType::Conditional => {
            if algo.callback_ratio.is_some()
                || algo.callback_spread.is_some()
                || algo.activation_price.is_some()
            {
                return Err(invalid("A conditional algo takes no trailing fields"));
            }
            let (trigger, order_type) = match (algo.sl_trigger_price, algo.tp_trigger_price) {
                (Some(stop), None) if market_priced(&algo.sl_order_price) => {
                    (stop, AlgoOrderType::StopMarket)
                }
                (None, Some(target)) if market_priced(&algo.tp_order_price) => {
                    (target, AlgoOrderType::TakeProfitMarket)
                }
                _ => {
                    return Err(invalid(
                        "A Binance algo is exactly one market stop loss or take profit",
                    ))
                }
            };
            body.order_type = order_type;
            body.trigger_price = Some(trigger);
        }
    }
    Ok(body)
}

// ---- specs (ruling 7) ---------------------------------------------------------------------------

fn is_usdt_perpetual(spec: &SymbolSpec) -> bool {
    spec.contract_type == "PERPETUAL"
        && spec.status == "TRADING"
        && spec.quote_asset == SETTLE_ASSET
}

// ---- reads --------------------------------------------------------------------------------------

/// A trade without a positive id and time cannot be ordered, paged or recorded: the read is
/// unreadable, never a row with id 0.
fn check_trade(trade: &Trade) -> Result<(), BinanceError> {
    if trade.id > 0 && trade.time > 0 {
        Ok(())
    } else {
        Err(BinanceError::Unknown(
            "Binance answered a trade without a readable id and time".into(),
        ))
    }
}

impl BinanceAdapter {
    /// Every trade of `symbol` in one window `[start, end]` of at most 7 days, oldest first. A
    /// full page continues by `fromId`, which Binance refuses with a window.
    async fn window_trades(
        &self,
        symbol: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<Trade>, BinanceError> {
        let inside = |trade: &Trade| trade.time >= start && trade.time <= end;
        let page = self
            .client
            .user_trades(symbol, TradeRange::Window { start, end }, TRADE_LIMIT)
            .await?;
        let mut full = page.len() >= TRADE_LIMIT as usize;
        let mut rows = Vec::with_capacity(page.len());
        for trade in page {
            check_trade(&trade)?;
            if inside(&trade) {
                rows.push(trade);
            }
        }
        for _ in 0..MAX_PAGES {
            if !full {
                return Ok(rows);
            }
            let Some(from) = rows.iter().map(|trade| trade.id).max() else {
                return Ok(rows);
            };
            let page = self
                .client
                .user_trades(symbol, TradeRange::FromId(from + 1), TRADE_LIMIT)
                .await?;
            full = page.len() >= TRADE_LIMIT as usize;
            for trade in page {
                check_trade(&trade)?;
                if trade.time > end {
                    full = false;
                } else if inside(&trade) {
                    rows.push(trade);
                }
            }
        }
        Err(BinanceError::Unknown(
            "Binance's trade list did not end".into(),
        ))
    }

    /// The trades of `symbol` at or before `end` that pass `keep`, a window at a time back to
    /// `oldest`, until at least `want` are found. Newest first. A range the session already read
    /// and that has settled comes from the cache; only the rest is read, so a quiet pass costs
    /// one window per pair (the part since the cached span).
    async fn trades_back(
        &self,
        symbol: &str,
        end: i64,
        oldest: i64,
        want: usize,
        keep: impl Fn(&Trade) -> bool,
    ) -> Result<Vec<Trade>, BinanceError> {
        let settled = self.now_ms() - TRADE_SETTLE_MS;
        let mut rows = Vec::new();
        let mut cursor = end;
        while cursor >= oldest && rows.len() < want {
            let span = self.cached_span(symbol);
            if let Some((from, _)) = span.filter(|(from, to)| *from <= cursor && cursor <= *to) {
                let low = from.max(oldest);
                rows.extend(
                    self.cached_trades(symbol, low, cursor)
                        .into_iter()
                        .filter(|trade| keep(trade)),
                );
                cursor = low - 1;
                continue;
            }
            let mut start = (cursor - TRADE_WINDOW_MS).max(oldest);
            // Read only down to the cached span; the loop then continues inside it.
            if let Some((_, to)) = span.filter(|(_, to)| *to >= start && *to < cursor) {
                start = to + 1;
            }
            let read = self.window_trades(symbol, start, cursor).await?;
            self.keep_span(symbol, start, cursor.min(settled), &read);
            rows.extend(read.into_iter().filter(|trade| keep(trade)));
            cursor = start - 1;
        }
        newest_first(&mut rows);
        Ok(rows)
    }

    /// The facts of a fill's order: kept ones, else read by order id. `None` only when Binance
    /// says the order does not exist (it forgets every order after 90 days).
    async fn facts_of(
        &self,
        symbol: &str,
        order_id: i64,
    ) -> Result<Option<OrderFacts>, BinanceError> {
        if let Some(facts) = self.known(symbol, order_id) {
            return Ok(Some(facts));
        }
        match self
            .client
            .query_order(symbol, OrderRef::Id(order_id))
            .await
        {
            Ok(row) => {
                self.remember(&row);
                Ok(Some(OrderFacts::of(&row)))
            }
            Err(error) if error.is_not_found() => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn facts_for(&self, trades: &[Trade]) -> Result<Vec<Option<OrderFacts>>, BinanceError> {
        let mut facts = Vec::with_capacity(trades.len());
        for trade in trades {
            facts.push(self.facts_of(&trade.symbol, trade.order_id).await?);
        }
        Ok(facts)
    }

    /// The order's own trades: those of its pair between its creation and its last update.
    async fn order_trades(&self, row: &OrderRow) -> Result<Vec<Trade>, BinanceError> {
        let now = self.now_ms();
        let oldest = now - TRADE_RETENTION_MS;
        let start = if row.time > 0 {
            row.time.max(oldest)
        } else {
            now - TRADE_WINDOW_MS
        };
        let end = row.update_time.max(row.time).max(start) + CLOCK_SLACK_MS;
        self.trades_back(&row.symbol, end, start, usize::MAX, |trade| {
            trade.order_id == row.order_id
        })
        .await
    }

    /// The session's pairs (ruling 6): the default pairs, every pair named in a call so far, and
    /// every pair with a position, an open order or a waiting algo.
    async fn session_symbols(&self) -> Result<Vec<String>, BinanceError> {
        for row in self.client.position_risk(None).await? {
            if dec_of(&row.position_amt).is_none_or(|amount| !amount.is_zero()) {
                self.note(&row.symbol);
            }
        }
        for row in self.client.open_orders(None).await? {
            self.note(&row.symbol);
        }
        for row in self.client.open_algos(None).await? {
            self.note(&row.symbol);
        }
        Ok(self
            .symbols
            .lock()
            .expect("the symbol set is never poisoned")
            .iter()
            .cloned()
            .collect())
    }

    /// A position's last trade: in one-way mode every fill on the pair changes the position, so
    /// it is the pair's newest ordinary trade of the last week. A liquidation or ADL fill is not
    /// an ordinary trade (the engine reads those as negative ids), and a fill whose order Binance
    /// has forgotten cannot be told apart, so both are passed over. Kept while the position row
    /// (update time, amount, entry) is unchanged, so a 5 s sync reads no trades for it.
    async fn position_trade_id(&self, row: &PositionRisk) -> Result<Option<i64>, BinanceError> {
        let key = (
            row.update_time,
            row.position_amt.clone(),
            row.entry_price.clone(),
        );
        if let Some(kept) = self
            .position_trades
            .lock()
            .expect("the position cache is never poisoned")
            .get(&row.symbol)
            .filter(|kept| kept.key == key)
        {
            return Ok(kept.trade_id);
        }
        let now = self.now_ms() + CLOCK_SLACK_MS;
        let trades = self
            .trades_back(&row.symbol, now, now - TRADE_WINDOW_MS, usize::MAX, |_| {
                true
            })
            .await?;
        // A trade newer than the row may be a fill made after the row was read (an add the row
        // does not show yet), or the same fill stamped a little after the row's update. The
        // pair's position is read again to tell: if it moved, the row is behind the trades, and
        // only trades it can include (at or before its update) are used, and nothing is kept.
        let row_behind = match trades.first() {
            Some(newest) if newest.time > row.update_time => self
                .client
                .position_risk(Some(&row.symbol))
                .await?
                .iter()
                .find(|again| again.symbol == row.symbol)
                .is_none_or(|again| {
                    (
                        again.update_time,
                        again.position_amt.clone(),
                        again.entry_price.clone(),
                    ) != key
                }),
            _ => false,
        };
        let mut trade_id = None;
        for trade in &trades {
            if row_behind && trade.time > row.update_time {
                continue;
            }
            let facts = self.facts_of(&trade.symbol, trade.order_id).await?;
            if facts.is_some_and(|facts| !is_system(&facts.client_order_id)) {
                trade_id = Some(trade.id);
                break;
            }
        }
        // Binance may show a fill on the position before its trade list has it. Only an answer
        // that has caught up with the row is kept: the pair's newest trade is at least as new as
        // the row's update, or there is no trade at all and the row is older than the window.
        // Otherwise the next sync reads again. Both times are Binance's own stamps, so no slack:
        // a close and a re-entry seconds apart must not keep the close's id. That `updateTime`
        // equals the fill's trade time is UNCONFIRMED; if Binance moves it for other reasons, the
        // id is only read again (never kept wrong). A row behind the trades is never kept.
        let caught_up = match trades.first() {
            Some(newest) => newest.time >= row.update_time,
            None => row.update_time < now - TRADE_WINDOW_MS,
        };
        if !caught_up {
            self.forget_missed(&row.symbol, row.update_time);
        }
        if caught_up && !row_behind {
            self.position_trades
                .lock()
                .expect("the position cache is never poisoned")
                .insert(row.symbol.clone(), PositionTrade { key, trade_id });
        }
        Ok(trade_id)
    }

    /// Wallet balance plus the unrealised PnL of every USDT-margined position.
    async fn unrealized_usdt(&self) -> Result<Dec, VenueError> {
        let mut total = zero();
        for row in self.client.position_risk(None).await? {
            let amount = required(&row.position_amt, "position amount")?;
            if amount.is_zero() {
                continue;
            }
            if row.margin_asset.is_empty() {
                return Err(unreadable("position margin asset"));
            }
            if row.margin_asset == SETTLE_ASSET {
                total = total.add(&required(&row.un_realized_profit, "unrealised PnL")?);
            }
        }
        Ok(total)
    }
}

// ---- the adapter --------------------------------------------------------------------------------

impl VenueAdapter for BinanceAdapter {
    fn name(&self) -> &str {
        "Binance"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            native_protection: NativeProtection {
                stop_loss: true,
                take_profit: true,
                trailing: true,
                // Ruling 4: Binance trails by a callback rate only.
                trailing_spread: false,
                // The engine can hold stages, but nothing here has run against Binance.
                trailing_stages: false,
            },
            key_permissions: true,
            demo: true,
            client_order_lookup_window_secs: None,
            // Binance algos keep the clientAlgoId we send.
            attached_algo_ids: true,
            // Ruling 3: no bracket on the entry; protection is placed after the fill.
            attached_protection: false,
            // recvWindow is 5 s and an unknown clientAlgoId reads as not found, so the owner's
            // exception for a lost fill's stop holds here (`FILL_STOP_REPLACE_AFTER_MS`).
            replaces_lost_stops: true,
            // The plugin watches Binance's user-data stream for each session.
            account_stream: true,
        }
    }

    /// Rulings 1, 2 and 11 and owner decision A. Binance documents `/sapi` only on the live spot
    /// host, so a 404 there means the permissions cannot be read. In every environment that is
    /// reported as `permissions_unverified`, never decided here: the core connects a Demo key
    /// with a warning (Demo funds are not real) and refuses a Live one.
    fn account_config(&self) -> BoxFuture<'_, Result<VenueAccountConfig, VenueError>> {
        Box::pin(async move {
            let demo = self.client.env() == BinanceEnv::Demo;
            // A missing permission endpoint is reported, not decided: the core accepts it on
            // Demo with a warning and refuses it on Live (owner decision A). Any other failed
            // read stays an error.
            let key = match self.client.api_restrictions().await {
                Ok(key) => Some(key),
                Err(error) if error.is_missing_endpoint() => None,
                Err(error) => return Err(error.into()),
            };
            // An empty uid would merge accounts, so a failed read refuses the key (the client
            // reads a missing or zero uid as unreadable).
            let uid = self.client.spot_account_uid().await?;
            let hedge = self.client.position_mode().await?;
            let multi_assets = self.client.multi_assets().await?;
            // Portfolio Margin does not exist on Demo. With no `/sapi` at all the key is already
            // reported unverified, which the core never connects on Live, so the mode read
            // there is moot; a Live account whose permissions were read must answer it.
            let sapi_missing = key.is_none();
            let portfolio_margin = match self.client.account_info_pm().await {
                Ok(info) => info.is_portfolio_margin_retail_enabled,
                Err(error) if (demo || sapi_missing) && error.is_missing_endpoint() => false,
                Err(error) => return Err(error.into()),
            };
            let account_mode_issue = if multi_assets {
                Some(AccountModeIssue::MultiAssets)
            } else if portfolio_margin {
                Some(AccountModeIssue::PortfolioMargin)
            } else {
                None
            };
            Ok(VenueAccountConfig {
                uid: Some(uid),
                // Binance gives a sub-account no way to read its master's uid.
                master_uid: None,
                can_withdraw: key.as_ref().is_some_and(|key| key.can_withdraw()),
                // Unverified on Demo: assumed able to trade, so connect can go on; the order
                // itself is refused by Binance if not.
                can_trade: key.as_ref().is_none_or(|key| key.can_trade()),
                one_way_mode: !hedge,
                account_mode_ok: account_mode_issue.is_none(),
                can_transfer: key.as_ref().is_some_and(|key| key.can_transfer()),
                account_mode_issue,
                permissions_unverified: key.is_none(),
            })
        })
    }

    /// Ruling 7: one contract is one base unit, the lot is `LOT_SIZE.stepSize`; leverage and
    /// maintenance margin come from the account's first bracket, absent when Binance lists none.
    fn contract(&self, symbol: &str) -> BoxFuture<'_, Result<VenueContract, VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move {
            let spec = self
                .exchange_info()
                .await?
                .iter()
                .find(|spec| spec.symbol == symbol && is_usdt_perpetual(spec))
                .cloned()
                .ok_or_else(|| {
                    VenueError::Invalid(format!(
                        "Binance does not list {symbol} as a USDT perpetual"
                    ))
                })?;
            if !dec_of(&spec.step_size).is_some_and(|step| step.gt(&zero())) {
                return Err(unreadable("lot size"));
            }
            self.note(&symbol);
            let brackets = self.client.leverage_bracket(Some(&symbol)).await?;
            let first = brackets
                .iter()
                .find(|row| row.symbol == symbol)
                .and_then(|row| row.brackets.iter().min_by_key(|tier| tier.bracket));
            Ok(VenueContract {
                contract_value: "1".into(),
                lot_size: spec.step_size,
                max_leverage: first
                    .and_then(|tier| u32::try_from(tier.initial_leverage).ok())
                    .filter(|leverage| *leverage > 0),
                maintenance_margin_rate: first
                    .and_then(|tier| dec_of(&tier.maint_margin_ratio))
                    .filter(|rate| !rate.is_negative())
                    .map(|rate| rate.to_fixed()),
            })
        })
    }

    /// The USDT asset. Equity is the wallet plus the unrealised PnL of every position, read from
    /// the positions: Binance's `crossUnPnl` leaves isolated positions out. The wallet is read
    /// before and after the positions, and the answer is used only when both reads agree: a
    /// close (or an opening fee, or funding) between them moves the wallet, and mixing its two
    /// sides would count a PnL twice or not at all.
    fn balance(&self) -> BoxFuture<'_, Result<Option<VenueBalance>, VenueError>> {
        Box::pin(async move {
            let usdt = |assets: Vec<crate::client::AssetBalance>| {
                assets.into_iter().find(|asset| asset.asset == SETTLE_ASSET)
            };
            let Some(mut before) = usdt(self.client.balance().await?) else {
                return Ok(None);
            };
            // The wallet's last-change time is what tells two snapshots apart, so a missing one
            // is unreadable rather than a zero that would match another missing one.
            let changed_at = |asset: &crate::client::AssetBalance| {
                (asset.update_time > 0)
                    .then_some(asset.update_time)
                    .ok_or_else(|| unreadable("wallet update time"))
            };
            required(&before.balance, "wallet balance")?;
            required(&before.available_balance, "available balance")?;
            changed_at(&before)?;
            for _ in 0..CONSISTENT_READS {
                let unrealized = self.unrealized_usdt().await?;
                let Some(after) = usdt(self.client.balance().await?) else {
                    return Ok(None);
                };
                let wallet = required(&after.balance, "wallet balance")?;
                let after_changed = changed_at(&after)?;
                // The same value is not enough: a loss and a gain settling on either side of the
                // positions read leave it unchanged. We take Binance's `updateTime` to be the
                // asset's last change (UNCONFIRMED, docs/EXCHANGES.md), which narrows this to two
                // offsetting settlements within one millisecond; it does not rule that out.
                let unchanged = required(&before.balance, "wallet balance")?.eq_value(&wallet)
                    && changed_at(&before)? == after_changed;
                if unchanged {
                    let available = required(&after.available_balance, "available balance")?;
                    return Ok(Some(VenueBalance {
                        equity: text(wallet.add(&unrealized).to_fixed()),
                        unrealized_pnl: text(unrealized.to_fixed()),
                        available_equity: None,
                        available_balance: text(available.to_fixed()),
                    }));
                }
                before = after;
            }
            Err(VenueError::Unknown(
                "Binance's wallet kept moving while the balance was read".into(),
            ))
        })
    }

    /// Open positions, one-way (signed size). The margin type is the pair's (ruling 1): a pair
    /// left in cross reports `cross`, which the engine never counts as its own.
    fn positions(&self) -> BoxFuture<'_, Result<Vec<VenuePosition>, VenueError>> {
        Box::pin(async move {
            let mut open = Vec::new();
            for row in self.client.position_risk(None).await? {
                if row.symbol.is_empty() {
                    return Err(unreadable("position symbol"));
                }
                if !required(&row.position_amt, "position amount")?.is_zero() {
                    open.push(row);
                }
            }
            if open.is_empty() {
                return Ok(Vec::new());
            }
            let configs: BTreeMap<String, _> = self
                .client
                .symbol_config(None)
                .await?
                .into_iter()
                .map(|config| (config.symbol.clone(), config))
                .collect();
            let mut positions = Vec::with_capacity(open.len());
            for row in open {
                self.note(&row.symbol);
                let config = configs
                    .get(&row.symbol)
                    .ok_or_else(|| unreadable("margin type"))?;
                let isolated = match config.margin_type.as_str() {
                    "ISOLATED" => true,
                    "CROSSED" => false,
                    _ => return Err(unreadable("margin type")),
                };
                for (value, what) in [
                    (&row.entry_price, "entry price"),
                    (&row.mark_price, "mark price"),
                    (&row.un_realized_profit, "unrealised PnL"),
                ] {
                    required(value, what)?;
                }
                if !dec_of(&config.leverage).is_some_and(|leverage| leverage.gt(&zero())) {
                    return Err(unreadable("leverage"));
                }
                let trade_id = self.position_trade_id(&row).await?;
                positions.push(VenuePosition {
                    symbol: text(&row.symbol),
                    size: text(&row.position_amt),
                    entry_price: text(&row.entry_price),
                    liquidation_price: text(&row.liquidation_price),
                    mark_price: text(&row.mark_price),
                    margin: text(if isolated {
                        &row.isolated_wallet
                    } else {
                        &row.position_initial_margin
                    }),
                    leverage: text(&config.leverage),
                    unrealized_pnl: text(&row.un_realized_profit),
                    // Binance's position carries no realised PnL.
                    realized_pnl: None,
                    // Binance has no position id; one one-way position per pair.
                    position_id: text(&row.symbol),
                    margin_mode: text(if isolated { "isolated" } else { "cross" }),
                    position_side: text("net"),
                    trade_id: trade_id.map(|id| id.to_string()).and_then(text),
                    created_ms: None,
                    updated_ms: (row.update_time > 0)
                        .then(|| row.update_time.to_string())
                        .and_then(text),
                });
            }
            Ok(positions)
        })
    }

    /// Ruling 6: Binance keeps no closed-position record.
    fn positions_history(
        &self,
        _after: Option<i64>,
    ) -> BoxFuture<'_, Result<Vec<VenueClosedPosition>, VenueError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Ruling 6: every session pair's trades below `after`, merged newest first. Each pair gives
    /// up to a page, so the merged page is exact. A page is never cut inside one bill id, so the
    /// next page's `after` skips none.
    fn execution_history(
        &self,
        after: Option<u64>,
    ) -> BoxFuture<'_, Result<Vec<VenueBill>, VenueError>> {
        Box::pin(async move {
            let now = self.now_ms() + CLOCK_SLACK_MS;
            let end = match after {
                Some(after) => i64::try_from(after / 1000)
                    .map_err(|_| invalid("The bill id is out of range"))?
                    .min(now),
                None => now,
            };
            let oldest = now - TRADE_RETENTION_MS;
            let below = |trade: &Trade| {
                bill_id_of(trade).is_some_and(|id| after.is_none_or(|after| id < after))
            };
            let mut trades = Vec::new();
            let unlisted = self
                .unlisted
                .lock()
                .expect("the unlisted set is never poisoned")
                .clone();
            for symbol in self.session_symbols().await? {
                if unlisted.contains(&symbol) {
                    continue;
                }
                match self
                    .trades_back(&symbol, end, oldest, EXECUTION_HISTORY_PAGE, below)
                    .await
                {
                    Ok(rows) => trades.extend(rows),
                    // A default pair Binance does not list has no trades.
                    Err(error) if is_unlisted(&error) => {
                        self.unlisted
                            .lock()
                            .expect("the unlisted set is never poisoned")
                            .insert(symbol);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            trades.sort_by_key(|trade| Reverse((bill_id_of(trade), trade.id)));
            if trades.len() > EXECUTION_HISTORY_PAGE {
                let boundary = bill_id_of(&trades[EXECUTION_HISTORY_PAGE - 1]);
                let mut kept = 0;
                trades.retain(|trade| {
                    kept += 1;
                    kept <= EXECUTION_HISTORY_PAGE || bill_id_of(trade) == boundary
                });
            }
            let facts = self.facts_for(&trades).await?;
            Ok(trades
                .iter()
                .zip(&facts)
                .map(|(trade, facts)| bill_of(trade, facts.as_ref()))
                .collect())
        })
    }

    /// The pair's newest fills of the last 7 days (one `userTrades` window, as Bybit's
    /// executions default to), newest first.
    fn recent_fills(&self, symbol: &str) -> BoxFuture<'_, Result<Vec<VenueFill>, VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move {
            self.note(&symbol);
            let now = self.now_ms() + CLOCK_SLACK_MS;
            let mut trades = self
                .trades_back(
                    &symbol,
                    now,
                    now - TRADE_WINDOW_MS,
                    RECENT_FILLS_PAGE,
                    |_| true,
                )
                .await?;
            trades.truncate(RECENT_FILLS_PAGE);
            let facts = self.facts_for(&trades).await?;
            Ok(trades
                .iter()
                .zip(&facts)
                .map(|(trade, facts)| fill_of(trade, facts.as_ref()))
                .collect())
        })
    }

    /// Ruling 1: isolated margin first, then the leverage. `-4046` (already isolated) is
    /// success; `-4047` and `-4048` (open orders or a position in cross) refuse the entry before
    /// it is sent, and the leverage is then not sent either.
    fn set_leverage(&self, symbol: &str, leverage: u32) -> BoxFuture<'_, Result<(), VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move {
            self.note(&symbol);
            self.write(async {
                self.client
                    .set_margin_type(&symbol, MarginType::Isolated)
                    .await?;
                self.client.set_leverage(&symbol, leverage).await?;
                Ok(())
            })
            .await
        })
    }

    fn place_order(&self, order: VenuePlaceOrder) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(async move {
            self.note(&order.symbol);
            let body = new_order_of(order)?;
            let row = self.write(self.client.new_order(&body)).await?;
            self.remember(&row);
            Ok(row.order_id.to_string())
        })
    }

    /// Ruling 8: by `origClientOrderId`. `None` only on Binance's "does not exist" (`-2013`),
    /// which for a never-filled order after 3 days is safe to read as gone.
    fn get_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueOrder>, VenueError>> {
        let symbol = symbol.to_string();
        let client_order_id = client_order_id.to_string();
        Box::pin(async move {
            self.note(&symbol);
            for _ in 0..CONSISTENT_READS {
                let row = match self
                    .client
                    .query_order(&symbol, OrderRef::Client(&client_order_id))
                    .await
                {
                    Ok(row) => row,
                    Err(error) if error.is_not_found() => return Ok(None),
                    Err(error) => return Err(error.into()),
                };
                self.remember(&row);
                let Some(executed) = dec_of(&row.executed_qty).filter(|qty| !qty.is_zero()) else {
                    return Ok(Some(order_of(&row, &[])?));
                };
                // Without the order's time its trades cannot be bounded, nor its age told apart
                // from one past Binance's trade retention, so the fill check could not run.
                if row.time <= 0 {
                    return Err(VenueError::Unknown(
                        "Binance's answer for the order has no readable time".into(),
                    ));
                }
                let trades = self.order_trades(&row).await?;
                let mut traded = zero();
                for trade in &trades {
                    traded = traded.add(&required(&trade.qty, "trade quantity")?);
                }
                // The fee, PnL and last trade must describe exactly the fills the row counts.
                // More traded than filled: a fill landed after the row was read. Less: the trade
                // list lags (or the cache missed a fill). Either way the order is read again; an
                // order older than Binance keeps trades for cannot be checked this way.
                let retained = row.time >= self.now_ms() - TRADE_RETENTION_MS;
                if traded.eq_value(&executed) || !retained {
                    return Ok(Some(order_of(&row, &trades)?));
                }
                if traded.lt(&executed) {
                    self.forget_missed(&row.symbol, row.update_time);
                }
            }
            Err(VenueError::Unknown(
                "Binance's trades for the order do not add up to its filled quantity".into(),
            ))
        })
    }

    fn cancel_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<(), VenueError>> {
        let symbol = symbol.to_string();
        let client_order_id = client_order_id.to_string();
        Box::pin(async move {
            self.write(
                self.client
                    .cancel_order(&symbol, OrderRef::Client(&client_order_id)),
            )
            .await?;
            Ok(())
        })
    }

    fn place_algo(&self, algo: VenuePlaceAlgo) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(async move {
            self.note(&algo.symbol);
            let body = new_algo_of(algo)?;
            Ok(self
                .write(self.client.new_algo(&body))
                .await?
                .algo_id
                .to_string())
        })
    }

    /// Waiting algos: stops and take profits in the conditional list, trailing stops in their
    /// own, as OKX lists them. Binance has no OCO. Both lists come from one `openAlgoOrders` read
    /// (weight 40 for every pair): a read made for one kind answers the next call for the other
    /// kind once, within [`ALGO_SHARE`] and with no write between; any other call reads afresh.
    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>> {
        Box::pin(async move {
            let trailing = match kind {
                AlgoKind::Conditional => false,
                AlgoKind::Trailing => true,
                AlgoKind::Oco => return Ok(Vec::new()),
            };
            let shared = self
                .algos
                .lock()
                .expect("the algo read is never poisoned")
                .take()
                .filter(|shared| shared.served != kind && shared.at.elapsed() < ALGO_SHARE);
            let rows = match shared {
                Some(shared) => shared.rows,
                None => {
                    let started = self.writes.load(Ordering::SeqCst);
                    let rows = self.client.open_algos(None).await?;
                    self.share_algos(started, kind, &rows);
                    rows
                }
            };
            Ok(rows
                .iter()
                .filter(|row| is_trailing(row) == trailing)
                .inspect(|row| self.note(&row.symbol))
                .map(algo_of)
                .collect())
        })
    }

    /// By `clientAlgoId`. Binance's "does not exist" stays a not-found rejection, as the trait
    /// asks.
    fn get_algo(
        &self,
        client_algo_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        let client_algo_id = client_algo_id.to_string();
        Box::pin(async move {
            let row = self
                .client
                .query_algo(OrderRef::Client(&client_algo_id))
                .await?;
            Ok(Some(algo_of(&row)))
        })
    }

    /// One at a time (Binance has no batch cancel for algos). Binance numbers algos per pair and
    /// its cancel takes no pair, so a bare algo id could name another pair's algo: each one is
    /// found in its own pair's waiting list and cancelled by its `clientAlgoId`, which Binance
    /// keeps unique among open algos. An algo not in its pair's list is no longer waiting
    /// (cancelled, fired or expired), which is what a cancel asks for, as is "unknown order" for
    /// one that ended between the list and the cancel. Any other refusal or failure is an error.
    /// The engine checks the pending list again on its next sync either way.
    fn cancel_algos(&self, items: Vec<VenueCancelAlgo>) -> BoxFuture<'_, Result<(), VenueError>> {
        Box::pin(async move {
            self.write(async {
                let mut waiting: HashMap<String, Vec<AlgoRow>> = HashMap::new();
                for item in items {
                    let algo_id: i64 = item
                        .exchange_algo_id
                        .trim()
                        .parse()
                        .map_err(|_| invalid("A Binance algo id is a number"))?;
                    if !waiting.contains_key(&item.symbol) {
                        let rows = self.client.open_algos(Some(&item.symbol)).await?;
                        waiting.insert(item.symbol.clone(), rows);
                    }
                    let Some(row) = waiting[&item.symbol]
                        .iter()
                        .find(|row| row.symbol == item.symbol && row.algo_id == algo_id)
                    else {
                        continue;
                    };
                    if row.client_algo_id.is_empty() {
                        return Err(unreadable("clientAlgoId"));
                    }
                    match self
                        .client
                        .cancel_algo(OrderRef::Client(&row.client_algo_id))
                        .await
                    {
                        Ok(()) => {}
                        Err(error) if error.is_not_found() => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                Ok(())
            })
            .await
        })
    }

    /// 32 hex characters: inside Binance's 36 of `[.A-Z:/a-z0-9_-]`.
    fn client_order_id(&self, order_id: &str) -> String {
        to_cl_ord_id(order_id)
    }

    fn client_algo_id(&self, order_id: &str) -> String {
        to_algo_cl_ord_id(order_id)
    }

    /// Binance's USDⓈ-M symbol is the pair itself (`BTCUSDT`).
    fn instrument_id(&self, symbol: &str) -> String {
        symbol.to_string()
    }

    fn recent_fills_page(&self) -> usize {
        RECENT_FILLS_PAGE
    }

    fn execution_history_page(&self) -> usize {
        EXECUTION_HISTORY_PAGE
    }

    fn positions_history_page(&self) -> usize {
        POSITIONS_HISTORY_PAGE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The states the fake never reaches.
    #[test]
    fn every_status_maps() {
        for (status, state) in [
            ("NEW", "live"),
            ("PARTIALLY_FILLED", "partially_filled"),
            ("FILLED", "filled"),
            ("CANCELED", "canceled"),
            ("EXPIRED", "canceled"),
            ("EXPIRED_IN_MATCH", "canceled"),
            ("REJECTED", "canceled"),
        ] {
            assert_eq!(order_state(status), state, "{status}");
        }
        for (status, state) in [
            ("NEW", "live"),
            ("TRIGGERING", "effective"),
            ("TRIGGERED", "effective"),
            ("FINISHED", "effective"),
            ("CANCELED", "canceled"),
            ("EXPIRED", "canceled"),
            ("REJECTED", "canceled"),
        ] {
            assert_eq!(algo_state(status), state, "{status}");
        }
        assert_eq!(order_state("NEW_INSURANCE"), "NEW_INSURANCE");
    }

    #[test]
    fn callback_conversion() {
        assert_eq!(callback_percent("0.015").unwrap(), "1.5");
        assert_eq!(callback_percent("0.2").unwrap(), "20");
        assert_eq!(callback_percent("0.001").unwrap(), "0.1");
        assert!(callback_percent("0.2000001").is_err());
        assert!(callback_percent("0").is_err());
        assert_eq!(ratio_of("1.5").as_deref(), Some("0.015"));
        assert_eq!(ratio_of(""), None);
    }

    /// A read that was in flight across a write is not kept: it may miss what the write placed.
    #[cfg(feature = "fake")]
    #[tokio::test]
    async fn a_read_across_a_write_is_not_shared() {
        let fake = crate::fake::FakeBinance::new();
        let adapter = BinanceAdapter::new(fake.client());
        let shared = |adapter: &BinanceAdapter| adapter.algos.lock().unwrap().is_some();

        let started = adapter.writes.load(Ordering::SeqCst);
        adapter.share_algos(started, AlgoKind::Conditional, &[]);
        assert!(shared(&adapter));

        // A write starts and ends while a read is in flight.
        let started = adapter.writes.load(Ordering::SeqCst);
        adapter.write(async {}).await;
        adapter.share_algos(started, AlgoKind::Conditional, &[]);
        assert!(!shared(&adapter));

        // A read that begins after the write was sent and ends after the write's answer: the
        // write's end still drops it.
        let started = adapter
            .write(async { adapter.writes.load(Ordering::SeqCst) })
            .await;
        adapter.share_algos(started, AlgoKind::Conditional, &[]);
        assert!(!shared(&adapter));

        // A write whose future is dropped mid-request still drops a read that began during it.
        let mut started = 0;
        {
            let pending = adapter.write(async {
                started = adapter.writes.load(Ordering::SeqCst);
                std::future::pending::<()>().await
            });
            let mut pending = std::pin::pin!(pending);
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::future::Future::poll(pending.as_mut(), &mut context).is_pending());
        }
        adapter.share_algos(started, AlgoKind::Conditional, &[]);
        assert!(!shared(&adapter));
    }

    #[test]
    fn ours_and_system_ids() {
        assert!(is_ours(&to_cl_ord_id("local")));
        assert!(!is_ours("web_123"));
        assert!(!is_ours(&to_cl_ord_id("local").to_uppercase()));
        assert!(is_system("autoclose-1700000000000"));
        assert!(is_system("adl_autoclose"));
        assert!(!is_system("algo-5"));
    }
}
