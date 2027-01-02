//! Protection on OKX: stop-loss, take-profit and trailing stop as reduce-only OKX algo orders, a
//! port of the protection half of `packages/exchanges/src/okx-engine.ts`.
//!
//! Two rules hold everywhere here. A position is never left without its stop: every new algo is
//! placed, and accepted, before any old one is cancelled. And an algo MochiPrep did not place (one
//! from the OKX app) is only ever reported, never cancelled.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::venue::{
    nullish, plain_number, strict, truthy, AttachedRef, RejectKind, VenueAdapter, VenueAlgo,
    VenueAlgoOrderType, VenueBalance, VenueCancelAlgo, VenueError, VenueField, VenueFill,
    VenueMarginMode, VenueOrder, VenuePlaceAlgo, VenuePosition,
};
use mochi_core::paper::StoreFailure;
use mochi_core::paper::{trailing_trigger, validate_trailing, ProtectionResult};
use mochi_core::protection_change::{
    classify_protection_change, same_price, same_trailing, ProtectionChangeClass,
};
use mochi_core::staged;
use mochi_decimal::Dec;
use mochi_domain::{
    default_account_config, default_live_limits, EndedStage, ExternalProtection,
    ExternalProtectionKind, InstrumentSpecification, Order, OrderSide, OrderStatus, OrderType,
    PaperAccountConfig, PositionSide, PositionView, Protection, RiskSettings, StagePlan,
    StageStart, TrailingStage, TrailingStageView, TrailingStopSpec, TrailingStopView,
    CANCEL_PENDING_PREFIX,
};

use super::sync::{isolated_net, PositionSnapshot, VenueWrites};
use super::{
    align, align_stages, align_trailing, dec, is_leg, side_text, to_body, to_contracts, Checked,
    EngineError, ExchangeEngine, LiveRows, Registry, FILL_STOP_REPLACE_AFTER_MS,
    NEVER_ARRIVED_AFTER_MS,
};

/// How far back sync looks for our own algo ids. Older ones read as external, which is the safe
/// side.
const RECENT_ORDERS: usize = 500;
/// How long a position must stay missing before our protection on it is cancelled.
const POSITION_MISSING_MS: i64 = 10_000;
/// Algo states that can still trigger. Anything else, including states OKX may add later, cannot.
const ALIVE_STATES: [&str; 2] = ["live", "partially_effective"];
const REPLACED: &str = "Replaced";
const REMOVED: &str = "Removed";
const POSITION_CLOSED: &str = "Position closed";
/// Reasons a stop loss row starts with when it retired because its position was gone or
/// changed side.
const CLOSED_WITH_POSITION_PREFIXES: [&str; 2] = [
    "Stop loss canceled: the position",
    "Stop loss canceled: position changed side",
];
/// Stored as an algo row's reason, like [`super::order_unconfirmed`].
pub(super) fn algo_not_arrived(venue: &str) -> String {
    format!("{venue} has no record of this algo")
}
/// Stored as the reason of a fill's stop row that never arrived and was placed again under a
/// new id ([`PLACED_AGAIN_TAG`]). Matched as text when rebuilding, so it must stay fixed.
fn stop_placed_again(venue: &str) -> String {
    format!("{venue} has no record of this algo; placed again under a new id")
}
/// Stored as the reason of a fill's stop row that never arrived and whose stop the owner has
/// since removed. Matched as text when rebuilding, so it must stay fixed.
fn lost_stop_removed(venue: &str) -> String {
    format!("{venue} has no record of this algo; the stop loss was removed")
}
/// Why a fill whose stop waits as [`STOP_CROSSED`] is reported, live and when rebuilt.
fn crossed_refused(venue: &str) -> String {
    format!(
        "{venue} refused the stop loss for a fill as already triggered; it waits for a fresh quote"
    )
}

/// Stored as the reason of a trailing stage's row whose algo triggered, and matched as text to show
/// the stage as filled ([`ended_stages`]), so it must stay fixed. Any other row whose algo is gone
/// says only that.
fn stage_triggered(venue: &str) -> String {
    format!("Triggered on {venue}")
}

/// Why a fill whose stop is gone from the exchange is reported, live and when rebuilt.
fn stop_gone(venue: &str) -> String {
    format!("The stop loss for a fill is no longer on {venue}, while its position is still held")
}

/// Stored as a reached target's reason and matched as text when recovering it.
pub(super) fn reached_exit_unconfirmed(venue: &str) -> String {
    format!("{venue} has no record of this market take profit; check its outcome in {venue}")
}
// These durable markers identify an unsent intent. Clearing them before sending permits
// only lookup after a crash, never another send.
const DEFERRED_TRAILING: &str = "Pending entry fill: trailing stop not yet sent";

const DEFERRED_TP: &str = "Pending entry fill: take profit not yet sent";
/// The stop loss of an entry on an exchange that takes no attached legs. The row itself is never
/// sent: each fill gets a stop of its own (see `place_fill_stops`), and while the row is open its
/// `filled_quantity` is how much of the entry already has one, written with that stop's row in
/// one transaction so a fill never gets two.
const DEFERRED_SL: &str = "Pending entry fill: stop loss not yet sent";
/// A fill's stop the exchange refused because its trigger was already crossed. Nothing holds the
/// position then, so it is not dropped: a fresh quote decides between closing the position and
/// placing the stop again.
const STOP_CROSSED: &str = "Pending fresh quote: stop loss was already crossed when sent";
/// How a [`DEFERRED_SL`] row ends once its entry is done and every fill has its stop.
const FILL_STOPS_SENT: &str = "Sent as a stop for each fill";
/// Marks a fill's own stop row: `{entry}:fill:{unique}:sl`. Ending in `:sl`, sync reads it as a
/// per-fill row, sized to its fill alone.
const FILL_STOP_TAG: &str = ":fill:";
/// Marks a fill's stop placed again after its first never arrived:
/// `{entry}:fill:{unique}:again:sl`. Such a row is never placed a third time.
const PLACED_AGAIN_TAG: &str = ":again";

/// A fill's stop row on an exchange without attached legs.
fn is_fill_stop(row: &Order) -> bool {
    leg_of(row) == Some(Leg::Sl) && row.id.contains(FILL_STOP_TAG)
}

/// The account's rows among `ids`, the fill stops whose first lookup found nothing. Read by id:
/// one still waiting for its second lookup may have left the newest rows a pass reads.
fn tracked_rows(
    rows: &dyn LiveRows,
    account_id: &str,
    ids: &[String],
) -> Result<Vec<Order>, StoreFailure> {
    let mut found = Vec::new();
    for id in ids {
        found.extend(
            rows.get_order(id)?
                .filter(|row| row.account_id == account_id),
        );
    }
    Ok(found)
}

/// A fill's stop row by id alone: a crossed stop turned into a market exit is no longer a leg
/// row.
pub(super) fn is_fill_stop_id(row: &Order) -> bool {
    row.id.contains(FILL_STOP_TAG) && row.id.ends_with(&format!(":{}", Leg::Sl.tag()))
}

/// An open position, on an exchange without attached legs, with a fill that has no working
/// exchange-held stop because its stop could not be placed: refused, never arrived, or refused
/// again and again as already triggered. The owner accepted a short gap after each fill, not an
/// unseen one. Never resending stays, so this only makes the state visible; it clears when the
/// position closes or a later stop (an edit, a cover) guards the whole position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnprotectedFill {
    pub symbol: String,
    /// The side of the position it belongs to.
    pub side: PositionSide,
    /// Why, in words the owner can act on.
    pub reason: String,
    /// When it was first seen.
    pub since: i64,
}

/// An exit an entry asked for beside its fixed stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitLeg {
    TakeProfit,
    TrailingStop,
    /// By its number.
    TrailingStage(u32),
}

/// An exit that came with an entry and was given up while its position is open: it could not be
/// matched to the position, or it was refused. It is never sent again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedExit {
    pub symbol: String,
    /// The side of the position it was for.
    pub side: PositionSide,
    /// What the entry filled at. The position may hold other entries too, or be a later one.
    pub entry_price: Option<String>,
    pub exit: ExitLeg,
    /// Why, as its order row says.
    pub reason: String,
}

const DEFERRED_POSITION_ADJUSTED: &str =
    "Pending protection: awaiting position adjustment evidence";
/// How the reason starts of an exit that was given up before it was sent.
const DEFERRED_CANCELED: &str = "Deferred protection canceled: ";
const ENTRY_NOT_FILLED: &str = "Deferred protection canceled: entry did not fill";
/// OKX stamps about one position in six a millisecond after the fill that changed it (seen on a
/// real account's closed positions), and never before it. A forced reduction in that very
/// millisecond passes for this lag until its own fill is listed. The exits then sent only reduce,
/// and the walk back over the fills keeps each within what the position holds.
const POSITION_STAMP_LAG_MS: i64 = 1;

/// Fields read from the current position inside the same queued step as the edit.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProtectionRetention {
    pub take_profit: bool,
    /// The one trailing stop, in force or still waiting to be sent, unless stages are asked for,
    /// which replace it. What happens to the stages is [`ProtectionOrderOptions::stages`]'s.
    pub trailing_stop: bool,
}

/// The position and protection used in an agent's risk calculation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedProtection {
    pub position_id: String,
    pub quantity: String,
    pub before: Protection,
}

pub struct ProtectionOrderOptions {
    pub retain: ProtectionRetention,
    /// The trailing stages the owner asks for, in place of those there are. `None` leaves them,
    /// in force or waiting to be sent, unless the change sets a trailing stop, which replaces
    /// them. `Protection::trailing_stages` is not read: a stage's price and number are worked out
    /// from the position inside the edit.
    pub stages: Option<Vec<StagePlan>>,
    pub agent_id: Option<String>,
    pub decision_id: Option<String>,
    pub checked: Option<CheckedProtection>,
}

const PER_ENTRY_TARGET_SUFFIX: &str = ":deferred:tp";

fn deferred_parent_id(row: &Order, leg: Leg) -> Option<&str> {
    row.id
        .strip_suffix(PER_ENTRY_TARGET_SUFFIX)
        .or_else(|| row.id.strip_suffix(&format!(":{}", leg.tag())))
}

/// The entry an attached stop-loss or take-profit row hangs from, and the leg's tag: the rows
/// `record_attached` writes, `{entry}:sl` and `{entry}:tp`. A deferred target
/// (`{entry}:deferred:tp`) is a standalone algo with our id, so it is not one.
fn attached_parent_id(row_id: &str) -> Option<(&str, &'static str)> {
    if row_id.ends_with(PER_ENTRY_TARGET_SUFFIX) {
        return None;
    }
    ["sl", "tp"].into_iter().find_map(|leg| {
        row_id
            .strip_suffix(leg)
            .and_then(|rest| rest.strip_suffix(':'))
            .map(|parent| (parent, leg))
    })
}

/// Whether `entry` was sent with this leg attached, exactly as `to_body` builds it.
fn sent_attached(entry: &Order, leg: &str) -> bool {
    let set = |price: &Option<String>| price.as_deref().is_some_and(|p| !p.is_empty());
    !entry.reduce_only
        && !is_leg(entry)
        && match leg {
            "sl" => set(&entry.attached_stop_loss),
            "tp" => set(&entry.attached_take_profit) && !defer_tp(entry),
            _ => false,
        }
}

/// A row that may be an attached leg: its index, id and symbol.
type LegCandidate = (usize, String, String);
/// An attached leg row: its index, its symbol, its entry's own client order id, and its leg.
type AttachedLeg = (usize, String, String, &'static str);

/// An attached leg as an exchange that names such legs itself lists it: (instrument id, parent
/// entry's client id, leg).
type ParentKey = (String, String, String);

/// The candidates that are attached legs of an entry sent with them. Runs in a store read.
fn attached_parents(
    rows: &dyn LiveRows,
    candidates: &[LegCandidate],
) -> Result<Vec<AttachedLeg>, EngineError> {
    let mut found = Vec::new();
    for (index, id, symbol) in candidates {
        let Some((parent_id, leg)) = attached_parent_id(id) else {
            continue;
        };
        let Some(entry) = rows.get_order(parent_id)? else {
            continue;
        };
        if entry.symbol == *symbol && sent_attached(&entry, leg) {
            found.push((*index, symbol.clone(), entry.client_order_id, leg));
        }
    }
    Ok(found)
}

pub(super) fn is_deferred(row: &Order) -> bool {
    matches!(
        row.reject_reason.as_deref(),
        Some(
            DEFERRED_TRAILING
                | DEFERRED_TP
                | DEFERRED_POSITION_ADJUSTED
                | DEFERRED_SL
                | STOP_CROSSED
        )
    )
}

/// The id of the [`DEFERRED_SL`] row an open, unsent take profit or trailing stop would wait for:
/// `submit_deferred_protection` sends neither while that row is open, which is until its entry is
/// done and each fill's stop has been sent. `None` for any other row. Only an exchange without
/// attached legs (Binance) writes that row, so on OKX and Bybit the wait never applies.
pub fn stop_row_awaited(row: &Order) -> Option<String> {
    if row.status != OrderStatus::Open
        || row
            .exchange_order_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        || !is_deferred(row)
    {
        return None;
    }
    let leg = leg_of(row).filter(|leg| *leg != Leg::Sl)?;
    let parent = deferred_parent_id(row, leg)?;
    Some(format!("{parent}:{}", Leg::Sl.tag()))
}

/// Whether `row` is an entry's stop loss still waiting for the entry to finish filling: the row
/// that holds that entry's take profit and trailing stop back (see [`stop_row_awaited`]).
pub fn holds_back_targets(row: &Order) -> bool {
    row.status == OrderStatus::Open && row.reject_reason.as_deref() == Some(DEFERRED_SL)
}

pub(super) fn defer_tp(entry: &Order) -> bool {
    !entry.reduce_only
        && entry
            .attached_stop_loss
            .as_deref()
            .is_some_and(|p| !p.is_empty())
        && entry
            .attached_take_profit
            .as_deref()
            .is_some_and(|p| !p.is_empty())
}

pub(super) fn defer_trailing(entry: &Order) -> bool {
    !entry.reduce_only
        && entry.attached_trailing_stop.is_some()
        && [
            entry.attached_stop_loss.as_deref(),
            entry.attached_take_profit.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|p| !p.is_empty())
}

/// Records the legs `entry` does not send attached, as rows sync places once the entry fills.
/// `attached` is whether the exchange takes legs on an entry at all. One that does not (Binance)
/// gets every requested leg this way, its stop loss as [`DEFERRED_SL`]: the position then has no
/// exchange-held stop between the fill and the stop's placement, a gap the owner accepted.
pub(super) fn record_deferred_protection(
    rows: &dyn LiveRows,
    entry: &Order,
    attached: bool,
) -> Result<(), EngineError> {
    let set = |price: &Option<String>| price.as_deref().is_some_and(|p| !p.is_empty());
    let opening = !entry.reduce_only;
    let (defer_sl, defer_target, defer_trail) = if attached {
        (false, defer_tp(entry), defer_trailing(entry))
    } else {
        (
            opening && set(&entry.attached_stop_loss),
            opening && set(&entry.attached_take_profit),
            opening && entry.attached_trailing_stop.is_some(),
        )
    };
    // Never sent with the entry: an exchange attaches one trailing stop at most, and a start at
    // break-even needs the fill's price.
    let stages = if opening {
        planned_stages(&entry.attached_trailing_stages)
    } else {
        Vec::new()
    };
    if !defer_sl && !defer_target && !defer_trail && stages.is_empty() {
        return Ok(());
    }
    let numbers: Vec<u32> = stages.iter().map(|s| s.stage).collect();
    let source = Source {
        account_id: entry.account_id.clone(),
        symbol: entry.symbol.clone(),
        side: if entry.side == OrderSide::Buy {
            PositionSide::Long
        } else {
            PositionSide::Short
        },
        quantity: entry.quantity.clone(),
        leverage: entry.leverage,
        agent_id: entry.agent_id.clone(),
        decision_id: entry.decision_id.clone(),
    };
    let target = Protection {
        trailing_stages: stages,
        stop_loss: entry.attached_stop_loss.clone(),
        take_profit: entry.attached_take_profit.clone(),
        trailing_stop: entry.attached_trailing_stop.clone(),
    };
    // The stop first: sync handles rows oldest first, then in insertion order.
    for (defer, leg, marker) in [
        (defer_sl, Leg::Sl, DEFERRED_SL),
        (defer_target, Leg::Tp, DEFERRED_TP),
        (defer_trail, Leg::Trail, DEFERRED_TRAILING),
    ]
    .into_iter()
    .chain(
        numbers
            .into_iter()
            .map(|n| (true, Leg::Stage(n), DEFERRED_TRAILING)),
    ) {
        if defer {
            let mut row = protection_row(
                if leg == Leg::Tp {
                    format!("{}{PER_ENTRY_TARGET_SUFFIX}", entry.id)
                } else {
                    format!("{}:{}", entry.id, leg.tag())
                },
                &source,
                leg,
                &target,
                entry.created_at,
            );
            row.reject_reason = Some(marker.into());
            rows.insert_order(&row)?;
        }
    }
    Ok(())
}

/// The stages as they wait for their entry's fill. A start at break-even has no price until then,
/// so its row reads like a start at once: [`stages_at`] works it out when the row is sent.
fn planned_stages(plans: &[StagePlan]) -> Vec<TrailingStage> {
    (1..)
        .zip(plans)
        .map(|(stage, plan)| TrailingStage {
            stage,
            spec: TrailingStopSpec {
                kind: plan.kind,
                callback: plan.callback.clone(),
                activation_price: match &plan.start {
                    StageStart::Price(price) => Some(price.clone()),
                    StageStart::AtOnce | StageStart::Breakeven => None,
                },
            },
            size_pct: plan.size_pct,
        })
        .collect()
}

/// `entry`'s stages with every start as a price, for a position entered at `price`.
pub(super) fn stages_at(
    entry: &Order,
    price: &Dec,
    fees: &PaperAccountConfig,
    tick: &Dec,
) -> Result<Vec<TrailingStage>, EngineError> {
    let side = match entry.side {
        OrderSide::Buy => PositionSide::Long,
        OrderSide::Sell => PositionSide::Short,
    };
    let cost = staged::round_trip_cost(price, fees).map_err(stage_error)?;
    staged::resolve(side, price, &entry.attached_trailing_stages, &cost, tick).map_err(stage_error)
}

pub(super) fn stage_error(error: mochi_core::CoreError) -> EngineError {
    EngineError::message(error.to_string())
}

/// The refusal for a stage whose part of the position is too small to order.
fn stage_too_small(size_pct: u32) -> String {
    format!("A trailing stop of {size_pct}% is below the minimum size of this position")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leg {
    Sl,
    Tp,
    Trail,
    /// A trailing stage by its number. Each is a leg of its own: two stages rest together, and
    /// only a newer algo of the same stage replaces one.
    Stage(u32),
}

const LEGS: [Leg; 3] = [Leg::Sl, Leg::Tp, Leg::Trail];

/// Every leg either protection may have: the fixed three, then the stages by number.
fn legs_of(a: &Protection, b: &Protection) -> Vec<Leg> {
    let mut numbers: Vec<u32> = a
        .trailing_stages
        .iter()
        .chain(&b.trailing_stages)
        .map(|s| s.stage)
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    LEGS.into_iter()
        .chain(numbers.into_iter().map(Leg::Stage))
        .collect()
}

fn stage_in(protection: &Protection, stage: u32) -> Option<&TrailingStage> {
    protection.trailing_stages.iter().find(|s| s.stage == stage)
}

impl Leg {
    fn tag(self) -> Cow<'static, str> {
        match self {
            Leg::Sl => "sl".into(),
            Leg::Tp => "tp".into(),
            Leg::Trail => "trail".into(),
            Leg::Stage(n) => format!("stage{n}").into(),
        }
    }

    /// A trailing stop, on its own or one stage of several.
    fn trails(self) -> bool {
        matches!(self, Leg::Trail | Leg::Stage(_))
    }

    fn order_type(self) -> OrderType {
        match self {
            Leg::Sl => OrderType::StopMarket,
            Leg::Tp => OrderType::TakeProfitMarket,
            Leg::Trail | Leg::Stage(_) => OrderType::TrailingStopMarket,
        }
    }

    fn is_set(self, protection: &Protection) -> bool {
        match self {
            Leg::Sl => protection.stop_loss.is_some(),
            Leg::Tp => protection.take_profit.is_some(),
            Leg::Trail => protection.trailing_stop.is_some(),
            Leg::Stage(n) => stage_in(protection, n).is_some(),
        }
    }
}

pub(crate) fn leg_of(order: &Order) -> Option<Leg> {
    if !is_leg(order) {
        return None;
    }
    if let Some(stage) = order.trailing_stage {
        return Some(Leg::Stage(stage));
    }
    LEGS.into_iter()
        .find(|leg| leg.order_type() == order.order_type)
}

/// The protection rows in force for one symbol, read back from OKX on the last sync.
#[derive(Clone, Debug, Default)]
pub(crate) struct SymbolProtection {
    sl: Option<Order>,
    tp: Option<Order>,
    trail: Option<Order>,
    pub(crate) trail_trigger: Option<String>,
    /// Each stage's row and its current trigger, by number.
    stages: BTreeMap<u32, (Order, Option<String>)>,
    pub(crate) external: Vec<ExternalProtection>,
}

impl SymbolProtection {
    fn leg(&self, leg: Leg) -> Option<&Order> {
        match leg {
            Leg::Sl => self.sl.as_ref(),
            Leg::Tp => self.tp.as_ref(),
            Leg::Trail => self.trail.as_ref(),
            Leg::Stage(n) => self.stages.get(&n).map(|(row, _)| row),
        }
    }

    /// Puts `row` in force. `trigger` is where a trailing one would close now.
    fn set(&mut self, leg: Leg, row: Order, trigger: Option<String>) {
        match leg {
            Leg::Sl => self.sl = Some(row),
            Leg::Tp => self.tp = Some(row),
            Leg::Trail => {
                self.trail = Some(row);
                self.trail_trigger = trigger;
            }
            Leg::Stage(n) => {
                self.stages.insert(n, (row, trigger));
            }
        }
    }

    /// The stages in force on a position of `held`. The exchange does not report the tracked
    /// extreme, only the current trigger.
    pub(super) fn stage_views(&self, held: &Dec) -> Result<Vec<TrailingStageView>, EngineError> {
        let mut views = Vec::new();
        for (row, trigger) in self.stages.values() {
            let Some(stage) = stage_of(row) else {
                continue;
            };
            views.push(TrailingStageView {
                stage: stage.stage,
                view: TrailingStopView {
                    spec: stage.spec,
                    extreme: None,
                    trigger_price: trigger.clone(),
                },
                size_pct: stage.size_pct,
                // It closes no more than is left of the position.
                quantity: if stage.size_pct < 100 {
                    dec(&row.quantity)?.min(held).to_fixed()
                } else {
                    held.to_fixed()
                },
            });
        }
        Ok(views)
    }
}

pub(crate) type ProtectionMap = HashMap<String, SymbolProtection>;

/// A position OKX listed on this sync: its side and its size in contracts, never negative.
#[derive(Clone)]
pub(crate) struct Held {
    pub side: PositionSide,
    pub contracts: Dec,
    pub trade_id: Option<u64>,
    pub position_id: String,
    pub updated_at: Option<String>,
}

impl PartialEq for Held {
    fn eq(&self, other: &Self) -> bool {
        self.same_position_size(other) && self.updated_at == other.updated_at
    }
}

impl Held {
    fn same_position_size(&self, other: &Self) -> bool {
        self.side == other.side
            && self.trade_id == other.trade_id
            && self.position_id == other.position_id
            && self.contracts.eq_value(&other.contracts)
    }
}

/// An order's or fill's last trade, when it is a positive id.
fn last_trade_id(field: &Option<VenueField>) -> Option<u64> {
    trade_id(strict(field))
}

/// [`last_trade_id`] for a position.
pub(super) fn position_trade_id(position: &VenuePosition) -> Option<u64> {
    trade_id(strict(&position.trade_id))
}

/// What a fill did to a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FillEffect {
    Added,
    Reduced,
}

/// What `fill` did to the pair's position if that was on `side`, or `None` when its type does not
/// say. OKX may type a one-way account's fills only as bought (1) or sold (2) instead of as opening
/// or closing a long or a short (3 to 6). Those two tell it only together with the side, so the
/// caller has to know that the position was on it at the time.
pub(super) fn effect_on(fill: &VenueFill, side: PositionSide) -> Option<FillEffect> {
    match (strict(&fill.sub_type)?, side) {
        ("1" | "3", PositionSide::Long) | ("2" | "4", PositionSide::Short) => {
            Some(FillEffect::Added)
        }
        ("2" | "5", PositionSide::Long) | ("1" | "6", PositionSide::Short) => {
            Some(FillEffect::Reduced)
        }
        _ => None,
    }
}

fn trade_id(text: Option<&str>) -> Option<u64> {
    text?.parse().ok().filter(|id| *id > 0)
}

/// An exchange time in ms, when it is a positive number sent as a string.
fn venue_time(field: &Option<VenueField>) -> Option<i64> {
    time_of(strict(field)?)
}

fn time_of(text: &str) -> Option<i64> {
    text.parse().ok().filter(|at| *at > 0)
}

pub(super) fn is_reached_exit(row: &Order) -> bool {
    row.order_type == OrderType::Market
        && row.reduce_only
        && row.trigger_price.is_some()
        && deferred_parent_id(row, Leg::Tp).is_some()
}

fn is_confirmed_reached_exit(order: &Order, symbol: &str, side: OrderSide) -> bool {
    order.symbol == symbol
        && order.side == side
        && order.status != OrderStatus::Rejected
        && is_reached_exit(order)
}

struct PositionHistory<'a> {
    venue: &'a dyn VenueAdapter,
    inst_id: &'a str,
    fills: &'a [VenueFill],
    trade: u64,
    updated_at: i64,
    side: PositionSide,
    contracts: &'a Dec,
    reached_exit_parents: &'a HashMap<String, String>,
    /// OKX order IDs of MochiPrep's own orders, which are always isolated. Fills do not
    /// carry a margin mode, so an ordinary fill from any other order could be cross.
    isolated_orders: &'a HashSet<String>,
}

enum EntryInterval {
    /// The position changed since this fill. `system` marks a break by an ADL or
    /// liquidation fill, whose margin mode OKX does not state.
    Different {
        system: bool,
    },
    Continuous {
        own_reduction: Dec,
    },
}

impl PositionHistory<'_> {
    fn trade_row(&self, id: u64) -> Option<&VenueFill> {
        self.fills
            .iter()
            .find(|row| last_trade_id(&row.trade_id) == Some(id))
    }

    fn last_trade_accounts_for_update(&self) -> bool {
        // Fill records can be generated after later position changes. Only the
        // execution time can account for the update directly.
        self.trade_row(self.trade)
            .and_then(|row| venue_time(&row.fill_ms))
            .is_some_and(|at| stamped_by_trade_at(self.updated_at, at))
    }

    fn entry_interval(&self, first_trade: u64, parent: &str) -> Option<EntryInterval> {
        let first = venue_time(&self.trade_row(first_trade)?.fill_ms)?;
        let last = venue_time(&self.trade_row(self.trade)?.fill_ms)?;
        if first > last || last > self.updated_at {
            return None;
        }
        let mut changes = Vec::new();
        for row in self.fills {
            let at = venue_time(&row.fill_ms)?;
            let trade = last_trade_id(&row.trade_id);
            // Liquidation and ADL have negative IDs and can change the position
            // after its last ordinary trade without advancing that trade ID.
            if at < first
                || trade.is_some_and(|id| {
                    (at == first && id < first_trade) || at > last || id > self.trade
                })
            {
                continue;
            }
            if at > self.updated_at {
                // A system fill is visible before the position snapshot caught up.
                return None;
            }
            if strict(&row.symbol)
                .map(|id| self.venue.instrument_id(id))
                .as_deref()
                != Some(self.inst_id)
                || strict(&row.position_side) != Some("net")
            {
                return Some(EntryInterval::Different { system: false });
            }
            // A cross-margin fill on the same instrument can sit between isolated entry
            // fills. Until the fill's margin mode is known, the interval stays unresolved
            // rather than splitting the entry into a smaller allocation.
            if trade.is_some()
                && strict(&row.exchange_order_id)
                    .is_none_or(|id| !self.isolated_orders.contains(id))
            {
                return None;
            }
            // The walk back below shows that the position was on this side at each of these.
            let effect = effect_on(row, self.side);
            let opening = effect == Some(FillEffect::Added);
            let own_exit = if opening {
                false
            } else {
                let source =
                    strict(&row.exchange_order_id).and_then(|id| self.reached_exit_parents.get(id));
                let Some(source) = source.filter(|_| effect == Some(FillEffect::Reduced)) else {
                    return Some(EntryInterval::Different {
                        system: trade.is_none(),
                    });
                };
                source == parent
            };
            changes.push((trade?, row, opening, own_exit));
        }
        // Walk back from the observed size. Missing reductions can make the
        // chain inconsistent even when the position's trade ID is unchanged.
        changes.sort_unstable_by_key(|(trade, _, _, _)| *trade);
        if changes.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return None;
        }
        let mut own_reduction = super::zero();
        let mut contracts = self.contracts.clone();
        for (_, row, opening, own_exit) in changes.into_iter().rev() {
            if !contracts.gt(&super::zero()) {
                return Some(EntryInterval::Different { system: false });
            }
            let size = dec(strict(&row.fill_size)?).ok()?;
            if !size.gt(&super::zero()) {
                return None;
            }
            if own_exit {
                own_reduction = own_reduction.add(&size);
            }
            contracts = if opening {
                contracts.sub(&size)
            } else {
                contracts.add(&size)
            };
        }
        if contracts.is_negative() {
            return None;
        }
        Some(EntryInterval::Continuous { own_reduction })
    }
}

/// Whether a position last updated at `updated_at` was last changed by a trade made at `at`.
fn stamped_by_trade_at(updated_at: i64, at: i64) -> bool {
    (at..=at + POSITION_STAMP_LAG_MS).contains(&updated_at)
}

/// Whether the position is exactly what this entry filled, by the order and the position alone:
/// the entry's last trade is the last that changed the position, and all that the entry filled is
/// what is held. For when the list of fills cannot settle it, as it may show the entry's own late.
fn entry_is_the_position(
    order: &VenueOrder,
    entry_trade: u64,
    filled: &Dec,
    held: &Held,
    updated_at: i64,
) -> bool {
    held.trade_id == Some(entry_trade)
        && held.contracts.eq_value(filled)
        && venue_time(&order.fill_ms).is_some_and(|at| stamped_by_trade_at(updated_at, at))
}

/// Count only the parent's fills that still belong to the observed position. The order's
/// cumulative size also includes executions that may have been closed before a later fill.
fn proven_entry_contracts(
    history: &PositionHistory<'_>,
    order_id: &str,
    parent_id: &str,
    entry_trade: u64,
    expected: &Dec,
) -> Option<Dec> {
    if history.fills.len() >= history.venue.recent_fills_page() {
        return None;
    }
    let mut total = super::zero();
    let mut remaining = super::zero();
    let mut own_reduction = super::zero();
    let mut trades = HashSet::new();
    let (mut split_by_system, mut continuous) = (false, false);
    for fill in history.fills {
        if strict(&fill.exchange_order_id) != Some(order_id) {
            continue;
        }
        let trade = last_trade_id(&fill.trade_id)?;
        if trade > entry_trade || !trades.insert(trade) {
            return None;
        }
        let size = dec(strict(&fill.fill_size)?).ok()?;
        if !size.gt(&super::zero()) {
            return None;
        }
        total = total.add(&size);
        match history.entry_interval(trade, parent_id)? {
            EntryInterval::Continuous {
                own_reduction: reduced,
            } => {
                continuous = true;
                remaining = remaining.add(&size);
                // The intervals overlap. The oldest proven entry interval includes all
                // confirmed reductions for this parent since that execution.
                own_reduction = own_reduction.max(&reduced);
            }
            EntryInterval::Different { system } => split_by_system |= system,
        }
    }
    // A system fill between the parent's fills may be cross-margin ADL on the same pair.
    // Counting only the later fills would then protect part of an intact position.
    if split_by_system && continuous {
        return None;
    }
    let remaining = remaining.sub(&own_reduction).max(&super::zero());
    (trades.contains(&entry_trade) && total.eq_value(expected) && remaining.lte(history.contracts))
        .then_some(remaining)
}

pub(super) fn isolated_net_position<'a>(
    venue: &dyn VenueAdapter,
    positions: &'a [VenuePosition],
    inst_id: &str,
) -> Option<(&'a VenuePosition, Dec)> {
    positions.iter().find_map(|position| {
        if strict(&position.symbol)
            .map(|id| venue.instrument_id(id))
            .as_deref()
            != Some(inst_id)
            || !isolated_net(position)
        {
            return None;
        }
        let size = dec(strict(&position.size)?).ok()?;
        (!size.is_zero()).then_some((position, size))
    })
}

/// Consecutive syncs that found our protection but no position, and the first such sync.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Miss {
    count: u32,
    since: i64,
}

/// A crossed fill's stop waiting for a fresh quote, and the syncs since it was written that saw
/// no position on its side. Counted per stop, so misses from before its fill (the pair flat, a
/// streak that never ended) never count toward its own.
#[derive(Clone, Debug)]
pub(crate) struct CrossedAbsence {
    inst_id: String,
    side: PositionSide,
    created_at: i64,
    count: u32,
    since: i64,
    /// The first miss of two syncs in a row at least [`POSITION_MISSING_MS`] apart: the position
    /// was gone by then. Kept after the position is seen again, as it may be another one.
    gone: Option<i64>,
}

impl CrossedAbsence {
    fn of(row: &Order, inst_id: String) -> Self {
        Self {
            inst_id,
            side: if row.side == OrderSide::Sell {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
            created_at: row.created_at,
            count: 0,
            since: 0,
            gone: None,
        }
    }

    /// Counts one sync's read: a held side starts the count again, and only a miss after the
    /// stop was written counts.
    fn count(&mut self, held: bool, at: i64) {
        if held {
            self.count = 0;
            return;
        }
        if at < self.created_at {
            return;
        }
        if self.count == 0 {
            self.since = at;
        }
        self.count += 1;
        if self.gone.is_none() && self.count >= 2 && at - self.since >= POSITION_MISSING_MS {
            self.gone = Some(self.since);
        }
    }
}

/// A trailing row's spec. Every trailing row MochiPrep writes carries one; a row without it is
/// read as no trailing stop rather than invented.
fn spec_of(row: &Order) -> Option<TrailingStopSpec> {
    Some(TrailingStopSpec {
        kind: row.trailing_kind?,
        callback: row.trailing_callback.clone()?,
        activation_price: row.trailing_activation_price.clone(),
    })
}

/// A trailing stage's row as the stage it is.
fn stage_of(row: &Order) -> Option<TrailingStage> {
    Some(TrailingStage {
        stage: row.trailing_stage?,
        spec: spec_of(row)?,
        size_pct: row.trailing_size_pct.unwrap_or(100),
    })
}

/// The stages of the position `orders` (newest first) that triggered or were refused, by number.
/// The position's own begin with the last entry that filled. A number in `resting` is in force
/// again, and of several rows with one number the newest counts.
pub(super) fn ended_stages(
    orders: &[Order],
    symbol: &str,
    side: PositionSide,
    resting: &[TrailingStageView],
    venue: &str,
) -> Vec<EndedStage> {
    let filled = |o: &Order| dec(&o.filled_quantity).is_ok_and(|q| q.gt(&super::zero()));
    let Some(entry) = orders
        .iter()
        .find(|o| o.symbol == symbol && !o.reduce_only && !is_leg(o) && filled(o))
    else {
        return Vec::new();
    };
    let triggered = stage_triggered(venue);
    let mut ended = BTreeMap::new();
    for row in orders {
        let Some(stage) = row.trailing_stage.filter(|n| {
            row.symbol == symbol
                && (row.side == OrderSide::Sell) == (side == PositionSide::Long)
                && row.created_at >= entry.created_at
                && !resting.iter().any(|s| s.stage == *n)
        }) else {
            continue;
        };
        let status = match row.status {
            OrderStatus::Rejected => OrderStatus::Rejected,
            OrderStatus::Canceled if row.reject_reason.as_deref() == Some(triggered.as_str()) => {
                OrderStatus::Filled
            }
            _ => continue,
        };
        ended.entry(stage).or_insert(status);
    }
    ended
        .into_iter()
        .map(|(stage, status)| EndedStage { stage, status })
        .collect()
}

/// Node's `effectiveOf`: our protection OKX listed as pending on the last sync. External algos are
/// not included.
pub(crate) fn effective_of(map: &ProtectionMap, symbol: &str) -> Protection {
    let entry = map.get(symbol);
    let leg = |leg: Leg| entry.and_then(|e| e.leg(leg));
    Protection {
        trailing_stages: entry
            .into_iter()
            .flat_map(|e| e.stages.values())
            .filter_map(|(row, _)| stage_of(row))
            .collect(),
        stop_loss: leg(Leg::Sl).and_then(|row| row.trigger_price.clone()),
        take_profit: leg(Leg::Tp).and_then(|row| row.trigger_price.clone()),
        trailing_stop: leg(Leg::Trail).and_then(spec_of),
    }
}

fn decimal_error(_: mochi_decimal::DecError) -> EngineError {
    EngineError::message("[DecimalError] Invalid argument")
}

fn same_leg(leg: Leg, a: &Protection, b: &Protection) -> Result<bool, EngineError> {
    match leg {
        Leg::Sl => same_price(a.stop_loss.as_deref(), b.stop_loss.as_deref()),
        Leg::Tp => same_price(a.take_profit.as_deref(), b.take_profit.as_deref()),
        Leg::Trail => same_trailing(a.trailing_stop.as_ref(), b.trailing_stop.as_ref()),
        Leg::Stage(n) => {
            let (a, b) = (stage_in(a, n), stage_in(b, n));
            same_trailing(a.map(|s| &s.spec), b.map(|s| &s.spec))
                .map(|same| same && a.map(|s| s.size_pct) == b.map(|s| s.size_pct))
        }
    }
    .map_err(decimal_error)
}

/// Exchange text never reaches the model: only fields that parse as plain numbers are kept.
fn num(field: &Option<VenueField>) -> Option<String> {
    plain_number(field)
}

/// A price for display. No contract trades at zero, so an exchange that sends `0` (in any
/// spelling) for a price means it is not set, such as a trailing stop that is not active yet.
fn shown_price(field: &Option<VenueField>) -> Option<String> {
    num(field).filter(|price| Dec::parse(price).is_ok_and(|p| p.gt(&super::zero())))
}

/// Where a trailing algo would close now, or None while it waits for its activation price. OKX
/// does not document what it reports for one that waits, so a trigger short of the one tracking
/// begins with is read as waiting. Reading a waiting one as tracking would drop its activation
/// price at its next edit, and start it too soon.
fn trailing_trigger_now(row: &Order, algo: &VenueAlgo, registry: &Registry) -> Option<String> {
    let shown = shown_price(&algo.move_trigger_price)?;
    let Some((spec, activation)) =
        spec_of(row).and_then(|spec| spec.activation_price.clone().map(|price| (spec, price)))
    else {
        return Some(shown);
    };
    let side = match row.side {
        OrderSide::Sell => PositionSide::Long,
        OrderSide::Buy => PositionSide::Short,
    };
    let tick = dec(&registry.get(&row.symbol).ok()?.price_tick).ok()?;
    let first = trailing_trigger(side, &spec, &dec(&activation).ok()?, &tick).ok()?;
    let now = dec(&shown).ok()?;
    let tracking = match side {
        PositionSide::Long => now.gte(&first),
        PositionSide::Short => now.lte(&first),
    };
    tracking.then_some(shown)
}

fn is_alive(algo: &VenueAlgo) -> bool {
    strict(&algo.state).is_some_and(|state| ALIVE_STATES.contains(&state))
}

fn live_trigger(row: &Order, algo: &VenueAlgo) -> Option<String> {
    let field = match leg_of(row)? {
        Leg::Sl => &algo.sl_trigger_price,
        Leg::Tp => &algo.tp_trigger_price,
        Leg::Trail | Leg::Stage(_) => return None,
    };
    num(field).filter(|price| price != "0")
}

fn live_algo_matches(algo: &VenueAlgo, leg: Leg, order: &Order) -> Result<bool, EngineError> {
    if !is_alive(algo) {
        return Ok(false);
    }
    let price_matches = |field: &Option<VenueField>, expected| {
        let remote = truthy(field).filter(|value| *value != "0");
        same_price(expected, remote).map_err(decimal_error)
    };
    match leg {
        Leg::Sl => price_matches(&algo.sl_trigger_price, order.trigger_price.as_deref()),
        Leg::Tp => price_matches(&algo.tp_trigger_price, order.trigger_price.as_deref()),
        Leg::Trail | Leg::Stage(_) => {
            let Some(spec) = spec_of(order) else {
                return Ok(false);
            };
            let field = match spec.kind {
                mochi_domain::TrailingKind::Ratio => &algo.callback_ratio,
                mochi_domain::TrailingKind::Spread => &algo.callback_spread,
            };
            Ok(price_matches(field, Some(&spec.callback))?
                && price_matches(&algo.activation_price, spec.activation_price.as_deref())?)
        }
    }
}

/// What an algo is, for display, built only from its numeric fields.
pub(crate) fn external_of(algo: &VenueAlgo) -> Vec<ExternalProtection> {
    if strict(&algo.order_type) == Some("move_order_stop") {
        let ratio = num(&algo.callback_ratio);
        let spread = num(&algo.callback_spread);
        let from = shown_price(&algo.activation_price);
        let distance = match ratio {
            Some(ratio) => {
                let hundred = Dec::parse("100").expect("100 is a decimal");
                let percent = Dec::parse(&ratio).map(|r| r.mul(&hundred).to_fixed());
                format!("{}%", percent.unwrap_or(ratio))
            }
            None => spread.unwrap_or_else(|| "unknown".into()),
        };
        let from = from.map(|f| format!(" from {f}")).unwrap_or_default();
        return vec![ExternalProtection {
            kind: ExternalProtectionKind::Trailing,
            trigger_price: shown_price(&algo.move_trigger_price),
            detail: format!("trailing {distance}{from}"),
        }];
    }
    let mut found = Vec::new();
    let legs = [
        (
            ExternalProtectionKind::StopLoss,
            "SL",
            &algo.sl_trigger_price,
        ),
        (
            ExternalProtectionKind::TakeProfit,
            "TP",
            &algo.tp_trigger_price,
        ),
    ];
    for (kind, label, field) in legs {
        // An empty or zero leg is not set. Any other unreadable one is still reported.
        if truthy(field).is_none_or(|text| Dec::parse(text).is_ok_and(|p| p.is_zero())) {
            continue;
        }
        let price = shown_price(field);
        let shown = price.clone().unwrap_or_else(|| "unknown".into());
        found.push(ExternalProtection {
            kind,
            trigger_price: price,
            detail: format!("{label} trigger {shown}"),
        });
    }
    found
}

/// Who and what a protection row is for.
pub(crate) struct Source {
    pub account_id: String,
    pub symbol: String,
    pub side: PositionSide,
    pub quantity: String,
    pub leverage: u32,
    pub agent_id: Option<String>,
    pub decision_id: Option<String>,
}

/// A local row for one protective algo. Its id is also its clientOrderId and the algoClOrdId
/// source. A stage's row still has the whole of `source`'s quantity: the caller, who knows the size
/// step, gives it its part.
pub(crate) fn protection_row(
    id: String,
    source: &Source,
    leg: Leg,
    protection: &Protection,
    now: i64,
) -> Order {
    let stage = match leg {
        Leg::Stage(n) => stage_in(protection, n),
        _ => None,
    };
    let trail = match leg {
        Leg::Trail => protection.trailing_stop.as_ref(),
        _ => stage.map(|s| &s.spec),
    };
    Order {
        attached_trailing_stages: Vec::new(),
        trailing_size_pct: stage.map(|s| s.size_pct),
        trailing_stage: stage.map(|s| s.stage),
        client_order_id: id.clone(),
        id,
        account_id: source.account_id.clone(),
        symbol: source.symbol.clone(),
        side: match source.side {
            PositionSide::Long => OrderSide::Sell,
            PositionSide::Short => OrderSide::Buy,
        },
        order_type: leg.order_type(),
        quantity: source.quantity.clone(),
        price: None,
        trigger_price: match leg {
            Leg::Sl => protection.stop_loss.clone(),
            Leg::Tp => protection.take_profit.clone(),
            Leg::Trail | Leg::Stage(_) => None,
        },
        leverage: source.leverage,
        reduce_only: true,
        close_position: true,
        status: OrderStatus::Open,
        filled_quantity: "0".into(),
        avg_fill_price: None,
        reserved_margin: "0".into(),
        attached_stop_loss: None,
        attached_take_profit: None,
        trailing_kind: trail.map(|t| t.kind),
        trailing_callback: trail.map(|t| t.callback.clone()),
        trailing_activation_price: trail.and_then(|t| t.activation_price.clone()),
        trailing_extreme: None,
        attached_trailing_stop: None,
        reject_reason: None,
        exchange_order_id: None,
        agent_id: source.agent_id.clone(),
        decision_id: source.decision_id.clone(),
        created_at: now,
        updated_at: now,
    }
}

/// Track exchange-attached protection after a terminal entry with a fill. Existing
/// deferred rows keep their submission state. Runs inside the entry's store transaction.
pub(crate) fn record_attached(
    rows: &dyn LiveRows,
    entry: &Order,
    filled: &Dec,
    now: i64,
) -> Result<(), EngineError> {
    let protection = Protection {
        trailing_stages: Vec::new(),
        stop_loss: entry.attached_stop_loss.clone(),
        take_profit: entry.attached_take_profit.clone(),
        trailing_stop: entry.attached_trailing_stop.clone(),
    };
    let source = Source {
        account_id: entry.account_id.clone(),
        symbol: entry.symbol.clone(),
        side: match entry.side {
            OrderSide::Buy => PositionSide::Long,
            OrderSide::Sell => PositionSide::Short,
        },
        quantity: filled.to_fixed(),
        leverage: entry.leverage,
        agent_id: entry.agent_id.clone(),
        decision_id: entry.decision_id.clone(),
    };
    for leg in LEGS {
        if leg == Leg::Tp
            && rows
                .get_order(&format!("{}{PER_ENTRY_TARGET_SUFFIX}", entry.id))?
                .is_some()
        {
            continue;
        }
        let id = format!("{}:{}", entry.id, leg.tag());
        if !leg.is_set(&protection) || rows.get_order(&id)?.is_some() {
            continue;
        }
        rows.insert_order(&protection_row(id, &source, leg, &protection, now))?;
    }
    Ok(())
}

/// Net mode is required at connect, so no posSide, exactly as entry orders are sent.
fn algo_body(
    row: &Order,
    registry: &Registry,
    venue: &dyn VenueAdapter,
) -> Result<VenuePlaceAlgo, EngineError> {
    let mut body = VenuePlaceAlgo {
        symbol: row.symbol.clone(),
        margin_mode: VenueMarginMode::Isolated,
        side: row.side,
        client_algo_id: venue.client_algo_id(&row.id),
        size: to_contracts(row, registry)?.to_fixed(),
        reduce_only: true,
        order_type: VenueAlgoOrderType::Conditional,
        sl_trigger_price: None,
        sl_order_price: None,
        tp_trigger_price: None,
        tp_order_price: None,
        callback_ratio: None,
        callback_spread: None,
        activation_price: None,
    };
    match row.order_type {
        OrderType::StopMarket => {
            body.sl_trigger_price = row.trigger_price.clone();
            body.sl_order_price = Some("-1".into());
        }
        OrderType::TakeProfitMarket => {
            body.tp_trigger_price = row.trigger_price.clone();
            body.tp_order_price = Some("-1".into());
        }
        _ => {
            body.order_type = VenueAlgoOrderType::Trailing;
            // A row without a spec sends neither callback, which the client refuses before
            // anything is signed.
            if let Some(spec) = spec_of(row) {
                match spec.kind {
                    mochi_domain::TrailingKind::Ratio => body.callback_ratio = Some(spec.callback),
                    mochi_domain::TrailingKind::Spread => {
                        body.callback_spread = Some(spec.callback)
                    }
                }
                body.activation_price = spec.activation_price.filter(|p| !p.is_empty());
            }
        }
    }
    Ok(body)
}

/// A row's size in contracts as OKX listed it in `algo`, and as the row records it (for an
/// attached row, what its entry filled), each when it reads.
fn sizes(row: &Order, algo: &VenueAlgo, registry: &Registry) -> (Option<Dec>, Option<Dec>) {
    let listed = num(&algo.size).and_then(|sz| Dec::parse(&sz).ok());
    (listed, to_contracts(row, registry).ok())
}

fn covers_with_reported_size(
    order: &Order,
    algo: &VenueAlgo,
    contracts: &Dec,
    registry: &Registry,
) -> bool {
    let (live, recorded) = sizes(order, algo, registry);
    live.zip(recorded)
        .is_some_and(|(live, recorded)| live.min(&recorded).gte(contracts))
}

fn stop_precedes_liquidation(
    stop: &str,
    position: &VenuePosition,
    side: PositionSide,
) -> Result<bool, EngineError> {
    let stop = dec(stop)?;
    let liquidation = dec(truthy(&position.liquidation_price).unwrap_or("0"))?;
    Ok(liquidation.is_zero()
        || match side {
            PositionSide::Long => stop.gt(&liquidation),
            PositionSide::Short => stop.lt(&liquidation),
        })
}

/// Whether `row`, whose algo OKX listed as `algo`, covers a position of `contracts`. It takes the
/// smaller of OKX's `sz` and the row's own size: older stops are retired on this, so a size OKX
/// reports above what was filled or sent is never trusted. A stage covers a position when it closes
/// its part of it.
fn covers(row: &Order, algo: &VenueAlgo, contracts: &Dec, registry: &Registry) -> bool {
    let part = row.trailing_size_pct.map(|pct| {
        let lot = dec(&registry.get(&row.symbol)?.venue_lot_size)?;
        staged::stage_quantity(contracts, pct, &lot).map_err(stage_error)
    });
    let contracts = match &part {
        None => contracts,
        Some(Ok(part)) => part,
        Some(Err(_)) => return false,
    };
    let size = match sizes(row, algo, registry) {
        (Some(listed), Some(own)) => Some(listed.min(&own)),
        (listed, own) => listed.or(own),
    };
    size.is_some_and(|size| size.gte(contracts))
}

/// A row attached to an entry, sized to that entry's fill alone. Other rows (a protection
/// change, a cover) were sized to the whole position when placed.
fn is_per_fill(row: &Order) -> bool {
    leg_of(row).is_some_and(|leg| row.id.ends_with(&format!(":{}", leg.tag())))
}

/// The contracts a group's live rows guard between them, oldest first: a whole-position row
/// counts as its own size, and each later per-fill row adds its fill. It takes the larger of
/// OKX's `sz` and the row's own, since a cover sized to it must not fall short. `None` when a
/// size does not read.
fn group_claim(members: &[(usize, VenueAlgo)], rows: &[Order], registry: &Registry) -> Option<Dec> {
    let mut claim = super::zero();
    for (i, algo) in members {
        let size = match sizes(&rows[*i], algo, registry) {
            (Some(listed), Some(own)) => listed.max(&own),
            (listed, own) => listed.or(own)?,
        };
        claim = if is_per_fill(&rows[*i]) {
            claim.add(&size)
        } else {
            size
        };
    }
    Some(claim)
}

/// The contracts a group's live rows are confirmed to guard, counted as `group_claim` counts
/// them but taking the smaller of the exchange's `sz` and the row's own size, as `covers` does:
/// a row recording more than the exchange holds must not read as protection. `None` when either
/// size of any row does not read, so an unconfirmed size never clears a report.
fn group_coverage(
    members: &[(usize, VenueAlgo)],
    rows: &[Order],
    registry: &Registry,
) -> Option<Dec> {
    let mut coverage = super::zero();
    for (i, algo) in members {
        let (listed, own) = sizes(&rows[*i], algo, registry);
        let size = listed?.min(&own?);
        coverage = if is_per_fill(&rows[*i]) {
            coverage.add(&size)
        } else {
            size
        };
    }
    Some(coverage)
}

/// A stop must sit below the price for a long and above it for a short; a target the other way
/// round. Node's texts.
fn wrong_side_refusal(
    side: PositionSide,
    last: &Dec,
    target: &Protection,
) -> Result<Option<String>, EngineError> {
    let long = side == PositionSide::Long;
    let wrong_side = |price: &str, below: bool| -> Result<bool, EngineError> {
        let price = dec(price)?;
        Ok(if below {
            price.gte(last)
        } else {
            price.lte(last)
        })
    };
    if let Some(stop) = target.stop_loss.as_deref().filter(|s| !s.is_empty()) {
        if wrong_side(stop, long)? {
            return Ok(Some(format!(
                "INVALID_PROTECTION: stop {stop} is on the wrong side of {} for {}",
                last.to_fixed(),
                side_text(side)
            )));
        }
    }
    if let Some(goal) = target.take_profit.as_deref().filter(|s| !s.is_empty()) {
        if wrong_side(goal, !long)? {
            return Ok(Some(format!(
                "INVALID_PROTECTION: target {goal} is on the wrong side of {} for {}",
                last.to_fixed(),
                side_text(side)
            )));
        }
    }
    Ok(None)
}

/// The most protective level among a leg's live rows, the one closest to the price on its side:
/// for a long, the highest stop and the lowest target; for a short, the other way round. A
/// full-size cover at any other level would loosen the stop of some fill. Only SL and TP have a
/// level; `None` when no row carries one.
fn tightest_level<'a>(
    leg: Leg,
    side: PositionSide,
    rows: impl Iterator<Item = &'a Order>,
) -> Result<Option<String>, EngineError> {
    // Highest wins for a long's stop and a short's target.
    let highest = (leg == Leg::Sl) == (side == PositionSide::Long);
    let mut best: Option<(Dec, String)> = None;
    for row in rows {
        let Some(text) = row.trigger_price.as_deref().filter(|t| !t.is_empty()) else {
            continue;
        };
        let level = dec(text)?;
        let better = best.as_ref().is_none_or(|(current, _)| {
            if highest {
                level.gt(current)
            } else {
                level.lt(current)
            }
        });
        if better {
            best = Some((level, text.to_string()));
        }
    }
    Ok(best.map(|(_, text)| text))
}

/// `size_pct` of `quantity`, rounded down to the contract's step.
fn stage_size(
    quantity: &str,
    size_pct: u32,
    spec: &InstrumentSpecification,
) -> Result<Dec, EngineError> {
    staged::stage_quantity(&dec(quantity)?, size_pct, &dec(&spec.quantity_step)?)
        .map_err(stage_error)
}

/// Gives `row`, stage `number` of `parent`, its start for a position entered at `price` and its
/// part of what filled, which `row` holds. Answers why the stage cannot be placed, if it cannot.
fn size_stage(
    row: &mut Order,
    number: u32,
    parent: &Order,
    price: Option<String>,
    fees: &PaperAccountConfig,
    registry: &Registry,
) -> Result<Option<String>, EngineError> {
    let Some(price) = price else {
        return Ok(Some("The entry's fill price is not known".into()));
    };
    let spec = registry.get(&row.symbol)?;
    let stages = stages_at(parent, &dec(&price)?, fees, &dec(&spec.price_tick)?)?;
    let Some(stage) = stages.into_iter().find(|s| s.stage == number) else {
        return Ok(Some("The entry has no such stage".into()));
    };
    let size = stage_size(&row.quantity, stage.size_pct, spec)?;
    if size.lt(&dec(&spec.min_quantity)?) {
        return Ok(Some(stage_too_small(stage.size_pct)));
    }
    row.quantity = size.to_fixed();
    row.trailing_activation_price = stage.spec.activation_price.clone();
    staged::never_starts(&[stage]).map_err(stage_error)
}

/// What a protection change reads from the store before deciding.
struct Context {
    limits: RiskSettings,
    /// The account's fees, for the costs a break-even start covers.
    fees: PaperAccountConfig,
    registry: Registry,
    open_orders: Vec<Order>,
}

impl ExchangeEngine {
    /// The exits given up since this was last called: each is told of once.
    pub fn take_dropped_exits(&self) -> Vec<DroppedExit> {
        std::mem::take(&mut self.state().dropped_exits)
    }

    /// The fixed stop in force for a position on `side`, as the last sync read it back.
    pub fn stop_loss_of(&self, symbol: &str, side: PositionSide) -> Option<String> {
        let state = self.state();
        let stop = state.protection.get(symbol)?.leg(Leg::Sl)?;
        ((stop.side == OrderSide::Sell) == (side == PositionSide::Long))
            .then(|| stop.trigger_price.clone())
            .flatten()
    }

    /// Our protection that OKX listed as pending on the last sync, as the runner and risk engine
    /// see it. External algos are not included.
    pub fn protection_of(&self, symbol: &str) -> Protection {
        effective_of(&self.state().protection, symbol)
    }

    /// Replaces the whole protection of an open position. A `None` leg removes that leg. Runs in
    /// the account's queue, like an order.
    pub async fn set_protection(
        self: &Arc<Self>,
        account_id: &str,
        symbol: &str,
        protection: Protection,
        agent_id: Option<String>,
        decision_id: Option<String>,
    ) -> Result<ProtectionResult, EngineError> {
        self.set_protection_with(
            account_id,
            symbol,
            protection,
            ProtectionRetention::default(),
            agent_id,
            decision_id,
        )
        .await
    }

    /// Preserve selected legs in the queued state, including deferred submissions.
    pub async fn set_protection_with(
        self: &Arc<Self>,
        account_id: &str,
        symbol: &str,
        protection: Protection,
        retain: ProtectionRetention,
        agent_id: Option<String>,
        decision_id: Option<String>,
    ) -> Result<ProtectionResult, EngineError> {
        self.set_protection_order(
            account_id,
            symbol,
            protection,
            ProtectionOrderOptions {
                retain,
                stages: None,
                agent_id,
                decision_id,
                checked: None,
            },
        )
        .await
    }

    pub async fn set_protection_order(
        self: &Arc<Self>,
        account_id: &str,
        symbol: &str,
        protection: Protection,
        options: ProtectionOrderOptions,
    ) -> Result<ProtectionResult, EngineError> {
        let (account_id, symbol) = (account_id.to_string(), symbol.to_string());
        self.queued(super::DeferredRestore::Required, move |engine| {
            Box::pin(async move {
                engine
                    .apply_protection(account_id, symbol, protection, options)
                    .await
            })
        })
        .await
    }

    pub(super) async fn save(&self, row: Order) -> Result<(), EngineError> {
        self.rows(move |rows| Ok(rows.save_order(&row)?)).await
    }

    async fn context(&self) -> Result<Context, EngineError> {
        let account_id = self.deps.account_id.clone();
        self.rows(move |rows| {
            let account = rows.get_account(&account_id)?;
            Ok(Context {
                fees: account
                    .as_ref()
                    .map_or_else(default_account_config, |account| account.config.clone()),
                limits: account
                    .and_then(|account| account.live_limits)
                    .unwrap_or_else(default_live_limits),
                registry: Registry(rows.instruments()),
                open_orders: rows.list_open_orders(&account_id)?,
            })
        })
        .await
    }

    /// Every changed leg is placed as a new algo first, and old or removed algos are cancelled
    /// only once OKX has accepted all of them, so the position is never left without a stop. Two
    /// reduce-only algos may briefly coexist; sync keeps the newest. A refused or unanswered
    /// placement stops here and cancels nothing.
    async fn apply_protection(
        &self,
        account_id: String,
        symbol: String,
        requested: Protection,
        options: ProtectionOrderOptions,
    ) -> Result<ProtectionResult, EngineError> {
        let ProtectionOrderOptions {
            retain,
            stages,
            agent_id,
            decision_id,
            checked,
        } = options;
        let mut positions = self
            .positions()
            .into_iter()
            .filter(|p| p.position.symbol == symbol && p.close_supported == Some(true));
        let position = positions
            .next()
            .ok_or_else(|| EngineError::message(format!("No open {symbol} position")))?;
        if positions.next().is_some() {
            return Err(EngineError::message(format!(
                "Several isolated {symbol} positions match"
            )));
        }
        let context = self.context().await?;
        let spec = context.registry.get(&symbol)?;
        let tick = dec(&spec.price_tick)?;
        let before = self.protection_of(&symbol);
        let old = self
            .state()
            .protection
            .get(&symbol)
            .cloned()
            .unwrap_or_default();
        let position_changed = || {
            let name = self.deps.venue.name();
            EngineError::message(if checked.is_some() {
                format!("The {name} position or protection changed after the agent's risk check")
            } else {
                format!("The {name} position changed while checking the stop loss")
            })
        };
        if let Some(checked) = &checked {
            let size = dec(&checked.quantity)?;
            if checked.position_id != position.position.id
                || !size.eq_value(&dec(&position.position.quantity)?)
                || checked.before != before
            {
                return Err(position_changed());
            }
            // An exchange-side edit can invalidate the stop used by the risk check
            // without changing the position's identity or quantity.
            for leg in legs_of(&before, &before) {
                if let Some(order) = old.leg(leg) {
                    if !self.checked_algo_matches(leg, order).await? {
                        return Err(position_changed());
                    }
                }
            }
        }
        let sets_trailing_stop = !retain.trailing_stop && requested.trailing_stop.is_some();
        let sets_stages = stages.as_ref().is_some_and(|plans| !plans.is_empty());
        if sets_trailing_stop && sets_stages {
            return Err(EngineError::message(
                "INVALID_PROTECTION: a trailing stop and trailing stages cannot be set together",
            ));
        }
        let target = Protection {
            trailing_stages: match &stages {
                Some(plans) => self.stages_by_hand(&position, plans, &before, spec, &context)?,
                None if sets_trailing_stop => Vec::new(),
                None => before.trailing_stages.clone(),
            },
            stop_loss: align(&requested.stop_loss, &tick)?,
            // Retained legs keep their exchange prices and sizes even if the tick changed.
            take_profit: if retain.take_profit {
                before.take_profit.clone()
            } else {
                align(&requested.take_profit, &tick)?
            },
            trailing_stop: if sets_stages {
                None
            } else if retain.trailing_stop {
                before.trailing_stop.clone()
            } else {
                requested
                    .trailing_stop
                    .map(|spec| align_trailing(spec, &tick))
                    .transpose()?
            },
        };
        let closing_side = if position.position.side == PositionSide::Long {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };
        // A fill's stop refused as crossed is not in force, so the effective stop can read as
        // none while it still waits to be placed or to close the position. Leaving the stop
        // empty then removes it, under the same arming and stop-required rules as removing a
        // stop in force. A fill's stop this engine may still place again (see
        // `replace_lost_fill_stops`) is pending the same way.
        let crossed_level = if before.stop_loss.is_none() && target.stop_loss.is_none() {
            let crossed = self
                .crossed_stops(&symbol, closing_side)
                .await?
                .into_iter()
                .find_map(|row| row.trigger_price);
            match crossed {
                Some(level) => Some(level),
                None => self.lost_stop_level(&symbol, closing_side).await?,
            }
        } else {
            None
        };
        let checked_before = Protection {
            stop_loss: crossed_level.clone().or_else(|| before.stop_loss.clone()),
            ..before.clone()
        };
        if let Some(refusal) =
            self.protection_refusal(&position, &checked_before, &target, &context)?
        {
            return Err(EngineError::Message(refusal));
        }

        let mut changed = Vec::new();
        for leg in legs_of(&before, &target) {
            if !same_leg(leg, &before, &target)? {
                changed.push(leg);
            } else if let Some(tp) = old
                .leg(leg)
                .filter(|_| leg == Leg::Tp && !retain.take_profit)
            {
                let contracts = self
                    .check_protection_position(&position, spec, None, &position_changed)
                    .await?;
                let covered = self
                    .live_target_coverage(tp, &contracts, &context.registry)
                    .await?
                    .ok_or_else(|| {
                        EngineError::message("Could not verify the live take profit size")
                    })?;
                if covered {
                    self.check_protection_position(&position, spec, None, &position_changed)
                        .await?;
                } else {
                    changed.push(leg);
                }
            }
        }
        if crossed_level.is_some() && !changed.contains(&Leg::Sl) {
            changed.push(Leg::Sl);
        }
        let new_stop = target
            .stop_loss
            .as_deref()
            .filter(|_| changed.contains(&Leg::Sl));
        let removing_trailing = changed
            .iter()
            .any(|leg| leg.trails() && !leg.is_set(&target));
        // A trailing stop on the whole position from the start still follows the price at every
        // point: taking another away then leaves no part to the fixed stop alone.
        let trails_whole_position = target.trailing_stop.is_some()
            || target
                .trailing_stages
                .iter()
                .any(|s| s.size_pct == 100 && s.spec.activation_price.is_none());
        let source = Source {
            account_id,
            symbol: symbol.clone(),
            side: position.position.side,
            quantity: position.position.quantity.clone(),
            leverage: position.position.leverage,
            agent_id,
            decision_id,
        };
        // A partially filled entry already belongs to an explicit removal. Stages asked for, or a
        // trailing stop in place of stages, replace those that wait: the entry's would otherwise
        // join them after its last fill.
        let trailing_reason =
            if target.trailing_stop.is_some() || !target.trailing_stages.is_empty() {
                REPLACED
            } else {
                REMOVED
            };
        let ends_target = !retain.take_profit && target.take_profit.is_none();
        let ends_trail = sets_stages || (!retain.trailing_stop && target.trailing_stop.is_none());
        let ends_stages = stages.is_some() || sets_trailing_stop;
        let removed = move |leg: Leg| match leg {
            Leg::Tp => ends_target.then_some(REMOVED),
            Leg::Trail => ends_trail.then_some(trailing_reason),
            Leg::Stage(_) => ends_stages.then_some(trailing_reason),
            Leg::Sl => None,
        };
        let (removed_targets, removed_trailing): (Vec<_>, Vec<_>) = self
            .deferred_to_retire(&source, removed, true)
            .await?
            .into_iter()
            .partition(|(row, _)| leg_of(row) == Some(Leg::Tp));
        let replaced_targets = if changed.contains(&Leg::Tp) && target.take_profit.is_some() {
            self.deferred_to_retire(&source, |leg| (leg == Leg::Tp).then_some(REPLACED), true)
                .await?
        } else {
            Vec::new()
        };
        let removes_trailing =
            (removing_trailing || !removed_trailing.is_empty()) && !trails_whole_position;
        let retained_stop = if removes_trailing && target.stop_loss.is_some() && new_stop.is_none()
        {
            Some(old.leg(Leg::Sl).ok_or_else(position_changed)?)
        } else {
            None
        };
        // Read the position after the entry lookups, before persisting changes or
        // submitting an algo based on the previously selected position.
        if let Some(fixed) = retained_stop {
            self.check_fixed_stop_coverage(fixed, &position, &context.registry, &position_changed)
                .await?;
        } else if checked.is_some()
            || changed.iter().any(|leg| leg.is_set(&target))
            || !removed_targets.is_empty()
            || !removed_trailing.is_empty()
        {
            self.check_protection_position(&position, spec, new_stop, &position_changed)
                .await?;
        }
        // A fill's stop lost before this change carries the old level too: it is never placed
        // again, whether the stop was changed or removed. Recorded when the stop leg itself is
        // sent (a new stop, a removal's first cancel, or, with no stop in force to cancel, as the
        // removal records the lost stops removed), whatever its answer: a new stop whose answer
        // is lost, or whose take profit is refused after it, may be in force, and a readback
        // inside this change already runs the re-placement. A change that fails before its stop
        // leg is sent supersedes nothing.
        let supersede_key = (symbol.clone(), position.position.side);
        let mut superseded = !changed.contains(&Leg::Sl);
        let mut supersede = |engine: &Self| {
            if !superseded {
                superseded = true;
                let now = engine.now();
                engine
                    .state()
                    .stop_superseded_at
                    .insert(supersede_key.clone(), now);
            }
        };
        let mut retired_deferred = self.retire_deferred(removed_targets).await?;

        // Place new legs before cancelling live algos, so swapping a stop for a
        // trailing stop can never leave the position with neither.
        let fixed_is_only_placement = changed
            .iter()
            .all(|leg| *leg == Leg::Sl || !leg.is_set(&target));
        let mut needs_position_check = false;
        let mut placed_fixed = None;
        for leg in changed.iter().copied().filter(|leg| leg.is_set(&target)) {
            if needs_position_check {
                self.check_follow_up_position(&position, spec, &position_changed)
                    .await?;
            }
            let mut row =
                protection_row((self.deps.new_id)("ord"), &source, leg, &target, self.now());
            if let Some(pct) = row.trailing_size_pct {
                row.quantity = stage_size(&row.quantity, pct, spec)?.to_fixed();
            }
            // Written before anything is sent, so an unanswered request can be looked up by
            // algoClOrdId.
            let inserted = row.clone();
            // Recovery must know which deferred exits this placement affects
            // even when its answer is lost before the edit can finish.
            let completes_trailing_removal = match leg {
                Leg::Sl => fixed_is_only_placement,
                Leg::Tp => placed_fixed.is_some() || retained_stop.is_some(),
                // What waited is replaced by the first trailing leg placed instead of it. With
                // none to place, no trailing leg reaches this loop.
                Leg::Trail | Leg::Stage(_) => true,
            };
            let replaces = replaced_targets
                .iter()
                .filter(|_| leg == Leg::Tp)
                .chain(
                    removed_trailing
                        .iter()
                        .filter(|_| completes_trailing_removal),
                )
                .map(|(deferred, _)| deferred.id.clone())
                .collect::<Vec<_>>();
            self.rows(move |rows| {
                rows.transaction(&mut || {
                    rows.insert_order(&inserted)?;
                    for deferred in &replaces {
                        rows.link_target_replacement(deferred, &inserted.id)?;
                    }
                    Ok(())
                })
            })
            .await?;
            // Only the stop leg's own dispatch: a take profit or trailing stop refused before
            // a removal cancels or records anything leaves the lost stop as it was. Superseded
            // only once the body is built and dispatch is allowed, so a stop that fails before
            // it can be sent leaves the lost stop to be placed again.
            let place = self.place_then(&mut row, &context.registry, |engine| {
                if leg == Leg::Sl {
                    supersede(engine);
                }
            });
            match place.await {
                Ok(()) => {
                    if leg == Leg::Sl {
                        placed_fixed = Some(row);
                    }
                }
                Err(error @ EngineError::SessionRetired) => return Err(error),
                // Unknown outcome: never placed again. A sync looks it up by algoClOrdId; if OKX
                // shows it live, the placement is known to have succeeded and the change carries
                // on.
                Err(EngineError::Venue(VenueError::Unknown(message))) => {
                    row.reject_reason = Some(format!("Awaiting confirmation: {message}"));
                    self.save(row.clone()).await?;
                    let _ = self.sync_without_deferred_orders().await;
                    let id = row.id.clone();
                    let resolved = self.rows(move |rows| Ok(rows.get_order(&id)?)).await?;
                    let confirmed = resolved.filter(|r| {
                        r.status == OrderStatus::Open
                            && r.exchange_order_id
                                .as_deref()
                                .is_some_and(|id| !id.is_empty())
                    });
                    if let Some(confirmed) = confirmed {
                        self.check_follow_up_position(&position, spec, &position_changed)
                            .await?;
                        if leg == Leg::Sl {
                            placed_fixed = Some(confirmed);
                        }
                        needs_position_check = false;
                        continue;
                    }
                    // Still unknown: the old algos stay until sync resolves it.
                    return Ok(ProtectionResult {
                        before,
                        after: self.protection_of(&symbol),
                        pending: true,
                        retired_deferred,
                    });
                }
                // A refusal, or Node's plain Error (a request refused before sending, an answer
                // that could not be read): this leg did not happen.
                Err(error) => {
                    let message = error.to_string();
                    row.status = OrderStatus::Rejected;
                    row.reject_reason = Some(message.clone());
                    row.updated_at = self.now();
                    self.save(row).await?;
                    return Err(self.protection_edit_error(&symbol, error).await);
                }
            }
            needs_position_check = true;
        }
        if needs_position_check && changed.contains(&Leg::Tp) && target.take_profit.is_some() {
            self.check_follow_up_position(&position, spec, &position_changed)
                .await?;
        }
        if let Some(fixed) = placed_fixed
            .as_ref()
            .filter(|_| removes_trailing)
            .or(retained_stop
                .filter(|_| changed.contains(&Leg::Tp) && target.take_profit.is_some()))
        {
            if let Err(error) = self
                .check_fixed_stop_coverage(fixed, &position, &context.registry, &position_changed)
                .await
            {
                return Err(self.protection_edit_error(&symbol, error).await);
            }
        }
        let mut lost_removal_recorded = false;
        for leg in &changed {
            if !leg.is_set(&target) {
                // More than one per-entry order can share a leg. An explicit removal
                // clears all of them, while a preserved field never reaches this branch.
                let account = self.deps.account_id.clone();
                let order_symbol = symbol.clone();
                let leg = *leg;
                let closing_side = if position.position.side == PositionSide::Long {
                    OrderSide::Sell
                } else {
                    OrderSide::Buy
                };
                let active: Vec<Order> = self
                    .rows(move |rows| {
                        Ok(rows
                            .list_open_orders(&account)?
                            .into_iter()
                            .filter(|row| {
                                row.symbol == order_symbol
                                    && row.side == closing_side
                                    && leg_of(row) == Some(leg)
                                    && row
                                        .exchange_order_id
                                        .as_deref()
                                        .is_some_and(|id| !id.is_empty())
                            })
                            .collect())
                    })
                    .await?;
                if let Some(fixed) = placed_fixed.as_ref().or(retained_stop).filter(|_| {
                    leg.trails() && removes_trailing && !active.is_empty() && changed.len() > 1
                }) {
                    // Other edits may have made exchange calls since preflight.
                    if let Err(error) = self
                        .check_fixed_stop_coverage(
                            fixed,
                            &position,
                            &context.registry,
                            &position_changed,
                        )
                        .await
                    {
                        return Err(self.protection_edit_error(&symbol, error).await);
                    }
                }
                // A stop removal takes effect with its first cancel; a read that failed before
                // it removed nothing.
                if leg == Leg::Sl && !active.is_empty() {
                    supersede(self);
                    // Recorded before the cancel: the stop it cancels as removed becomes the
                    // history's cutoff, which hides every lost stop sent before it.
                    self.record_stop_removal(&symbol, position.position.side, closing_side)
                        .await?;
                    lost_removal_recorded = true;
                }
                self.cancel_rows(active, Some(REMOVED)).await?;
                continue;
            }
            // A sync above may already have retired a superseded row; it is not cancelled twice.
            let Some(previous) = old.leg(*leg) else {
                continue;
            };
            let id = previous.id.clone();
            let row = self.rows(move |rows| Ok(rows.get_order(&id)?)).await?;
            if let Some(row) = row.filter(|r| r.status == OrderStatus::Open) {
                self.cancel_rows(vec![row], Some(REPLACED)).await?;
            }
        }

        if changed.contains(&Leg::Sl) {
            // A fill's stop refused as crossed still carries the old level, which this change
            // supersedes: once the new stop is accepted, or the stop removed, it is retired.
            let crossed = self.crossed_stops(&symbol, closing_side).await?;
            let reason = if target.stop_loss.is_some() {
                REPLACED
            } else {
                // An edit is refused while a leg on the pair awaits its answer, so every lost
                // stop here is already final as never arrived, and is recorded as removed now.
                // Until that record commits the stops stay removable, and reported: a retry must
                // find them, and a restart would report them again.
                // With no stop in force to cancel, the removal takes effect here, on the lost
                // stops: a failure before this point leaves them to be placed again.
                if !lost_removal_recorded {
                    supersede(self);
                    self.record_stop_removal(&symbol, position.position.side, closing_side)
                        .await?;
                }
                // The report is rebuilt from the stored stops at the next sync, as a restart would:
                // the removal retires what it marked (and a stop removed in force, a close), while
                // another fill's failed stop on the position stays reported.
                {
                    let mut state = self.state();
                    state.unprotected.remove(&symbol);
                    state.unprotected_missing.remove(&symbol);
                    state.unprotected_rebuilt = false;
                    state.rebuild_settled.clear();
                }
                REMOVED
            };
            for mut row in crossed {
                self.close_row(&mut row, reason).await?;
            }
        }
        // Keep the unsent trailing stop until any new protection has succeeded.
        retired_deferred |= self.retire_deferred(removed_trailing).await?;
        if !retain.trailing_stop && target.trailing_stop.is_some() {
            let replaced = self
                .deferred_to_retire(
                    &source,
                    |leg| (leg == Leg::Trail).then_some(REPLACED),
                    false,
                )
                .await?;
            retired_deferred |= self.retire_deferred(replaced).await?;
        }
        // A replacement take profit is resolved in reconciliation. The accepted
        // size may be smaller than the position once another entry fills.
        let confirmed = self.sync_now().await.is_ok();
        // Every placement was accepted; if the view could not be refreshed, `after` may still be
        // the old protection, which must not read as "nothing changed".
        Ok(ProtectionResult {
            before,
            after: self.protection_of(&symbol),
            pending: !confirmed && !changed.is_empty(),
            retired_deferred,
        })
    }

    /// The stages the owner asks for on `position`, or why they are refused. What must hold before
    /// a price can be worked out is checked here; the rest, like any protection, in
    /// [`Self::protection_refusal`].
    fn stages_by_hand(
        &self,
        position: &PositionView,
        plans: &[StagePlan],
        before: &Protection,
        spec: &InstrumentSpecification,
        context: &Context,
    ) -> Result<Vec<TrailingStage>, EngineError> {
        if plans.is_empty() {
            return Ok(Vec::new());
        }
        let venue = self.deps.venue.as_ref();
        if let Some(refusal) =
            super::refusal::unsupported_protection(venue, false, false, None, true)
        {
            return Err(EngineError::Message(refusal));
        }
        let invalid =
            |refused: String| EngineError::message(format!("INVALID_PROTECTION: {refused}"));
        if let Some(refused) = staged::shape_refusal(plans.iter().map(|p| p.size_pct)) {
            return Err(invalid(refused));
        }
        let quote = (self.deps.get_quote)(&position.position.symbol)
            .ok_or_else(|| EngineError::message("NO_MARKET_DATA: no quote"))?;
        let tick = dec(&spec.price_tick)?;
        let plans = align_stages(plans.to_vec(), &tick)?;
        staged::by_hand(
            &staged::ByHand {
                side: position.position.side,
                entry: &dec(&position.position.entry_price)?,
                last: &dec(&quote.last)?,
                quantity: &dec(&position.position.quantity)?,
                current: &before.trailing_stages,
                fees: &context.fees,
                instrument: spec,
            },
            &plans,
        )
        .map_err(stage_error)?
        .map_err(invalid)
    }

    /// The open fill stops on `symbol` that the exchange refused as already crossed, closing
    /// `closing_side`'s position.
    async fn crossed_stops(
        &self,
        symbol: &str,
        closing_side: OrderSide,
    ) -> Result<Vec<Order>, EngineError> {
        let account = self.deps.account_id.clone();
        let symbol = symbol.to_string();
        self.rows(move |rows| {
            Ok(rows
                .list_open_orders(&account)?
                .into_iter()
                .filter(|row| {
                    row.symbol == symbol
                        && row.side == closing_side
                        && row.reject_reason.as_deref() == Some(STOP_CROSSED)
                })
                .collect())
        })
        .await
    }

    /// Records the owner's stop removal on the lost stops of `symbol`'s `side` position. Until the
    /// record commits they stay removable, so a failed removal can be retried.
    async fn record_stop_removal(
        &self,
        symbol: &str,
        side: PositionSide,
        closing_side: OrderSide,
    ) -> Result<(), EngineError> {
        let key = (symbol.to_string(), side);
        let now = self.now();
        self.state().unrecorded_removal.insert(key.clone(), now);
        self.record_lost_stops_removed(symbol, closing_side).await?;
        self.state().unrecorded_removal.remove(&key);
        Ok(())
    }

    /// Marks each fill's stop on `symbol` that never arrived, closing `closing_side`'s position,
    /// as one whose stop the owner has since removed, so a restart does not report those fills
    /// again. The new reason retires only its own row: it is not a close, so it never hides
    /// another fill's failed stop on the pair from the rebuild. Read and written in one
    /// transaction.
    async fn record_lost_stops_removed(
        &self,
        symbol: &str,
        closing_side: OrderSide,
    ) -> Result<(), EngineError> {
        let account = self.deps.account_id.clone();
        let name = self.deps.venue.name();
        let never_arrived = algo_not_arrived(name);
        let removed = lost_stop_removed(name);
        let symbol = symbol.to_string();
        let now = self.now();
        self.rows(move |rows| {
            rows.transaction(&mut || {
                let lost = rows
                    .list_fill_stop_history(
                        &account,
                        FILL_STOP_TAG,
                        &[POSITION_CLOSED, REMOVED],
                        &CLOSED_WITH_POSITION_PREFIXES,
                    )?
                    .into_iter()
                    .filter(|row| {
                        row.symbol == symbol
                            && row.side == closing_side
                            && is_fill_stop(row)
                            && row.status == OrderStatus::Canceled
                            && row.reject_reason.as_deref() == Some(never_arrived.as_str())
                    });
                for mut row in lost {
                    row.reject_reason = Some(removed.clone());
                    row.updated_at = now;
                    rows.save_order(&row)?;
                }
                Ok(())
            })
        })
        .await
    }

    /// The level of a fill's stop on `symbol`, closing `closing_side`'s position, that is not in
    /// force but that this engine sent and that may still arrive or be placed again: one still
    /// awaiting the exchange's answer, or one that never arrived and is not yet decided. A
    /// replacement counts too: never placed a third time, it still leaves its fill reported until
    /// the owner removes it.
    async fn lost_stop_level(
        &self,
        symbol: &str,
        closing_side: OrderSide,
    ) -> Result<Option<String>, EngineError> {
        let account = self.deps.account_id.clone();
        // The whole history since the position's last close, however many orders came after: a
        // removal retried after newer orders must still find its stops.
        let recent = self
            .rows(move |rows| {
                let mut found = rows.list_open_orders(&account)?;
                found.extend(rows.list_fill_stop_history(
                    &account,
                    FILL_STOP_TAG,
                    &[POSITION_CLOSED, REMOVED],
                    &CLOSED_WITH_POSITION_PREFIXES,
                )?);
                Ok(found)
            })
            .await?;
        let never_arrived = algo_not_arrived(self.deps.venue.name());
        let side = match closing_side {
            OrderSide::Sell => PositionSide::Long,
            OrderSide::Buy => PositionSide::Short,
        };
        let state = self.state();
        let key = (symbol.to_string(), side);
        let superseded = state.stop_superseded_at.get(&key).copied();
        let unrecorded = state.unrecorded_removal.get(&key).copied();
        Ok(recent
            .into_iter()
            .filter(|row| {
                row.symbol == symbol
                    && row.side == closing_side
                    && is_fill_stop(row)
                    && row.exchange_order_id.as_deref().is_none_or(str::is_empty)
                    && state.sent_fill_stops.contains(&row.id)
                    && ((!state.not_replaced.contains(&row.id)
                        && superseded.is_none_or(|at| at < row.created_at))
                        // A removal that failed to record leaves its stops removable again.
                        || unrecorded.is_some_and(|at| at >= row.created_at))
                    && match row.status {
                        OrderStatus::Open => !is_deferred(row),
                        OrderStatus::Canceled => {
                            row.reject_reason.as_deref() == Some(never_arrived.as_str())
                        }
                        _ => false,
                    }
            })
            .find_map(|row| row.trigger_price))
    }

    async fn check_protection_position(
        &self,
        position: &PositionView,
        spec: &InstrumentSpecification,
        stop: Option<&str>,
        changed: &impl Fn() -> EngineError,
    ) -> Result<Dec, EngineError> {
        let venue = self.deps.venue.as_ref();
        let position = &position.position;
        let remote = self.deps.venue.positions().await?;
        let (row, side, contracts) =
            super::select_close(venue, &remote, &position.symbol, Some(&position.id))
                .map_err(|_| changed())?;
        let size = dec(&position.quantity)?;
        if !size.eq_value(&contracts.mul(&dec(&spec.venue_contract_value)?)) {
            return Err(changed());
        }
        if let Some(stop) = stop {
            if !stop_precedes_liquidation(stop, row, side)? {
                return Err(EngineError::message(
                    "Stop loss must trigger before liquidation",
                ));
            }
        }
        Ok(contracts)
    }

    async fn check_follow_up_position(
        &self,
        position: &PositionView,
        spec: &InstrumentSpecification,
        changed: &impl Fn() -> EngineError,
    ) -> Result<(), EngineError> {
        if let Err(error) = self
            .check_protection_position(position, spec, None, changed)
            .await
        {
            return Err(self
                .protection_edit_error(&position.position.symbol, error)
                .await);
        }
        Ok(())
    }

    async fn protection_edit_error(&self, symbol: &str, error: EngineError) -> EngineError {
        let confirmed = self.sync_without_deferred_orders().await.is_ok();
        let note = if confirmed {
            String::new()
        } else {
            format!(
                "; current protection not yet confirmed from {}",
                self.deps.venue.name()
            )
        };
        EngineError::ProtectionChange {
            message: format!("{error}{note}"),
            after: confirmed.then(|| Box::new(self.protection_of(symbol))),
        }
    }

    async fn live_target_coverage(
        &self,
        target: &Order,
        contracts: &Dec,
        registry: &Registry,
    ) -> Result<Option<bool>, EngineError> {
        // An uncertain lookup must not be treated as proof that a live target is too small.
        let Some(algo) = self.lookup_algo(&target.id).await? else {
            return Ok(None);
        };
        let (Some(listed), Some(recorded)) = sizes(target, &algo, registry) else {
            return Ok(None);
        };
        Ok(Some(
            live_algo_matches(&algo, Leg::Tp, target)?
                && strict(&algo.tp_order_price) == Some("-1")
                && listed.min(&recorded).gte(contracts),
        ))
    }

    async fn live_fixed_stop_covers(
        &self,
        fixed: &Order,
        contracts: &Dec,
        registry: &Registry,
    ) -> Result<bool, EngineError> {
        let Some(algo) = self.lookup_algo(&fixed.id).await? else {
            return Ok(false);
        };
        Ok(live_algo_matches(&algo, Leg::Sl, fixed)?
            && strict(&algo.sl_order_price) == Some("-1")
            && covers_with_reported_size(fixed, &algo, contracts, registry))
    }

    async fn refresh_matching_position(
        &self,
        snapshot: &mut PositionSnapshot,
        inst_id: &str,
    ) -> Result<bool, EngineError> {
        let venue = self.deps.venue.as_ref();
        let fresh = PositionSnapshot::new(venue, self.deps.venue.positions().await?)?;
        let before = isolated_net_position(venue, &snapshot.open, inst_id);
        let after = isolated_net_position(venue, &fresh.open, inst_id);
        let same = before
            .zip(after)
            .is_some_and(|((before, size), (after, fresh_size))| {
                let side = if size.is_negative() {
                    PositionSide::Short
                } else {
                    PositionSide::Long
                };
                size.eq_value(&fresh_size)
                && super::views::position_id(venue, before, side) == super::views::position_id(venue, after, side)
                // Some system reductions do not change tradeId.
                && before.updated_ms == after.updated_ms
            });
        self.read_positions_into(snapshot, fresh);
        Ok(same)
    }

    async fn check_fixed_stop_coverage(
        &self,
        fixed: &Order,
        position: &PositionView,
        registry: &Registry,
        changed: &impl Fn() -> EngineError,
    ) -> Result<(), EngineError> {
        let spec = registry.get(&position.position.symbol)?;
        let contracts = self
            .check_protection_position(position, spec, fixed.trigger_price.as_deref(), changed)
            .await?;
        // Read size and price together after the position lookup. An unchanged
        // trigger alone does not establish full coverage.
        let algo = self.lookup_algo(&fixed.id).await?.ok_or_else(changed)?;
        if !live_algo_matches(&algo, Leg::Sl, fixed)? {
            return Err(changed());
        }
        if strict(&algo.sl_order_price) != Some("-1") {
            return Err(EngineError::message(
                "The fixed stop loss must be a market order to remove the trailing stop",
            ));
        }
        if !covers_with_reported_size(fixed, &algo, &contracts, registry) {
            return Err(EngineError::message(format!(
                "The fixed stop loss does not cover the entire {} position",
                self.deps.venue.name()
            )));
        }
        self.check_protection_position(position, spec, fixed.trigger_price.as_deref(), changed)
            .await?;
        Ok(())
    }

    async fn deferred_to_retire(
        &self,
        source: &Source,
        reason_of: impl Fn(Leg) -> Option<&'static str> + Send + 'static,
        check_exchange: bool,
    ) -> Result<Vec<(Order, &'static str)>, EngineError> {
        let account = source.account_id.clone();
        let symbol = source.symbol.clone();
        let side = if source.side == PositionSide::Long {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };
        let candidates = self
            .rows(move |rows| {
                let mut candidates = Vec::new();
                for pending in rows
                    .list_open_orders(&account)?
                    .into_iter()
                    .filter(|row| row.symbol == symbol && row.side == side && is_deferred(row))
                {
                    let Some((leg, reason)) =
                        leg_of(&pending).and_then(|leg| Some((leg, reason_of(leg)?)))
                    else {
                        continue;
                    };
                    let Some(parent_id) = deferred_parent_id(&pending, leg) else {
                        continue;
                    };
                    if let Some(parent) = rows.get_order(parent_id)? {
                        candidates.push((pending, parent, reason));
                    }
                }
                Ok(candidates)
            })
            .await?;
        let mut retired = Vec::new();
        for (pending, parent, reason) in candidates {
            let retire = if check_exchange && parent.status == OrderStatus::Open {
                // The current position may already contain some or all of this
                // order. Truly unfilled entries keep their own future take profit.
                let client_id = self.deps.venue.client_order_id(&parent.client_order_id);
                let remote = self
                    .deps
                    .venue
                    .get_order(&parent.symbol, &client_id)
                    .await?;
                let state = remote.as_ref().and_then(|row| strict(&row.state));
                let filled = remote
                    .as_ref()
                    .and_then(|row| truthy(&row.filled_size))
                    .map(dec)
                    .transpose()?;
                matches!(
                    state,
                    Some("partially_filled" | "filled" | "canceled" | "mmp_canceled")
                ) || filled.is_some_and(|size| size.gt(&super::zero()))
                    || dec(&parent.filled_quantity)?.gt(&super::zero())
            } else {
                parent.status != OrderStatus::Open
            };
            if retire {
                retired.push((pending, reason));
            }
        }
        Ok(retired)
    }

    async fn retire_deferred(
        &self,
        retired: Vec<(Order, &'static str)>,
    ) -> Result<bool, EngineError> {
        let changed = !retired.is_empty();
        for (mut pending, reason) in retired {
            self.close_row(&mut pending, reason).await?;
        }
        Ok(changed)
    }

    /// Node's `try` block for one leg: the body, the placement and the saved algoId. A leg the
    /// venue does not hold itself is refused here too, whichever path reached it, so nothing
    /// is sent for it.
    async fn place(&self, row: &mut Order, registry: &Registry) -> Result<(), EngineError> {
        self.place_then(row, registry, |_| {}).await
    }

    /// [`Self::place`], running `before_send` once the body is built and dispatch is allowed,
    /// just before the request goes out, so what it records holds only for a leg actually sent.
    async fn place_then(
        &self,
        row: &mut Order,
        registry: &Registry,
        before_send: impl FnOnce(&Self),
    ) -> Result<(), EngineError> {
        if let Some(refusal) = self.unheld_leg(row) {
            return Err(EngineError::Message(refusal));
        }
        let body = algo_body(row, registry, self.deps.venue.as_ref())?;
        self.check_dispatch()?;
        before_send(self);
        row.exchange_order_id = Some(self.deps.venue.place_algo(body).await?);
        row.updated_at = self.now();
        self.save(row.clone()).await
    }

    /// [`super::refusal::unsupported_protection`] for the one leg `row` places.
    fn unheld_leg(&self, row: &Order) -> Option<String> {
        let leg = leg_of(row)?;
        // A trailing row without a spec is refused by the client before anything is signed, so
        // only its kind matters here.
        let trailing = leg
            .trails()
            .then(|| spec_of(row).map_or(mochi_domain::TrailingKind::Ratio, |spec| spec.kind));
        super::refusal::unsupported_protection(
            self.deps.venue.as_ref(),
            leg == Leg::Sl,
            leg == Leg::Tp,
            trailing,
            matches!(leg, Leg::Stage(_)),
        )
    }

    /// The gate for protection changes. A change that only lowers risk needs no arming, like an
    /// exit. The checks run in Node's order and the texts are Node's, word for word.
    fn protection_refusal(
        &self,
        position: &PositionView,
        before: &Protection,
        target: &Protection,
        context: &Context,
    ) -> Result<Option<String>, EngineError> {
        let symbol = &position.position.symbol;
        let side = position.position.side;
        // Only a leg being placed needs the venue to hold it: removing one is always allowed.
        // Read only for a venue that lacks a kind, so a venue holding all of them (OKX) meets
        // every later check exactly as before.
        let held = self.deps.venue.capabilities().native_protection;
        if !(held.stop_loss
            && held.take_profit
            && held.trailing
            && held.trailing_spread
            && held.trailing_stages)
        {
            let placing = |leg: Leg| -> Result<bool, EngineError> {
                Ok(leg.is_set(target) && !same_leg(leg, before, target)?)
            };
            let trailing = if placing(Leg::Trail)? {
                target.trailing_stop.as_ref().map(|spec| spec.kind)
            } else {
                None
            };
            if let Some(refusal) = super::refusal::unsupported_protection(
                self.deps.venue.as_ref(),
                placing(Leg::Sl)?,
                placing(Leg::Tp)?,
                trailing,
                // Kept ones are not placed again, and each is compared under its own number.
                target
                    .trailing_stages
                    .iter()
                    .any(|s| !before.trailing_stages.contains(s)),
            ) {
                return Ok(Some(refusal));
            }
        }
        let unresolved = context.open_orders.iter().any(|o| {
            &o.symbol == symbol
                && is_leg(o)
                && !is_deferred(o)
                && o.exchange_order_id.as_deref().is_none_or(str::is_empty)
        });
        if unresolved {
            return Ok(Some(format!(
                "PROTECTION_PENDING: an earlier protection change is awaiting confirmation from {}",
                self.deps.venue.name()
            )));
        }
        if !(self.deps.is_armed)()
            && classify_protection_change(side, before, target).map_err(decimal_error)?
                == ProtectionChangeClass::NeedsArmed
        {
            return Ok(Some("NOT_ARMED: this change increases risk".into()));
        }
        let limits = &context.limits;
        let last = match self.market_refusal(symbol, limits)? {
            Ok(last) => last,
            Err(refusal) => return Ok(Some(refusal)),
        };
        if limits.require_stop_loss && before.stop_loss.is_some() && target.stop_loss.is_none() {
            return Ok(Some(
                "LIMIT_STOP_REQUIRED: positions must keep a stop loss".into(),
            ));
        }
        if let Some(refusal) = wrong_side_refusal(side, &last, target)? {
            return Ok(Some(refusal));
        }
        // A kept trailing stop is not re-checked: its activation may rightly be behind the market
        // by now.
        if let Some(spec) = &target.trailing_stop {
            if !same_trailing(before.trailing_stop.as_ref(), Some(spec)).map_err(decimal_error)? {
                let tick = dec(&context.registry.get(symbol)?.price_tick)?;
                let refused = validate_trailing(side, &last, spec, &tick)
                    .map_err(|e| EngineError::Message(e.to_string()))?;
                if let Some(refused) = refused {
                    return Ok(Some(format!("INVALID_PROTECTION: {refused}")));
                }
            }
        }
        for stage in &target.trailing_stages {
            if same_leg(Leg::Stage(stage.stage), before, target)? {
                continue;
            }
            let tick = dec(&context.registry.get(symbol)?.price_tick)?;
            let refused =
                validate_trailing(side, &last, &stage.spec, &tick).map_err(stage_error)?;
            if let Some(refused) = refused {
                return Ok(Some(format!(
                    "INVALID_PROTECTION: stage {}: {refused}",
                    stage.stage
                )));
            }
        }
        Ok(None)
    }

    /// The market checks any placement of protection passes, a protection change or a full-size
    /// cover: a recent healthy sync with a balance, and a fresh quote. Answers the last price, or
    /// the refusal in Node's words.
    fn market_refusal(
        &self,
        symbol: &str,
        limits: &RiskSettings,
    ) -> Result<Result<Dec, String>, EngineError> {
        let healthy = self.healthy();
        let (has_balance, sync_error) = {
            let state = self.state();
            (state.balance.is_some(), state.sync_error.clone())
        };
        if !healthy || !has_balance {
            let why = sync_error
                .unwrap_or_else(|| format!("no recent sync with {}", self.deps.venue.name()));
            return Ok(Err(format!("EXCHANGE_NOT_SYNCED: {why}")));
        }
        let Some(quote) = (self.deps.get_quote)(symbol) else {
            return Ok(Err("NO_MARKET_DATA: no quote".into()));
        };
        let age = (self.now() - quote.ts) as f64 / 1000.0;
        if age > limits.max_quote_age_sec {
            return Ok(Err(format!(
                "MARKET_DATA_STALE: quote is {}s old",
                mochi_domain::jsnum::js_to_fixed(age, 0)
            )));
        }
        Ok(Ok(dec(&quote.last)?))
    }

    /// Cancels the algos behind these rows and marks the rows closed. The cancel answer is not
    /// trusted either way: the next sync sees whether each algo is still pending and cancels it
    /// again if so. `reason` None keeps a row's existing reason.
    pub(super) async fn cancel_rows(
        &self,
        rows: Vec<Order>,
        reason: Option<&'static str>,
    ) -> Result<Option<String>, EngineError> {
        let sent: Vec<VenueCancelAlgo> = rows
            .iter()
            .filter_map(|row| {
                let exchange_algo_id = row.exchange_order_id.clone().filter(|id| !id.is_empty())?;
                Some(VenueCancelAlgo {
                    symbol: row.symbol.clone(),
                    exchange_algo_id,
                })
            })
            .collect();
        let mut failure = None;
        let mut dispatched = HashSet::new();
        let mut retirement = None;
        for batch in sent.chunks(10) {
            if let Err(error) = self.check_dispatch() {
                if dispatched.is_empty() {
                    return Err(error);
                }
                retirement = Some(error);
                break;
            }
            dispatched.extend(batch.iter().map(|item| item.exchange_algo_id.as_str()));
            if let Err(error) = self.deps.venue.cancel_algos(batch.to_vec()).await {
                failure = Some(format!(
                    "Could not cancel an {} algo order: {error}",
                    self.deps.venue.name()
                ));
            }
        }
        let now = self.now();
        let rows: Vec<Order> = rows
            .into_iter()
            // A later batch can still be live when a previously sent batch is reconciled.
            .filter(|row| {
                retirement.is_none()
                    || row
                        .exchange_order_id
                        .as_deref()
                        .is_some_and(|id| dispatched.contains(id))
            })
            .map(|mut row| {
                if row.status == OrderStatus::Open {
                    row.status = OrderStatus::Canceled;
                }
                if let Some(reason) = reason {
                    row.reject_reason = Some(reason.into());
                }
                row.updated_at = now;
                row
            })
            .collect();
        self.rows(move |store| {
            for row in &rows {
                store.save_order(row)?;
            }
            Ok(())
        })
        .await?;
        // Shown with the account status (redacted there). It does not make the account
        // unhealthy: the algo is only an extra reduce-only order, and sync keeps retrying.
        if let Some(failure) = &failure {
            self.state().cancel_error = Some(failure.clone());
        }
        if let Some(error) = retirement {
            return Err(error);
        }
        Ok(failure)
    }

    /// True when the linked stop has resolved the removal or still needs confirmation.
    /// A known loss of coverage leaves the original trailing intent eligible to send.
    async fn resolve_deferred_trailing_removal(
        &self,
        row: &mut Order,
        linked_replacements: &[Order],
        registry: &Registry,
        snapshot: &mut PositionSnapshot,
    ) -> Result<bool, EngineError> {
        let venue = self.deps.venue.as_ref();
        let Some(completion) = linked_replacements.iter().rev().find(|order| {
            order.status == OrderStatus::Open
                && order.symbol == row.symbol
                && order.side == row.side
        }) else {
            return Ok(false);
        };
        if completion
            .exchange_order_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Ok(true);
        }
        let fixed = match leg_of(completion) {
            Some(Leg::Sl) => completion.clone(),
            Some(Leg::Tp) => {
                let Some(confirmed) = self.lookup_algo(&completion.id).await? else {
                    return Ok(true);
                };
                if !live_algo_matches(&confirmed, Leg::Tp, completion)? {
                    return Ok(false);
                }
                // The edit already confirmed a new or retained fixed stop.
                // Recheck its current coverage before retiring the trail.
                let account = row.account_id.clone();
                let symbol = row.symbol.clone();
                let side = row.side;
                let fixed = self
                    .rows(move |rows| {
                        Ok(rows
                            .list_open_orders(&account)?
                            .into_iter()
                            .rev()
                            .find(|order| {
                                order.symbol == symbol
                                    && order.side == side
                                    && leg_of(order) == Some(Leg::Sl)
                                    && order
                                        .exchange_order_id
                                        .as_deref()
                                        .is_some_and(|id| !id.is_empty())
                            }))
                    })
                    .await?;
                let Some(fixed) = fixed else {
                    return Ok(false);
                };
                fixed
            }
            _ => return Ok(false),
        };
        let inst = venue.instrument_id(&row.symbol);
        let side = match fixed.side {
            OrderSide::Buy => PositionSide::Short,
            OrderSide::Sell => PositionSide::Long,
        };
        self.read_positions_into(
            snapshot,
            PositionSnapshot::new(venue, self.deps.venue.positions().await?)?,
        );
        let Some((position, original_size)) = isolated_net_position(venue, &snapshot.open, &inst)
        else {
            return Ok(false);
        };
        if (side == PositionSide::Short) != original_size.is_negative() {
            return Ok(false);
        }
        let original_id = super::views::position_id(venue, position, side);
        let Some(algo) = self.lookup_algo(&fixed.id).await? else {
            return Ok(true);
        };
        if !live_algo_matches(&algo, Leg::Sl, &fixed)? || strict(&algo.sl_order_price) != Some("-1")
        {
            return Ok(false);
        }
        self.read_positions_into(
            snapshot,
            PositionSnapshot::new(venue, self.deps.venue.positions().await?)?,
        );
        let Some((position, signed_size)) = isolated_net_position(venue, &snapshot.open, &inst)
        else {
            return Ok(false);
        };
        if !original_size.eq_value(&signed_size)
            || super::views::position_id(venue, position, side) != original_id
        {
            return Ok(true);
        }
        let contracts = if side == PositionSide::Short {
            signed_size.neg()
        } else {
            signed_size
        };
        let Some(stop) = fixed.trigger_price.as_deref() else {
            return Ok(false);
        };
        if !covers_with_reported_size(&fixed, &algo, &contracts, registry)
            || !stop_precedes_liquidation(stop, position, side)?
        {
            return Ok(false);
        }
        self.close_row(row, REMOVED).await?;
        Ok(true)
    }

    /// The OKX order IDs among `fills` on `inst_id` that belong to this account's own
    /// orders. Every order MochiPrep sends is isolated.
    async fn own_order_ids(
        &self,
        row: &Order,
        inst_id: &str,
        fills: &[VenueFill],
        entry_order_id: &str,
    ) -> Result<HashSet<String>, EngineError> {
        let venue = self.deps.venue.as_ref();
        let mut ids: Vec<String> = fills
            .iter()
            .filter(|fill| {
                strict(&fill.symbol)
                    .map(|id| venue.instrument_id(id))
                    .as_deref()
                    == Some(inst_id)
            })
            .filter_map(|fill| strict(&fill.exchange_order_id))
            .filter(|id| !id.is_empty() && *id != entry_order_id)
            .map(str::to_owned)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut own = HashSet::from([entry_order_id.to_owned()]);
        if ids.is_empty() {
            return Ok(own);
        }
        let account_id = row.account_id.clone();
        let found = self
            .rows(move |rows| Ok(rows.find_orders_by_exchange_ids(&account_id, &ids)?))
            .await?;
        own.extend(
            found
                .into_iter()
                .filter_map(|order| order.exchange_order_id),
        );
        Ok(own)
    }

    async fn reached_exit_parents(
        &self,
        row: &Order,
        inst_id: &str,
        fills: &[VenueFill],
        position: PositionSide,
    ) -> Result<HashMap<String, String>, EngineError> {
        let venue = self.deps.venue.as_ref();
        // The proof below requires a complete page. Only look up IDs from fills
        // that could belong to a reached exit on this instrument and side.
        if fills.len() >= self.deps.venue.recent_fills_page() {
            return Ok(HashMap::new());
        }
        let mut ids: Vec<_> = fills
            .iter()
            .filter(|fill| {
                strict(&fill.symbol)
                    .map(|id| venue.instrument_id(id))
                    .as_deref()
                    == Some(inst_id)
                    && strict(&fill.position_side) == Some("net")
                    && effect_on(fill, position) == Some(FillEffect::Reduced)
            })
            .filter_map(|fill| strict(&fill.exchange_order_id))
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let account_id = row.account_id.clone();
        let symbol = row.symbol.clone();
        let side = row.side;
        self.rows(move |rows| {
            // A confirmed exit can be older than the recent local orders window.
            let orders = rows.find_orders_by_exchange_ids(&account_id, &ids)?;
            Ok(orders
                .into_iter()
                .filter(|order| is_confirmed_reached_exit(order, &symbol, side))
                .filter_map(|order| {
                    let parent = deferred_parent_id(&order, Leg::Tp)?.to_owned();
                    Some((order.exchange_order_id?, parent))
                })
                .collect())
        })
        .await
    }

    async fn awaiting_exit_attribution(
        &self,
        row: &Order,
        mut exchange_ids: Vec<String>,
        client_ids: HashSet<String>,
    ) -> Result<bool, EngineError> {
        if exchange_ids.is_empty() && client_ids.is_empty() {
            return Ok(false);
        }
        exchange_ids.sort_unstable();
        exchange_ids.dedup();
        let account_id = row.account_id.clone();
        let symbol = row.symbol.clone();
        let side = row.side;
        let venue = self.deps.venue.clone();
        self.rows(move |rows| {
            // Retired targets can still fill. Their venue ID is a hash of the
            // local key, so compare it only among eligible recovery candidates.
            if !client_ids.is_empty()
                && rows.any_canceled_order_for_recovery(
                    &account_id,
                    &symbol,
                    side,
                    &reached_exit_unconfirmed(venue.name()),
                    &|order| {
                        is_reached_exit(order)
                            && client_ids.contains(&venue.client_order_id(&order.client_order_id))
                    },
                )?
            {
                return Ok(true);
            }
            // Another engine may have confirmed the exit after our first
            // read and removed it from recovery. Retry attribution next sync.
            Ok(rows
                .find_orders_by_exchange_ids(&account_id, &exchange_ids)?
                .iter()
                .any(|order| is_confirmed_reached_exit(order, &symbol, side)))
        })
        .await
    }

    /// Keeps an entry's exit that this sync just gave up for [`Self::take_dropped_exits`], if a
    /// position on its side is open: it was refused, canceled before it was sent, or never
    /// arrived. One whose entry never filled, or that the owner replaced or removed, is not
    /// missing from anything.
    async fn note_dropped_exit(&self, row: &Order, leg: Option<Leg>, snapshot: &PositionSnapshot) {
        let reason = row.reject_reason.as_deref().unwrap_or_default();
        let reason = match row.status {
            OrderStatus::Rejected => reason,
            OrderStatus::Canceled if reason == algo_not_arrived(self.deps.venue.name()) => reason,
            OrderStatus::Canceled if reason != ENTRY_NOT_FILLED => {
                let Some(reason) = reason.strip_prefix(DEFERRED_CANCELED) else {
                    return;
                };
                reason
            }
            _ => return,
        };
        let exit = match leg {
            Some(Leg::Tp) => ExitLeg::TakeProfit,
            Some(Leg::Trail) => ExitLeg::TrailingStop,
            Some(Leg::Stage(stage)) => ExitLeg::TrailingStage(stage),
            Some(Leg::Sl) | None => return,
        };
        // One set by hand hangs from no entry, and whoever set it was shown the outcome.
        let Some(entry) = leg.and_then(|leg| deferred_parent_id(row, leg)) else {
            return;
        };
        let venue = self.deps.venue.as_ref();
        let inst_id = venue.instrument_id(&row.symbol);
        let Some((_, size)) = isolated_net_position(venue, &snapshot.open, &inst_id) else {
            return;
        };
        let short = size.is_negative();
        if (row.side == OrderSide::Sell) == short {
            return;
        }
        // The outcome is saved already, so a failed read only leaves the price out.
        let entry = entry.to_owned();
        let entry = self.rows(move |rows| Ok(rows.get_order(&entry)?)).await;
        let entry_price = entry.ok().flatten().and_then(|entry| entry.avg_fill_price);
        self.state().dropped_exits.push(DroppedExit {
            symbol: row.symbol.clone(),
            side: if short {
                PositionSide::Short
            } else {
                PositionSide::Long
            },
            entry_price,
            exit,
            reason: reason.to_owned(),
        });
    }

    async fn submit_deferred_protection(
        &self,
        row: &mut Order,
        registry: &Registry,
        snapshot: &mut PositionSnapshot,
    ) -> Result<(), EngineError> {
        let venue = self.deps.venue.as_ref();
        let leg =
            leg_of(row).ok_or_else(|| EngineError::message("Invalid deferred protection leg"))?;
        let parent_id = deferred_parent_id(row, leg)
            .ok_or_else(|| EngineError::message("Invalid deferred protection id"))?
            .to_string();
        let parent = self
            .rows(move |rows| Ok(rows.get_order(&parent_id)?))
            .await?;
        let Some(parent) = parent else {
            return self
                .close_row(row, "Deferred protection canceled: parent missing")
                .await;
        };
        let id = row.id.clone();
        let linked_replacements = self
            .rows(move |rows| Ok(rows.target_replacements(&id)?))
            .await?;
        if leg.trails()
            && self
                .resolve_deferred_trailing_removal(row, &linked_replacements, registry, snapshot)
                .await?
        {
            return Ok(());
        }
        if parent.status == OrderStatus::Open {
            return Ok(());
        }
        if !dec(&parent.filled_quantity)?.gt(&super::zero()) {
            return self.close_row(row, ENTRY_NOT_FILLED).await;
        }
        let attached = venue.capabilities().attached_protection;
        if !attached
            && parent
                .attached_stop_loss
                .as_deref()
                .is_some_and(|p| !p.is_empty())
        {
            // The stop goes first: nothing else is sent while a fill still waits for its stop.
            let id = format!("{}:{}", parent.id, Leg::Sl.tag());
            let stop = self.rows(move |rows| Ok(rows.get_order(&id)?)).await?;
            if stop.is_some_and(|stop| {
                stop.status == OrderStatus::Open
                    && stop.reject_reason.as_deref() == Some(DEFERRED_SL)
            }) {
                return Ok(());
            }
        }
        let inst_id = venue.instrument_id(&row.symbol);
        let waited = self.now().saturating_sub(parent.updated_at);
        let confirming = waited < POSITION_MISSING_MS;
        let context = self.context().await?;
        let replacement = context.open_orders.iter().rev().find(|other| {
            other.symbol == row.symbol
                && other.side == row.side
                && !is_per_fill(other)
                // Trailing legs set by hand replace all that an entry asked for, whatever
                // their numbers.
                && leg_of(other).is_some_and(|o| o == leg || (leg.trails() && o.trails()))
                // Keep the timestamp fallback for orders written before replacement
                // links existed. A later partial fill changes the parent's timestamp.
                && (other.created_at >= parent.updated_at
                    || linked_replacements.iter().any(|linked| linked.id == other.id))
        });
        if let Some(replacement) = replacement {
            if replacement
                .exchange_order_id
                .as_deref()
                .is_none_or(str::is_empty)
            {
                // A manual replacement of unknown outcome must resolve before this intent sends.
                return Ok(());
            }
            if leg != Leg::Tp {
                return self.close_row(row, REPLACED).await;
            }
        }
        let parent_client_id = self.deps.venue.client_order_id(&parent.client_order_id);
        let remote = self
            .deps
            .venue
            .get_order(&row.symbol, &parent_client_id)
            .await?;
        // Only an attached stop can be missing after a partial fill: on an exchange without
        // attached legs each fill's stop is the engine's own, sent before this.
        let needs_replacement_stop = if attached
            && parent.status == OrderStatus::Canceled
            && parent.attached_stop_loss.is_some()
        {
            // Single attached stops also apply to a partial fill when the remainder is
            // canceled. Confirm the fixed stop appeared before placing optional exits.
            let stop = self.lookup_algo(&format!("{}:sl", parent.id)).await?;
            !stop.as_ref().is_some_and(is_alive)
        } else {
            false
        };
        // Read fresh after the parent/stop calls, which may have outlived the earlier snapshot.
        self.read_positions_into(
            snapshot,
            PositionSnapshot::new(venue, self.deps.venue.positions().await?)?,
        );
        let Some((position, signed_size)) = isolated_net_position(venue, &snapshot.open, &inst_id)
        else {
            if confirming {
                return Ok(());
            }
            return self
                .close_row(
                    row,
                    "Deferred protection canceled: entry position is no longer present",
                )
                .await;
        };
        let short = signed_size.is_negative();
        let side = if short {
            PositionSide::Short
        } else {
            PositionSide::Long
        };
        let closes = (row.side == OrderSide::Sell) != short;
        let order_trade = remote
            .as_ref()
            .and_then(|remote| last_trade_id(&remote.trade_id));
        let (Some(entry_trade), Some(position_trade), Some(position_updated_at)) = (
            order_trade,
            position_trade_id(position),
            venue_time(&position.updated_ms),
        ) else {
            if confirming {
                return Ok(());
            }
            return self
                .close_row(
                    row,
                    "Deferred protection canceled: entry fill cannot be confirmed",
                )
                .await;
        };
        if !closes {
            return self
                .close_row(row, "Deferred protection canceled: position changed side")
                .await;
        }
        if position_trade < entry_trade {
            if confirming {
                return Ok(());
            }
            return self
                .close_row(
                    row,
                    "Deferred protection canceled: latest position trade is older than the entry",
                )
                .await;
        }
        let observed = Held {
            side,
            contracts: if short {
                signed_size.neg()
            } else {
                signed_size.clone()
            },
            trade_id: Some(position_trade),
            position_id: super::views::position_id(venue, position, side),
            updated_at: nullish(&position.updated_ms).map(str::to_owned),
        };
        let position_entry = truthy(&position.entry_price).map(str::to_owned);
        if needs_replacement_stop {
            // An SL-only edit may have superseded the attached stop while leaving
            // the entry's deferred exits in place.
            let replacement_stop = context.open_orders.iter().rev().find(|other| {
                other.symbol == row.symbol
                    && other.side == row.side
                    && !is_per_fill(other)
                    && leg_of(other) == Some(Leg::Sl)
                    && other
                        .exchange_order_id
                        .as_deref()
                        .is_some_and(|id| !id.is_empty())
            });
            let mut confirmed = false;
            if let Some((fixed, stop)) = replacement_stop
                .and_then(|fixed| fixed.trigger_price.as_deref().map(|stop| (fixed, stop)))
            {
                let contracts = if short {
                    signed_size.neg()
                } else {
                    signed_size.clone()
                };
                if self
                    .live_fixed_stop_covers(fixed, &contracts, registry)
                    .await?
                {
                    if !self.refresh_matching_position(snapshot, &inst_id).await? {
                        return Ok(());
                    }
                    let (position, _) = isolated_net_position(venue, &snapshot.open, &inst_id)
                        .expect("the fresh position matched");
                    confirmed = stop_precedes_liquidation(stop, position, side)?;
                }
            }
            if !confirmed {
                if confirming {
                    return Ok(());
                }
                let reason = format!(
                    "Deferred protection canceled: {} did not confirm the fixed stop for the partial fill",
                    self.deps.venue.name()
                );
                return self.close_row(row, &reason).await;
            }
        }
        if let Some(replacement) = replacement {
            let contracts = if short {
                signed_size.neg()
            } else {
                signed_size
            };
            if self
                .live_target_coverage(replacement, &contracts, registry)
                .await?
                == Some(true)
                && self.refresh_matching_position(snapshot, &inst_id).await?
            {
                return self.close_row(row, REPLACED).await;
            }
            // Until coverage is known, keep intent pending without sending a
            // second target that could overlap the already accepted replacement.
            return Ok(());
        }
        if leg == Leg::Tp
            && linked_replacements.iter().any(|replacement| {
                replacement
                    .exchange_order_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
            })
        {
            // Acceptance of the replacement superseded this price. A later fill
            // or cancellation of the replacement cannot authorize the old target.
            return Ok(());
        }
        let remote = remote
            .as_ref()
            .expect("the order trade came from a remote order");
        let expected = dec(&parent.filled_quantity)?;
        let contract_value = dec(&registry.get(&row.symbol)?.venue_contract_value)?;
        let expected = expected.div(&contract_value).map_err(decimal_error)?;
        let filled = {
            let Some(order_id) = strict(&remote.exchange_order_id).filter(|id| !id.is_empty())
            else {
                return self
                    .close_row(
                        row,
                        "Deferred protection canceled: entry order ID is missing",
                    )
                    .await;
            };
            let fills = self.deps.venue.recent_fills(&row.symbol).await?;
            let unresolved: HashSet<_> = context
                .open_orders
                .iter()
                .filter(|other| {
                    other.symbol == row.symbol
                        && other.side == row.side
                        && is_reached_exit(other)
                        && other.exchange_order_id.as_deref().is_none_or(str::is_empty)
                })
                .map(|other| self.deps.venue.client_order_id(&other.client_order_id))
                .collect();
            let first_entry_trade = fills
                .iter()
                .filter(|fill| strict(&fill.exchange_order_id) == Some(order_id))
                .filter_map(|fill| last_trade_id(&fill.trade_id))
                .min()
                .unwrap_or(entry_trade);
            // Only a reduction in this entry's interval can make the unanswered exit
            // relevant. Local submission time and exchange fill time can disagree.
            let reached_exit_parents = self
                .reached_exit_parents(row, &inst_id, &fills, side)
                .await?;
            let unattributed_closings = fills.iter().filter(|fill| {
                last_trade_id(&fill.trade_id)
                    .is_some_and(|id| (first_entry_trade..=position_trade).contains(&id))
                    && strict(&fill.symbol)
                        .map(|id| venue.instrument_id(id))
                        .as_deref()
                        == Some(inst_id.as_str())
                    && strict(&fill.position_side) == Some("net")
                    && effect_on(fill, side) == Some(FillEffect::Reduced)
                    && strict(&fill.exchange_order_id)
                        .is_none_or(|id| !reached_exit_parents.contains_key(id))
            });
            let awaiting_active = unattributed_closings.clone().any(|fill| {
                match strict(&fill.client_order_id) {
                    Some(id) if !id.is_empty() => unresolved.contains(id),
                    // Only an active unresolved target can justify waiting on an
                    // anonymous reduction. Retired ones require a matching ID.
                    _ => !unresolved.is_empty(),
                }
            });
            let isolated_orders = self.own_order_ids(row, &inst_id, &fills, order_id).await?;
            let unlisted = fills
                .iter()
                .filter(|fill| strict(&fill.exchange_order_id) == Some(order_id))
                .filter_map(|fill| dec(strict(&fill.fill_size)?).ok())
                .fold(super::zero(), |listed, size| listed.add(&size))
                .lt(&expected);
            let history = PositionHistory {
                venue: self.deps.venue.as_ref(),
                inst_id: &inst_id,
                fills: &fills,
                trade: position_trade,
                updated_at: position_updated_at,
                side,
                contracts: &observed.contracts,
                reached_exit_parents: &reached_exit_parents,
                isolated_orders: &isolated_orders,
            };
            let listed =
                proven_entry_contracts(&history, order_id, &parent.id, entry_trade, &expected);
            // Another order's fill since the entry's first may have closed the position and opened
            // it again, whatever its size is now.
            let first_entry_at = fills
                .iter()
                .filter(|fill| strict(&fill.exchange_order_id) == Some(order_id))
                .filter_map(|fill| venue_time(&fill.fill_ms))
                .min()
                .or_else(|| venue_time(&remote.fill_ms));
            let interrupted = fills
                .iter()
                .filter(|fill| strict(&fill.exchange_order_id) != Some(order_id))
                .any(|fill| match last_trade_id(&fill.trade_id) {
                    Some(id) => (first_entry_trade..=position_trade).contains(&id),
                    None => venue_time(&fill.fill_ms)
                        .zip(first_entry_at)
                        .is_none_or(|(at, first)| at >= first),
                });
            // What the fills do show counts first: only where they settle nothing may the position
            // speak for itself.
            let shown_by_position = listed.is_none()
                && !awaiting_active
                && !interrupted
                && entry_is_the_position(
                    remote,
                    entry_trade,
                    &expected,
                    &observed,
                    position_updated_at,
                );
            let filled = match listed.or_else(|| shown_by_position.then(|| expected.clone())) {
                Some(quantity) if quantity.gt(&super::zero()) => quantity,
                // An unattributed reduction could belong to our own unanswered exit.
                // Let lookup identify it before rejecting another entry's intent.
                _ if awaiting_active => return Ok(()),
                // The position and parent can become visible before the fills endpoint catches up.
                // On a real account that seemed to take it more than ten seconds.
                None if confirming
                    || (unlisted && waited < NEVER_ARRIVED_AFTER_MS)
                    || row.reject_reason.as_deref() == Some(DEFERRED_POSITION_ADJUSTED) =>
                {
                    return Ok(());
                }
                _ => {
                    let exchange_ids = if fills.len() < self.deps.venue.recent_fills_page() {
                        unattributed_closings
                            .clone()
                            .filter_map(|fill| strict(&fill.exchange_order_id))
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let client_ids = unattributed_closings
                        .filter_map(|fill| strict(&fill.client_order_id))
                        .filter(|id| {
                            id.len() == 32
                                && id.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                        .map(str::to_owned)
                        .collect();
                    if self
                        .awaiting_exit_attribution(row, exchange_ids, client_ids)
                        .await?
                    {
                        // A client ID can justify waiting. Only order lookup can
                        // persist the exchange ID used to prove position lifetime.
                        return Ok(());
                    }
                    if unlisted {
                        let reason = format!(
                            "{DEFERRED_CANCELED}{} did not list all of the entry's fills in time",
                            self.deps.venue.name()
                        );
                        return self.close_row(row, &reason).await;
                    }
                    // The type is shown nowhere else, and without it an exchange that types
                    // fills in a way not known here would look like any other mismatch.
                    let unread = fills
                        .iter()
                        .filter(|fill| strict(&fill.exchange_order_id) == Some(order_id))
                        .find(|fill| effect_on(fill, side).is_none())
                        .map(|fill| strict(&fill.sub_type).unwrap_or("none"))
                        .map(|kind| kind.chars().take(16).collect::<String>())
                        .map_or_else(String::new, |kind| format!(" (fill type {kind})"));
                    let reason = format!(
                        "{DEFERRED_CANCELED}entry position lifetime cannot be confirmed{unread}"
                    );
                    return self.close_row(row, &reason).await;
                }
            };
            let explained_by_trade = shown_by_position || history.last_trade_accounts_for_update();
            let known_size = !explained_by_trade
                && self
                    .state()
                    .confirmed_entry_positions
                    .get(&inst_id)
                    .is_some_and(|confirmed| {
                        confirmed.same_position_size(&observed)
                            && confirmed
                                .updated_at
                                .as_deref()
                                .and_then(|at| at.parse::<i64>().ok())
                                .is_some_and(|at| at < position_updated_at)
                    });
            // Liquidation and ADL can leave tradeId unchanged and only reduce size.
            // The same previously confirmed size rules out a later system reduction.
            // A first observation after an adjustment cannot establish that by itself.
            if !explained_by_trade && !known_size {
                if row.reject_reason.as_deref() != Some(DEFERRED_POSITION_ADJUSTED) {
                    row.reject_reason = Some(DEFERRED_POSITION_ADJUSTED.into());
                    row.updated_at = self.now();
                    self.save(row.clone()).await?;
                }
                return Ok(());
            }
            if !self.refresh_matching_position(snapshot, &inst_id).await? {
                return Ok(());
            }
            if explained_by_trade {
                self.state()
                    .confirmed_entry_positions
                    .insert(inst_id.clone(), observed);
            }
            filled
        };
        let unsent = row.clone();
        row.quantity = filled.mul(&contract_value).to_fixed();
        if let Leg::Stage(number) = leg {
            let price = parent.avg_fill_price.clone().or(position_entry);
            let refused = size_stage(row, number, &parent, price, &context.fees, registry)?;
            if let Some(refused) = refused {
                return self.refuse_row(row, refused).await;
            }
        }
        let Some(quote) = (self.deps.get_quote)(&row.symbol) else {
            return Ok(());
        };
        if (self.now() - quote.ts) as f64 / 1000.0 > context.limits.max_quote_age_sec {
            return Ok(());
        }
        let last = dec(&quote.last)?;
        let after_fill = venue_time(&remote.fill_ms).is_some_and(|at| quote.ts > at);
        let reached = |target: &Dec| match side {
            PositionSide::Long => last.gte(target),
            PositionSide::Short => last.lte(target),
        };
        if leg == Leg::Tp {
            let target = dec(row.trigger_price.as_deref().unwrap_or_default())?;
            if reached(&target) {
                // OKX timestamps are in milliseconds. Equality doesn't establish
                // that the ticker price was observed after the last execution.
                if !after_fill {
                    return Ok(());
                }
                return self
                    .submit_reached_target(row, unsent, &inst_id, registry, side, snapshot, leg)
                    .await;
            }
        }
        if let Some(mut spec) = spec_of(row) {
            // This pass already fetched balance/positions/algos successfully. The cached health
            // flag may still be false on restart, so use the fresh quote directly, not last sync.
            if let Some(activation) = spec.activation_price.as_deref() {
                if reached(&dec(activation)?) {
                    if !after_fill {
                        return Ok(());
                    }
                    // OKX starts tracking immediately when no activation price is passed.
                    spec.activation_price = None;
                }
            }
            let tick = dec(&registry.get(&row.symbol)?.price_tick)?;
            if let Some(reason) = validate_trailing(side, &last, &spec, &tick)
                .map_err(|e| EngineError::message(e.to_string()))?
            {
                if matches!(leg, Leg::Stage(_)) {
                    return self.refuse_row(row, reason).await;
                }
                return self
                    .close_row(row, &format!("Deferred protection canceled: {reason}"))
                    .await;
            }
            row.trailing_activation_price = spec.activation_price;
        }
        if let Some(refusal) = self.unheld_leg(row) {
            return self
                .close_row(row, &format!("Deferred protection canceled: {refusal}"))
                .await;
        }
        let body = algo_body(row, registry, self.deps.venue.as_ref())?;
        row.reject_reason = Some(format!(
            "Awaiting confirmation: deferred {} submission started",
            leg.tag()
        ));
        row.created_at = self.now();
        row.updated_at = self.now();
        let _staged = self.stage_order(super::UnsentOrder::new(
            self.deps.venue.as_ref(),
            super::Unsent::Deferred {
                original: Box::new(unsent),
                marker: Box::new(row.clone()),
            },
        ))?;
        self.save(row.clone()).await?;
        if !self
            .recheck_deferred_dispatch(row, snapshot, &inst_id)
            .await?
        {
            return Ok(());
        }
        self.handoff_order(row)?;
        match self.deps.venue.place_algo(body).await {
            Ok(id) => {
                row.exchange_order_id = Some(id);
                row.reject_reason = None;
            }
            // These explicit price refusals mean no algo was accepted. Let the next fresh
            // quote decide whether the target has triggered while the request was in flight.
            Err(VenueError::Rejection {
                kind: Some(RejectKind::TriggerWouldFireNow),
                ..
            }) if leg == Leg::Tp => {
                row.reject_reason = Some(DEFERRED_TP.into());
            }
            Err(rejection @ VenueError::Rejection { .. }) => {
                row.status = OrderStatus::Rejected;
                row.reject_reason = Some(rejection.to_string());
            }
            Err(error) => {
                row.reject_reason = Some(format!("Awaiting confirmation: {error}"));
            }
        }
        self.save(row.clone()).await
    }

    /// Sends a stop for the part of `parent` that filled since its last one, on an exchange that
    /// takes no attached legs: what OKX does itself with an attached stop. Called as soon as an
    /// entry's outcome shows a fill, and by every sync while its stop is pending, so a limit
    /// entry filling over several syncs gets a stop per fill; sync's cover merges them.
    pub(super) async fn place_fill_stops(
        &self,
        parent: &Order,
        registry: &Registry,
    ) -> Result<(), EngineError> {
        if self.deps.venue.capabilities().attached_protection || parent.reduce_only {
            return Ok(());
        }
        let id = format!("{}:{}", parent.id, Leg::Sl.tag());
        let pending = self.rows(move |rows| Ok(rows.get_order(&id)?)).await?;
        let Some(mut pending) = pending.filter(|row| {
            row.status == OrderStatus::Open && row.reject_reason.as_deref() == Some(DEFERRED_SL)
        }) else {
            return Ok(());
        };
        self.send_fill_stops(&mut pending, parent, registry).await
    }

    /// A deferred stop row met by sync: an entry's pending stop, or a fill's stop the exchange
    /// refused as already crossed.
    async fn submit_deferred_stop(
        &self,
        row: &mut Order,
        registry: &Registry,
        snapshot: &mut PositionSnapshot,
        writes: VenueWrites,
    ) -> Result<(), EngineError> {
        if row.reject_reason.as_deref() == Some(STOP_CROSSED) {
            // Before the fresh-quote gate: an exchange with no position identity (Binance) cannot
            // tell a position reopened on the same side from this one, so the stop is dropped on
            // the pass that sees its position gone, not after a later quote has let its market
            // exit reach the new position.
            if let Some((reason, seen)) = self.crossed_position_gone(row, snapshot) {
                return self.close_row_at(row, reason, seen).await;
            }
            if !writes.submit_deferred() {
                return Ok(());
            }
            return self.resolve_crossed_stop(row, registry, snapshot).await;
        }
        let parent_id = deferred_parent_id(row, Leg::Sl)
            .ok_or_else(|| EngineError::message("Invalid deferred protection id"))?
            .to_string();
        let parent = self
            .rows(move |rows| Ok(rows.get_order(&parent_id)?))
            .await?;
        let Some(parent) = parent else {
            return self
                .close_row(row, "Deferred protection canceled: parent missing")
                .await;
        };
        self.send_fill_stops(row, &parent, registry).await
    }

    /// `pending` is `parent`'s [`DEFERRED_SL`] row. The new stop's row and the coverage it adds
    /// are written together before anything is sent, so the stop is sent at most once: an
    /// unknown outcome is resolved by lookup on a later sync, like any other row.
    async fn send_fill_stops(
        &self,
        pending: &mut Order,
        parent: &Order,
        registry: &Registry,
    ) -> Result<(), EngineError> {
        let filled = dec(&parent.filled_quantity)?;
        let covered = dec(&pending.filled_quantity)?;
        let done = parent.status != OrderStatus::Open;
        let now = self.now();
        let mut stop = None;
        let part = filled.sub(&covered);
        if part.gt(&super::zero()) {
            let source = Source {
                account_id: parent.account_id.clone(),
                symbol: parent.symbol.clone(),
                side: match parent.side {
                    OrderSide::Buy => PositionSide::Long,
                    OrderSide::Sell => PositionSide::Short,
                },
                quantity: part.to_fixed(),
                leverage: parent.leverage,
                agent_id: parent.agent_id.clone(),
                decision_id: parent.decision_id.clone(),
            };
            let level = Protection {
                trailing_stages: Vec::new(),
                stop_loss: pending.trigger_price.clone(),
                take_profit: None,
                trailing_stop: None,
            };
            let id = format!(
                "{}{FILL_STOP_TAG}{}:{}",
                parent.id,
                (self.deps.new_id)("stop"),
                Leg::Sl.tag()
            );
            let row = protection_row(id, &source, Leg::Sl, &level, now);
            // Fills come in whole lots; a part below one could not be held anyway.
            if to_contracts(&row, registry)?.gt(&super::zero()) {
                stop = Some(row);
            }
        }
        if stop.is_none() && !done {
            return Ok(());
        }
        let mut updated = pending.clone();
        updated.updated_at = now;
        if stop.is_some() {
            updated.filled_quantity = filled.to_fixed();
        }
        if done {
            updated.status = OrderStatus::Canceled;
            updated.reject_reason = Some(if filled.gt(&super::zero()) {
                FILL_STOPS_SENT.into()
            } else {
                ENTRY_NOT_FILLED.into()
            });
        }
        // Nothing is written for a session that may no longer send.
        self.check_dispatch()?;
        // Staged before the write: a retirement from here until the stop is handed off leaves
        // the runtime this proof that it never left, to record so and give the fill back to the
        // pending stop. The retired session's own store writes are refused.
        let _staged = stop
            .as_ref()
            .map(|stop| {
                self.stage_order(super::UnsentOrder::new(
                    self.deps.venue.as_ref(),
                    super::Unsent::FillStop {
                        written: Box::new(updated.clone()),
                        prior: Box::new(pending.clone()),
                        stop: Box::new(stop.clone()),
                    },
                ))
            })
            .transpose()?;
        let (observed, written, inserted) = (pending.clone(), updated.clone(), stop.clone());
        let current = self
            .rows(move |rows| {
                let mut current = None;
                rows.transaction(&mut || {
                    current = rows.get_order(&written.id)?;
                    if current.as_ref() == Some(&observed) {
                        if let Some(stop) = &inserted {
                            rows.insert_order(stop)?;
                        }
                        rows.save_order(&written)?;
                    }
                    Ok(())
                })?;
                Ok(current)
            })
            .await?;
        if current.as_ref() != Some(&*pending) {
            // Another session moved this row first, and owns whatever it sent.
            if let Some(current) = current {
                *pending = current;
            }
            return Ok(());
        }
        *pending = updated;
        let Some(mut stop) = stop else {
            return Ok(());
        };
        self.send_stop(&mut stop, registry).await
    }

    /// Sends one stop row already written to the store, and records the answer. A stop the
    /// exchange refused as already crossed becomes [`STOP_CROSSED`]; any other refusal is final,
    /// and an unknown outcome is only ever looked up.
    async fn send_stop(&self, row: &mut Order, registry: &Registry) -> Result<(), EngineError> {
        if let Some(refusal) = self.unheld_leg(row) {
            return self.reject_stop(row, refusal).await;
        }
        let body = match algo_body(row, registry, self.deps.venue.as_ref()) {
            Ok(body) => body,
            Err(error) => return self.reject_stop(row, error.to_string()).await,
        };
        self.handoff_algo(&row.id)?;
        if is_fill_stop(row) {
            let inst_id = self.deps.venue.instrument_id(&row.symbol);
            let mut state = self.state();
            state.sent_fill_stops.insert(row.id.clone());
            state.fill_stop_inst_ids.insert(inst_id);
        }
        match self.deps.venue.place_algo(body).await {
            Ok(id) => {
                row.exchange_order_id = Some(id);
                row.reject_reason = None;
            }
            Err(VenueError::Rejection {
                kind: Some(RejectKind::TriggerWouldFireNow),
                ..
            }) => {
                // Reported at once: until a fresh quote decides, the fill has no exchange-held
                // stop, and a quote feed that stops would otherwise leave that unsaid.
                self.mark_unprotected(row, crossed_refused(self.deps.venue.name()));
                row.reject_reason = Some(STOP_CROSSED.into());
                // Counted from the next sync's first position read on, failed syncs included.
                let inst_id = self.deps.venue.instrument_id(&row.symbol);
                self.state()
                    .crossed_absence
                    .entry(row.id.clone())
                    .or_insert_with(|| CrossedAbsence::of(row, inst_id));
            }
            Err(rejection @ VenueError::Rejection { .. }) => {
                return self.reject_stop(row, rejection.to_string()).await;
            }
            Err(error) => row.reject_reason = Some(format!("Awaiting confirmation: {error}")),
        }
        row.updated_at = self.now();
        self.save(row.clone()).await
    }

    async fn reject_stop(&self, row: &mut Order, reason: String) -> Result<(), EngineError> {
        self.mark_unprotected(
            row,
            format!(
                "{} refused the stop loss for a fill: {reason}",
                self.deps.venue.name()
            ),
        );
        row.status = OrderStatus::Rejected;
        row.reject_reason = Some(reason);
        row.updated_at = self.now();
        self.save(row.clone()).await
    }

    /// The owner's one exception to never resending (2026-12-04). A fill's stop this engine
    /// sent, which two lookups by its client id, the second at least
    /// [`FILL_STOP_REPLACE_AFTER_MS`] after the first, find the exchange has no record of, is
    /// placed once more under a new id: by then a request signed for the old id can no longer be
    /// accepted, so the two cannot both come into force. Never after a failed lookup (its error
    /// fails the sync and records nothing), never for a row an earlier engine sent (its request
    /// may still be in flight), never for a row already placed again, and never once a pass has
    /// seen its position gone since the stop was written: the position held now may be another.
    /// Gone means on the other side at any time after the write, or absent
    /// [`POSITION_MISSING_MS`] or more after it, as a list may lag behind the fill; both are seen
    /// on syncs, and the position is read once more just before the stop is sent. Every placement passes `pre_trade_refusal`, which lets a reduce-only stop
    /// through while disarmed.
    ///
    /// Returns the symbols it sent a stop on: that stop is not among this pass's rows, so the
    /// pass sends no cover over them.
    async fn replace_lost_fill_stops(
        &self,
        rows: &[Order],
        alive: &[(usize, VenueAlgo)],
        registry: &Registry,
    ) -> Result<HashSet<String>, EngineError> {
        let venue = self.deps.venue.as_ref();
        let name = venue.name();
        let never_arrived = algo_not_arrived(name);
        let mut sent = HashSet::new();
        let candidates: Vec<Order> = {
            let mut state = self.state();
            let candidates: Vec<Order> = rows
                .iter()
                .filter(|row| {
                    is_fill_stop(row)
                        && row.status == OrderStatus::Canceled
                        && row.reject_reason.as_deref() == Some(never_arrived.as_str())
                        && row.exchange_order_id.as_deref().is_none_or(str::is_empty)
                        && !row.id.contains(PLACED_AGAIN_TAG)
                        && state.sent_fill_stops.contains(&row.id)
                        && !state.not_replaced.contains(&row.id)
                })
                .cloned()
                .collect();
            // Only an open row still being looked up, or a candidate, needs its first miss.
            state.not_found_at.retain(|id, _| {
                candidates.iter().any(|row| row.id == *id)
                    || rows
                        .iter()
                        .any(|row| row.id == *id && row.status == OrderStatus::Open)
            });
            candidates
        };
        for row in candidates {
            let side = match row.side {
                OrderSide::Sell => PositionSide::Long,
                OrderSide::Buy => PositionSide::Short,
            };
            // A stop change or removal since this stop was written decides the level now.
            let superseded = self
                .state()
                .stop_superseded_at
                .get(&(row.symbol.clone(), side))
                .is_some_and(|at| *at >= row.created_at);
            let inst_id = venue.instrument_id(&row.symbol);
            let key = (inst_id.clone(), side);
            // Checked before the lookup: a stop that can never be placed again must not fail the
            // sync while its lookup does.
            let seen_closed = {
                let state = self.state();
                state
                    .absent_at
                    .get(&key)
                    .is_some_and(|seen| *seen >= row.created_at + POSITION_MISSING_MS)
                    || state
                        .turned_at
                        .get(&key)
                        .is_some_and(|seen| *seen >= row.created_at)
            };
            if superseded || seen_closed {
                let mut state = self.state();
                state.not_found_at.remove(&row.id);
                state.not_replaced.insert(row.id.clone());
                continue;
            }
            if self.lookup_algo(&row.id).await?.is_some() {
                // It arrived after all, so it is never placed again; the strays pass decides
                // whether it still guards anything.
                let mut state = self.state();
                state.not_found_at.remove(&row.id);
                state.not_replaced.insert(row.id.clone());
                continue;
            }
            let now = self.now();
            let first = *self
                .state()
                .not_found_at
                .entry(row.id.clone())
                .or_insert(now);
            if now - first < FILL_STOP_REPLACE_AFTER_MS {
                continue;
            }
            let entry = row.id.split_once(FILL_STOP_TAG).map(|(entry, _)| entry);
            let Some(entry) = entry else {
                self.state().not_replaced.insert(row.id.clone());
                continue;
            };
            let source = Source {
                account_id: row.account_id.clone(),
                symbol: row.symbol.clone(),
                side,
                quantity: row.quantity.clone(),
                leverage: row.leverage,
                agent_id: row.agent_id.clone(),
                decision_id: row.decision_id.clone(),
            };
            let level = Protection {
                trailing_stages: Vec::new(),
                stop_loss: row.trigger_price.clone(),
                take_profit: None,
                trailing_stop: None,
            };
            let id = format!(
                "{entry}{FILL_STOP_TAG}{}{PLACED_AGAIN_TAG}:{}",
                (self.deps.new_id)("stop"),
                Leg::Sl.tag()
            );
            let mut stop = protection_row(id, &source, Leg::Sl, &level, now);
            let prepared = self
                .prepare(&stop.account_id, &stop.client_order_id)
                .await?;
            // Read again: the pass's positions predate the lookups above, and the position may
            // have closed since. This narrows the gap; with no position identity, a close and
            // reopen between two reads still goes unseen.
            let fresh = PositionSnapshot::new(venue, venue.positions().await?)?;
            // What it shows counts for every lost stop after this one in the pass too.
            self.observe_fill_stop_positions(rows, &fresh, self.now());
            let position = fresh.held.get(&inst_id);
            let held = position.map(|held| held.side);
            // A whole-position stop written since (a cover) that is at least the size of the
            // position just read already guards this fill: placing the lost stop again would
            // only add another reduce-only order beside it. Only this pass waits: a list that
            // lags behind a fill may show a position smaller than the one the cover must guard,
            // so a later pass checks again. Live as this pass read it, by both its recorded size
            // and the one the exchange reports.
            let covered = position
                .filter(|held| held.side == side)
                .is_some_and(|held| {
                    alive.iter().any(|(i, algo)| {
                        let other = &rows[*i];
                        other.symbol == row.symbol
                            && other.side == row.side
                            && leg_of(other) == Some(Leg::Sl)
                            && !is_per_fill(other)
                            && other.created_at >= row.created_at
                            && covers_with_reported_size(other, algo, &held.contracts, registry)
                    })
                });
            if covered {
                continue;
            }
            // The stop is reduce-only, so `pre_trade_refusal` checks nothing but that position:
            // no arming, sync health, quote or limit, which a later pass could change. Its one
            // refusal, no position on the side this stop closes, is the position seen gone or
            // turned, which forfeits the stop for good as above.
            if held != Some(side) || self.pre_trade_refusal(&stop, held, &prepared)?.is_some() {
                self.state().not_replaced.insert(row.id.clone());
                continue;
            }
            let mut retired = row.clone();
            retired.reject_reason = Some(stop_placed_again(name));
            retired.updated_at = now;
            // Nothing is written for a session that may no longer send.
            self.check_dispatch()?;
            // Staged before the write: a retirement from here until the stop is handed off leaves
            // the runtime this proof that it never left, to record so and put the old row back
            // as never arrived. The retired session's own store writes are refused.
            let _staged = self.stage_order(super::UnsentOrder::new(
                venue,
                super::Unsent::FillStop {
                    written: Box::new(retired.clone()),
                    prior: Box::new(row.clone()),
                    stop: Box::new(stop.clone()),
                },
            ))?;
            let (observed, inserted) = (row.clone(), stop.clone());
            let written = self
                .rows(move |rows| {
                    let mut written = false;
                    rows.transaction(&mut || {
                        written = rows.get_order(&observed.id)?.as_ref() == Some(&observed);
                        if written {
                            rows.insert_order(&inserted)?;
                            rows.save_order(&retired)?;
                        }
                        Ok(())
                    })?;
                    Ok(written)
                })
                .await?;
            if !written {
                // Another session moved the row first, and owns whatever it does with it.
                let mut state = self.state();
                state.not_found_at.remove(&row.id);
                state.not_replaced.insert(row.id.clone());
                continue;
            }
            self.state().not_found_at.remove(&row.id);
            sent.insert(stop.symbol.clone());
            self.send_stop(&mut stop, registry).await?;
        }
        Ok(sent)
    }

    /// Records, for every position `snapshot` holds, that its other side was seen turned, and for
    /// every instId with a fill's stop this engine knows, each side seen without a position (see
    /// `replace_lost_fill_stops`). Needs no rows, so a sync records it before any other read can
    /// fail.
    pub(super) fn observe_positions(&self, snapshot: &PositionSnapshot, at: i64) {
        let mut state = self.state();
        for (inst_id, held) in &snapshot.held {
            let other = match held.side {
                PositionSide::Long => PositionSide::Short,
                PositionSide::Short => PositionSide::Long,
            };
            state.turned_at.insert((inst_id.clone(), other), at);
        }
        let watched: Vec<String> = state.fill_stop_inst_ids.iter().cloned().collect();
        for inst_id in watched {
            let held = snapshot.held.get(&inst_id).map(|held| held.side);
            for side in [PositionSide::Long, PositionSide::Short] {
                if held != Some(side) {
                    state.absent_at.insert((inst_id.clone(), side), at);
                }
            }
        }
        for watch in state.crossed_absence.values_mut() {
            let held = snapshot.held.get(&watch.inst_id).map(|held| held.side);
            watch.count(held == Some(watch.side), at);
        }
    }

    /// Records, per instId and position side of every fill's stop row read, whether this pass
    /// saw no position on that side and whether it saw one on the other side (see
    /// `replace_lost_fill_stops`).
    fn observe_fill_stop_positions(&self, rows: &[Order], snapshot: &PositionSnapshot, at: i64) {
        let venue = self.deps.venue.as_ref();
        let mut inst_ids: Vec<String> = rows
            .iter()
            .filter(|row| is_fill_stop_id(row))
            .map(|row| venue.instrument_id(&row.symbol))
            .collect();
        inst_ids.sort();
        inst_ids.dedup();
        let mut state = self.state();
        let waiting: Vec<&Order> = rows
            .iter()
            .filter(|row| {
                is_fill_stop_id(row)
                    && row.status == OrderStatus::Open
                    && row.reject_reason.as_deref() == Some(STOP_CROSSED)
            })
            .collect();
        // The rows read hold every open order, so a tracker whose stop is not among them waits
        // no more: placed again, retired, or turned into a market exit (no longer a leg row).
        state
            .crossed_absence
            .retain(|id, _| waiting.iter().any(|row| row.id == *id));
        for row in waiting {
            let inst_id = venue.instrument_id(&row.symbol);
            let held = snapshot.held.get(&inst_id).map(|held| held.side);
            match state.crossed_absence.get_mut(&row.id) {
                // Any read that sees the side held starts the count again; a miss counts once a
                // sync, from its first position read.
                Some(watch) => {
                    if held == Some(watch.side) {
                        watch.count(true, at);
                    }
                }
                // First read since this engine started (a stop stored before a restart): the
                // sync's first position read could not count it, so this read, the same one,
                // does.
                None => {
                    let mut watch = CrossedAbsence::of(row, inst_id);
                    watch.count(held == Some(watch.side), at);
                    state.crossed_absence.insert(row.id.clone(), watch);
                }
            }
        }
        for inst_id in inst_ids {
            state.fill_stop_inst_ids.insert(inst_id.clone());
            let held = snapshot.held.get(&inst_id).map(|held| held.side);
            for side in [PositionSide::Long, PositionSide::Short] {
                if held != Some(side) {
                    state.absent_at.insert((inst_id.clone(), side), at);
                }
                if held.is_some_and(|held| held != side) {
                    state.turned_at.insert((inst_id.clone(), side), at);
                }
            }
        }
    }

    /// Takes `fresh` as `snapshot`'s positions. A side it shows held starts a crossed stop's
    /// absence count again, as every read that sees the position must.
    fn read_positions_into(&self, snapshot: &mut PositionSnapshot, fresh: PositionSnapshot) {
        {
            let mut state = self.state();
            for watch in state.crossed_absence.values_mut() {
                if fresh.held.get(&watch.inst_id).map(|held| held.side) == Some(watch.side) {
                    watch.count(true, 0);
                }
            }
        }
        snapshot.update_positions(fresh);
    }

    /// Records that `row`, a fill's stop, does not guard its fill. Only an exchange without
    /// attached legs has such rows.
    pub(super) fn mark_unprotected(&self, row: &Order, reason: String) {
        if self.deps.venue.capabilities().attached_protection {
            return;
        }
        let side = match row.side {
            OrderSide::Sell => PositionSide::Long,
            OrderSide::Buy => PositionSide::Short,
        };
        let now = self.now();
        let mut state = self.state();
        let since = state
            .unprotected
            .get(&row.symbol)
            .filter(|known| known.side == side)
            .map_or(now, |known| known.since);
        state.unprotected.insert(
            row.symbol.clone(),
            UnprotectedFill {
                symbol: row.symbol.clone(),
                side,
                reason,
                since,
            },
        );
    }

    /// The records `mark_unprotected` keeps live only in memory, rebuilt from the stored rows by
    /// each new engine, so a restart does not hide a position its stops never reached. Read
    /// only: it sends nothing.
    ///
    /// A fill's failed stop counts while a position on its side is held and nothing stored says
    /// a position on that side closed after the stop was written; positions carry no opening
    /// time to bound it more tightly. A position the first reads leave out may be a lagging
    /// list, so its symbol and side stay pending, and the rebuild runs again on each sync,
    /// until the position is seen (and rebuilt) or is missing on two syncs and for
    /// POSITION_MISSING_MS since the first miss, as `position_gone` reads it. The coverage
    /// check that follows clears any position the live stops fully guard.
    ///
    /// The rows come from `list_fill_stop_history`: every fill stop written since its pair's
    /// position last closed, however old, not a window of the newest rows.
    ///
    /// A connection candidate's read-only pass (`registered` false) does not rebuild: the active
    /// session may still change the rows (finalize a proof of non-dispatch that puts a fill's
    /// stop back as never arrived, or record a removal), and a record rebuilt from them before
    /// would outlive the change. The first registered sync rebuilds instead.
    async fn rebuild_unprotected(
        &self,
        held: &HashMap<String, Held>,
        at: i64,
        registered: bool,
    ) -> Result<(), EngineError> {
        if !registered {
            return Ok(());
        }
        let venue = self.deps.venue.as_ref();
        let account_id = self.deps.account_id.clone();
        let recent = self
            .rows(move |rows| {
                Ok(rows.list_fill_stop_history(
                    &account_id,
                    FILL_STOP_TAG,
                    &[POSITION_CLOSED, REMOVED],
                    &CLOSED_WITH_POSITION_PREFIXES,
                )?)
            })
            .await?;
        // What the read-only passes reported is rebuilt from these rows from here on.
        self.state().unprotected_set_aside = None;
        let name = venue.name();
        let never_arrived = algo_not_arrived(name);
        let unsent = EngineError::SessionRetired.to_string();
        let gone = format!("Gone from {name}");
        // Only a stop loss row retires with its position. Other legs are removed alone, and a
        // leg gone from the pending list may simply have vanished, so neither says it closed.
        // A stop loss the owner removed counts too: nothing is missing once the stop is gone.
        let closed_with_position = |reason: &str| {
            [POSITION_CLOSED, REMOVED].contains(&reason)
                || CLOSED_WITH_POSITION_PREFIXES
                    .iter()
                    .any(|prefix| reason.starts_with(prefix))
        };
        let mut closed: HashMap<(String, bool), i64> = HashMap::new();
        for row in recent.iter().filter(|row| leg_of(row) == Some(Leg::Sl)) {
            if row.status == OrderStatus::Canceled
                && row
                    .reject_reason
                    .as_deref()
                    .is_some_and(closed_with_position)
            {
                let latest = closed
                    .entry((row.symbol.clone(), row.side == OrderSide::Sell))
                    .or_insert(i64::MIN);
                *latest = (*latest).max(row.updated_at);
            }
        }
        let mut found: Vec<((String, bool), UnprotectedFill)> = Vec::new();
        for row in recent.iter().filter(|row| is_fill_stop_id(row)) {
            let key = (row.symbol.clone(), row.side == OrderSide::Sell);
            if closed.get(&key).is_some_and(|at| *at >= row.created_at) {
                continue;
            }
            let why = row.reject_reason.clone().unwrap_or_default();
            let reason = match row.status {
                // Written back unsent when its session retired; the fill waits for a new stop.
                OrderStatus::Rejected if why == unsent => continue,
                // A crossed stop turned into a market exit that was refused.
                OrderStatus::Rejected if row.order_type == OrderType::Market => {
                    format!("The exit for a stop loss already crossed was not sent: {why}")
                }
                OrderStatus::Rejected => format!("{name} refused the stop loss for a fill: {why}"),
                // Refused as crossed and still waiting for a fresh quote to decide.
                OrderStatus::Open if why == STOP_CROSSED => crossed_refused(name),
                OrderStatus::Canceled if why == never_arrived => {
                    format!("The stop loss for a fill never reached {name}")
                }
                // Gone from the exchange after it was placed: canceled there, or triggered. A
                // position its other stops still guard is cleared by the coverage check.
                OrderStatus::Canceled if why == gone => stop_gone(name),
                // Never arrived, and placed again under a new id: that row speaks for the fill.
                OrderStatus::Canceled if why == stop_placed_again(name) => continue,
                // Never arrived, and the owner has since removed the stop. Not a close: other
                // fills' failed stops on the pair still count.
                OrderStatus::Canceled if why == lost_stop_removed(name) => continue,
                // A stop placed again whose answer is not known yet: the fill stays reported, as
                // it was before the restart, until a stop is seen guarding it.
                OrderStatus::Open
                    if row.id.contains(PLACED_AGAIN_TAG)
                        && row.exchange_order_id.as_deref().is_none_or(str::is_empty) =>
                {
                    format!("The stop loss for a fill never reached {name}")
                }
                // Retired by a stop change or a close: not a stop that never worked.
                OrderStatus::Canceled if why == REPLACED || closed_with_position(&why) => continue,
                // Any other cancel is a crossed stop whose exit was refused or never sent.
                OrderStatus::Canceled => {
                    format!("The exit for a stop loss already crossed was not sent: {why}")
                }
                _ => continue,
            };
            let side = if key.1 {
                PositionSide::Long
            } else {
                PositionSide::Short
            };
            found.push((
                key,
                UnprotectedFill {
                    symbol: row.symbol.clone(),
                    side,
                    reason,
                    since: row.updated_at,
                },
            ));
        }
        // Newest first per symbol, as a live mark would have left it; `since` is the oldest.
        found.sort_by_key(|(_, record)| std::cmp::Reverse(record.since));
        let mut keys: Vec<(String, bool)> = found.iter().map(|(key, _)| key.clone()).collect();
        keys.sort();
        keys.dedup();
        let mut state = self.state();
        // A candidate that left the read rows (since closed, or no longer failed) is never
        // visited again: its miss would otherwise keep the rebuild running on every sync.
        state.rebuild_misses.retain(|key, _| keys.contains(key));
        for key in keys {
            if state.rebuild_settled.contains(&key) {
                continue;
            }
            let side = if key.1 {
                PositionSide::Long
            } else {
                PositionSide::Short
            };
            match held.get(&venue.instrument_id(&key.0)) {
                Some(position) if position.side == side => {
                    for (_, record) in found.iter().filter(|(k, _)| *k == key) {
                        let kept = state
                            .unprotected
                            .entry(record.symbol.clone())
                            .or_insert_with(|| record.clone());
                        if kept.side == side {
                            kept.since = kept.since.min(record.since);
                        }
                    }
                    state.rebuild_misses.remove(&key);
                    state.rebuild_settled.insert(key);
                }
                // Turned side: the position these stops were for is gone.
                Some(_) => {
                    state.rebuild_misses.remove(&key);
                    state.rebuild_settled.insert(key);
                }
                None => {
                    let miss = state.rebuild_misses.entry(key.clone()).or_insert(Miss {
                        count: 0,
                        since: at,
                    });
                    miss.count += 1;
                    if miss.count >= 2 && at - miss.since >= POSITION_MISSING_MS {
                        state.rebuild_misses.remove(&key);
                        state.rebuild_settled.insert(key);
                    }
                }
            }
        }
        if state.rebuild_misses.is_empty() {
            state.unprotected_rebuilt = true;
            state.rebuild_settled.clear();
        }
        Ok(())
    }

    /// Open positions whose fill has no working exchange-held stop because its stop could not
    /// be placed (see [`UnprotectedFill`]), by symbol. Empty on an exchange with attached legs.
    pub fn unprotected_fills(&self) -> Vec<UnprotectedFill> {
        let mut found: Vec<_> = self.state().unprotected.values().cloned().collect();
        found.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        found
    }

    /// Why a crossed stop no longer has its position, and when that was seen: read from this
    /// pass's positions, and from what earlier syncs saw, failed ones included, with no venue
    /// read. A missing position counts only once two syncs in a row, both after the stop was
    /// written, have missed it, the second at least [`POSITION_MISSING_MS`] after the first: one
    /// list that lags behind a fill must not drop the stop, as dropping it leaves the fill unguarded
    /// and unreported. A turn counts at once, as a list never shows the wrong side. The stop is
    /// retired as of when that was seen: as a close, it hides from the rebuild only the fill
    /// stops written before it, never those of a position reopened since.
    fn crossed_position_gone(
        &self,
        row: &Order,
        snapshot: &PositionSnapshot,
    ) -> Option<(&'static str, i64)> {
        let venue = self.deps.venue.as_ref();
        let inst_id = venue.instrument_id(&row.symbol);
        let now = self.now();
        // A position seen gone or turned since the stop was written, by any pass, may have
        // reopened on the same side since: this pass alone would take it for the stop's own.
        let key = (
            inst_id.clone(),
            if row.side == OrderSide::Sell {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
        );
        {
            let state = self.state();
            if let Some(seen) = state
                .turned_at
                .get(&key)
                .copied()
                .filter(|seen| *seen >= row.created_at)
            {
                return Some(("Stop loss canceled: position changed side", seen));
            }
            // Counted from each sync's first position read, this pass's included, and only from
            // after the stop was written: misses while the pair was flat before this fill say
            // nothing about the position the fill opened.
            if let Some(since) = state
                .crossed_absence
                .get(&row.id)
                .and_then(|watch| watch.gone)
            {
                return Some((
                    "Stop loss canceled: the position is no longer present",
                    since,
                ));
            }
        }
        // Gone from this list alone waits for the next sync: it may lag behind the fill.
        let (_, signed_size) = isolated_net_position(venue, &snapshot.open, &inst_id)?;
        let side = if signed_size.is_negative() {
            PositionSide::Short
        } else {
            PositionSide::Long
        };
        ((row.side == OrderSide::Sell) != (side == PositionSide::Long))
            .then_some(("Stop loss canceled: position changed side", now))
    }

    /// A fill's stop the exchange refused as already crossed. The quote it was refused against
    /// may be gone by now, so only a quote seen after the refusal decides: still crossed, the
    /// position is closed reduce-only, as a reached take profit is; back on the right side, the
    /// stop is placed again. Re-sending after a definite refusal is not a resend: nothing was
    /// accepted under this id.
    async fn resolve_crossed_stop(
        &self,
        row: &mut Order,
        registry: &Registry,
        snapshot: &mut PositionSnapshot,
    ) -> Result<(), EngineError> {
        let venue = self.deps.venue.as_ref();
        let limits = self.context().await?.limits;
        let Some(quote) = (self.deps.get_quote)(&row.symbol) else {
            return Ok(());
        };
        // `quote.ts` is the exchange's event time and `updated_at` this machine's clock, and a
        // quote carries no local receive time. With the exchange's clock behind, a fresh quote
        // only waits longer. With it ahead, a quote seen just before the refusal can decide, and
        // either outcome stays guarded: a close is reduce-only, and a stop placed again while
        // the price is still past it is refused again and reported as an unprotected fill.
        if quote.ts <= row.updated_at
            || (self.now() - quote.ts) as f64 / 1000.0 > limits.max_quote_age_sec
        {
            return Ok(());
        }
        let inst_id = venue.instrument_id(&row.symbol);
        self.read_positions_into(
            snapshot,
            PositionSnapshot::new(venue, self.deps.venue.positions().await?)?,
        );
        let Some((_, signed_size)) = isolated_net_position(venue, &snapshot.open, &inst_id) else {
            // No position to exit now. Whether it is gone is decided over syncs, as one list may
            // lag behind the fill this stop was for (see `crossed_position_gone`).
            return Ok(());
        };
        let side = if signed_size.is_negative() {
            PositionSide::Short
        } else {
            PositionSide::Long
        };
        if (row.side == OrderSide::Sell) != (side == PositionSide::Long) {
            return self
                .close_row(row, "Stop loss canceled: position changed side")
                .await;
        }
        let stop = dec(row.trigger_price.as_deref().unwrap_or_default())?;
        let last = dec(&quote.last)?;
        let crossed = match side {
            PositionSide::Long => last.lte(&stop),
            PositionSide::Short => last.gte(&stop),
        };
        let unsent = row.clone();
        if crossed {
            self.submit_reached_target(row, unsent, &inst_id, registry, side, snapshot, Leg::Sl)
                .await?;
            // The position is still held: an exit refused or never sent leaves it unguarded.
            if matches!(row.status, OrderStatus::Rejected | OrderStatus::Canceled) {
                let why = row.reject_reason.clone().unwrap_or_default();
                self.mark_unprotected(
                    row,
                    format!("The exit for a stop loss already crossed was not sent: {why}"),
                );
            }
            return Ok(());
        }
        // Lookup only from here on, should the answer be lost or the process stop. Its age
        // starts now, as a new placement's does, so a lookup that misses within the never-
        // arrived window does not expire a stop that may be live.
        row.reject_reason = Some(format!(
            "Awaiting confirmation: deferred {} submission started",
            Leg::Sl.tag()
        ));
        row.created_at = self.now();
        row.updated_at = self.now();
        // A retirement before the handoff leaves the runtime this proof that the stop was not
        // sent, to put the row back as it was. The retired session's own store writes are
        // refused.
        let _staged = self.stage_order(super::UnsentOrder::new(
            self.deps.venue.as_ref(),
            super::Unsent::Deferred {
                original: Box::new(unsent),
                marker: Box::new(row.clone()),
            },
        ))?;
        self.save(row.clone()).await?;
        match self.send_stop(row, registry).await {
            Ok(()) if row.reject_reason.as_deref() == Some(STOP_CROSSED) => {
                self.mark_unprotected(
                    row,
                    format!(
                        "{} keeps refusing the stop loss as already triggered, while the latest price has not reached it",
                        self.deps.venue.name()
                    ),
                );
                Ok(())
            }
            other => other,
        }
    }

    /// The target already triggered on a fresh quote (or, `leg` a stop loss, a fill's stop the
    /// exchange refused as already crossed). Convert its unsent intent to a normal reduce-only
    /// market order so sync uses regular order lookup, even after a lost response.
    #[allow(clippy::too_many_arguments)]
    async fn submit_reached_target(
        &self,
        row: &mut Order,
        unsent: Order,
        inst_id: &str,
        registry: &Registry,
        side: PositionSide,
        snapshot: &mut PositionSnapshot,
        leg: Leg,
    ) -> Result<(), EngineError> {
        let venue = self.deps.venue.as_ref();
        let prepared = self.prepare(&row.account_id, &row.client_order_id).await?;
        if let Some(reason) = self.pre_trade_refusal(row, Some(side), &prepared)? {
            return self.close_row(row, &reason).await;
        }
        let (below_lot, started) = if leg == Leg::Sl {
            (
                "Stop loss canceled: below one lot",
                "Awaiting confirmation: crossed stop loss submission started",
            )
        } else {
            (
                "Deferred take profit canceled: below one lot",
                "Awaiting confirmation: reached take profit submission started",
            )
        };
        let contracts = to_contracts(row, registry)?;
        if contracts.is_zero() {
            return self.close_row(row, below_lot).await;
        }
        let contract_value = dec(&registry.get(&row.symbol)?.venue_contract_value)?;
        row.quantity = contracts.mul(&contract_value).to_fixed();
        row.order_type = OrderType::Market;
        row.close_position = false;
        row.reject_reason = Some(started.into());
        row.created_at = self.now();
        row.updated_at = self.now();
        let _staged = self.stage_order(super::UnsentOrder::new(
            self.deps.venue.as_ref(),
            super::Unsent::Deferred {
                original: Box::new(unsent),
                marker: Box::new(row.clone()),
            },
        ))?;
        self.save(row.clone()).await?;
        let body = to_body(row, self.deps.venue.as_ref(), contracts.to_fixed());
        if !self
            .recheck_deferred_dispatch(row, snapshot, inst_id)
            .await?
        {
            return Ok(());
        }
        let checked = Checked {
            limits: &prepared.limits,
            held_side: Some(side),
            sized_risk_pct: None,
        };
        match self.send(row, body, checked).await {
            Err(error @ EngineError::SessionRetired) => return Err(error),
            Err(error @ EngineError::Venue(VenueError::Rejection { .. })) => {
                row.status = OrderStatus::Rejected;
                row.reject_reason = Some(error.to_string());
                return self.save(row.clone()).await;
            }
            result => {
                // An unanswered market order may already have changed the position.
                snapshot.post_exit_unverified = true;
                if let Err(error) = result {
                    row.reject_reason = Some(format!("Awaiting confirmation: {error}"));
                    self.save(row.clone()).await?;
                }
            }
        }
        self.sync_order(row, registry).await?;
        self.read_positions_into(
            snapshot,
            PositionSnapshot::new(venue, self.deps.venue.positions().await?)?,
        );
        Ok(())
    }

    async fn recheck_deferred_dispatch(
        &self,
        row: &mut Order,
        snapshot: &mut PositionSnapshot,
        inst_id: &str,
    ) -> Result<bool, EngineError> {
        let current = self.refresh_matching_position(snapshot, inst_id).await;
        if !matches!(current, Ok(true)) {
            // The POST has not started. Restore the intent for fresh attribution.
            // A crash before this write leaves the marker eligible only for lookup.
            self.abandon_staged_order()?;
            if let Some(restored) = self.restore_unsent_order().await? {
                *row = restored;
            }
        }
        current
    }

    /// A temporary refusal cannot establish whether the algo is still live.
    async fn lookup_algo(&self, id: &str) -> Result<Option<VenueAlgo>, EngineError> {
        let venue = self.deps.venue.as_ref();
        let client_algo_id = venue.client_algo_id(id);
        // An exchange that names attached legs itself knows them only by their entry.
        let capabilities = venue.capabilities();
        let attached = if capabilities.attached_algo_ids || !capabilities.attached_protection {
            None
        } else {
            self.attached_ref(id).await?
        };
        let answer = match attached {
            Some(attached) => venue.get_attached_algo(&client_algo_id, attached).await,
            None => venue.get_algo(&client_algo_id).await,
        };
        match answer {
            Ok(found) => Ok(found),
            Err(VenueError::Rejection {
                kind: Some(RejectKind::NotFound),
                ..
            }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// How an exchange that names attached legs itself finds the leg behind row `id`: `None`
    /// for any row that is not an attached leg of an entry sent with it.
    async fn attached_ref(&self, id: &str) -> Result<Option<AttachedRef>, EngineError> {
        let id = id.to_owned();
        let found = self
            .rows(move |rows| {
                let Some(row) = rows.get_order(&id)? else {
                    return Ok(Vec::new());
                };
                attached_parents(rows, &[(0, row.id, row.symbol)])
            })
            .await?;
        Ok(found
            .into_iter()
            .next()
            .map(|(_, symbol, parent, leg)| AttachedRef {
                symbol,
                parent_client_order_id: self.deps.venue.client_order_id(&parent),
                leg: leg.to_owned(),
            }))
    }

    /// The (instrument id, parent client id, leg) key of every attached leg among `rows[from..]`,
    /// for matching pending algos on an exchange that names attached legs itself. A key already
    /// taken keeps its row.
    async fn parent_keys(
        &self,
        rows: &[Order],
        from: usize,
        keys: &mut HashMap<ParentKey, usize>,
    ) -> Result<(), EngineError> {
        let candidates: Vec<LegCandidate> = rows
            .iter()
            .enumerate()
            .skip(from)
            .filter(|(_, row)| attached_parent_id(&row.id).is_some())
            .map(|(i, row)| (i, row.id.clone(), row.symbol.clone()))
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let found = self
            .rows(move |rows| attached_parents(rows, &candidates))
            .await?;
        let venue = self.deps.venue.as_ref();
        for (index, symbol, parent, leg) in found {
            keys.entry((
                venue.instrument_id(&symbol),
                venue.client_order_id(&parent),
                leg.to_owned(),
            ))
            .or_insert(index);
        }
        Ok(())
    }

    async fn checked_algo_matches(&self, leg: Leg, order: &Order) -> Result<bool, EngineError> {
        let Some(algo) = self.lookup_algo(&order.id).await? else {
            return Ok(false);
        };
        live_algo_matches(&algo, leg, order)
    }

    /// A row OKX lists live: it carries the algoId and no stale reason.
    /// Saves `update` only if the stored row still equals `observed`, in one transaction.
    /// Answers the newer stored row when another session changed it first.
    async fn save_if_unchanged(
        &self,
        observed: Order,
        update: Order,
    ) -> Result<Option<Order>, EngineError> {
        self.rows(move |rows| {
            let mut current = None;
            rows.transaction(&mut || {
                current = rows.get_order(&update.id)?;
                if current.as_ref() == Some(&observed) {
                    rows.save_order(&update)?;
                }
                Ok(())
            })?;
            Ok(current.filter(|current| *current != observed))
        })
        .await
    }

    async fn confirm(
        &self,
        row: &mut Order,
        algo: &VenueAlgo,
        at: i64,
        alive: &mut Vec<(usize, VenueAlgo)>,
        index: usize,
    ) -> Result<(), EngineError> {
        let algo_id = nullish(&algo.exchange_algo_id).map(str::to_owned);
        let trigger = live_trigger(row, algo);
        if row.exchange_order_id != algo_id
            || row.reject_reason.as_deref().is_some_and(|r| !r.is_empty())
            || trigger
                .as_ref()
                .is_some_and(|price| row.trigger_price.as_ref() != Some(price))
        {
            let observed = row.clone();
            row.exchange_order_id = algo_id;
            row.reject_reason = None;
            if trigger.is_some() {
                row.trigger_price = trigger;
            }
            row.updated_at = at;
            // A connection candidate reads while the active session can still retire this
            // row. Save only over the row as read, so a stale copy never reopens it.
            if let Some(current) = self.save_if_unchanged(observed, row.clone()).await? {
                // `algo` was read before that change, so it is not used for this row. Left
                // out of `alive`, an open row is looked up again in this pass and confirmed
                // against its stored state; a closed one stays closed.
                *row = current;
                return Ok(());
            }
        }
        match alive.iter_mut().find(|(i, _)| *i == index) {
            Some(entry) => entry.1 = algo.clone(),
            None => alive.push((index, algo.clone())),
        }
        Ok(())
    }

    /// Matches pending algos to our protection rows by algoClOrdId. OKX is the truth: a row counts
    /// only once its algo is seen live, and an algo we did not place is reported as external and
    /// never touched. Per (symbol, leg) the newest live row is in force and older ones are
    /// cancelled; rows on a symbol whose position is missing on two syncs in a row, over at least
    /// 10 s, are cancelled. An algo still pending after a cancel attempt stays on the view,
    /// marked, and the cancel is retried each sync. A row belongs to the held position only if
    /// its side closes it (SELL a long, BUY a short): after a quick re-entry on the other side,
    /// the previous position's algos are cancelled, never put in force.
    ///
    /// Older rows of a leg are cancelled only once the newest, a row sized to the whole position,
    /// covers it. Two entries filling into one position each attach an algo sized to their own
    /// fill, so retiring the older one would leave the rest of the position without that leg on
    /// OKX. A newest per-fill row never retires older ones: the position list can lag behind the
    /// fills this sync confirmed and make it look as if it covers. Until then every row stays
    /// live and, armed, one SL or legacy attached TP algo is placed at the most protective level among the live
    /// rows, never a looser one, sized to the larger of the position and what the rows guard
    /// between them. The sync after OKX lists it retires the rest (placed before cancelled).
    /// Deferred per-entry targets and trailing stops stay distinct.
    pub(super) async fn reconcile_protection(
        &self,
        algos: Vec<VenueAlgo>,
        snapshot: &mut PositionSnapshot,
        balance: &mut Option<VenueBalance>,
        writes: VenueWrites,
    ) -> Result<ProtectionMap, EngineError> {
        let venue = self.deps.venue.as_ref();
        match self
            .reconcile_protection_pass(algos, snapshot, writes)
            .await?
        {
            Some(result) => Ok(result),
            None => {
                // An exit or a position change can invalidate the earlier algo list.
                let refreshed = self.pending_protection().await;
                let post_exit = PositionSnapshot::new(venue, self.deps.venue.positions().await?)?;
                let position_changed = snapshot.held != post_exit.held;
                self.read_positions_into(snapshot, post_exit);
                let refreshed = if position_changed {
                    let refreshed = self.pending_protection().await?;
                    let latest = PositionSnapshot::new(venue, self.deps.venue.positions().await?)?;
                    let changed_again = snapshot.held != latest.held;
                    self.read_positions_into(snapshot, latest);
                    if changed_again {
                        return Err(EngineError::message(
                            "Position changed during protection readback",
                        ));
                    }
                    refreshed
                } else {
                    refreshed?
                };
                let post_exit_balance = self.deps.venue.balance().await?;
                // The balance must describe the positions published with it. A change
                // during the balance read leaves both stale for the next sync.
                let after_balance =
                    PositionSnapshot::new(venue, self.deps.venue.positions().await?)?;
                // Cross-margin positions are published too, so they must also agree.
                if snapshot.held != after_balance.held
                    || snapshot.identity(venue) != after_balance.identity(venue)
                {
                    return Err(EngineError::message(
                        "Position changed while reading the post-exit balance",
                    ));
                }
                *balance = post_exit_balance;
                snapshot.post_exit_unverified = false;
                self.reconcile_protection_pass(refreshed, snapshot, writes.without_deferred())
                    .await?
                    .ok_or_else(|| EngineError::message("Protection changed during readback"))
            }
        }
    }

    async fn reconcile_protection_pass(
        &self,
        algos: Vec<VenueAlgo>,
        snapshot: &mut PositionSnapshot,
        writes: VenueWrites,
    ) -> Result<Option<ProtectionMap>, EngineError> {
        let venue = self.deps.venue.as_ref();
        let at = self.now();
        let account_id = self.deps.account_id.clone();
        let tracked: Vec<String> = self.state().not_found_at.keys().cloned().collect();
        let (open, recent, tracked, registry) = self
            .rows(move |rows| {
                Ok((
                    rows.list_open_orders(&account_id)?,
                    rows.list_orders(&account_id, RECENT_ORDERS)?,
                    tracked_rows(rows, &account_id, &tracked)?,
                    Registry(rows.instruments()),
                ))
            })
            .await?;
        // Open rows first, in listOpenOrders order (oldest first, its contract), so an index is
        // also a row's rank: a later index is a newer row.
        let mut rows: Vec<Order> = open.into_iter().filter(is_leg).collect();
        let open_count = rows.len();
        let open_ids: HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
        rows.extend(
            recent
                .into_iter()
                .filter(|r| is_leg(r) && !open_ids.contains(&r.id)),
        );
        let read: HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
        rows.extend(
            tracked
                .into_iter()
                .filter(|r| is_leg(r) && !read.contains(&r.id)),
        );
        // Before any lookup below can fail the pass: a position seen turned or gone counts even
        // then.
        if !venue.capabilities().attached_protection {
            self.observe_fill_stop_positions(&rows, snapshot, snapshot.read_at.unwrap_or(at));
        }
        let mut ours: HashMap<String, usize> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| (self.deps.venue.client_algo_id(&row.id), i))
            .collect();
        // An exchange that names attached legs itself lists them by their entry's client id and
        // leg instead. Only such an exchange is matched this way; OKX keeps our ids on them.
        // An exchange that takes no attached legs has none to match, whatever it names.
        let capabilities = venue.capabilities();
        let by_parent = !capabilities.attached_algo_ids && capabilities.attached_protection;
        let mut parents: HashMap<ParentKey, usize> = HashMap::new();
        if by_parent {
            self.parent_keys(&rows, 0, &mut parents).await?;
        }
        // The strict rule PLUGIN_PROTOCOL.md promises: only a leg with no client id of its own
        // is matched by its entry, and only on the entry's own instrument. A leg that carries
        // another client id is someone else's, whatever parent it names, and stays external.
        let parent_key = |algo: &VenueAlgo| -> Option<ParentKey> {
            if !by_parent || truthy(&algo.client_algo_id).is_some() {
                return None;
            }
            Some((
                venue.instrument_id(nullish(&algo.symbol)?),
                strict(&algo.parent_client_order_id)
                    .filter(|parent| !parent.is_empty())?
                    .to_owned(),
                strict(&algo.leg).filter(|leg| !leg.is_empty())?.to_owned(),
            ))
        };
        // A live algo with a client id but no row in that window may be ours from further back,
        // most often a cancel OKX refused and newer orders have since pushed out. It is looked up
        // by algoId, so it is still cancelled rather than shown as someone else's. An attached
        // leg named by its entry is looked up the same way.
        let unmatched: Vec<String> = algos
            .iter()
            .filter(|algo| {
                let id = truthy(&algo.client_algo_id);
                if id.is_some_and(|id| ours.contains_key(id)) {
                    return false;
                }
                match parent_key(algo) {
                    Some(key) => !parents.contains_key(&key),
                    None => id.is_some(),
                }
            })
            .filter_map(|algo| truthy(&algo.exchange_algo_id).map(str::to_owned))
            .collect();
        if !unmatched.is_empty() {
            let account_id = self.deps.account_id.clone();
            let older = self
                .rows(move |rows| Ok(rows.find_orders_by_exchange_ids(&account_id, &unmatched)?))
                .await?;
            let first_older = rows.len();
            for row in older.into_iter().filter(is_leg) {
                let key = self.deps.venue.client_algo_id(&row.id);
                if let std::collections::hash_map::Entry::Vacant(slot) = ours.entry(key) {
                    slot.insert(rows.len());
                    rows.push(row);
                }
            }
            if by_parent {
                self.parent_keys(&rows, first_older, &mut parents).await?;
            }
        }

        let mut result = ProtectionMap::new();
        let mut alive: Vec<(usize, VenueAlgo)> = Vec::new();
        let mut strays: Vec<(usize, VenueAlgo)> = Vec::new();
        for algo in algos {
            let index = truthy(&algo.client_algo_id)
                .and_then(|id| ours.get(id).copied())
                .or_else(|| parent_key(&algo).and_then(|key| parents.get(&key).copied()));
            match index {
                None => {
                    let inst_id = nullish(&algo.symbol)
                        .map(|id| venue.instrument_id(id))
                        .unwrap_or_default();
                    if let Some(spec) = registry.symbol_of_inst_id(venue, &inst_id) {
                        result
                            .entry(spec.symbol.clone())
                            .or_default()
                            .external
                            .extend(external_of(&algo));
                    }
                }
                Some(i) if rows[i].status == OrderStatus::Open => {
                    let mut row = rows[i].clone();
                    self.confirm(&mut row, &algo, at, &mut alive, i).await?;
                    rows[i] = row;
                }
                Some(i) => strays.push((i, algo)),
            }
        }

        // The pending lists have already confirmed any matching submitted algo. An unsent
        // deferred row has no exchange order to reconcile until its one permitted placement.
        let initial_held = snapshot.held.clone();
        let mut refresh_readback = false;
        for (i, slot) in rows.iter_mut().enumerate().take(open_count) {
            if slot.status != OrderStatus::Open || alive.iter().any(|(a, _)| *a == i) {
                continue;
            }
            if is_deferred(slot) {
                if leg_of(slot) == Some(Leg::Sl) {
                    // Only an exchange that takes no attached legs has deferred stops. A fill's
                    // stop is protection, not an exit, so it is placed whenever algos are
                    // maintained; a crossed one may close the position, which waits for a pass
                    // that may submit exits.
                    if !writes.maintain_algos() {
                        continue;
                    }
                    self.submit_deferred_stop(slot, &registry, snapshot, writes)
                        .await?;
                } else {
                    if !writes.submit_deferred() {
                        continue;
                    }
                    let leg = leg_of(slot);
                    self.submit_deferred_protection(slot, &registry, snapshot)
                        .await?;
                    self.note_dropped_exit(slot, leg, snapshot).await;
                }
                refresh_readback |= snapshot.held != initial_held
                    || (slot.order_type == OrderType::Market
                        && slot.status != OrderStatus::Rejected);
                if is_leg(slot) && slot.status == OrderStatus::Open && !is_deferred(slot) {
                    if let Some(remote) = self.lookup_algo(&slot.id).await? {
                        if is_alive(&remote) {
                            self.confirm(slot, &remote, at, &mut alive, i).await?;
                        }
                    }
                }
                continue;
            }
            let remote = self.lookup_algo(&slot.id).await?;
            // Only an exchange that places a lost stop again needs its first miss; elsewhere the
            // row would stay tracked, and read, on every sync for nothing.
            if venue.capabilities().replaces_lost_stops
                && is_fill_stop(slot)
                && slot.exchange_order_id.as_deref().is_none_or(str::is_empty)
            {
                let mut state = self.state();
                if remote.is_none() {
                    // The first answer that the exchange has no record of it: the wait before
                    // placing it again counts from here (see `replace_lost_fill_stops`).
                    state
                        .not_found_at
                        .entry(slot.id.clone())
                        .or_insert(self.now());
                } else {
                    state.not_found_at.remove(&slot.id);
                }
            }
            let live = remote.as_ref().is_some_and(is_alive);
            let row = slot;
            if let (true, Some(remote)) = (live, &remote) {
                self.confirm(row, remote, at, &mut alive, i).await?;
            } else if remote.is_some()
                || row
                    .exchange_order_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
            {
                if let Some(id) = remote
                    .as_ref()
                    .and_then(|algo| truthy(&algo.exchange_algo_id).map(str::to_owned))
                {
                    row.exchange_order_id = Some(id);
                }
                // The other stages stay, so the owner is told which one closed its part.
                let triggered = row.trailing_stage.is_some()
                    && remote.as_ref().and_then(|algo| strict(&algo.state)) == Some("effective");
                let reason = if triggered {
                    stage_triggered(self.deps.venue.name())
                } else {
                    format!("Gone from {}", self.deps.venue.name())
                };
                self.close_row(row, &reason).await?;
                // A fill's stop gone while its position is still held: canceled on the exchange,
                // or triggered for part of it. The coverage check below clears the report when
                // the stops left still guard the whole position, and a closed position clears it.
                let held_side = snapshot
                    .held
                    .get(&venue.instrument_id(&row.symbol))
                    .map(|held| held.side);
                if is_fill_stop(row)
                    && held_side.is_some_and(|side| {
                        (side == PositionSide::Long) == (row.side == OrderSide::Sell)
                    })
                {
                    self.mark_unprotected(row, stop_gone(self.deps.venue.name()));
                }
            } else if at - row.created_at >= NEVER_ARRIVED_AFTER_MS {
                let never_arrived = algo_not_arrived(self.deps.venue.name());
                self.expire_unconfirmed_order(row, never_arrived.clone(), self.now())
                    .await?;
                self.note_dropped_exit(row, leg_of(row), snapshot).await;
                // The row read back may be one another session closed first (replaced or
                // removed): only this expiry says the stop never arrived.
                if is_fill_stop(row)
                    && row.status == OrderStatus::Canceled
                    && row.reject_reason.as_deref() == Some(never_arrived.as_str())
                {
                    self.mark_unprotected(
                        row,
                        format!(
                            "The stop loss for a fill never reached {}",
                            self.deps.venue.name()
                        ),
                    );
                }
            }
        }
        // Only an exchange that declares the owner's exception (Binance, whose recvWindow the
        // wait is built on) places a lost stop again.
        let capabilities = venue.capabilities();
        let replaced = if writes.maintain_algos()
            && !capabilities.attached_protection
            && capabilities.replaces_lost_stops
        {
            self.replace_lost_fill_stops(&rows, &alive, &registry)
                .await?
        } else {
            HashSet::new()
        };
        if refresh_readback || snapshot.post_exit_unverified {
            return Ok(None);
        }

        let held = &snapshot.held;
        // Compared by instId, which every row maps to, so a symbol missing from the registry
        // still counts as held.
        let is_held = |row: &Order| held.contains_key(&venue.instrument_id(&row.symbol));
        let closes_held = |row: &Order| {
            held.get(&venue.instrument_id(&row.symbol))
                .is_some_and(|held| {
                    (held.side == PositionSide::Long) == (row.side == OrderSide::Sell)
                })
        };
        let other_side = |row: &Order| is_held(row) && !closes_held(row);
        let key_of = |row: &Order| format!("{}:{:?}", row.symbol, leg_of(row));

        let mut cancel: Vec<(usize, VenueAlgo, Option<&'static str>)> = Vec::new();
        let mut groups: Vec<(String, Vec<(usize, VenueAlgo)>)> = Vec::new();
        let mut ranked = alive.clone();
        ranked.sort_by_key(|(i, _)| *i);
        for (i, algo) in ranked {
            if other_side(&rows[i]) {
                cancel.push((i, algo, Some(POSITION_CLOSED)));
                continue;
            }
            let key = key_of(&rows[i]);
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, members)) => members.push((i, algo)),
                None => groups.push((key, vec![(i, algo)])),
            }
        }

        // A position must be missing on two syncs in a row, and for at least
        // POSITION_MISSING_MS since the first miss, before its rows are cancelled: syncs can be
        // milliseconds apart, and the position list may lag behind a fill.
        let mut missing: HashMap<String, Miss> = HashMap::new();
        {
            let prior = self.state().missing_position.clone();
            for i in alive.iter().chain(strays.iter()).map(|(i, _)| *i) {
                let inst_id = venue.instrument_id(&rows[i].symbol);
                if held.contains_key(&inst_id) || missing.contains_key(&inst_id) {
                    continue;
                }
                let before = prior.get(&inst_id);
                missing.insert(
                    inst_id,
                    Miss {
                        count: before.map_or(0, |m| m.count) + 1,
                        since: before.map_or(at, |m| m.since),
                    },
                );
            }
            let mut state = self.state();
            state.leftovers = missing.keys().cloned().collect();
            state.missing_position = missing.clone();
        }
        let position_gone = |row: &Order| {
            missing
                .get(&venue.instrument_id(&row.symbol))
                .is_some_and(|m| m.count >= 2 && at - m.since >= POSITION_MISSING_MS)
        };

        // A closed row whose algo is still live: cancel it again, unless it is the only stop for
        // that leg. A row closed with its position, or one for the other side, never protects a
        // later position: those are marked POSITION_CLOSED, so a cancel that fails again cannot
        // let a later same-side position take the algo up.
        for (i, algo) in strays {
            let observed = rows[i].clone();
            rows[i].exchange_order_id = nullish(&algo.exchange_algo_id).map(str::to_owned);
            let key = key_of(&rows[i]);
            let row = &rows[i];
            // A fill's stop the owner removed before it arrived is removed too.
            let closed_for_good = matches!(
                row.reject_reason.as_deref(),
                Some(REMOVED | POSITION_CLOSED)
            ) || row.reject_reason.as_deref()
                == Some(lost_stop_removed(venue.name()).as_str());
            if !is_held(row) {
                if position_gone(row) {
                    cancel.push((i, algo, Some(POSITION_CLOSED)));
                }
            } else if other_side(row) {
                cancel.push((i, algo, Some(POSITION_CLOSED)));
            } else if closed_for_good || groups.iter().any(|(k, _)| *k == key) {
                cancel.push((i, algo, None));
            } else {
                // The pending list may predate a replacement that has since triggered or
                // gone. Reopen only a stop OKX still lists live now, over the row as read.
                let Some(live) = self.lookup_algo(&row.id).await?.filter(is_alive) else {
                    continue;
                };
                let mut row = row.clone();
                row.status = OrderStatus::Open;
                row.reject_reason = None;
                row.trigger_price = live_trigger(&row, &live).or(row.trigger_price);
                row.updated_at = at;
                if let Some(current) = self.save_if_unchanged(observed, row.clone()).await? {
                    // Another session settled this row first. Keep its newer state.
                    rows[i] = current;
                    continue;
                }
                rows[i] = row;
                groups.push((key, vec![(i, live)]));
            }
        }

        let mut uncovered: Vec<(Vec<usize>, Option<Dec>)> = Vec::new();
        for (_, members) in &groups {
            let first = &rows[members[0].0];
            let Some(position) = held.get(&venue.instrument_id(&first.symbol)) else {
                if position_gone(first) {
                    for (i, algo) in members {
                        cancel.push((*i, algo.clone(), Some(POSITION_CLOSED)));
                    }
                }
                continue;
            };
            let (last, older) = members.split_last().expect("a group has a row");
            if !is_per_fill(&rows[last.0])
                && covers(&rows[last.0], &last.1, &position.contracts, &registry)
            {
                for (i, algo) in older {
                    cancel.push((*i, algo.clone(), Some(REPLACED)));
                }
            } else if !older.is_empty() {
                uncovered.push((
                    members.iter().map(|(i, _)| *i).collect(),
                    group_claim(members, &rows, &registry),
                ));
            }
            let effective = &rows[last.0];
            let Some(leg) = leg_of(effective) else {
                continue;
            };
            let entry = result.entry(effective.symbol.clone()).or_default();
            let trigger = trailing_trigger_now(effective, &last.1, &registry);
            entry.set(leg, effective.clone(), trigger);
        }

        // A position left without a working stop stays reported until it closes, turns side, or
        // the live stops guard all of it. Closed means missing on two syncs and for
        // POSITION_MISSING_MS since the first miss, as position_gone reads it: one lagging list
        // must not clear a record that nothing would mark again, its stop rows being final.
        if !venue.capabilities().attached_protection {
            if !self.state().unprotected_rebuilt {
                self.rebuild_unprotected(held, at, writes.maintain_algos())
                    .await?;
            }
            let tracked: Vec<UnprotectedFill> =
                self.state().unprotected.values().cloned().collect();
            for record in tracked {
                let clear = match held.get(&venue.instrument_id(&record.symbol)) {
                    None => {
                        let mut state = self.state();
                        let miss = state
                            .unprotected_missing
                            .entry(record.symbol.clone())
                            .or_insert(Miss {
                                count: 0,
                                since: at,
                            });
                        miss.count += 1;
                        miss.count >= 2 && at - miss.since >= POSITION_MISSING_MS
                    }
                    Some(position) => {
                        self.state().unprotected_missing.remove(&record.symbol);
                        position.side != record.side
                            || groups.iter().any(|(_, members)| {
                                let first = &rows[members[0].0];
                                first.symbol == record.symbol
                                    && leg_of(first) == Some(Leg::Sl)
                                    && group_coverage(members, &rows, &registry)
                                        .is_some_and(|covered| covered.gte(&position.contracts))
                            })
                    }
                };
                if clear {
                    let mut state = self.state();
                    state.unprotected.remove(&record.symbol);
                    state.unprotected_missing.remove(&record.symbol);
                }
            }
        }

        // A full-size cover changes which algo guards the older fills, so it needs the account
        // armed, read before each placement so that a disarm mid-loop stops the rest. Disarmed,
        // every fill keeps its own algo, which between them still cover the whole position.
        // A placement still awaiting OKX's answer (a protection change, or an earlier cover) may
        // already be the replacement, so nothing more is sent until it is resolved. So may a lost
        // fill's stop placed again in this pass, which the rows read for it do not hold.
        let mut limits: Option<RiskSettings> = None;
        for (members, claim) in uncovered {
            if !(self.deps.is_armed)() {
                break;
            }
            let newest = &rows[*members.last().expect("a group has a row")];
            let Some(leg) = leg_of(newest) else {
                continue;
            };
            // Deferred targets retain their entry-specific prices and sizes. Legacy attached
            // targets still use the whole-position cover policy. Trails always keep their history.
            if leg.trails()
                || (leg == Leg::Tp
                    && members
                        .iter()
                        .any(|&i| rows[i].id.ends_with(PER_ENTRY_TARGET_SUFFIX)))
            {
                continue;
            }
            let awaiting = replaced.contains(&newest.symbol)
                || rows.iter().take(open_count).any(|r| {
                    r.status == OrderStatus::Open
                        && r.symbol == newest.symbol
                        && !is_deferred(r)
                        && r.exchange_order_id.as_deref().is_none_or(str::is_empty)
                });
            if awaiting {
                continue;
            }
            let Some(position) = held.get(&venue.instrument_id(&newest.symbol)) else {
                continue;
            };
            // A size that does not read leaves the per-fill rows as they are.
            let Some(claim) = claim else {
                continue;
            };
            let cover = Held {
                contracts: position.contracts.max(&claim),
                ..position.clone()
            };
            let group = members.iter().map(|i| &rows[*i]);
            let Some(level) = tightest_level(leg, position.side, group)? else {
                continue;
            };
            if !writes.maintain_algos() {
                continue;
            }
            if limits.is_none() {
                limits = Some(self.context().await?.limits);
            }
            let limits = limits.as_ref().expect("read above");
            self.cover_position(newest, leg, level, &cover, &registry, limits)
                .await?;
        }

        // Still live on OKX as of this sync, so still shown, marked, until a later sync no longer
        // lists it.
        for (i, algo, _) in &cancel {
            let row = &rows[*i];
            if !is_held(row) {
                continue;
            }
            let marked = external_of(algo).into_iter().map(|e| ExternalProtection {
                detail: format!("{CANCEL_PENDING_PREFIX} {}", e.detail),
                ..e
            });
            result
                .entry(row.symbol.clone())
                .or_default()
                .external
                .extend(marked);
        }
        let mut reasons: Vec<Option<&'static str>> = Vec::new();
        for (_, _, reason) in &cancel {
            if !reasons.contains(reason) {
                reasons.push(*reason);
            }
        }
        if !writes.maintain_algos() {
            // The rows stay open, so the first sync with dispatch sends these cancels.
            return Ok(Some(result));
        }
        let mut failure = None;
        for reason in reasons {
            let batch: Vec<Order> = cancel
                .iter()
                .filter(|(_, _, r)| *r == reason)
                .map(|(i, _, _)| rows[*i].clone())
                .collect();
            if let Some(failed) = self.cancel_rows(batch, reason).await? {
                failure = Some(failed);
            }
        }
        self.state().cancel_error = failure;
        Ok(Some(result))
    }

    /// Places one algo for `newest`'s leg at `level`, the most protective in its group, on
    /// `cover`'s side and sized to its contracts, at least the whole position. It first passes the market checks a protection
    /// change gets (a healthy recent sync, a fresh quote, the level on the right side of the
    /// price); refused, nothing is written or sent, the per-fill algos stay, and a later sync
    /// tries again. Its id is fixed by the row and the size, so it is sent at most once: an
    /// unknown outcome is resolved by lookup on a later sync like any other row, and an OKX
    /// refusal is not retried (the older algos then simply stay). Only an OKX answer is absorbed
    /// here; a store failure aborts the sync.
    async fn cover_position(
        &self,
        newest: &Order,
        leg: Leg,
        level: String,
        cover: &Held,
        registry: &Registry,
        limits: &RiskSettings,
    ) -> Result<(), EngineError> {
        let id = format!("{}:cover:{}", newest.id, cover.contracts.to_fixed());
        let lookup = id.clone();
        if self
            .rows(move |rows| Ok(rows.get_order(&lookup)?))
            .await?
            .is_some()
        {
            return Ok(());
        }
        let Ok(spec) = registry.get(&newest.symbol) else {
            return Ok(());
        };
        let protection = Protection {
            trailing_stages: Vec::new(),
            stop_loss: (leg == Leg::Sl).then(|| level.clone()),
            take_profit: (leg == Leg::Tp).then_some(level),
            trailing_stop: None,
        };
        let last = match self.market_refusal(&newest.symbol, limits)? {
            Ok(last) => last,
            Err(_) => return Ok(()),
        };
        if wrong_side_refusal(cover.side, &last, &protection)?.is_some() {
            return Ok(());
        }
        let source = Source {
            account_id: newest.account_id.clone(),
            symbol: newest.symbol.clone(),
            side: cover.side,
            quantity: cover
                .contracts
                .mul(&dec(&spec.venue_contract_value)?)
                .to_fixed(),
            leverage: newest.leverage,
            agent_id: newest.agent_id.clone(),
            decision_id: newest.decision_id.clone(),
        };
        let mut row = protection_row(id, &source, leg, &protection, self.now());
        // Written before anything is sent, so an unanswered request can be looked up by
        // algoClOrdId.
        let inserted = row.clone();
        self.rows(move |rows| Ok(rows.insert_order(&inserted)?))
            .await?;
        match self.place(&mut row, registry).await {
            Ok(()) => Ok(()),
            // Unknown outcome: never placed again; a later sync looks it up.
            Err(EngineError::Venue(VenueError::Unknown(message))) => {
                row.reject_reason = Some(format!("Awaiting confirmation: {message}"));
                self.save(row).await
            }
            Err(error @ (EngineError::Venue(_) | EngineError::Message(_))) => {
                row.status = OrderStatus::Rejected;
                row.reject_reason = Some(error.to_string());
                row.updated_at = self.now();
                self.save(row).await
            }
            Err(error) => Err(error),
        }
    }

    async fn close_row(&self, row: &mut Order, reason: &str) -> Result<(), EngineError> {
        self.close_row_at(row, reason, self.now()).await
    }

    /// Ends a stage that was never sent as refused, so it shows as one and is not tried again.
    async fn refuse_row(&self, row: &mut Order, reason: String) -> Result<(), EngineError> {
        row.status = OrderStatus::Rejected;
        row.reject_reason = Some(reason);
        row.updated_at = self.now();
        self.save(row.clone()).await
    }

    async fn close_row_at(
        &self,
        row: &mut Order,
        reason: &str,
        at: i64,
    ) -> Result<(), EngineError> {
        row.status = OrderStatus::Canceled;
        row.reject_reason = Some(reason.into());
        row.updated_at = at;
        self.save(row.clone()).await
    }
}
