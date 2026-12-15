//! Whether an order or fill opens or closes a position, for the order and fill reads.
//!
//! `side` alone cannot say it: a SELL closes a long or opens a short. The answer is derived on every
//! read from what is already stored, so old records have it too and nothing is written. Where the
//! records do not settle it the field is left out, and the web shows the plain side.

use std::collections::HashMap;

use mochi_core::paper::{PaperStore, StoreFailure};
use mochi_domain::{
    AccountVenue, Fill, Liquidity, Order, OrderSide, OrderStatus, PaperAccount, PositionSide,
};
use rusqlite::params;
use serde_json::Value;

use crate::error::ApiError;
use crate::runtime::Runtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderEffect {
    Open,
    Close,
    CloseAndOpen,
}

impl OrderEffect {
    fn text(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Close => "CLOSE",
            Self::CloseAndOpen => "CLOSE_AND_OPEN",
        }
    }

    fn of(closed: bool, opened: bool) -> Option<Self> {
        match (closed, opened) {
            (true, true) => Some(Self::CloseAndOpen),
            (true, false) => Some(Self::Close),
            (false, true) => Some(Self::Open),
            (false, false) => None,
        }
    }

    fn closes(self) -> bool {
        self != Self::Open
    }

    fn opens(self) -> bool {
        self != Self::Close
    }
}

/// Adds `effect` to the rows of a JSON list, in step with `effects`.
pub fn mark(list: &mut Value, effects: &[Option<OrderEffect>]) {
    for (row, effect) in list.as_array_mut().into_iter().flatten().zip(effects) {
        mark_one(row, *effect);
    }
}

pub fn mark_one(row: &mut Value, effect: Option<OrderEffect>) {
    if let (Some(row), Some(effect)) = (row.as_object_mut(), effect) {
        row.insert("effect".into(), Value::from(effect.text()));
    }
}

/// One effect per fill of `account`, in order.
pub fn fill_effects(
    runtime: &Runtime,
    account: &PaperAccount,
    fills: &[Fill],
) -> Result<Vec<Option<OrderEffect>>, ApiError> {
    if account.venue == AccountVenue::Paper {
        return paper_fill_effects(runtime, &account.id, fills).map_err(|e| runtime.api_error(e));
    }
    let store = runtime.engine().store();
    let mut orders: HashMap<&str, Option<Order>> = HashMap::new();
    fills
        .iter()
        .map(|fill| {
            if !orders.contains_key(fill.order_id.as_str()) {
                let order = store.get_order(&fill.order_id)?;
                orders.insert(&fill.order_id, order);
            }
            let order = orders.get(fill.order_id.as_str()).and_then(Option::as_ref);
            Ok(order.and_then(|order| exchange_fill_effect(order, fill)))
        })
        .collect::<Result<_, StoreFailure>>()
        .map_err(|e| runtime.api_error(e))
}

/// One effect per order of `account`, in order.
pub fn order_effects(
    runtime: &Runtime,
    account: &PaperAccount,
    orders: &[Order],
) -> Result<Vec<Option<OrderEffect>>, ApiError> {
    let store = runtime.engine().store();
    let mut fills = Vec::new();
    for order in orders.iter().filter(|order| !exits_only(order)) {
        fills.extend(
            store
                .list_fills_by_order(&order.id)
                .map_err(|e| runtime.api_error(e))?,
        );
    }
    let effects = fill_effects(runtime, account, &fills)?;
    let mut by_order: HashMap<&str, Vec<Option<OrderEffect>>> = HashMap::new();
    for (fill, effect) in fills.iter().zip(effects) {
        by_order.entry(&fill.order_id).or_default().push(effect);
    }
    orders
        .iter()
        .map(|order| {
            if exits_only(order) {
                return Ok(Some(OrderEffect::Close));
            }
            match by_order.get(order.id.as_str()) {
                Some(effects) => Ok(combine(effects)),
                None => unfilled_effect(store, account, order),
            }
        })
        .collect::<Result<_, StoreFailure>>()
        .map_err(|e| runtime.api_error(e))
}

/// A reduce-only or protection order can never add to a position.
fn exits_only(order: &Order) -> bool {
    order.reduce_only || order.close_position
}

/// What all of an order's fills did together; one unknown fill makes the order unknown.
fn combine(effects: &[Option<OrderEffect>]) -> Option<OrderEffect> {
    let known: Vec<OrderEffect> = effects.iter().copied().collect::<Option<_>>()?;
    OrderEffect::of(
        known.iter().any(|e| e.closes()),
        known.iter().any(|e| e.opens()),
    )
}

/// The paper ledger says exactly what each fill did. `MARGIN_RELEASE` counts as a close beside
/// `REALIZED_PNL`, since the ledger skips zero postings and a break-even close realizes nothing.
fn paper_fill_effects(
    runtime: &Runtime,
    account_id: &str,
    fills: &[Fill],
) -> rusqlite::Result<Vec<Option<OrderEffect>>> {
    let Some(since) = fills.iter().map(|fill| fill.ts).min() else {
        return Ok(Vec::new());
    };
    let until = fills.iter().map(|fill| fill.ts).max().unwrap_or(since);
    // A fill's postings carry its own time, so the account and time index bounds the read.
    let mut statement = runtime.connection().prepare_cached(
        "SELECT fill_id, MAX(type IN ('REALIZED_PNL','MARGIN_RELEASE')), MAX(type='MARGIN_LOCK')
         FROM ledger_events WHERE account_id=? AND ts BETWEEN ? AND ? AND fill_id IS NOT NULL
         GROUP BY fill_id",
    )?;
    let seen = statement
        .query_map(params![account_id, since, until], |row| {
            Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?)))
        })?
        .collect::<Result<HashMap<String, (bool, bool)>, _>>()?;
    Ok(fills
        .iter()
        .map(|fill| {
            let (closed, opened) = seen.get(&fill.id).copied().unwrap_or_default();
            OrderEffect::of(closed, opened)
        })
        .collect())
}

/// An exchange account has no local ledger. The engine refuses an entry while the pair has a
/// position, so an entry opens; one that still realized PnL met a position it did not know of. An exit of
/// such a position at exactly its entry price realizes nothing and cannot be told from an entry.
fn exchange_fill_effect(order: &Order, fill: &Fill) -> Option<OrderEffect> {
    if exits_only(order) || fill.liquidity == Liquidity::Liquidation {
        return Some(OrderEffect::Close);
    }
    let realized = mochi_decimal::Dec::parse(&fill.realized_pnl).ok()?;
    realized.is_zero().then_some(OrderEffect::Open)
}

/// What an entry order that has not filled would do. A resting paper entry opens unless the pair
/// holds the other side by now; one that ended unfilled did nothing, so it has no effect to name.
fn unfilled_effect(
    store: &impl PaperStore,
    account: &PaperAccount,
    order: &Order,
) -> Result<Option<OrderEffect>, StoreFailure> {
    if matches!(order.status, OrderStatus::Canceled | OrderStatus::Rejected) {
        return Ok(None);
    }
    if account.venue != AccountVenue::Paper {
        return Ok(Some(OrderEffect::Open));
    }
    if order.status != OrderStatus::Open {
        return Ok(None);
    }
    let own = match order.side {
        OrderSide::Buy => PositionSide::Long,
        OrderSide::Sell => PositionSide::Short,
    };
    let opposed = store
        .get_open_position(&account.id, &order.symbol)?
        .is_some_and(|position| position.side != own);
    Ok((!opposed).then_some(OrderEffect::Open))
}
