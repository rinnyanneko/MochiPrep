//! Trades through a [`VenueAdapter`] (OKX is the only one): a port of
//! `packages/exchanges/src/okx-engine.ts`. The exchange is the source
//! of truth for balances and positions; local rows record what MochiPrep asked for, so nothing here
//! pretends to be a ledger of the real account.
//!
//! The engine owns no database. Every read and write goes through [`StoreAccess`], which runs one
//! piece of work at a time against the store (in the server, on the runtime task), so network calls
//! never hold the store and the store never waits on the network.

mod closes;
pub use closes::{CloseKind, GonePosition, PositionClose};
mod history;
pub use history::OpenPositionResult;
mod protection;
pub use protection::{
    holds_back_targets, stop_row_awaited, CheckedProtection, DroppedExit, ExitLeg,
    ProtectionOrderOptions, ProtectionRetention, UnprotectedFill,
};
mod refusal;
mod sync;
mod views;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mochi_core::paper::{CloseAmount, CloseSelection, DailyRisk, PaperStore, StoreFailure};
use mochi_decimal::Dec;
use mochi_domain::{
    default_account_config, default_live_limits, AccountBalance, EntryOrderType, EquityPoint,
    ExchangeExecutionCursor, ExchangePositionRecord, Fill, InstrumentSpecification, Order,
    OrderRequest, OrderResult, OrderSide, OrderStatus, OrderType, PaperAccount, PaperAccountConfig,
    PositionSide, PositionView, Protection, Quote, RiskSettings, StagePlan, StageStart,
    TrailingKind, TrailingStopSpec,
};

use protection::{Held, Miss, ProtectionMap};
use tokio::sync::oneshot;

use crate::venue::{
    strict, BoxFuture, VenueAdapter, VenueAttachedAlgo, VenueError, VenueMarginMode,
    VenueOrderType, VenuePlaceOrder, VenuePosition,
};

/// Longest gap since the last good sync before new exposure is refused.
const MAX_SNAPSHOT_AGE_MS: i64 = 30_000;
/// An order the exchange still has no record of after this long never arrived.
const NEVER_ARRIVED_AFTER_MS: i64 = 60_000;
/// How long after the first lookup that found no record of a fill's stop a second one must also
/// find none before the stop is placed again under a new id, the owner's one exception to never
/// resending (2026-12-04). Binance refuses a request signed more than its recvWindow (5 s) ago,
/// and the plugin signs a request only when its worker takes it, possibly after the core's own
/// timeout; the extra minute covers that queue and clock skew.
pub const FILL_STOP_REPLACE_AFTER_MS: i64 = 65_000;
/// Why a readback finally closes an order the exchange never recorded, once
/// [`order_unconfirmed`] has been looked up for [`UNCONFIRMED_LOOKUP_MS`]. Stored as the
/// order's reason and matched as text, so it must stay fixed for a venue.
pub(super) fn order_not_arrived(venue: &str) -> String {
    format!("{venue} has no record of this order")
}
/// A local expiry, not an exchange cancellation: the exchange had no record of the order after
/// [`NEVER_ARRIVED_AFTER_MS`], so it leaves the open list but is still looked up, and a
/// later answer (live, filled or canceled) replaces this state. The web UI keeps its
/// retry key for this reason.
pub(super) fn order_unconfirmed(venue: &str) -> String {
    format!("{venue} has no record of this order yet; check its outcome in {venue}")
}
/// How long an unconfirmed order keeps being looked up, from its local expiry.
pub(super) const UNCONFIRMED_LOOKUP_MS: i64 = 3 * 24 * 60 * 60 * 1_000;
const EQUITY_EVERY_MS: i64 = 60_000;

/// The rows the engine reads and writes, which are the paper tables. `list_open_orders` must return
/// the account's OPEN orders oldest first (creation time, then insertion order).
pub trait LiveRows {
    /// Runs `work` atomically: an `Err` rolls back everything it wrote.
    fn transaction(
        &self,
        work: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError>;
    fn get_account(&self, id: &str) -> Result<Option<PaperAccount>, StoreFailure>;
    fn insert_order(&self, order: &Order) -> Result<(), StoreFailure>;
    fn save_order(&self, order: &Order) -> Result<(), StoreFailure>;
    fn get_order(&self, id: &str) -> Result<Option<Order>, StoreFailure>;
    fn record_close_selection(
        &self,
        order_id: &str,
        selection: &CloseSelection,
    ) -> Result<(), StoreFailure>;
    fn close_selection(&self, order_id: &str) -> Result<Option<CloseSelection>, StoreFailure>;
    fn link_target_replacement(
        &self,
        deferred_order_id: &str,
        replacement_order_id: &str,
    ) -> Result<(), StoreFailure>;
    fn target_replacements(&self, deferred_order_id: &str) -> Result<Vec<Order>, StoreFailure>;
    fn get_order_by_client_id(
        &self,
        account_id: &str,
        client_order_id: &str,
    ) -> Result<Option<Order>, StoreFailure>;
    fn list_open_orders(&self, account_id: &str) -> Result<Vec<Order>, StoreFailure>;
    fn list_orders(&self, account_id: &str, limit: usize) -> Result<Vec<Order>, StoreFailure>;
    fn list_canceled_orders_for_recovery(
        &self,
        account_id: &str,
        reason: &str,
        limit: usize,
    ) -> Result<Vec<Order>, StoreFailure>;
    fn any_canceled_order_for_recovery(
        &self,
        account_id: &str,
        symbol: &str,
        side: OrderSide,
        reason: &str,
        matches: &dyn Fn(&Order) -> bool,
    ) -> Result<bool, StoreFailure>;
    fn mark_order_recovery_checked(
        &self,
        order_id: &str,
        reason: &str,
        checked_at: i64,
    ) -> Result<(), StoreFailure>;
    /// The account's orders carrying any of these exchange order ids, however old.
    fn find_orders_by_exchange_ids(
        &self,
        account_id: &str,
        exchange_order_ids: &[String],
    ) -> Result<Vec<Order>, StoreFailure>;
    /// See [`PaperStore::list_fill_stop_history`].
    fn list_fill_stop_history(
        &self,
        account_id: &str,
        fill_tag: &str,
        closed_reasons: &[&str],
        closed_prefixes: &[&str],
    ) -> Result<Vec<Order>, StoreFailure>;
    fn insert_fill(&self, fill: &Fill) -> Result<(), StoreFailure>;
    fn list_fills_by_order(&self, order_id: &str) -> Result<Vec<Fill>, StoreFailure>;
    fn list_fills(&self, account_id: &str, limit: usize) -> Result<Vec<Fill>, StoreFailure>;
    fn upsert_equity_point(&self, point: &EquityPoint) -> Result<(), StoreFailure>;
    fn list_equity(&self, account_id: &str, limit: usize)
        -> Result<Vec<EquityPoint>, StoreFailure>;
    fn execution_cursor(&self, account_id: &str) -> Result<ExchangeExecutionCursor, StoreFailure>;
    fn save_execution_cursor(
        &self,
        account_id: &str,
        cursor: &ExchangeExecutionCursor,
    ) -> Result<(), StoreFailure>;
    fn record_exchange_execution(
        &self,
        order_id: &str,
        trade_id: &str,
        executed_at: i64,
    ) -> Result<(), StoreFailure>;
    fn upsert_position_record(&self, record: &ExchangePositionRecord) -> Result<(), StoreFailure>;
    fn latest_position_record_at(&self, account_id: &str) -> Result<Option<i64>, StoreFailure>;
    fn position_history_backfill(&self, account_id: &str) -> Result<Option<i64>, StoreFailure>;
    fn set_position_history_backfill(
        &self,
        account_id: &str,
        before: Option<i64>,
    ) -> Result<(), StoreFailure>;
    fn position_details_read(&self, account_id: &str) -> Result<bool, StoreFailure>;
    fn set_position_details_read(&self, account_id: &str) -> Result<(), StoreFailure>;
    /// The instrument registry: built-ins first, then added pairs in the order registered
    /// (Node's `listSymbols()` order), so an instId maps back to the symbol Node would pick.
    fn instruments(&self) -> Vec<InstrumentSpecification>;
    /// Whether the owner removed `symbol`, so nothing new may open on it. An added pair they
    /// removed is only gone from [`Self::instruments`], so a pair missing there is closed too.
    fn closed_to_entries(&self, symbol: &str) -> bool;
}

/// A paper store and the registry it trades, as [`LiveRows`].
pub struct Rows<'a, S: PaperStore> {
    pub store: &'a S,
    pub instruments: &'a [InstrumentSpecification],
    /// The pairs the owner removed from this exchange's list.
    pub removed: &'a [String],
}

impl<S: PaperStore> LiveRows for Rows<'_, S> {
    fn closed_to_entries(&self, symbol: &str) -> bool {
        self.removed.iter().any(|removed| removed == symbol)
            || !self.instruments.iter().any(|spec| spec.symbol == symbol)
    }
    fn transaction(
        &self,
        work: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        self.store.transaction(work)
    }
    fn get_account(&self, id: &str) -> Result<Option<PaperAccount>, StoreFailure> {
        self.store.get_account(id)
    }
    fn insert_order(&self, order: &Order) -> Result<(), StoreFailure> {
        self.store.insert_order(order)
    }
    fn save_order(&self, order: &Order) -> Result<(), StoreFailure> {
        self.store.save_order(order)
    }
    fn get_order(&self, id: &str) -> Result<Option<Order>, StoreFailure> {
        self.store.get_order(id)
    }
    fn record_close_selection(
        &self,
        order_id: &str,
        selection: &CloseSelection,
    ) -> Result<(), StoreFailure> {
        self.store.record_close_selection(order_id, selection)
    }
    fn close_selection(&self, order_id: &str) -> Result<Option<CloseSelection>, StoreFailure> {
        self.store.close_selection(order_id)
    }
    fn link_target_replacement(
        &self,
        deferred_order_id: &str,
        replacement_order_id: &str,
    ) -> Result<(), StoreFailure> {
        self.store
            .link_target_replacement(deferred_order_id, replacement_order_id)
    }
    fn target_replacements(&self, deferred_order_id: &str) -> Result<Vec<Order>, StoreFailure> {
        self.store.target_replacements(deferred_order_id)
    }
    fn get_order_by_client_id(
        &self,
        account_id: &str,
        client_order_id: &str,
    ) -> Result<Option<Order>, StoreFailure> {
        self.store
            .get_order_by_client_id(account_id, client_order_id)
    }
    fn list_open_orders(&self, account_id: &str) -> Result<Vec<Order>, StoreFailure> {
        self.store.list_open_orders(account_id)
    }
    fn list_orders(&self, account_id: &str, limit: usize) -> Result<Vec<Order>, StoreFailure> {
        self.store.list_orders(account_id, limit)
    }
    fn list_canceled_orders_for_recovery(
        &self,
        account_id: &str,
        reason: &str,
        limit: usize,
    ) -> Result<Vec<Order>, StoreFailure> {
        self.store
            .list_canceled_orders_for_recovery(account_id, reason, limit)
    }
    fn any_canceled_order_for_recovery(
        &self,
        account_id: &str,
        symbol: &str,
        side: OrderSide,
        reason: &str,
        matches: &dyn Fn(&Order) -> bool,
    ) -> Result<bool, StoreFailure> {
        self.store
            .any_canceled_order_for_recovery(account_id, symbol, side, reason, matches)
    }
    fn mark_order_recovery_checked(
        &self,
        order_id: &str,
        reason: &str,
        checked_at: i64,
    ) -> Result<(), StoreFailure> {
        self.store
            .mark_order_recovery_checked(order_id, reason, checked_at)
    }
    fn find_orders_by_exchange_ids(
        &self,
        account_id: &str,
        exchange_order_ids: &[String],
    ) -> Result<Vec<Order>, StoreFailure> {
        self.store
            .find_orders_by_exchange_ids(account_id, exchange_order_ids)
    }
    fn list_fill_stop_history(
        &self,
        account_id: &str,
        fill_tag: &str,
        closed_reasons: &[&str],
        closed_prefixes: &[&str],
    ) -> Result<Vec<Order>, StoreFailure> {
        self.store
            .list_fill_stop_history(account_id, fill_tag, closed_reasons, closed_prefixes)
    }
    fn insert_fill(&self, fill: &Fill) -> Result<(), StoreFailure> {
        self.store.insert_fill(fill)
    }
    fn list_fills_by_order(&self, order_id: &str) -> Result<Vec<Fill>, StoreFailure> {
        self.store.list_fills_by_order(order_id)
    }
    fn list_fills(&self, account_id: &str, limit: usize) -> Result<Vec<Fill>, StoreFailure> {
        self.store.list_fills(account_id, limit)
    }
    fn upsert_equity_point(&self, point: &EquityPoint) -> Result<(), StoreFailure> {
        self.store.upsert_equity_point(point)
    }
    fn list_equity(
        &self,
        account_id: &str,
        limit: usize,
    ) -> Result<Vec<EquityPoint>, StoreFailure> {
        self.store.list_equity(account_id, limit)
    }
    fn execution_cursor(&self, account_id: &str) -> Result<ExchangeExecutionCursor, StoreFailure> {
        self.store.execution_cursor(account_id)
    }
    fn save_execution_cursor(
        &self,
        account_id: &str,
        cursor: &ExchangeExecutionCursor,
    ) -> Result<(), StoreFailure> {
        self.store.save_execution_cursor(account_id, cursor)
    }
    fn record_exchange_execution(
        &self,
        order_id: &str,
        trade_id: &str,
        executed_at: i64,
    ) -> Result<(), StoreFailure> {
        self.store
            .record_exchange_execution(order_id, trade_id, executed_at)
    }
    fn upsert_position_record(&self, record: &ExchangePositionRecord) -> Result<(), StoreFailure> {
        self.store.upsert_position_record(record)
    }
    fn latest_position_record_at(&self, account_id: &str) -> Result<Option<i64>, StoreFailure> {
        self.store.latest_position_record_at(account_id)
    }
    fn position_history_backfill(&self, account_id: &str) -> Result<Option<i64>, StoreFailure> {
        self.store.position_history_backfill(account_id)
    }
    fn set_position_history_backfill(
        &self,
        account_id: &str,
        before: Option<i64>,
    ) -> Result<(), StoreFailure> {
        self.store.set_position_history_backfill(account_id, before)
    }
    fn position_details_read(&self, account_id: &str) -> Result<bool, StoreFailure> {
        self.store.position_details_read(account_id)
    }
    fn set_position_details_read(&self, account_id: &str) -> Result<(), StoreFailure> {
        self.store.set_position_details_read(account_id)
    }
    fn instruments(&self) -> Vec<InstrumentSpecification> {
        self.instruments.to_vec()
    }
}

/// One piece of store work. It runs to completion with nothing else touching the store.
pub type StoreWork = Box<dyn FnOnce(&dyn LiveRows) + Send>;

/// Where the store lives. The future resolves once `work` has run, or once it never will (its
/// owner has stopped, or refuses this engine's writes), in which case `work` is dropped unrun.
pub trait StoreAccess: Send + Sync {
    fn run(&self, work: StoreWork) -> BoxFuture<'static, ()>;

    /// Why work was dropped unrun, when it was not because the owner stopped.
    fn refusal(&self) -> Option<String> {
        None
    }
}

pub type QuoteSource = Arc<dyn Fn(&str) -> Option<Quote> + Send + Sync>;
pub type Now = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type ArmedFlag = Arc<dyn Fn() -> bool + Send + Sync>;
pub type NewId = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Node's `OkxEngineDeps`. Live limits are not a dependency: they are re-read from the account
/// row on every call, as Node's `limits()` callback does.
pub struct EngineDeps {
    pub account_id: String,
    /// The exchange the engine reads from and sends orders through.
    pub venue: Arc<dyn VenueAdapter>,
    pub store: Arc<dyn StoreAccess>,
    pub get_quote: QuoteSource,
    pub now: Now,
    pub is_armed: ArmedFlag,
    /// `<prefix>_<unique>`; Node draws `crypto.randomUUID()`.
    pub new_id: NewId,
}

/// Why an engine call failed. `Display` is the message Node's thrown error carries.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// Node's plain `Error`s, such as `Unknown order <id>`.
    #[error("{0}")]
    Message(String),
    /// Node's `ProtectionChangeError`: a protection change refused part-way. `after` is set
    /// only when the protection in force was confirmed after the refusal.
    #[error("{message}")]
    ProtectionChange {
        message: String,
        after: Option<Box<Protection>>,
    },
    #[error(transparent)]
    Venue(#[from] VenueError),
    #[error(transparent)]
    Store(#[from] StoreFailure),
    /// The store's owner stopped before the work could run.
    #[error("The backend is shutting down")]
    Stopped,
    #[error("The OKX session was replaced or disconnected before order dispatch")]
    SessionRetired,
    #[error("NOT_ARMED: real-money orders are switched off for this account")]
    OpeningDisarmed,
    #[error(transparent)]
    LeverageSetup(VenueError),
    /// An opening order that no longer fits its account's ceilings, or whose ceilings could not
    /// be read again, just before it would have been sent.
    #[error("{0}")]
    Ceilings(String),
    /// A selected-position reduction refused before anything reached OKX, with any
    /// staged row already recorded as rejected. The caller may correct and resubmit
    /// under a new client order ID.
    #[error("{0}")]
    RefusedBeforeDispatch(String),
}

impl EngineError {
    fn message(text: impl Into<String>) -> Self {
        EngineError::Message(text.into())
    }
}

pub(crate) fn zero() -> Dec {
    Dec::parse("0").expect("0 is a decimal")
}

pub(crate) fn dec(text: &str) -> Result<Dec, EngineError> {
    // decimal.js's own text for a value it cannot read.
    Dec::parse(text)
        .map_err(|_| EngineError::message(format!("[DecimalError] Invalid argument: {text}")))
}

/// What the last sync read from OKX, and how it went.
#[derive(Default)]
struct State {
    balance: Option<AccountBalance>,
    positions: Vec<PositionView>,
    last_sync_at: Option<i64>,
    last_equity_at: i64,
    /// When the closed-position history was last read.
    last_history_at: i64,
    /// A history pass is out.
    history_running: bool,
    open_results: Vec<OpenPositionResult>,
    sync_error: Option<String>,
    /// Our protection per symbol, as the last sync read it back from OKX.
    protection: ProtectionMap,
    /// Exchange trade and side that the last observed protection belonged to.
    protection_keys: HashMap<String, String>,
    /// Per instrument, the last position whose size was reconciled with its entry fills.
    confirmed_entry_positions: HashMap<String, Held>,
    /// The last failed algo cancel, until a sync finishes with every cancel accepted.
    cancel_error: Option<String>,
    /// Per instId: consecutive syncs that found our protection but no position.
    missing_position: HashMap<String, Miss>,
    /// instIds where the last sync saw our algos live with no position: leftovers still being
    /// cancelled.
    leftovers: HashSet<String>,
    /// Exits given up since [`ExchangeEngine::take_dropped_exits`] last took them, oldest first.
    dropped_exits: Vec<DroppedExit>,
    /// Per symbol, a position whose fill has no working stop (exchanges without attached legs).
    unprotected: HashMap<String, protection::UnprotectedFill>,
    /// Per symbol in `unprotected`: consecutive syncs that found no position, and since when.
    unprotected_missing: HashMap<String, Miss>,
    /// Whether `unprotected` was rebuilt from the stored rows since this engine started.
    unprotected_rebuilt: bool,
    /// Whether a connection candidate's read-only pass may have marked `unprotected`. The active
    /// session may since have changed the rows those marks came from (removed the stop), so the
    /// first pass that maintains algos drops them and rebuilds from the stored rows.
    unprotected_read_only: bool,
    /// The read-only passes' marks, set aside by the first pass that maintains algos until its
    /// rebuild has read the stored rows. A pass that fails before then puts them back, so a
    /// report never vanishes while nothing has replaced it.
    unprotected_set_aside: Option<HashMap<String, UnprotectedFill>>,
    /// While rebuilding: per symbol and closing side (true for sells) with stored failed stops,
    /// the misses of a position not yet seen held.
    rebuild_misses: HashMap<(String, bool), Miss>,
    /// While rebuilding: the symbols and closing sides already rebuilt or found closed.
    rebuild_settled: HashSet<(String, bool)>,
    /// Per fill's stop row: when this engine first got an answer that the exchange has no
    /// record of it. Only an answer counts; a failed lookup says nothing.
    not_found_at: HashMap<String, i64>,
    /// Per instId and position side: the latest pass that saw no position on that side.
    absent_at: HashMap<(String, PositionSide), i64>,
    /// Per fill's stop refused as crossed and still waiting: the syncs in a row, since it was
    /// written, that saw no position on its side, and when its position was confirmed gone.
    crossed_absence: HashMap<String, protection::CrossedAbsence>,
    /// Per instId and position side: the latest pass that saw a position on the other side. A
    /// list may lag behind a fill and leave a position out, but never shows the wrong side.
    turned_at: HashMap<(String, PositionSide), i64>,
    /// Fill's stop rows confirmed absent that are never placed again: their position may not be
    /// the one held now, the exchange refused, or a lookup found them after all.
    not_replaced: HashSet<String>,
    /// Per symbol and position side: when a stop change or removal last superseded the stops
    /// written before it. A fill's stop lost before then is never placed again at its old level.
    stop_superseded_at: HashMap<(String, PositionSide), i64>,
    /// Per symbol and position side: a stop removal whose record on the lost stops failed to
    /// commit. Those stops still count as pending, so the owner can retry the removal.
    unrecorded_removal: HashMap<(String, PositionSide), i64>,
    /// Fill's stop rows this engine handed to the exchange. Only these may be placed again: a
    /// request from an earlier engine may still be in flight.
    sent_fill_stops: HashSet<String>,
    /// The instIds of fill's stops this engine sent or read: each pass records, from its first
    /// position read, which sides of them it saw without a position.
    fill_stop_inst_ids: HashSet<String>,
}

/// One exchange account's trading. Cheap to share: callers hold it in an `Arc`.
pub struct ExchangeEngine {
    deps: EngineDeps,
    state: Mutex<State>,
    dispatch: Arc<Mutex<DispatchState>>,
    /// Node's `serialized`: one operation at a time, in arrival order (tokio's mutex is fair), so
    /// two callers can never both pass the same exposure check. Sync takes the same queue.
    queue: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct DispatchState {
    retired: bool,
    staged_order: Option<UnsentOrder>,
    restore_order: Option<UnsentOrder>,
    /// Submissions refused before dispatch whose rejection could not be written yet.
    /// Kept apart from `restore_order`, so they never wait on a deferred restore.
    unsent_rejections: Vec<UnsentOrder>,
}

enum DeferredRestore {
    Required,
    AllowPending,
}

/// In-memory proof of non-dispatch for a staged order that needs finalizing.
pub struct UnsentOrder {
    /// The venue's name, which the stored reasons it matches and writes carry.
    venue: String,
    kind: Unsent,
}

enum Unsent {
    Submission(String),
    /// A submission refused before dispatch, with the refusal to record.
    Rejection {
        id: String,
        reason: String,
    },
    Deferred {
        original: Box<Order>,
        marker: Box<Order>,
    },
    /// A fill's stop written, before it was sent, together with the one other row that write
    /// changed: `stop` is the new stop row as inserted, `written` the other row as the same
    /// write left it, and `prior` that row before it. For a fill's first stop the other row is
    /// the entry's pending stop, which gave up the fill's coverage; for a stop placed again it is
    /// the never-arrived row, marked as placed again.
    FillStop {
        written: Box<Order>,
        prior: Box<Order>,
        stop: Box<Order>,
    },
}

impl UnsentOrder {
    fn new(venue: &dyn VenueAdapter, kind: Unsent) -> Self {
        UnsentOrder {
            venue: venue.name().to_string(),
            kind,
        }
    }

    fn id(&self) -> &str {
        match &self.kind {
            Unsent::Submission(id) | Unsent::Rejection { id, .. } => id,
            Unsent::Deferred { original, .. } => &original.id,
            Unsent::FillStop { stop, .. } => &stop.id,
        }
    }

    pub fn finalize(
        &self,
        rows: &dyn LiveRows,
        account_id: &str,
        now: i64,
    ) -> Result<Option<Order>, EngineError> {
        if let Unsent::FillStop {
            written,
            prior,
            stop,
        } = &self.kind
        {
            return self.finalize_fill_stop(rows, account_id, now, written, prior, stop);
        }
        let mut current = None;
        rows.transaction(&mut || {
            if let Some(mut order) = rows
                .get_order(self.id())?
                .filter(|order| order.account_id == account_id)
            {
                if self.restore(&mut order, now) {
                    rows.save_order(&order)?;
                }
                current = Some(order);
            }
            Ok(())
        })?;
        Ok(current)
    }

    /// The stop never left: it is recorded as never sent, and the other row goes back to `prior`
    /// (the fill to the pending stop, or the old stop to never arrived), in one transaction so
    /// the fill is never both covered and uncovered. Only while both
    /// rows are still as this session left them: anything else was moved by a later session,
    /// which owns what it did.
    fn finalize_fill_stop(
        &self,
        rows: &dyn LiveRows,
        account_id: &str,
        now: i64,
        written: &Order,
        prior: &Order,
        stop: &Order,
    ) -> Result<Option<Order>, EngineError> {
        let mut current = None;
        rows.transaction(&mut || {
            current = rows
                .get_order(&stop.id)?
                .filter(|order| order.account_id == account_id);
            let Some(found) = current.as_ref() else {
                return Ok(());
            };
            // A connection candidate cannot see this proof, so its lookup may already have
            // expired the never-sent stop.
            let mut expired = stop.clone();
            expired.status = OrderStatus::Canceled;
            expired.reject_reason = Some(protection::algo_not_arrived(&self.venue));
            expired.updated_at = found.updated_at;
            if (*found != *stop && *found != expired)
                || rows.get_order(&written.id)?.as_ref() != Some(written)
            {
                return Ok(());
            }
            let mut never_sent = stop.clone();
            never_sent.status = OrderStatus::Rejected;
            never_sent.reject_reason = Some(EngineError::SessionRetired.to_string());
            never_sent.updated_at = now;
            rows.save_order(&never_sent)?;
            rows.save_order(prior)?;
            current = Some(never_sent);
            Ok(())
        })?;
        Ok(current)
    }

    fn restore(&self, order: &mut Order, now: i64) -> bool {
        if order
            .exchange_order_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        {
            return false;
        }
        // A connection candidate cannot see this proof, so its readback may already have
        // expired the never-sent order. The proof is the accurate record.
        let venue = self.venue.as_str();
        let expired_unsent = order.status == OrderStatus::Canceled
            && order.reject_reason.as_ref().is_some_and(|reason| {
                *reason == order_not_arrived(venue) || *reason == order_unconfirmed(venue)
            });
        match &self.kind {
            Unsent::Submission(_) if order.status == OrderStatus::Open || expired_unsent => {
                order.status = OrderStatus::Rejected;
                order.reject_reason = Some(EngineError::SessionRetired.to_string());
                order.updated_at = now;
            }
            Unsent::Rejection { reason, .. }
                if order.status == OrderStatus::Open || expired_unsent =>
            {
                order.status = OrderStatus::Rejected;
                order.reject_reason = Some(reason.clone());
                order.updated_at = now;
            }
            Unsent::Deferred { original, marker } => {
                if *order != **marker {
                    // A connection's readback may already have expired this marker.
                    // Confirm it is still the same attempt before restoring its intent.
                    let mut expired = marker.as_ref().clone();
                    expired.status = OrderStatus::Canceled;
                    // A crossed stop's market exit is not a reached target, so sync expires
                    // it as a plain order.
                    expired.reject_reason = Some(if protection::is_reached_exit(marker) {
                        protection::reached_exit_unconfirmed(venue)
                    } else if marker.order_type == OrderType::Market {
                        order_unconfirmed(venue)
                    } else {
                        protection::algo_not_arrived(venue)
                    });
                    expired.updated_at = order.updated_at;
                    if *order != expired {
                        return false;
                    }
                }
                order.clone_from(original);
            }
            _ => return false,
        }
        true
    }
}

impl DispatchState {
    fn check(&self) -> Result<(), EngineError> {
        if self.retired {
            return Err(EngineError::SessionRetired);
        }
        Ok(())
    }
}

struct StagedOrder<'a>(&'a Mutex<DispatchState>);

impl Drop for StagedOrder<'_> {
    fn drop(&mut self) {
        let mut dispatch = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        dispatch.staged_order = None;
    }
}

/// The registry as one operation saw it.
pub(crate) struct Registry(Vec<InstrumentSpecification>);

impl Registry {
    /// Node's `getInstrument`.
    pub(crate) fn get(&self, symbol: &str) -> Result<&InstrumentSpecification, EngineError> {
        self.0
            .iter()
            .find(|spec| spec.symbol == symbol)
            .ok_or_else(|| EngineError::message(format!("Unknown instrument {symbol}")))
    }

    /// Node's `fromInstId`: unknown instIds are not ours to show.
    pub(crate) fn symbol_of_inst_id(
        &self,
        venue: &dyn VenueAdapter,
        inst_id: &str,
    ) -> Option<&InstrumentSpecification> {
        self.0
            .iter()
            .find(|spec| venue.instrument_id(&spec.symbol) == inst_id)
    }
}

/// A protection leg row: closes the position, and is changed only through protection settings.
pub(crate) fn is_leg(order: &Order) -> bool {
    order.close_position
        && matches!(
            order.order_type,
            OrderType::StopMarket | OrderType::TakeProfitMarket | OrderType::TrailingStopMarket
        )
}

fn status_text(status: OrderStatus) -> &'static str {
    match status {
        OrderStatus::Open => "OPEN",
        OrderStatus::Filled => "FILLED",
        OrderStatus::Canceled => "CANCELED",
        OrderStatus::Rejected => "REJECTED",
    }
}

pub(crate) fn side_text(side: PositionSide) -> &'static str {
    match side {
        PositionSide::Long => "LONG",
        PositionSide::Short => "SHORT",
    }
}

/// What `submit` reads before deciding: everything Node reads synchronously at that point.
struct Prepared {
    prior: Option<(Order, Vec<Fill>)>,
    limits: RiskSettings,
    fees: PaperAccountConfig,
    registry: Registry,
    open_orders: Vec<Order>,
    equity: Vec<EquityPoint>,
}

/// What an order was found to fit before it is sent.
struct Checked<'a> {
    limits: &'a RiskSettings,
    /// The side of the position held on its pair then.
    held_side: Option<PositionSide>,
    /// See [`ExchangeEngine::place_sized_order`].
    sized_risk_pct: Option<f64>,
}

struct SelectedClose {
    id: String,
    side: PositionSide,
    contracts: Dec,
    held: Dec,
    selection: CloseSelection,
}

struct CloseIntent {
    account_id: String,
    symbol: String,
    fraction: f64,
    client_order_id: String,
    position_id: Option<String>,
    /// The size the owner agreed to close. Any other is refused, and so is this one while an
    /// earlier close has no answer.
    agreed: Option<String>,
    agent_id: Option<String>,
    decision_id: Option<String>,
}

impl Prepared {
    fn take_duplicate(&mut self) -> Option<OrderResult> {
        let (order, fills) = self.prior.take()?;
        Some(OrderResult {
            order,
            fills,
            duplicate: true,
        })
    }
}

impl ExchangeEngine {
    pub fn new(deps: EngineDeps) -> Arc<Self> {
        Arc::new(ExchangeEngine {
            deps,
            state: Mutex::new(State::default()),
            dispatch: Arc::new(Mutex::new(DispatchState::default())),
            queue: tokio::sync::Mutex::new(()),
        })
    }

    /// Stops new dispatches and returns the orders that never reached handoff.
    pub fn retire(&self) -> Vec<UnsentOrder> {
        let mut dispatch = self.dispatch();
        dispatch.retired = true;
        // Finalize the current submission first if an older restore keeps failing.
        let mut unsent: Vec<UnsentOrder> =
            [dispatch.staged_order.take(), dispatch.restore_order.take()]
                .into_iter()
                .flatten()
                .collect();
        unsent.append(&mut dispatch.unsent_rejections);
        unsent
    }

    pub(super) fn check_dispatch(&self) -> Result<(), EngineError> {
        // Retirement before this handoff forbids a mutation. After handoff,
        // a request with an unknown outcome must be resolved by lookup.
        self.dispatch().check()
    }

    fn dispatch(&self) -> MutexGuard<'_, DispatchState> {
        self.dispatch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stage_order(&self, order: UnsentOrder) -> Result<StagedOrder<'_>, EngineError> {
        let mut dispatch = self.dispatch();
        dispatch.check()?;
        // The account's queue allows at most one submission at a time.
        debug_assert!(dispatch.staged_order.is_none());
        dispatch.staged_order = Some(order);
        Ok(StagedOrder(&self.dispatch))
    }

    fn abandon_staged_order(&self) -> Result<(), EngineError> {
        let mut dispatch = self.dispatch();
        dispatch.check()?;
        debug_assert!(dispatch.restore_order.is_none());
        dispatch.restore_order = dispatch.staged_order.take();
        Ok(())
    }

    /// Whether `id` was refused before dispatch and its rejection is still unwritten.
    pub(super) fn is_unsent_rejection(&self, id: &str) -> bool {
        self.dispatch()
            .unsent_rejections
            .iter()
            .any(|pending| pending.id() == id)
    }

    /// Writes the rejections held in memory. Each one that still fails stays held.
    pub(super) async fn finalize_unsent_rejections(&self) -> Result<(), EngineError> {
        if self.dispatch().unsent_rejections.is_empty() {
            return Ok(());
        }
        let dispatch = self.dispatch.clone();
        let account_id = self.deps.account_id.clone();
        let now = self.now();
        self.rows(move |rows| {
            let mut dispatch = dispatch.lock().unwrap_or_else(PoisonError::into_inner);
            let mut failure = None;
            for pending in std::mem::take(&mut dispatch.unsent_rejections) {
                if let Err(error) = pending.finalize(rows, &account_id, now) {
                    failure.get_or_insert(error);
                    dispatch.unsent_rejections.push(pending);
                }
            }
            failure.map_or(Ok(()), Err)
        })
        .await
    }

    async fn restore_unsent_order(&self) -> Result<Option<Order>, EngineError> {
        if self.dispatch().restore_order.is_none() {
            return Ok(None);
        }
        let dispatch = self.dispatch.clone();
        let account_id = self.deps.account_id.clone();
        let now = self.now();
        self.rows(move |rows| {
            let mut dispatch = dispatch.lock().unwrap_or_else(PoisonError::into_inner);
            dispatch.check()?;
            let Some(pending) = dispatch.restore_order.as_ref() else {
                return Ok(None);
            };
            let restored = pending.finalize(rows, &account_id, now)?;
            // A failed transaction leaves the token for the next queued operation or retirement.
            dispatch.restore_order = None;
            Ok(restored)
        })
        .await
    }

    fn handoff_order(&self, order: &Order) -> Result<(), EngineError> {
        let mut dispatch = self.dispatch();
        dispatch.check()?;
        if !order.reduce_only && !(self.deps.is_armed)() {
            return Err(EngineError::OpeningDisarmed);
        }
        if dispatch
            .staged_order
            .as_ref()
            .is_some_and(|pending| pending.id() == order.id)
        {
            dispatch.staged_order = None;
        }
        Ok(())
    }

    /// [`Self::handoff_order`] for a protective algo, which is sent armed or not: a stop guards
    /// a position already held, and protection must stay possible when disarmed.
    pub(super) fn handoff_algo(&self, id: &str) -> Result<(), EngineError> {
        let mut dispatch = self.dispatch();
        dispatch.check()?;
        if dispatch
            .staged_order
            .as_ref()
            .is_some_and(|pending| pending.id() == id)
        {
            dispatch.staged_order = None;
        }
        Ok(())
    }

    /// The exchange's display name, as its adapter gives it ("OKX", "Bybit").
    pub fn venue_name(&self) -> &str {
        self.deps.venue.name()
    }

    pub fn account_id(&self) -> &str {
        &self.deps.account_id
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing panics halfway through updating the state, so a poisoned lock is still whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> i64 {
        (self.deps.now)()
    }

    pub fn last_sync(&self) -> Option<i64> {
        self.state().last_sync_at
    }

    /// The sync failure, else the last failed algo cancel. Only the first makes the account
    /// unhealthy.
    pub fn error(&self) -> Option<String> {
        let state = self.state();
        state
            .sync_error
            .clone()
            .or_else(|| state.cancel_error.clone())
    }

    pub fn healthy(&self) -> bool {
        let now = self.now();
        let state = self.state();
        state.sync_error.is_none()
            && state
                .last_sync_at
                .is_some_and(|at| now - at <= MAX_SNAPSHOT_AGE_MS)
    }

    /// Runs `work` on the store and returns its answer.
    pub(crate) async fn rows<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn LiveRows) -> Result<T, EngineError> + Send + 'static,
    ) -> Result<T, EngineError> {
        let (answer, answered) = oneshot::channel();
        self.deps
            .store
            .run(Box::new(move |rows| {
                let _ = answer.send(work(rows));
            }))
            .await;
        answered.await.map_err(|_| {
            self.deps
                .store
                .refusal()
                .map_or(EngineError::Stopped, EngineError::Message)
        })?
    }

    pub(crate) async fn registry(&self) -> Result<Registry, EngineError> {
        self.rows(|rows| Ok(Registry(rows.instruments()))).await
    }

    /// Runs one operation in the account's queue, on its own task, so it finishes even if the
    /// caller stops waiting: an order half sent must still be recorded.
    async fn queued<T: Send + 'static>(
        self: &Arc<Self>,
        restore: DeferredRestore,
        work: impl FnOnce(Arc<Self>) -> BoxFuture<'static, Result<T, EngineError>> + Send + 'static,
    ) -> Result<T, EngineError> {
        let engine = self.clone();
        tokio::spawn(async move {
            let _turn = engine.queue.lock().await;
            // A held rejection is retried on every turn. While it fails, sync skips its
            // order and an exact retry still sees it open, never sent.
            let _ = engine.finalize_unsent_rejections().await;
            if matches!(restore, DeferredRestore::Required) {
                engine.restore_unsent_order().await?;
            }
            work(engine.clone()).await
        })
        .await
        .map_err(|_| {
            EngineError::message(format!(
                "The {} operation failed unexpectedly",
                self.deps.venue.name()
            ))
        })?
    }

    /// Node's `getBalance`.
    pub fn balance(&self) -> Result<AccountBalance, EngineError> {
        self.state().balance.clone().ok_or_else(|| {
            EngineError::message(format!("No balance from {} yet", self.deps.venue.name()))
        })
    }

    /// Last synced balance, for read models that must not fail while disconnected.
    pub fn cached_balance(&self) -> Option<AccountBalance> {
        self.state().balance.clone()
    }

    /// The positions OKX reported on the last sync.
    pub fn positions(&self) -> Vec<PositionView> {
        self.state().positions.clone()
    }

    pub async fn open_orders(&self, account_id: &str) -> Result<Vec<Order>, EngineError> {
        let account_id = account_id.to_string();
        self.rows(move |rows| Ok(rows.list_open_orders(&account_id)?))
            .await
    }

    /// Change since 00:00 UTC, for the daily-loss limit.
    pub async fn daily_risk(&self, account_id: &str) -> Result<DailyRisk, EngineError> {
        let balance = self.balance()?;
        let account_id = account_id.to_string();
        let equity = self
            .rows(move |rows| Ok(rows.list_equity(&account_id, 2000)?))
            .await?;
        self.daily_risk_of(&balance, &equity)
    }

    /// [`Self::daily_risk`] over equity points the caller already read (the latest 2000), for a
    /// caller that owns the store and cannot wait on it.
    pub fn daily_risk_from(&self, equity: &[EquityPoint]) -> Result<DailyRisk, EngineError> {
        self.daily_risk_of(&self.balance()?, equity)
    }

    fn daily_risk_of(
        &self,
        balance: &AccountBalance,
        equity: &[EquityPoint],
    ) -> Result<DailyRisk, EngineError> {
        let base = day_start_equity(equity, self.now(), &balance.equity);
        Ok(DailyRisk {
            daily_pnl: dec(&balance.equity)?.sub(&dec(&base)?).to_fixed(),
            day_start_equity: base,
        })
    }

    pub async fn place_order(
        self: &Arc<Self>,
        request: OrderRequest,
    ) -> Result<OrderResult, EngineError> {
        self.place_request(request, None).await
    }

    /// [`Self::place_order`] for an agent's entry, whose quantity was worked out to lose at most
    /// `risk_pct` percent of the equity at its stop. The owner can lower the account's risk per
    /// trade after that, and the quantity is then too large, so the order is refused.
    pub async fn place_sized_order(
        self: &Arc<Self>,
        request: OrderRequest,
        risk_pct: f64,
    ) -> Result<OrderResult, EngineError> {
        self.place_request(request, Some(risk_pct)).await
    }

    async fn place_request(
        self: &Arc<Self>,
        request: OrderRequest,
        sized_risk_pct: Option<f64>,
    ) -> Result<OrderResult, EngineError> {
        self.queued(DeferredRestore::Required, move |engine| {
            Box::pin(async move {
                let mut prepared = engine
                    .prepare(&request.account_id, &request.client_order_id)
                    .await?;
                if let Some(prior) = prepared.take_duplicate() {
                    if request.reduce_only == Some(true) {
                        let order_id = prior.order.id.clone();
                        let stored = engine
                            .rows(move |rows| Ok(rows.close_selection(&order_id)?))
                            .await?;
                        if stored.is_some_and(|stored| {
                            matches!(stored.amount, CloseAmount::Quantity { .. })
                        }) {
                            // The key already names a selected reduction, so this is not
                            // a refusal before dispatch.
                            return Err(EngineError::message(close_changed_text(
                                engine.deps.venue.as_ref(),
                            )));
                        }
                    }
                    return Ok(prior);
                }
                if request.reduce_only == Some(true) {
                    return Err(EngineError::message(format!(
                        "Select an {} position for this reduce-only order",
                        engine.deps.venue.name()
                    )));
                }
                engine.submit(request, None, prepared, sized_risk_pct).await
            })
        })
        .await
    }

    pub async fn reduce_position(
        self: &Arc<Self>,
        request: OrderRequest,
        position_id: String,
    ) -> Result<OrderResult, EngineError> {
        let key = (request.account_id.clone(), request.client_order_id.clone());
        // The refusal is recorded under the request's key, as any refused order is, so
        // that a retry under the same key finds it instead of claiming the key anew.
        let claim = dec(&request.quantity).ok().map(|quantity| {
            let selection = CloseSelection {
                position_id: Some(position_id.clone()),
                amount: CloseAmount::Quantity {
                    quantity: quantity.to_fixed(),
                    limit_price: request
                        .price
                        .as_deref()
                        .and_then(|price| dec(price).ok())
                        .map(|price| price.to_fixed()),
                },
            };
            (self.build_order(&request), selection)
        });
        let result = self.reduce_selected(request, position_id).await;
        self.confirm_not_dispatched(result, &key.0, &key.1, claim)
            .await
    }

    async fn reduce_selected(
        self: &Arc<Self>,
        request: OrderRequest,
        position_id: String,
    ) -> Result<OrderResult, EngineError> {
        self.queued(DeferredRestore::AllowPending, move |engine| {
            Box::pin(async move {
                let mut request = request;
                if request.reduce_only != Some(true)
                    || request.stop_loss.is_some()
                    || request.take_profit.is_some()
                    || request.trailing_stop.is_some()
                    || !request.trailing_stages.is_empty()
                {
                    return Err(EngineError::message(
                        "A selected position requires a reduce-only order without attached protection",
                    ));
                }
                let limit_price = if request.order_type == EntryOrderType::Limit {
                    let price = request.price.as_deref().ok_or_else(|| {
                        EngineError::message("A reduce-only limit order requires a price")
                    })?;
                    let value = dec(price)?;
                    if !value.gt(&zero()) {
                        return Err(EngineError::message("Limit price must be positive"));
                    }
                    Some(value)
                } else {
                    None
                };
                request.price = limit_price.as_ref().map(Dec::to_fixed);
                let quantity = dec(&request.quantity)?;
                let selection = CloseSelection {
                    position_id: Some(position_id),
                    amount: CloseAmount::Quantity {
                        quantity: quantity.to_fixed(),
                        limit_price: request.price.clone(),
                    },
                };
                let mut prepared = engine.prepare(&request.account_id, &request.client_order_id).await?;
                if let Some(prior) = prepared.take_duplicate() {
                    if prior.order.side != request.side {
                        return Err(close_retry_changed());
                    }
                    return engine.check_close_retry(prior, &request.symbol, &selection).await;
                }
                if let Some(price) = limit_price {
                    let tick = &prepared.registry.get(&request.symbol)?.price_tick;
                    let aligned = price.round_to_step(&dec(tick)?).map_err(step_error)?;
                    if !price.eq_value(&aligned) {
                        return Err(EngineError::message(format!(
                            "Reduction limit price must be a multiple of {tick}"
                        )));
                    }
                }
                let (position, leverage) = engine
                    .read_selected_close(&request.symbol, selection, &prepared.registry)
                    .await?;
                if !quantity.gt(&zero()) || quantity.gt(&position.held) {
                    return Err(EngineError::RefusedBeforeDispatch(
                        "Reduction quantity must be positive and cannot exceed the selected position"
                            .into(),
                    ));
                }
                request.leverage = leverage;
                engine.submit(request, Some(position), prepared, None).await
            })
        })
        .await
    }

    /// Reduce-only market close of a fraction. Works even when disarmed: exits must always be
    /// possible. The fraction is sized inside the account's queue from the position as it is
    /// then, so two overlapping half closes leave a quarter, not nothing.
    pub async fn close_position(
        self: &Arc<Self>,
        account_id: &str,
        symbol: &str,
        fraction: f64,
        client_order_id: &str,
    ) -> Result<OrderResult, EngineError> {
        self.close_selected_position(account_id, symbol, fraction, client_order_id, None, None)
            .await
    }

    /// `agreed` is the size the owner was shown, for a close that must not take any other.
    pub async fn close_selected_position(
        self: &Arc<Self>,
        account_id: &str,
        symbol: &str,
        fraction: f64,
        client_order_id: &str,
        position_id: Option<&str>,
        agreed: Option<&str>,
    ) -> Result<OrderResult, EngineError> {
        self.dispatch_close(CloseIntent {
            account_id: account_id.to_owned(),
            symbol: symbol.to_owned(),
            fraction,
            client_order_id: client_order_id.to_owned(),
            position_id: position_id.map(str::to_owned),
            agreed: agreed.map(str::to_owned),
            agent_id: None,
            decision_id: None,
        })
        .await
    }

    pub async fn close_agent_position(
        self: &Arc<Self>,
        request: OrderRequest,
        position_id: String,
    ) -> Result<OrderResult, EngineError> {
        self.dispatch_close(CloseIntent {
            account_id: request.account_id,
            symbol: request.symbol,
            fraction: 1.0,
            client_order_id: request.client_order_id,
            position_id: Some(position_id),
            agreed: None,
            agent_id: request.agent_id,
            decision_id: request.decision_id,
        })
        .await
    }

    async fn dispatch_close(
        self: &Arc<Self>,
        intent: CloseIntent,
    ) -> Result<OrderResult, EngineError> {
        let key = (intent.account_id.clone(), intent.client_order_id.clone());
        let result = self.dispatch_close_queued(intent).await;
        // A fractional close cannot build its order once the position is gone, so only
        // a refusal already recorded on its own row stays NOT_DISPATCHED.
        self.confirm_not_dispatched(result, &key.0, &key.1, None)
            .await
    }

    /// A refusal before dispatch tells the client to drop its key, so it holds only while
    /// this session owns that key and nothing was sent under it. A retired session cannot
    /// see what its successor did. Otherwise the key is claimed in the store, atomically by
    /// its unique constraint: a refusal recorded under it settles any later request with
    /// the same key, and a key already taken means another request may have sent an order.
    /// Then the refusal is a plain error, and the client resolves the key by lookup.
    async fn confirm_not_dispatched(
        &self,
        result: Result<OrderResult, EngineError>,
        account_id: &str,
        client_order_id: &str,
        claim: Option<(Order, CloseSelection)>,
    ) -> Result<OrderResult, EngineError> {
        let Err(EngineError::RefusedBeforeDispatch(message)) = result else {
            return result;
        };
        if self.dispatch().retired {
            return Err(EngineError::Message(message));
        }
        let (account_id, client_order_id) = (account_id.to_owned(), client_order_id.to_owned());
        let used = self
            .rows(move |rows| Ok(rows.get_order_by_client_id(&account_id, &client_order_id)?))
            .await;
        let claimed = match used {
            // The final recheck recorded this session's own rejection of the same refusal.
            Ok(Some(order)) => {
                order.status == OrderStatus::Rejected
                    && order.reject_reason.as_deref() == Some(message.as_str())
            }
            Ok(None) => match claim {
                Some((order, selection)) => self
                    .reject(order, message.clone(), Some(selection))
                    .await
                    .is_ok(),
                None => false,
            },
            Err(_) => false,
        };
        if claimed {
            Err(EngineError::RefusedBeforeDispatch(message))
        } else {
            Err(EngineError::Message(message))
        }
    }

    async fn dispatch_close_queued(
        self: &Arc<Self>,
        intent: CloseIntent,
    ) -> Result<OrderResult, EngineError> {
        self.queued(DeferredRestore::AllowPending, move |engine| {
            Box::pin(async move {
                let CloseIntent {
                    account_id,
                    symbol,
                    fraction,
                    client_order_id,
                    position_id,
                    agreed,
                    agent_id,
                    decision_id,
                } = intent;
                let mut prepared = engine.prepare(&account_id, &client_order_id).await?;
                if let Some(prior) = prepared.take_duplicate() {
                    let selection = CloseSelection {
                        position_id,
                        amount: CloseAmount::Fraction(fraction),
                    };
                    return engine.check_close_retry(prior, &symbol, &selection).await;
                }
                let (mut request, position) = engine
                    .close_request(
                        account_id,
                        symbol,
                        fraction,
                        client_order_id,
                        position_id.as_deref(),
                    )
                    .await?;
                if let Some(agreed) = agreed {
                    let unanswered = prepared.open_orders.iter().any(|order| {
                        order.order_type == OrderType::Market
                            && order.reduce_only
                            && order.symbol == request.symbol
                            && order.side == request.side
                    });
                    if unanswered {
                        return Err(EngineError::RefusedBeforeDispatch(
                            "An earlier order to close this position has no answer yet. Wait until it is known what became of it.".into(),
                        ));
                    }
                    if !position.held.eq_value(&dec(&agreed)?) {
                        return Err(close_changed(engine.deps.venue.as_ref()));
                    }
                }
                request.agent_id = agent_id;
                request.decision_id = decision_id;
                engine.submit(request, Some(position), prepared, None).await
            })
        })
        .await
    }

    async fn check_close_retry(
        &self,
        prior: OrderResult,
        symbol: &str,
        selection: &CloseSelection,
    ) -> Result<OrderResult, EngineError> {
        let order_id = prior.order.id.clone();
        let stored = self
            .rows(move |rows| Ok(rows.close_selection(&order_id)?))
            .await?;
        // Preserve same-symbol fraction retries from before their inputs were stored. A
        // request bound to a position needs a stored selection: without one it cannot
        // tell whether the earlier close reduced the position it names.
        let matches = stored.as_ref().map_or_else(
            || {
                selection.position_id.is_none()
                    && matches!(selection.amount, CloseAmount::Fraction(_))
            },
            |stored| stored == selection,
        );
        if !prior.order.reduce_only || prior.order.symbol != symbol || !matches {
            return Err(close_retry_changed());
        }
        Ok(prior)
    }

    async fn read_selected_close(
        &self,
        symbol: &str,
        selection: CloseSelection,
        registry: &Registry,
    ) -> Result<(SelectedClose, u32), EngineError> {
        let venue = self.deps.venue.as_ref();
        let spec = registry.get(symbol)?;
        // The cached size can predate a fill or an unanswered reduce-only order.
        let positions = self.deps.venue.positions().await?;
        let (position, side, contracts) =
            select_close(venue, &positions, symbol, selection.position_id.as_deref())?;
        let held = contracts.mul(&dec(&spec.venue_contract_value)?);
        Ok((
            SelectedClose {
                id: views::position_id(venue, position, side),
                side,
                contracts,
                held,
                selection,
            },
            views::leverage_of(position),
        ))
    }

    async fn close_request(
        &self,
        account_id: String,
        symbol: String,
        fraction: f64,
        client_order_id: String,
        position_id: Option<&str>,
    ) -> Result<(OrderRequest, SelectedClose), EngineError> {
        let registry = self.registry().await?;
        let spec = registry.get(&symbol)?;
        let selection = CloseSelection {
            position_id: position_id.map(str::to_owned),
            amount: CloseAmount::Fraction(fraction),
        };
        let (position, leverage) = self
            .read_selected_close(&symbol, selection, &registry)
            .await?;
        let quantity = if fraction >= 1.0 {
            position.held.clone()
        } else {
            let step = dec(&spec.quantity_step)?;
            position
                .held
                .mul(&Dec::from_js_number(fraction))
                .floor_to_step(&step)
                .map_err(|_| EngineError::message("Invalid quantity step"))?
        };
        let request = OrderRequest {
            trailing_stages: Vec::new(),
            account_id,
            client_order_id,
            symbol,
            side: match position.side {
                PositionSide::Long => OrderSide::Sell,
                PositionSide::Short => OrderSide::Buy,
            },
            order_type: EntryOrderType::Market,
            quantity: quantity.to_fixed(),
            price: None,
            leverage,
            reduce_only: Some(true),
            stop_loss: None,
            take_profit: None,
            trailing_stop: None,
            agent_id: None,
            decision_id: None,
        };
        Ok((request, position))
    }

    pub async fn cancel_order(self: &Arc<Self>, order_id: &str) -> Result<(), EngineError> {
        let order_id = order_id.to_string();
        self.queued(DeferredRestore::AllowPending, move |engine| {
            Box::pin(async move {
                let id = order_id.clone();
                let (order, registry) = engine
                    .rows(move |rows| Ok((rows.get_order(&id)?, Registry(rows.instruments()))))
                    .await?;
                let mut order = order
                    .ok_or_else(|| EngineError::message(format!("Unknown order {order_id}")))?;
                // OKX accepts a cancellation by client ID. Only this order's
                // own recovery can change it from a market order to an unsent algo.
                let needs_restore = engine
                    .dispatch()
                    .restore_order
                    .as_ref()
                    .is_some_and(|pending| pending.id() == order.id);
                if needs_restore {
                    if let Some(restored) = engine
                        .restore_unsent_order()
                        .await?
                        .filter(|restored| restored.id == order.id)
                    {
                        order = restored;
                    }
                }
                if order.status != OrderStatus::Open {
                    return Err(EngineError::message(format!(
                        "Order {order_id} is {}",
                        status_text(order.status)
                    )));
                }
                // A protective algo is not an order on OKX, and removing one may need arming.
                if is_leg(&order) {
                    return Err(EngineError::message(format!(
                        "Change protection on {} through the protection settings",
                        engine.deps.venue.name()
                    )));
                }
                engine.check_dispatch()?;
                let client_id = engine.deps.venue.client_order_id(&order.client_order_id);
                engine
                    .deps
                    .venue
                    .cancel_order(&order.symbol, &client_id)
                    .await?;
                engine.sync_order(&mut order, &registry).await
            })
        })
        .await
    }

    /// Full reconciliation with the exchange. Throws, and marks the account unhealthy, on failure.
    pub async fn sync(self: &Arc<Self>) -> Result<(), EngineError> {
        self.queued(DeferredRestore::AllowPending, |engine| {
            Box::pin(async move {
                match engine.restore_unsent_order().await {
                    Ok(_) => engine.sync_now().await,
                    Err(error @ (EngineError::Stopped | EngineError::SessionRetired)) => Err(error),
                    Err(error) => {
                        // Failed recovery only blocks more deferred submissions. Orders
                        // already at OKX can still fill and must be reconciled.
                        match engine.sync_without_deferred_orders().await {
                            Err(EngineError::Stopped) => Err(EngineError::Stopped),
                            _ => Err(error),
                        }
                    }
                }
            })
        })
        .await
    }

    /// A connection candidate can read back orders while the current session still
    /// owns dispatch. It sends nothing to OKX: deferred exits, covers and cleanup
    /// cancels wait for the first sync after registration.
    pub async fn sync_before_registration(self: &Arc<Self>) -> Result<(), EngineError> {
        self.queued(DeferredRestore::Required, |engine| {
            Box::pin(async move { engine.sync_read_only().await })
        })
        .await
    }

    /// Starts a history pass as a task of its own (see [`ExchangeEngine::sync_position_history`]).
    /// Only the arena reads the history, so a failure must not make the account unhealthy (that
    /// pauses its agents); the pass is tried again after the next sync.
    pub fn spawn_position_history(self: &Arc<Self>) {
        let engine = self.clone();
        tokio::spawn(async move {
            let _ = engine.sync_position_history().await;
        });
    }

    /// [`Self::positions`] and [`Self::open_results`] of one and the same sync.
    pub fn positions_and_results(&self) -> (Vec<PositionView>, Vec<OpenPositionResult>) {
        let state = self.state();
        (state.positions.clone(), state.open_results.clone())
    }

    /// What each open position has made so far, as of the last sync.
    pub fn open_results(&self) -> Vec<OpenPositionResult> {
        self.state().open_results.clone()
    }

    async fn prepare(
        &self,
        account_id: &str,
        client_order_id: &str,
    ) -> Result<Prepared, EngineError> {
        let (account_id, client_order_id) = (account_id.to_string(), client_order_id.to_string());
        let own = self.deps.account_id.clone();
        self.rows(move |rows| {
            let prior = match rows.get_order_by_client_id(&account_id, &client_order_id)? {
                Some(order) => {
                    let fills = rows.list_fills_by_order(&order.id)?;
                    Some((order, fills))
                }
                None => None,
            };
            let account = rows.get_account(&own)?;
            let fees = account
                .as_ref()
                .map_or_else(default_account_config, |account| account.config.clone());
            let limits = account
                .and_then(|account| account.live_limits)
                .unwrap_or_else(default_live_limits);
            Ok(Prepared {
                prior,
                limits,
                fees,
                registry: Registry(rows.instruments()),
                open_orders: rows.list_open_orders(&account_id)?,
                equity: rows.list_equity(&account_id, 2000)?,
            })
        })
        .await
    }

    async fn submit(
        &self,
        request: OrderRequest,
        fresh_position: Option<SelectedClose>,
        prepared: Prepared,
        sized_risk_pct: Option<f64>,
    ) -> Result<OrderResult, EngineError> {
        let venue = self.deps.venue.as_ref();
        let close_selection = fresh_position
            .as_ref()
            .map(|position| position.selection.clone());
        let registry = &prepared.registry;
        let mut order = self.build_order(&request);
        align_to_tick(&mut order, registry)?;
        let position = match &fresh_position {
            Some(position) => Some((position.side, position.held.clone())),
            None => self
                .positions()
                .into_iter()
                .find(|p| p.position.symbol == request.symbol)
                .map(|p| dec(&p.position.quantity).map(|qty| (p.position.side, qty)))
                .transpose()?,
        };
        if order.reduce_only {
            if let Some((_, held)) = &position {
                order.quantity = dec(&order.quantity)?.min(held).to_fixed();
            }
        }

        let held_side = position.map(|(side, _)| side);
        let refusal = self
            .pre_trade_refusal(&order, held_side, &prepared)?
            .or_else(|| refusal::sizing_refusal(sized_risk_pct, &prepared.limits));
        let contracts = to_contracts(&order, registry)?;
        let spec = registry.get(&order.symbol)?;
        let executable_quantity = contracts.mul(&dec(&spec.venue_contract_value)?);
        if close_selection
            .as_ref()
            .is_some_and(|selection| matches!(selection.amount, CloseAmount::Quantity { .. }))
            && !executable_quantity.eq_value(&dec(&order.quantity)?)
        {
            return Err(EngineError::message(format!(
                "Reduction quantity must be a multiple of {}",
                spec.quantity_step
            )));
        }
        if refusal.is_some() || contracts.lte(&zero()) {
            let reason = refusal.unwrap_or_else(|| "INVALID_QUANTITY: below one lot".into());
            return self.reject(order, reason, close_selection).await;
        }
        order.quantity = executable_quantity.to_fixed();

        // Written before anything is sent, so a crash can never leave an order we do not know
        // about.
        let _staged = self.stage_order(UnsentOrder::new(
            venue,
            Unsent::Submission(order.id.clone()),
        ))?;
        self.insert_submission(order.clone(), close_selection)
            .await?;

        let body = to_body(&order, self.deps.venue.as_ref(), contracts.to_fixed());
        if let Some(selected) = fresh_position {
            // OKX's order endpoint has no position-version condition. Recheck just before
            // dispatch to narrow the window in which a concurrent trade can change the position.
            let checked = async {
                let positions = self.deps.venue.positions().await?;
                let (_, _, current) =
                    select_close(venue, &positions, &order.symbol, Some(&selected.id))?;
                if !current.eq_value(&selected.contracts) {
                    return Err(close_changed(venue));
                }
                Ok::<_, EngineError>(())
            }
            .await;
            if let Err(error) = checked {
                if order.agent_id.is_some() {
                    return self.finish_unsent(order, error.to_string()).await;
                }
                self.finish_unsent(order, error.to_string()).await?;
                return Err(error);
            }
        }
        let checked = Checked {
            limits: &prepared.limits,
            held_side,
            sized_risk_pct,
        };
        match self.send(&mut order, body, checked).await {
            Ok(()) => {}
            Err(error @ EngineError::SessionRetired) => return Err(error),
            Err(
                error @ (EngineError::OpeningDisarmed
                | EngineError::LeverageSetup(_)
                | EngineError::Ceilings(_)),
            ) => {
                return self.finish_unsent(order, error.to_string()).await;
            }
            Err(EngineError::Venue(rejection @ VenueError::Rejection { .. })) => {
                let reason = rejection.to_string();
                return self.finish_rejected(order, reason).await;
            }
            // Unknown outcome, or an answer that could not be read: the order stays OPEN and is
            // resolved by lookup. It is never resent.
            Err(error) => {
                order.reject_reason = Some(format!("Awaiting confirmation: {error}"));
                let row = order.clone();
                self.rows(move |rows| Ok(rows.save_order(&row)?)).await?;
            }
        }

        let _ = self.sync_order(&mut order, registry).await;
        // Without attached legs a fill has no exchange-held stop until one is sent, so it is
        // sent now, before anything else for this entry, rather than at the next sync. A failure
        // leaves the stop pending for that sync.
        let _ = self.place_fill_stops(&order, registry).await;
        // Reduce-only orders can stage independently of a failed deferred restore.
        // Until that restore completes, reconcile positions without staging another protection.
        let restore_pending = self.dispatch().restore_order.is_some();
        if restore_pending {
            let _ = self.sync_without_deferred_orders().await;
        } else {
            let _ = self.sync_now().await;
        }
        let id = order.id.clone();
        self.rows(move |rows| {
            let order = rows
                .get_order(&id)?
                .ok_or_else(|| EngineError::message(format!("Unknown order {id}")))?;
            let fills = rows.list_fills_by_order(&id)?;
            Ok(OrderResult {
                order,
                fills,
                duplicate: false,
            })
        })
        .await
    }

    /// Node's `try` block: leverage for an opening order, the order, and the saved ordId.
    async fn send(
        &self,
        order: &mut Order,
        body: VenuePlaceOrder,
        checked: Checked<'_>,
    ) -> Result<(), EngineError> {
        let venue = self.deps.venue.as_ref();
        if !order.reduce_only {
            self.check_dispatch()?;
            if !(self.deps.is_armed)() {
                return Err(EngineError::OpeningDisarmed);
            }
            // An uncertain leverage result still means the order itself never went out.
            venue
                .set_leverage(&order.symbol, order.leverage)
                .await
                .map_err(EngineError::LeverageSetup)?;
            self.recheck_ceilings(order, checked).await?;
        }
        // Stop All can disarm this account while the leverage request is in flight.
        self.handoff_order(order)?;
        order.exchange_order_id = Some(venue.place_order(body).await?);
        let row = order.clone();
        self.rows(move |rows| Ok(rows.save_order(&row)?)).await
    }

    /// The owner can change the account's ceilings while the leverage request is in flight. The
    /// order must then pass the whole check again under the ones in force.
    async fn recheck_ceilings(
        &self,
        order: &Order,
        checked: Checked<'_>,
    ) -> Result<(), EngineError> {
        let refused = |error: EngineError| match error {
            EngineError::SessionRetired => error,
            // Nothing was sent, which any other error would leave in doubt.
            error => EngineError::Ceilings(error.to_string()),
        };
        let mut now = self
            .prepare(&order.account_id, &order.client_order_id)
            .await
            .map_err(refused)?;
        if now.limits == *checked.limits {
            return Ok(());
        }
        // Its own row is written by now, and does not count against it.
        now.open_orders.retain(|open| open.id != order.id);
        let refusal = self
            .pre_trade_refusal(order, checked.held_side, &now)
            .map_err(refused)?
            .or_else(|| refusal::sizing_refusal(checked.sized_risk_pct, &now.limits));
        match refusal {
            Some(reason) => Err(EngineError::Ceilings(reason)),
            None => Ok(()),
        }
    }

    fn build_order(&self, request: &OrderRequest) -> Order {
        let now = self.now();
        Order {
            attached_trailing_stages: request.trailing_stages.clone(),
            trailing_size_pct: None,
            trailing_stage: None,
            id: (self.deps.new_id)("ord"),
            account_id: request.account_id.clone(),
            client_order_id: request.client_order_id.clone(),
            symbol: request.symbol.clone(),
            side: request.side,
            order_type: match request.order_type {
                EntryOrderType::Market => OrderType::Market,
                EntryOrderType::Limit => OrderType::Limit,
            },
            quantity: request.quantity.clone(),
            price: request.price.clone(),
            trigger_price: None,
            leverage: request.leverage,
            reduce_only: request.reduce_only.unwrap_or(false),
            close_position: false,
            status: OrderStatus::Open,
            filled_quantity: "0".into(),
            avg_fill_price: None,
            reserved_margin: "0".into(),
            attached_stop_loss: request.stop_loss.clone(),
            attached_take_profit: request.take_profit.clone(),
            trailing_kind: None,
            trailing_callback: None,
            trailing_activation_price: None,
            trailing_extreme: None,
            attached_trailing_stop: request.trailing_stop.clone(),
            reject_reason: None,
            exchange_order_id: None,
            agent_id: request.agent_id.clone(),
            decision_id: request.decision_id.clone(),
            created_at: now,
            updated_at: now,
        }
    }

    async fn insert_submission(
        &self,
        row: Order,
        close_selection: Option<CloseSelection>,
    ) -> Result<(), EngineError> {
        let attached = self.deps.venue.capabilities().attached_protection;
        self.rows(move |rows| {
            // The owner can remove the pair after the caller's check and before this row exists.
            // From this row on, removing it is refused. Not `RefusedBeforeDispatch`: no row claims
            // the client order id, so the caller must keep it for a retry.
            if row.status == OrderStatus::Open
                && !row.reduce_only
                && rows.closed_to_entries(&row.symbol)
            {
                return Err(EngineError::message(format!(
                    "{} was removed. Add it in Settings first.",
                    row.symbol
                )));
            }
            rows.transaction(&mut || {
                rows.insert_order(&row)?;
                if let Some(selection) = &close_selection {
                    rows.record_close_selection(&row.id, selection)?;
                }
                if row.status == OrderStatus::Open {
                    protection::record_deferred_protection(rows, &row, attached)?;
                }
                Ok(())
            })
        })
        .await
    }

    /// A refused order is recorded, never an HTTP error.
    async fn reject(
        &self,
        mut order: Order,
        reason: String,
        close_selection: Option<CloseSelection>,
    ) -> Result<OrderResult, EngineError> {
        order.status = OrderStatus::Rejected;
        order.reject_reason = Some(reason);
        self.insert_submission(order.clone(), close_selection)
            .await?;
        Ok(OrderResult {
            order,
            fills: Vec::new(),
            duplicate: false,
        })
    }

    /// Records a refusal for a submission that may still be staged. If the write fails
    /// while the order is still known unsent, the proof is held until it commits.
    async fn finish_unsent(
        &self,
        order: Order,
        reason: String,
    ) -> Result<OrderResult, EngineError> {
        let id = order.id.clone();
        let result = self.finish_rejected(order, reason.clone()).await;
        if result.is_err() {
            let mut dispatch = self.dispatch();
            if dispatch
                .staged_order
                .as_ref()
                .is_some_and(|pending| pending.id() == id)
            {
                dispatch.staged_order = None;
                dispatch.unsent_rejections.push(UnsentOrder::new(
                    self.deps.venue.as_ref(),
                    Unsent::Rejection { id, reason },
                ));
            }
        }
        result
    }

    async fn finish_rejected(
        &self,
        mut order: Order,
        reason: String,
    ) -> Result<OrderResult, EngineError> {
        order.status = OrderStatus::Rejected;
        order.reject_reason = Some(reason);
        order.updated_at = self.now();
        let row = order.clone();
        self.rows(move |rows| Ok(rows.save_order(&row)?)).await?;
        Ok(OrderResult {
            order,
            fills: Vec::new(),
            duplicate: false,
        })
    }
}

fn close_changed_text(venue: &dyn VenueAdapter) -> String {
    format!(
        "The selected {} position has changed. Refresh and try again.",
        venue.name()
    )
}

/// Raised only before dispatch: by the first position read, or by the final recheck
/// once its rejection is recorded.
fn close_changed(venue: &dyn VenueAdapter) -> EngineError {
    EngineError::RefusedBeforeDispatch(close_changed_text(venue))
}

fn close_retry_changed() -> EngineError {
    EngineError::message("This client order ID was already used for a different close request")
}

fn select_close<'a>(
    venue: &dyn VenueAdapter,
    positions: &'a [VenuePosition],
    symbol: &str,
    position_id: Option<&str>,
) -> Result<(&'a VenuePosition, PositionSide, Dec), EngineError> {
    let inst_id = venue.instrument_id(symbol);
    let mut matches = positions.iter().filter_map(|p| {
        if strict(&p.symbol)
            .map(|id| venue.instrument_id(id))
            .as_deref()
            != Some(inst_id.as_str())
        {
            return None;
        }
        let signed = dec(strict(&p.size)?).ok()?;
        let side = views::position_side(p, signed.is_negative());
        let selected = match position_id {
            Some(id) => views::position_id(venue, p, side) == id,
            None => sync::isolated_net(p),
        };
        if !selected || signed.is_zero() {
            return None;
        }
        let contracts = if signed.is_negative() {
            signed.neg()
        } else {
            signed
        };
        Some((p, side, contracts))
    });
    let found = matches.next().ok_or_else(|| {
        if position_id.is_some() {
            close_changed(venue)
        } else {
            EngineError::message(format!("No open {symbol} position"))
        }
    })?;
    if matches.next().is_some() {
        return Err(EngineError::message(format!(
            "Several {} positions match. Select a position to close.",
            venue.name()
        )));
    }
    if !sync::isolated_net(found.0) {
        return Err(EngineError::message(format!(
            "Only isolated net positions can be closed in MochiPrep. Close this position in {}.",
            venue.name()
        )));
    }
    Ok(found)
}

/// The first equity point of the UTC day, else the current equity.
pub(crate) fn day_start_equity(points: &[EquityPoint], now: i64, equity: &str) -> String {
    let day_start = now.div_euclid(86_400_000) * 86_400_000;
    points
        .iter()
        .find(|p| p.ts >= day_start)
        .map_or_else(|| equity.to_string(), |p| p.equity.clone())
}

fn step_error(_: mochi_decimal::DecError) -> EngineError {
    EngineError::message("[DecimalError] Division by zero")
}

/// Node's aligner: `price ? roundToStep(d(price), priceTick).toFixed() : null`, so an empty
/// string becomes null as well.
fn align(price: &Option<String>, tick: &Dec) -> Result<Option<String>, EngineError> {
    price
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|p| Ok(dec(p)?.round_to_step(tick).map_err(step_error)?.to_fixed()))
        .transpose()
}

/// OKX refuses prices off the tick, and models rarely produce them on it.
fn align_to_tick(order: &mut Order, registry: &Registry) -> Result<(), EngineError> {
    let tick = dec(&registry.get(&order.symbol)?.price_tick)?;
    order.price = align(&order.price, &tick)?;
    order.attached_stop_loss = align(&order.attached_stop_loss, &tick)?;
    order.attached_take_profit = align(&order.attached_take_profit, &tick)?;
    if let Some(spec) = order.attached_trailing_stop.take() {
        order.attached_trailing_stop = Some(align_trailing(spec, &tick)?);
    }
    order.attached_trailing_stages =
        align_stages(std::mem::take(&mut order.attached_trailing_stages), &tick)?;
    Ok(())
}

/// [`align_trailing`] for stages, whose starts are not all prices yet.
fn align_stages(plans: Vec<StagePlan>, tick: &Dec) -> Result<Vec<StagePlan>, EngineError> {
    plans
        .into_iter()
        .map(|plan| {
            let price = match &plan.start {
                StageStart::Price(price) => Some(price.clone()),
                StageStart::AtOnce | StageStart::Breakeven => None,
            };
            let spec = TrailingStopSpec {
                kind: plan.kind,
                callback: plan.callback,
                activation_price: price,
            };
            let spec = align_trailing(spec, tick)?;
            Ok(StagePlan {
                kind: spec.kind,
                callback: spec.callback,
                size_pct: plan.size_pct,
                start: spec.activation_price.map_or(plan.start, StageStart::Price),
            })
        })
        .collect()
}

fn align_trailing(spec: TrailingStopSpec, tick: &Dec) -> Result<TrailingStopSpec, EngineError> {
    let callback = match spec.kind {
        TrailingKind::Spread => align(&Some(spec.callback), tick)?.unwrap_or_default(),
        TrailingKind::Ratio => spec.callback,
    };
    Ok(TrailingStopSpec {
        kind: spec.kind,
        callback,
        activation_price: align(&spec.activation_price, tick)?,
    })
}

/// Base units to whole lots of contracts, rounded down.
fn to_contracts(order: &Order, registry: &Registry) -> Result<Dec, EngineError> {
    let spec = registry.get(&order.symbol)?;
    dec(&order.quantity)?
        .div(&dec(&spec.venue_contract_value)?)
        .map_err(step_error)?
        .floor_to_step(&dec(&spec.venue_lot_size)?)
        .map_err(step_error)
}

/// The trailing fields OKX takes: exactly one callback, and the activation price when set.
fn trailing_fields(spec: &TrailingStopSpec, leg: &mut VenueAttachedAlgo) {
    match spec.kind {
        TrailingKind::Ratio => leg.callback_ratio = Some(spec.callback.clone()),
        TrailingKind::Spread => leg.callback_spread = Some(spec.callback.clone()),
    }
    leg.activation_price = spec.activation_price.clone().filter(|p| !p.is_empty());
}

/// Attach one protective leg. In particular, a single fixed stop remains eligible
/// for exchange placement when a partial fill is followed by cancellation. An exchange that
/// takes no legs on its entries ([`crate::venue::Capabilities::attached_protection`] false)
/// gets none: every leg was recorded as deferred and is placed on its own after the fill.
fn to_body(order: &Order, venue: &dyn VenueAdapter, size: String) -> VenuePlaceOrder {
    let mut algo = Vec::new();
    if !order.reduce_only && venue.capabilities().attached_protection {
        let tag = |leg: &str| Some(venue.client_algo_id(&format!("{}:{leg}", order.id)));
        // Node's truthiness: an empty price attaches nothing.
        if let Some(stop) = order.attached_stop_loss.clone().filter(|p| !p.is_empty()) {
            algo.push(VenueAttachedAlgo {
                client_algo_id: tag("sl"),
                sl_trigger_price: Some(stop),
                sl_order_price: Some("-1".into()),
                ..Default::default()
            });
        }
        if let Some(target) = order
            .attached_take_profit
            .clone()
            .filter(|p| !p.is_empty() && !protection::defer_tp(order))
        {
            algo.push(VenueAttachedAlgo {
                client_algo_id: tag("tp"),
                tp_trigger_price: Some(target),
                tp_order_price: Some("-1".into()),
                ..Default::default()
            });
        }
        if let Some(spec) = order
            .attached_trailing_stop
            .as_ref()
            .filter(|_| !protection::defer_trailing(order))
        {
            let mut leg = VenueAttachedAlgo {
                client_algo_id: tag("trail"),
                ..Default::default()
            };
            trailing_fields(spec, &mut leg);
            algo.push(leg);
        }
    }
    let limit = order.order_type == OrderType::Limit;
    VenuePlaceOrder {
        symbol: order.symbol.clone(),
        margin_mode: VenueMarginMode::Isolated,
        side: order.side,
        order_type: if limit {
            VenueOrderType::Limit
        } else {
            VenueOrderType::Market
        },
        size,
        client_order_id: venue.client_order_id(&order.client_order_id),
        price: if limit { order.price.clone() } else { None },
        reduce_only: order.reduce_only.then_some(true),
        attached_algos: (!algo.is_empty()).then_some(algo),
    }
}

#[cfg(test)]
mod web_contract {
    /// The web app matches this reason as text to keep a reduction's retry key, so a reworded
    /// reason would silently drop that key. The two must change together.
    #[test]
    fn the_web_app_names_the_unconfirmed_reason_exactly() {
        let page = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/web/src/pages/Paper.tsx");
        let page = std::fs::read_to_string(page).unwrap();
        // The page builds it per exchange from the exchange's name, as the engine does.
        let expected = format!(
            "const unconfirmedExpiry = (name: string) => `{}`;",
            super::order_unconfirmed("${name}")
        );
        assert!(
            page.contains(&expected),
            "Paper.tsx must declare {expected}"
        );
    }
}
