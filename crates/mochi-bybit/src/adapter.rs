//! `BybitAdapter`: the exchange-neutral `VenueAdapter` over `BybitClient`. It translates Bybit's
//! words into the vocabulary the engine compares (docs/PLUGIN_PROTOCOL.md, "Values the core
//! reads") and decides nothing itself: every mapping follows the rulings of the Bybit plan, and
//! everything not stated by Bybit's documentation is on the Bybit UNCONFIRMED list.
//!
//! Bybit has no single answer for several things OKX answers at once (an order's last trade, a
//! filled page cut at `after`, the open and recently closed orders), so a call here may make more
//! than one read. It never makes more than one write, and never resends one.

use std::collections::HashSet;

use mochi_decimal::Dec;
use mochi_domain::{OrderSide, DEFAULT_SYMBOLS};
use mochi_exchange::ids::{to_algo_cl_ord_id, to_cl_ord_id};
use mochi_exchange::venue::{
    AccountModeIssue, AlgoKind, AttachedRef, BoxFuture, Capabilities, NativeProtection,
    VenueAccountConfig, VenueAdapter, VenueAlgo, VenueAlgoOrderType, VenueAttachedAlgo,
    VenueBalance, VenueBill, VenueCancelAlgo, VenueClosedPosition, VenueContract, VenueError,
    VenueField, VenueFill, VenueOrder, VenueOrderType, VenuePlaceAlgo, VenuePlaceOrder,
    VenuePosition,
};
use serde_json::Value;

use crate::client::{
    BybitClient, BybitError, CancelItem, ClosedPnl, CoinBalance, CreateOrder, Execution,
    HistoryQuery, OrderQuery, OrderRow, OrderType, Page, PositionRow, PositionTarget, Side,
    CANCEL_BATCH_MAX, ORDER_NOT_FOUND,
};

/// The page sizes the engine pages by: Bybit's `execution/list` and `closed-pnl` take 100.
pub const RECENT_FILLS_PAGE: usize = 100;
pub const EXECUTION_HISTORY_PAGE: usize = 100;
pub const POSITIONS_HISTORY_PAGE: usize = 100;

const SETTLE_COIN: &str = "USDT";
/// `order/realtime` and `order/history` answer at most 50 rows a page.
const ORDER_PAGE: u32 = 50;
/// A bound on cursor paging, so an answer that never ends cannot hold a call forever. Reaching it
/// is an error, never a short (and so "complete") answer.
const MAX_PAGES: usize = 20;
/// `position/list?symbol=` for a pair Bybit does not list: "params error: symbol invalid".
const SYMBOL_NOT_LISTED: i64 = 10001;
/// "The requested symbol is invalid, please check symbol whitelist": the key is restricted to
/// symbols that do not include this one.
const SYMBOL_NOT_WHITELISTED: i64 = 10029;
const STOP_ORDERS: &str = "StopOrder";
const TPSL_ORDERS: &str = "tpslOrder";
const LAST_PRICE: &str = "LastPrice";
const MARKET: &str = "Market";
/// OKX's "market order" price for an algo leg, which the engine compares.
const MARKET_PRICE: &str = "-1";

pub struct BybitAdapter {
    client: BybitClient,
}

impl BybitAdapter {
    pub fn new(client: BybitClient) -> Self {
        BybitAdapter { client }
    }

    /// The client beneath, for the plugin's own calls (time sync) and for tests.
    pub fn client(&self) -> &BybitClient {
        &self.client
    }
}

// ---- field helpers ------------------------------------------------------------------------------

/// Bybit sends every value as a JSON string; it reaches the engine as one, `""` included.
fn text(value: impl Into<String>) -> Option<VenueField> {
    Some(VenueField::Text(value.into()))
}

fn dec_of(value: &str) -> Option<Dec> {
    Dec::parse(value.trim()).ok()
}

fn int_of(value: &str) -> Option<i64> {
    value.trim().parse().ok()
}

// ---- states (ruling 9) ------------------------------------------------------------------------

/// An order's `orderStatus` as the engine's order state. A status not listed passes through as
/// Bybit wrote it, which the engine reads as still open: never as filled or canceled.
fn order_state(status: &str) -> String {
    match status {
        "New" | "Untriggered" | "Triggered" => "live",
        "PartiallyFilled" => "partially_filled",
        "Filled" => "filled",
        "Cancelled" | "Rejected" | "Deactivated" | "PartiallyFilledCanceled" => "canceled",
        other => other,
    }
    .to_string()
}

/// A conditional order's `orderStatus` as the engine's algo state. Only `live` is alive.
/// `Created` is a conditional order Bybit has accepted but not yet listed as `Untriggered`: it
/// must not read as gone.
fn algo_state(status: &str) -> String {
    match status {
        "Untriggered" | "Created" => "live",
        "Triggered" | "New" | "PartiallyFilled" | "Filled" => "effective",
        "Cancelled" | "Deactivated" | "Rejected" => "canceled",
        other => other,
    }
    .to_string()
}

// ---- algos (ruling 3) ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leg {
    Sl,
    Tp,
    Trailing,
}

/// A stop loss or take profit placed by `place_algo` is told apart only by its side and trigger
/// direction: the algo's side is the closing side, so a stop loss for a long (a sell) waits for
/// the price to fall (2) and for a short (a buy) to rise (1); a take profit the opposite.
fn trigger_direction(side: Side, leg: Leg) -> u8 {
    match (side, leg) {
        (Side::Sell, Leg::Sl) | (Side::Buy, Leg::Tp) => 2,
        _ => 1,
    }
}

/// Which kind of protection a conditional row is, `None` for a row that is not conditional.
fn leg_of(row: &OrderRow) -> Option<Leg> {
    match row.stop_order_type.as_str() {
        "StopLoss" | "PartialStopLoss" => return Some(Leg::Sl),
        "TakeProfit" | "PartialTakeProfit" => return Some(Leg::Tp),
        "TrailingStop" => return Some(Leg::Trailing),
        _ => {}
    }
    // A plain order may list a trigger price of "0" or "".
    let zero = Dec::parse("0").ok()?;
    if !dec_of(&row.trigger_price).is_some_and(|price| price.gt(&zero)) {
        return None;
    }
    let side = match row.side.as_str() {
        "Buy" => Side::Buy,
        "Sell" => Side::Sell,
        _ => return None,
    };
    [Leg::Sl, Leg::Tp]
        .into_iter()
        .find(|leg| i64::from(trigger_direction(side, *leg)) == row.trigger_direction)
}

/// An attached TP/SL leg of an entry: Bybit names it itself and links it to the entry's
/// `orderLinkId` by `parentOrderLinkId`.
fn is_attached_leg(row: &OrderRow) -> bool {
    !row.parent_order_link_id.is_empty()
        && matches!(
            row.stop_order_type.as_str(),
            "PartialStopLoss" | "PartialTakeProfit" | "StopLoss" | "TakeProfit"
        )
}

fn leg_name(leg: Leg) -> &'static str {
    match leg {
        Leg::Sl => "sl",
        Leg::Tp => "tp",
        Leg::Trailing => "trail",
    }
}

fn algo_of(row: &OrderRow) -> VenueAlgo {
    let leg = leg_of(row);
    let attached = is_attached_leg(row);
    let order_price = if row.order_type == MARKET {
        MARKET_PRICE.to_string()
    } else {
        row.price.clone()
    };
    let mut algo = VenueAlgo {
        symbol: text(&row.symbol),
        exchange_algo_id: text(&row.order_id),
        // An attached leg's link id is Bybit's, never ours: the engine matches it by parent.
        client_algo_id: (!attached).then(|| text(&row.order_link_id)).flatten(),
        state: text(algo_state(&row.order_status)),
        order_type: text(if leg == Some(Leg::Trailing) {
            "move_order_stop"
        } else {
            "conditional"
        }),
        size: text(&row.qty),
        parent_client_order_id: attached.then(|| text(&row.parent_order_link_id)).flatten(),
        leg: attached
            .then(|| leg.map(|leg| text(leg_name(leg))))
            .flatten()
            .flatten(),
        ..VenueAlgo::default()
    };
    match leg {
        Some(Leg::Sl) => {
            algo.sl_trigger_price = text(&row.trigger_price);
            algo.sl_order_price = text(order_price);
        }
        Some(Leg::Tp) => {
            algo.tp_trigger_price = text(&row.trigger_price);
            algo.tp_order_price = text(order_price);
        }
        // MochiPrep never places one (ruling 2), so a TrailingStop row Bybit lists among the
        // account's orders is shown as external. A TP/SL or trailing stop that is only a setting
        // on the position row is not read: the engine's position has no field for it, and
        // whether Bybit also lists it as an order is unconfirmed (docs/EXCHANGES.md).
        Some(Leg::Trailing) => algo.move_trigger_price = text(&row.trigger_price),
        None => {}
    }
    algo
}

// ---- orders -------------------------------------------------------------------------------------

/// The USDT fee of an order (`cumFeeDetail`; `cumExecFee` is deprecated for linear).
fn fee_of(row: &OrderRow) -> Option<VenueField> {
    match row.cum_fee_detail.get(SETTLE_COIN) {
        Some(Value::String(fee)) => text(fee),
        _ => None,
    }
}

fn order_of(
    row: &OrderRow,
    last: Option<(String, String)>,
    realized_pnl: Option<String>,
) -> VenueOrder {
    let (trade_id, fill_ms) = match last {
        Some((trade_id, fill_ms)) => (text(trade_id), text(fill_ms)),
        None => (None, None),
    };
    VenueOrder {
        exchange_order_id: text(&row.order_id),
        state: text(order_state(&row.order_status)),
        // Kept on a cancel: a cancelled derivatives order may have filled in part.
        filled_size: text(&row.cum_exec_qty),
        average_price: text(&row.avg_price),
        fee: fee_of(row),
        // Bybit's order carries no PnL: it comes from the order's closed-PnL rows, absent (0 to
        // the engine) for an order that closed nothing or whose rows are not there yet.
        realized_pnl: realized_pnl.and_then(text),
        trade_id,
        fill_ms,
    }
}

// ---- executions (ruling 8) ----------------------------------------------------------------------

/// Bybit's execution types that move a position the account did not ask for: OKX's negative ids.
fn is_system(execution: &Execution) -> bool {
    matches!(execution.exec_type.as_str(), "BustTrade" | "AdlTrade")
}

/// A funding fee is listed among executions but fills nothing.
fn is_fill(execution: &Execution) -> bool {
    execution.exec_type != "Funding"
}

/// `seq`, or `-seq` for a liquidation or ADL fill.
fn trade_id_of(execution: &Execution) -> Option<String> {
    let seq = int_of(&execution.seq)?;
    Some(if is_system(execution) { -seq } else { seq }.to_string())
}

/// `execTime_ms * 1000 + (seq % 1000)`. A row without a sequence (a funding fee may have none)
/// counts as sequence 0, so the page still reads.
fn bill_id_of(execution: &Execution) -> Option<u64> {
    let time = u64::try_from(int_of(&execution.exec_time)?).ok()?;
    let seq = int_of(&execution.seq).unwrap_or(0).rem_euclid(1000);
    time.checked_mul(1000)?
        .checked_add(u64::try_from(seq).ok()?)
}

/// The size a fill closed. Bybit's documented example of an opening fill writes `closedSize` as
/// `""`, so an empty value is zero. A row without the key, or with a value that does not read,
/// has none: it cannot be told opening from closing.
fn closed_size_of(execution: &Execution) -> Option<Dec> {
    let closed = execution.closed_size.as_deref()?.trim();
    if closed.is_empty() {
        Dec::parse("0").ok()
    } else {
        dec_of(closed)
    }
}

/// Opening buy 3, opening sell 4, closing sell 5, closing buy 6. A fill that closes the position
/// and opens the other side has none of these: the engine then reads the position as changed.
/// A row without a readable closed size has none either (see [`closed_size_of`]).
fn sub_type_of(execution: &Execution) -> Option<VenueField> {
    let closed = closed_size_of(execution)?;
    let quantity = dec_of(&execution.exec_qty)?;
    let sub_type = match (
        closed.is_zero(),
        closed.eq_value(&quantity),
        execution.side.as_str(),
    ) {
        (true, _, "Buy") => "3",
        (true, _, "Sell") => "4",
        (false, true, "Sell") => "5",
        (false, true, "Buy") => "6",
        _ => return None,
    };
    text(sub_type)
}

fn fill_of(execution: &Execution) -> VenueFill {
    VenueFill {
        symbol: text(&execution.symbol),
        exchange_order_id: text(&execution.order_id),
        client_order_id: text(&execution.order_link_id),
        position_side: text("net"),
        sub_type: sub_type_of(execution),
        fill_size: text(&execution.exec_qty),
        trade_id: trade_id_of(execution).and_then(text),
        fill_ms: text(&execution.exec_time),
        // Bybit lists what each closing order made, so what each fill made is not needed.
        ..VenueFill::default()
    }
}

fn bill_of(execution: &Execution) -> VenueBill {
    VenueBill {
        bill_id: bill_id_of(execution)
            .map(|id| id.to_string())
            .and_then(text),
        symbol: text(&execution.symbol),
        exchange_order_id: text(&execution.order_id),
        position_side: text("net"),
        side: text(match execution.side.as_str() {
            "Buy" => "buy",
            "Sell" => "sell",
            other => other,
        }),
        trade_id: trade_id_of(execution).and_then(text),
        fill_ms: text(&execution.exec_time),
    }
}

/// One closed-PnL row. Bybit's row is one closing order, with no position id, no time the
/// position opened and no partial/full mark, so `direction` is left out: the arena then gives such
/// a row no lifetime instead of a wrong one. `side` is only shown. The closing order's id stands
/// for the position id, which keys the stored row. Funding is not reported.
fn closed_of(row: &ClosedPnl) -> VenueClosedPosition {
    let fees = match (dec_of(&row.open_fee), dec_of(&row.close_fee)) {
        (Some(open), Some(close)) => Some(open.add(&close)),
        _ => None,
    };
    VenueClosedPosition {
        symbol: text(&row.symbol),
        position_id: text(&row.order_id),
        realized_pnl: text(&row.closed_pnl),
        // "3" is the core's word for a liquidation.
        close_type: (row.exec_type == "BustTrade").then(|| VenueField::Text("3".into())),
        margin_mode: text("isolated"),
        position_side: text("net"),
        direction: None,
        created_ms: text(&row.created_time),
        updated_ms: text(&row.updated_time),
        // The row's side is the closing order's.
        side: match row.side.as_str() {
            "Sell" => text("long"),
            "Buy" => text("short"),
            _ => None,
        },
        size: text(&row.closed_size),
        entry_price: text(&row.avg_entry_price),
        exit_price: text(&row.avg_exit_price),
        // Bybit's help page shows funding taken off `closedPnl` too. The row does not say how much,
        // so the gross cannot be worked out by adding the fees back.
        gross_pnl: None,
        fees_paid: fees.and_then(|fees| text(fees.to_fixed())),
        funding_paid: None,
    }
}

// ---- positions and balance ----------------------------------------------------------------------

/// One-way positions only (the connect check requires it): the size is signed by side, and the
/// margin mode is the account's, isolated (also required at connect).
fn position_of(row: &PositionRow) -> VenuePosition {
    let short = row.side == "Sell" && dec_of(&row.size).is_some_and(|size| !size.is_zero());
    VenuePosition {
        symbol: text(&row.symbol),
        size: text(if short {
            format!("-{}", row.size.trim())
        } else {
            row.size.clone()
        }),
        entry_price: text(&row.avg_price),
        liquidation_price: text(&row.liq_price),
        mark_price: text(&row.mark_price),
        margin: text(&row.position_im),
        leverage: text(&row.leverage),
        unrealized_pnl: text(&row.unrealised_pnl),
        realized_pnl: text(&row.cur_realised_pnl),
        // Bybit has no position id; one one-way position per symbol.
        position_id: text(&row.symbol),
        margin_mode: text("isolated"),
        position_side: text("net"),
        // The position's sequence, the same counter as its executions' `seq`.
        trade_id: int_of(&row.seq).map(|seq| seq.to_string()).and_then(text),
        created_ms: text(&row.created_time),
        updated_ms: text(&row.updated_time),
    }
}

/// What the account can still use: under isolated margin, the wallet less the margin held by
/// positions and orders and anything locked. Unrealised profit is not usable. `None` when the
/// wallet balance does not read, which the engine counts as nothing available.
fn available_of(coin: &CoinBalance) -> Option<String> {
    let held = |value: &str| {
        if value.trim().is_empty() {
            Dec::parse("0").ok()
        } else {
            dec_of(value)
        }
    };
    let available = dec_of(&coin.wallet_balance)?
        .sub(&held(&coin.total_position_im)?)
        .sub(&held(&coin.total_order_im)?)
        .sub(&held(&coin.locked)?);
    Some(available.to_fixed())
}

// ---- requests -----------------------------------------------------------------------------------

fn side_of(side: OrderSide) -> Side {
    match side {
        OrderSide::Buy => Side::Buy,
        OrderSide::Sell => Side::Sell,
    }
}

fn invalid(message: &str) -> VenueError {
    VenueError::Invalid(message.to_string())
}

/// A leg priced as "market" (`-1`) or not priced; Bybit's attached and conditional legs are sent
/// as market orders only.
fn market_priced(price: &Option<String>) -> bool {
    price.as_deref().is_none_or(|price| price == MARKET_PRICE)
}

/// The entry's attached stop loss and take profit as Bybit's partial TP/SL (ruling 3).
fn attach_legs(body: &mut CreateOrder, legs: Vec<VenueAttachedAlgo>) -> Result<(), VenueError> {
    for leg in legs {
        if leg.callback_ratio.is_some()
            || leg.callback_spread.is_some()
            || leg.activation_price.is_some()
        {
            return Err(invalid("Bybit does not hold trailing stops"));
        }
        if leg.size.is_some() {
            return Err(invalid(
                "Bybit attaches stops to the whole filled size only",
            ));
        }
        if leg.sl_trigger_price.is_none() && leg.tp_trigger_price.is_none() {
            return Err(invalid("An attached leg needs a trigger price"));
        }
        if let Some(stop) = leg.sl_trigger_price {
            if body.stop_loss.is_some() || !market_priced(&leg.sl_order_price) {
                return Err(invalid("Bybit takes one market stop loss per order"));
            }
            body.stop_loss = Some(stop);
            body.sl_order_type = Some(MARKET.into());
            body.sl_trigger_by = Some(LAST_PRICE.into());
        }
        if let Some(target) = leg.tp_trigger_price {
            if body.take_profit.is_some() || !market_priced(&leg.tp_order_price) {
                return Err(invalid("Bybit takes one market take profit per order"));
            }
            body.take_profit = Some(target);
            body.tp_order_type = Some(MARKET.into());
            body.tp_trigger_by = Some(LAST_PRICE.into());
        }
    }
    if body.stop_loss.is_some() || body.take_profit.is_some() {
        body.tpsl_mode = Some("Partial".into());
    }
    Ok(())
}

fn order_body(order: VenuePlaceOrder) -> Result<CreateOrder, VenueError> {
    let mut body = CreateOrder::market(
        &order.symbol,
        side_of(order.side),
        &order.size,
        &order.client_order_id,
    );
    if order.order_type == VenueOrderType::Limit {
        let Some(price) = order.price.filter(|price| !price.is_empty()) else {
            return Err(invalid("A limit order needs a price"));
        };
        body.order_type = OrderType::Limit;
        body.price = Some(price);
    }
    body.reduce_only = order.reduce_only;
    if let Some(legs) = order.attached_algos {
        attach_legs(&mut body, legs)?;
    }
    Ok(body)
}

/// A standalone protective algo as a Bybit conditional market order that only closes.
fn algo_body(algo: VenuePlaceAlgo) -> Result<CreateOrder, VenueError> {
    if algo.order_type == VenueAlgoOrderType::Trailing
        || algo.callback_ratio.is_some()
        || algo.callback_spread.is_some()
        || algo.activation_price.is_some()
    {
        return Err(invalid("Bybit does not hold trailing stops"));
    }
    if !algo.reduce_only {
        return Err(invalid("A protective algo only closes"));
    }
    let (trigger, leg) = match (algo.sl_trigger_price, algo.tp_trigger_price) {
        (Some(stop), None) if market_priced(&algo.sl_order_price) => (stop, Leg::Sl),
        (None, Some(target)) if market_priced(&algo.tp_order_price) => (target, Leg::Tp),
        _ => {
            return Err(invalid(
                "A Bybit algo is exactly one market stop loss or take profit",
            ))
        }
    };
    let side = side_of(algo.side);
    let mut body = CreateOrder::market(&algo.symbol, side, &algo.size, &algo.client_algo_id);
    body.trigger_price = Some(trigger);
    body.trigger_direction = Some(trigger_direction(side, leg));
    body.trigger_by = Some(LAST_PRICE.into());
    body.reduce_only = Some(true);
    body.close_on_trigger = Some(true);
    Ok(body)
}

// ---- lookups ------------------------------------------------------------------------------------

/// Where an order lookup reads: `order/realtime` (open orders), `order/realtime` with `openOnly=1`
/// (the recent closed orders Bybit keeps there), then `order/history`. A query by `orderLinkId`
/// makes Bybit ignore `openOnly`; both reads are still made, so a lookup does not depend on that.
#[derive(Clone, Copy)]
enum Book {
    Realtime,
    RealtimeClosed,
    History,
}

const BOOKS: [Book; 3] = [Book::Realtime, Book::RealtimeClosed, Book::History];

#[derive(Clone, Copy)]
enum Scope<'a> {
    Symbol(&'a str),
    Account,
}

fn query(scope: Scope<'_>, link: Option<&str>, filter: Option<&str>) -> OrderQuery {
    let (symbol, settle_coin) = match scope {
        Scope::Symbol(symbol) => (Some(symbol.to_string()), None),
        Scope::Account => (None, Some(SETTLE_COIN.to_string())),
    };
    OrderQuery {
        symbol,
        settle_coin,
        order_link_id: link.map(str::to_string),
        order_filter: filter.map(str::to_string),
        limit: Some(ORDER_PAGE),
        ..OrderQuery::default()
    }
}

/// Rows newest first, for an attached leg: one still waiting first, then the latest.
fn best_leg(mut rows: Vec<OrderRow>) -> Option<OrderRow> {
    rows.sort_by_key(|row| {
        (
            row.order_status == "Untriggered",
            int_of(&row.created_time).unwrap_or(0),
            int_of(&row.updated_time).unwrap_or(0),
        )
    });
    rows.pop()
}

/// What an order's executions say about it.
struct OrderFills {
    last: Option<(String, String)>,
    closed: bool,
}

impl BybitAdapter {
    async fn orders(&self, book: Book, query: &OrderQuery) -> Result<Page<OrderRow>, BybitError> {
        match book {
            Book::Realtime => self.client.order_realtime(query).await,
            Book::RealtimeClosed => {
                let mut closed = query.clone();
                closed.open_only = Some(1);
                self.client.order_realtime(&closed).await
            }
            Book::History => self.client.order_history(query).await,
        }
    }

    /// Every page of one order list.
    async fn all_orders(&self, book: Book, query: OrderQuery) -> Result<Vec<OrderRow>, VenueError> {
        let mut rows = Vec::new();
        let mut query = query;
        for _ in 0..MAX_PAGES {
            let page = self.orders(book, &query).await?;
            rows.extend(page.list);
            if page.next_page_cursor.is_empty() {
                return Ok(rows);
            }
            query.cursor = Some(page.next_page_cursor);
        }
        Err(VenueError::Unknown("Bybit's order list did not end".into()))
    }

    /// The order whose `orderLinkId` is `link`: realtime first, then history. `None` only when
    /// every read answered without it; a failed read is an error.
    async fn find_by_link(
        &self,
        scope: Scope<'_>,
        link: &str,
        filters: &[Option<&str>],
    ) -> Result<Option<OrderRow>, VenueError> {
        for book in BOOKS {
            for filter in filters {
                let page = self
                    .orders(book, &query(scope, Some(link), *filter))
                    .await?;
                if let Some(row) = page.list.into_iter().find(|row| row.order_link_id == link) {
                    return Ok(Some(row));
                }
            }
        }
        Ok(None)
    }

    /// The order's executions, read by its id: its last trade id and time, as OKX's order carries
    /// them, and whether any of them closed a position. Bybit ignores every other parameter when
    /// `orderId` is given, a time window included, so none is sent; how far back such a read
    /// reaches is not documented. No rows leaves the trade id absent.
    async fn order_fills(&self, row: &OrderRow) -> Result<OrderFills, VenueError> {
        let page = self
            .client
            .executions(&HistoryQuery {
                symbol: Some(row.symbol.clone()),
                order_id: Some(row.order_id.clone()),
                limit: Some(RECENT_FILLS_PAGE as u32),
                ..HistoryQuery::default()
            })
            .await?;
        let own: Vec<&Execution> = page
            .list
            .iter()
            .filter(|execution| execution.order_id == row.order_id && is_fill(execution))
            .collect();
        let last = own
            .iter()
            .filter_map(|execution| Some((int_of(&execution.seq)?, *execution)))
            .max_by_key(|(seq, _)| *seq)
            .and_then(|(_, execution)| {
                Some((trade_id_of(execution)?, execution.exec_time.clone()))
            });
        let closed = own
            .iter()
            .any(|execution| closed_size_of(execution).is_some_and(|size| !size.is_zero()));
        Ok(OrderFills { last, closed })
    }

    /// Ruling E: the gross PnL of an order that closed something, as OKX's order `pnl`: the sum of
    /// `closedPnl + openFee + closeFee` over the order's closed-PnL rows. `None` while Bybit lists
    /// no row for it, or when a row does not read.
    async fn realized_pnl(&self, row: &OrderRow) -> Result<Option<String>, VenueError> {
        let mut query = HistoryQuery {
            symbol: Some(row.symbol.clone()),
            start_time: int_of(&row.created_time).filter(|time| *time > 0),
            limit: Some(POSITIONS_HISTORY_PAGE as u32),
            ..HistoryQuery::default()
        };
        let mut total: Option<Dec> = None;
        for _ in 0..MAX_PAGES {
            let page = self.client.closed_pnl(&query).await?;
            for closed in page
                .list
                .iter()
                .filter(|closed| closed.order_id == row.order_id)
            {
                let (Some(pnl), Some(open_fee), Some(close_fee)) = (
                    dec_of(&closed.closed_pnl),
                    dec_of(&closed.open_fee),
                    dec_of(&closed.close_fee),
                ) else {
                    return Ok(None);
                };
                let gross = pnl.add(&open_fee).add(&close_fee);
                total = Some(match total {
                    Some(sum) => sum.add(&gross),
                    None => gross,
                });
            }
            if page.next_page_cursor.is_empty() {
                return Ok(total.map(|sum| sum.to_fixed()));
            }
            query.cursor = Some(page.next_page_cursor);
        }
        Err(VenueError::Unknown(
            "Bybit's closed PnL list did not end".into(),
        ))
    }

    /// Reads cursor pages until `want` rows pass `keep`, or the list ends. A page is never cut
    /// inside a millisecond (`time`), so a row at the boundary is never skipped by the next
    /// page's `after`. Hitting the page bound is an error: a short answer would read as the end.
    async fn collect<'a, T>(
        &'a self,
        want: usize,
        mut fetch: impl FnMut(Option<String>) -> BoxFuture<'a, Result<Page<T>, BybitError>>,
        keep: impl Fn(&T) -> bool,
        time: impl Fn(&T) -> Option<i64>,
    ) -> Result<Vec<T>, VenueError> {
        let mut rows: Vec<T> = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_PAGES {
            let page = fetch(cursor.take()).await?;
            let fetched_last = page.list.last().and_then(&time);
            rows.extend(page.list.into_iter().filter(|row| keep(row)));
            let ended = page.next_page_cursor.is_empty();
            if rows.len() >= want {
                let boundary = time(&rows[want - 1]);
                // Done once the list ends or has moved past the boundary millisecond.
                if ended || fetched_last != boundary {
                    let mut kept = 0;
                    rows.retain(|row| {
                        kept += 1;
                        kept <= want || time(row) == boundary
                    });
                    return Ok(rows);
                }
            } else if ended {
                return Ok(rows);
            }
            cursor = Some(page.next_page_cursor);
        }
        Err(VenueError::Unknown(
            "Bybit's history did not fill a page".into(),
        ))
    }
}

// ---- the adapter --------------------------------------------------------------------------------

impl VenueAdapter for BybitAdapter {
    fn name(&self) -> &str {
        "Bybit"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            native_protection: NativeProtection {
                stop_loss: true,
                take_profit: true,
                // Ruling 2: Bybit's trailing stop is a position setting without an id.
                trailing: false,
                trailing_spread: true,
                trailing_stages: false,
            },
            key_permissions: true,
            demo: true,
            client_order_lookup_window_secs: None,
            // Ruling 3: attached legs get Bybit's own ids, linked by parentOrderLinkId.
            attached_algo_ids: false,
            attached_protection: true,
            replaces_lost_stops: false,
            // The plugin watches Bybit's private stream for each session.
            account_stream: true,
        }
    }

    /// Rulings 1 and 4: the key's permissions, the account's mode, and one-way mode read from the
    /// default pairs' positions (listed even at size 0) and every open position.
    fn account_config(&self) -> BoxFuture<'_, Result<VenueAccountConfig, VenueError>> {
        Box::pin(async move {
            let key = self.client.query_api().await?;
            let account = self.client.account_info().await?;
            let mut indexes = Vec::new();
            for symbol in DEFAULT_SYMBOLS {
                match self
                    .client
                    .positions(PositionTarget::Symbol(symbol), None)
                    .await
                {
                    Ok(page) => indexes.extend(page.list.iter().map(|row| row.position_idx)),
                    // A pair Bybit does not list, or one outside the key's symbol whitelist, says
                    // nothing about the position mode. Any other refusal or failure is an error,
                    // never a skipped pair; and with no row read at all, below, the mode is not
                    // one-way.
                    Err(BybitError::Rejection { code, .. })
                        if code == SYMBOL_NOT_LISTED || code == SYMBOL_NOT_WHITELISTED => {}
                    Err(error) => return Err(error.into()),
                }
            }
            let mut cursor: Option<String> = None;
            for page_number in 0..=MAX_PAGES {
                if page_number == MAX_PAGES {
                    return Err(VenueError::Unknown(
                        "Bybit's position list did not end".into(),
                    ));
                }
                let page = self
                    .client
                    .positions(PositionTarget::SettleCoin(SETTLE_COIN), cursor.as_deref())
                    .await?;
                indexes.extend(page.list.iter().map(|row| row.position_idx));
                if page.next_page_cursor.is_empty() {
                    break;
                }
                cursor = Some(page.next_page_cursor);
            }
            let unified = account.is_unified();
            let isolated = account.margin_mode == "ISOLATED_MARGIN";
            Ok(VenueAccountConfig {
                uid: (!key.user_id.is_empty()).then(|| key.user_id.clone()),
                master_uid: (!key.parent_uid.is_empty() && key.parent_uid != "0")
                    .then(|| key.parent_uid.clone()),
                can_withdraw: key.can_withdraw(),
                can_trade: key.can_trade(),
                // A row whose positionIdx does not read is not one-way.
                one_way_mode: !indexes.is_empty() && indexes.iter().all(|idx| *idx == Some(0)),
                account_mode_ok: unified && isolated,
                can_transfer: key.can_transfer(),
                account_mode_issue: if !unified {
                    Some(AccountModeIssue::NotUnified)
                } else if !isolated {
                    Some(AccountModeIssue::NotIsolatedMargin)
                } else {
                    None
                },
                permissions_unverified: false,
            })
        })
    }

    /// Ruling 6: a contract is one base unit; the lot is `qtyStep`. A key whose symbol whitelist
    /// leaves the pair out is refused the signed read (`10029`); the contract is public, so it is
    /// then read unsigned. Every other refusal stays an error.
    fn contract(&self, symbol: &str) -> BoxFuture<'_, Result<VenueContract, VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move {
            let instrument = match self.client.instrument(&symbol).await {
                Err(BybitError::Rejection { code, .. }) if code == SYMBOL_NOT_WHITELISTED => {
                    self.client.instrument_unsigned(&symbol).await?
                }
                read => read?,
            };
            match instrument {
                Some(instrument) => Ok(VenueContract {
                    contract_value: "1".into(),
                    lot_size: instrument.qty_step,
                    max_leverage: None,
                    maintenance_margin_rate: None,
                }),
                None => Err(VenueError::Invalid(format!("Bybit does not list {symbol}"))),
            }
        })
    }

    fn balance(&self) -> BoxFuture<'_, Result<Option<VenueBalance>, VenueError>> {
        Box::pin(async move {
            let wallet = self.client.wallet_balance().await?;
            Ok(wallet.coin(SETTLE_COIN).map(|coin| VenueBalance {
                equity: text(&coin.equity),
                unrealized_pnl: text(&coin.unrealised_pnl),
                available_equity: None,
                available_balance: available_of(coin).and_then(text),
            }))
        })
    }

    fn positions(&self) -> BoxFuture<'_, Result<Vec<VenuePosition>, VenueError>> {
        Box::pin(async move {
            let mut rows = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..MAX_PAGES {
                let page = self
                    .client
                    .positions(PositionTarget::SettleCoin(SETTLE_COIN), cursor.as_deref())
                    .await?;
                rows.extend(page.list.iter().map(position_of));
                if page.next_page_cursor.is_empty() {
                    return Ok(rows);
                }
                cursor = Some(page.next_page_cursor);
            }
            Err(VenueError::Unknown(
                "Bybit's position list did not end".into(),
            ))
        })
    }

    /// Closed PnL, newest first, updated strictly before `after`.
    fn positions_history(
        &self,
        after: Option<i64>,
    ) -> BoxFuture<'_, Result<Vec<VenueClosedPosition>, VenueError>> {
        Box::pin(async move {
            let rows = self
                .collect(
                    POSITIONS_HISTORY_PAGE,
                    |cursor| {
                        let query = HistoryQuery {
                            end_time: after,
                            limit: Some(POSITIONS_HISTORY_PAGE as u32),
                            cursor,
                            ..HistoryQuery::default()
                        };
                        Box::pin(async move { self.client.closed_pnl(&query).await })
                    },
                    |row: &ClosedPnl| {
                        after.is_none_or(|after| {
                            int_of(&row.updated_time).is_none_or(|time| time < after)
                        })
                    },
                    |row| int_of(&row.updated_time),
                )
                .await?;
            Ok(rows.iter().map(closed_of).collect())
        })
    }

    /// Ruling 8: `endTime = after / 1000`, rows at or above `after` left out.
    fn execution_history(
        &self,
        after: Option<u64>,
    ) -> BoxFuture<'_, Result<Vec<VenueBill>, VenueError>> {
        Box::pin(async move {
            let end_time = match after {
                Some(after) => Some(
                    i64::try_from(after / 1000)
                        .map_err(|_| invalid("The bill id is out of range"))?,
                ),
                None => None,
            };
            let rows = self
                .collect(
                    EXECUTION_HISTORY_PAGE,
                    |cursor| {
                        let query = HistoryQuery {
                            end_time,
                            limit: Some(EXECUTION_HISTORY_PAGE as u32),
                            cursor,
                            ..HistoryQuery::default()
                        };
                        Box::pin(async move { self.client.executions(&query).await })
                    },
                    |row: &Execution| {
                        after.is_none_or(|after| bill_id_of(row).is_none_or(|id| id < after))
                    },
                    |row| int_of(&row.exec_time),
                )
                .await?;
            Ok(rows.iter().map(bill_of).collect())
        })
    }

    /// The pair's latest executions, funding fees left out.
    fn recent_fills(&self, symbol: &str) -> BoxFuture<'_, Result<Vec<VenueFill>, VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move {
            let rows = self
                .collect(
                    RECENT_FILLS_PAGE,
                    |cursor| {
                        let query = HistoryQuery {
                            symbol: Some(symbol.clone()),
                            limit: Some(RECENT_FILLS_PAGE as u32),
                            cursor,
                            ..HistoryQuery::default()
                        };
                        Box::pin(async move { self.client.executions(&query).await })
                    },
                    is_fill,
                    |row| int_of(&row.exec_time),
                )
                .await?;
            Ok(rows.iter().map(fill_of).collect())
        })
    }

    fn set_leverage(&self, symbol: &str, leverage: u32) -> BoxFuture<'_, Result<(), VenueError>> {
        let symbol = symbol.to_string();
        Box::pin(async move { Ok(self.client.set_leverage(&symbol, leverage).await?) })
    }

    fn place_order(&self, order: VenuePlaceOrder) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(async move {
            let body = order_body(order)?;
            Ok(self.client.create_order(&body).await?.order_id)
        })
    }

    /// Ruling 10: realtime, then history; `None` only when every read answered empty.
    fn get_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueOrder>, VenueError>> {
        let symbol = symbol.to_string();
        let link = client_order_id.to_string();
        Box::pin(async move {
            let Some(row) = self
                .find_by_link(Scope::Symbol(&symbol), &link, &[None])
                .await?
            else {
                return Ok(None);
            };
            let filled = dec_of(&row.cum_exec_qty).is_some_and(|qty| !qty.is_zero());
            if !filled {
                return Ok(Some(order_of(&row, None, None)));
            }
            let fills = self.order_fills(&row).await?;
            let realized = if fills.closed {
                self.realized_pnl(&row).await?
            } else {
                None
            };
            Ok(Some(order_of(&row, fills.last, realized)))
        })
    }

    fn cancel_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<(), VenueError>> {
        let symbol = symbol.to_string();
        let link = client_order_id.to_string();
        Box::pin(async move { Ok(self.client.cancel_order(&symbol, &link).await?) })
    }

    fn place_algo(&self, algo: VenuePlaceAlgo) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(async move {
            let body = algo_body(algo)?;
            Ok(self.client.create_order(&body).await?.order_id)
        })
    }

    /// Every waiting conditional order and attached leg. Bybit has no OCO or trailing algo
    /// orders, so those lists are empty.
    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>> {
        Box::pin(async move {
            if kind != AlgoKind::Conditional {
                return Ok(Vec::new());
            }
            let mut seen = HashSet::new();
            let mut algos = Vec::new();
            for filter in [STOP_ORDERS, TPSL_ORDERS] {
                let rows = self
                    .all_orders(Book::Realtime, query(Scope::Account, None, Some(filter)))
                    .await?;
                for row in rows {
                    if row.order_status == "Untriggered"
                        && leg_of(&row).is_some()
                        && seen.insert(row.order_id.clone())
                    {
                        algos.push(algo_of(&row));
                    }
                }
            }
            Ok(algos)
        })
    }

    fn get_algo(
        &self,
        client_algo_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        let link = client_algo_id.to_string();
        Box::pin(async move {
            let row = self
                .find_by_link(Scope::Account, &link, &[Some(STOP_ORDERS), None])
                .await?;
            Ok(row.as_ref().map(algo_of))
        })
    }

    /// The leg hanging from `attached.parent_client_order_id`, read from realtime and then
    /// history. `None` only when every list was read to its end without it.
    fn get_attached_algo(
        &self,
        _client_algo_id: &str,
        attached: AttachedRef,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        Box::pin(async move {
            let leg = match attached.leg.as_str() {
                "sl" => Leg::Sl,
                "tp" => Leg::Tp,
                _ => return Err(invalid("An attached leg is sl or tp")),
            };
            for book in BOOKS {
                let filters: &[Option<&str>] = match book {
                    Book::History => &[Some(TPSL_ORDERS), Some(STOP_ORDERS), None],
                    _ => &[Some(TPSL_ORDERS), Some(STOP_ORDERS)],
                };
                let mut found = Vec::new();
                for filter in filters {
                    let rows = self
                        .all_orders(book, query(Scope::Symbol(&attached.symbol), None, *filter))
                        .await?;
                    found.extend(rows.into_iter().filter(|row| {
                        is_attached_leg(row)
                            && row.parent_order_link_id == attached.parent_client_order_id
                            && leg_of(row) == Some(leg)
                    }));
                }
                if let Some(row) = best_leg(found) {
                    return Ok(Some(algo_of(&row)));
                }
            }
            Ok(None)
        })
    }

    /// Cancels by Bybit's order id, which an attached leg has and our link id does not name. A
    /// status that is missing or a refusal other than "does not exist" is not a confirmed cancel.
    fn cancel_algos(&self, items: Vec<VenueCancelAlgo>) -> BoxFuture<'_, Result<(), VenueError>> {
        Box::pin(async move {
            let items: Vec<CancelItem> = items
                .into_iter()
                .map(|item| CancelItem {
                    symbol: item.symbol,
                    order_link_id: String::new(),
                    order_id: Some(item.exchange_algo_id),
                })
                .collect();
            for batch in items.chunks(CANCEL_BATCH_MAX) {
                let results = self.client.cancel_batch(batch).await?;
                if let Some(bad) = results
                    .iter()
                    .find(|result| !matches!(result.code, Some(0) | Some(ORDER_NOT_FOUND)))
                {
                    let status = match bad.code {
                        Some(code) => format!("Bybit {code}: {}", bad.msg),
                        None => "no status".to_string(),
                    };
                    return Err(VenueError::Unknown(format!(
                        "Bybit did not confirm cancelling order {} ({status})",
                        bad.order_id
                    )));
                }
            }
            Ok(())
        })
    }

    fn client_order_id(&self, order_id: &str) -> String {
        to_cl_ord_id(order_id)
    }

    fn client_algo_id(&self, order_id: &str) -> String {
        to_algo_cl_ord_id(order_id)
    }

    /// Bybit's linear symbol is the pair itself (`BTCUSDT`).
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
    use super::algo_state;

    /// A conditional order Bybit has only just created is still in force.
    #[test]
    fn created_is_live() {
        assert_eq!(algo_state("Created"), "live");
        assert_eq!(algo_state("Untriggered"), "live");
        assert_eq!(algo_state("Deactivated"), "canceled");
    }
}
