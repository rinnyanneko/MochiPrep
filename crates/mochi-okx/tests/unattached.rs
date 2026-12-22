//! The engine on an exchange that takes no protection attached to its entries and holds trailing
//! stops by ratio only (Binance), run against the fake OKX through an adapter that declares so.
//! Every leg is then placed by the engine after the fill, the stop first. OKX's own behaviour is
//! pinned by the rest of this directory, unchanged.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use mochi_core::paper::PaperStore;
use mochi_domain::{
    default_live_limits, DataSource, EntryOrderType, Order, OrderRequest, OrderStatus, OrderType,
    PaperAccount, Protection, Quote, RiskSettings, TrailingKind, TrailingStopSpec,
};
use mochi_exchange::engine::{
    holds_back_targets, stop_row_awaited, EngineDeps, EngineError, ExchangeEngine,
    ProtectionOrderOptions, Rows, StoreAccess, StoreWork, UnsentOrder,
};
use mochi_exchange::venue::{
    AlgoKind, AttachedRef, Capabilities, VenueAdapter, VenueAlgo, VenueError, VenueField,
    VenuePlaceAlgo, VenuePosition,
};
use mochi_okx::fake::{self, FakeOkx, Refusal};
use mochi_okx::{to_algo_cl_ord_id, BoxFuture, OkxAdapter, OkxClient, Venue};
use mochi_store::{open_in_memory, SqlitePaperStore};
use serde_json::Value;

#[macro_use]
mod common;

use common::engine::{armed_of, ids_of, market_buy, now_of, testx_account, Local};

const ACCOUNT: &str = "acct_unattached";
const START: i64 = 1_800_000_000_000;

/// OKX declaring Binance's capabilities: no attached legs, trailing stops by ratio only.
struct Unattached {
    inner: OkxAdapter,
    /// Leaves every algo out of the pending lists, so sync can only look one up by its id.
    hide_pending: AtomicBool,
    /// Client ids the single lookup was asked for.
    get_algo_calls: Mutex<Vec<String>>,
    /// Declares that the exchange names attached legs itself, as Bybit does.
    names_attached: AtomicBool,
    /// Withholds the owner's exception for a lost fill's stop, as any exchange but Binance does.
    keeps_lost_stops: AtomicBool,
    /// Once the next algo is sent, the position list leaves every position out, as one that
    /// lags behind a fill does, and cannot be read at all until `positions_down` is cleared.
    lag_after_next_algo: AtomicBool,
    hide_positions: AtomicBool,
    positions_down: AtomicBool,
    /// Lookups by parent entry, which an exchange without attached legs never needs.
    attached_calls: Mutex<Vec<AttachedRef>>,
    /// A size to list for the stop at a trigger price, as (trigger, contracts), in place of the
    /// size the exchange holds: a stop shown smaller than its row records.
    listed_size: Mutex<Option<(String, String)>>,
}

impl Unattached {
    fn listed(&self, mut algo: VenueAlgo) -> VenueAlgo {
        if let Some((trigger, size)) = self.listed_size.lock().unwrap().clone() {
            if algo.sl_trigger_price == Some(VenueField::Text(trigger)) {
                algo.size = Some(VenueField::Text(size));
            }
        }
        algo
    }
}

impl VenueAdapter for Unattached {
    fn name(&self) -> &str {
        "TESTX"
    }
    fn capabilities(&self) -> Capabilities {
        let mut capabilities = self.inner.capabilities();
        capabilities.attached_protection = false;
        capabilities.replaces_lost_stops = !self.keeps_lost_stops.load(Ordering::SeqCst);
        capabilities.native_protection.trailing_spread = false;
        capabilities.attached_algo_ids = !self.names_attached.load(Ordering::SeqCst);
        capabilities
    }
    pass_to_inner!(
        account_config,
        contract,
        balance,
        positions_history,
        execution_history,
        recent_fills,
        set_leverage,
        place_order,
        get_order,
        cancel_order,
    );
    fn positions(&self) -> BoxFuture<'_, Result<Vec<VenuePosition>, VenueError>> {
        Box::pin(async move {
            if self.positions_down.load(Ordering::SeqCst) {
                return Err(VenueError::Unknown("positions unavailable".into()));
            }
            let listed = self.inner.positions().await?;
            if self.hide_positions.load(Ordering::SeqCst) {
                return Ok(Vec::new());
            }
            Ok(listed)
        })
    }
    fn place_algo(&self, algo: VenuePlaceAlgo) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(async move {
            let placed = self.inner.place_algo(algo).await;
            if self.lag_after_next_algo.swap(false, Ordering::SeqCst) {
                self.hide_positions.store(true, Ordering::SeqCst);
                self.positions_down.store(true, Ordering::SeqCst);
            }
            placed
        })
    }
    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>> {
        Box::pin(async move {
            let listed = self.inner.pending_algos(kind).await?;
            if self.hide_pending.load(Ordering::SeqCst) {
                return Ok(Vec::new());
            }
            Ok(listed.into_iter().map(|algo| self.listed(algo)).collect())
        })
    }
    fn get_algo(
        &self,
        client_algo_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        self.get_algo_calls
            .lock()
            .unwrap()
            .push(client_algo_id.to_string());
        let id = client_algo_id.to_string();
        Box::pin(async move {
            let found = self.inner.get_algo(&id).await?;
            Ok(found.map(|algo| self.listed(algo)))
        })
    }
    fn get_attached_algo(
        &self,
        client_algo_id: &str,
        attached: AttachedRef,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        self.attached_calls.lock().unwrap().push(attached);
        self.inner.get_algo(client_algo_id)
    }
    pass_to_inner!(
        cancel_algos,
        client_order_id,
        client_algo_id,
        instrument_id,
        recent_fills_page,
        execution_history_page,
        positions_history_page,
    );
}

struct Harness {
    okx: Arc<FakeOkx>,
    venue: Arc<Unattached>,
    engine: Arc<ExchangeEngine>,
    store: Arc<Local>,
    clock: Arc<AtomicI64>,
    /// The quote's last price.
    last: Arc<Mutex<String>>,
    /// The quote's event time when set; otherwise the engine clock's time.
    quote_ts: Arc<Mutex<Option<i64>>>,
    armed: Arc<AtomicBool>,
    /// Shared by every engine over this store, so a restart never reuses a row id.
    ids: Arc<AtomicU64>,
}

fn account() -> PaperAccount {
    testx_account(
        ACCOUNT,
        // Two lots, so a limit entry can fill in parts.
        RiskSettings {
            require_stop_loss: false,
            max_notional: 1000.0,
            ..default_live_limits()
        },
        START,
    )
}

async fn connect() -> Harness {
    let okx = FakeOkx::new();
    let store = SqlitePaperStore::new(open_in_memory().unwrap());
    store.insert_account(&account()).unwrap();
    let store = Arc::new(Local(Mutex::new((
        store,
        mochi_domain::default_instruments(),
    ))));
    let clock = Arc::new(AtomicI64::new(START));
    let ticks = clock.clone();
    let client = OkxClient::new(fake::credentials(), Venue::OkxLive, okx.transport())
        .with_base_url("https://okx.invalid")
        .with_clock(move || ticks.load(Ordering::SeqCst));
    let venue = Arc::new(Unattached {
        inner: OkxAdapter::new(client),
        hide_pending: AtomicBool::new(false),
        get_algo_calls: Mutex::new(Vec::new()),
        names_attached: AtomicBool::new(false),
        keeps_lost_stops: AtomicBool::new(false),
        lag_after_next_algo: AtomicBool::new(false),
        hide_positions: AtomicBool::new(false),
        positions_down: AtomicBool::new(false),
        attached_calls: Mutex::new(Vec::new()),
        listed_size: Mutex::new(None),
    });
    let armed = Arc::new(AtomicBool::new(true));
    let last = Arc::new(Mutex::new("75000".to_string()));
    let ids = Arc::new(AtomicU64::new(0));
    let quote_ts = Arc::new(Mutex::new(None));
    let engine = engine_over(&venue, &store, &clock, &last, &quote_ts, &armed, &ids);
    engine.sync().await.unwrap();
    Harness {
        okx,
        venue,
        engine,
        store,
        clock,
        last,
        quote_ts,
        armed,
        ids,
    }
}

fn engine_over(
    venue: &Arc<Unattached>,
    store: &Arc<Local>,
    clock: &Arc<AtomicI64>,
    last: &Arc<Mutex<String>>,
    quote_ts: &Arc<Mutex<Option<i64>>>,
    armed: &Arc<AtomicBool>,
    ids: &Arc<AtomicU64>,
) -> Arc<ExchangeEngine> {
    engine_with_store(venue, store.clone(), clock, last, quote_ts, armed, ids)
}

fn engine_with_store(
    venue: &Arc<Unattached>,
    store: Arc<dyn StoreAccess>,
    clock: &Arc<AtomicI64>,
    last: &Arc<Mutex<String>>,
    quote_ts: &Arc<Mutex<Option<i64>>>,
    armed: &Arc<AtomicBool>,
    ids: &Arc<AtomicU64>,
) -> Arc<ExchangeEngine> {
    ExchangeEngine::new(EngineDeps {
        account_id: ACCOUNT.into(),
        venue: venue.clone(),
        store,
        get_quote: {
            let clock = clock.clone();
            let last = last.clone();
            let quote_ts = quote_ts.clone();
            Arc::new(move |symbol: &str| {
                Some(Quote {
                    source: DataSource::Live,
                    symbol: symbol.into(),
                    bid: "74999".into(),
                    ask: "75001".into(),
                    mark: "75000".into(),
                    last: last.lock().unwrap().clone(),
                    mark_estimated: false,
                    funding_rate: Some("0".into()),
                    next_funding_time: None,
                    ts: quote_ts
                        .lock()
                        .unwrap()
                        .unwrap_or_else(|| clock.load(Ordering::SeqCst)),
                })
            })
        },
        now: now_of(clock),
        is_armed: armed_of(armed),
        new_id: ids_of(ids.clone()),
    })
}

type RetireTrigger = Box<dyn Fn(&SqlitePaperStore) -> bool + Send>;

/// The server's store for a session: once the session is retired, every later write of its engine
/// is dropped unrun. The session is retired right after the work that makes `trigger` hold, as
/// replacing a session does between two store writes of its engine.
struct Retiring {
    local: Arc<Local>,
    trigger: Mutex<Option<RetireTrigger>>,
    engine: Mutex<Weak<ExchangeEngine>>,
    /// What the retirement handed over, for the runtime to finalize.
    retired: Mutex<Vec<UnsentOrder>>,
    refused: AtomicBool,
}

impl StoreAccess for Retiring {
    fn run(&self, work: StoreWork) -> BoxFuture<'static, ()> {
        if self.refused.load(Ordering::SeqCst) {
            drop(work);
            return Box::pin(async {});
        }
        let ran = self.local.run(work);
        let holds = {
            let trigger = self.trigger.lock().unwrap();
            trigger
                .as_ref()
                .is_some_and(|holds| holds(&self.local.0.lock().unwrap().0))
        };
        if holds {
            self.refused.store(true, Ordering::SeqCst);
            self.trigger.lock().unwrap().take();
            let engine = self.engine.lock().unwrap().upgrade();
            if let Some(engine) = engine {
                self.retired.lock().unwrap().extend(engine.retire());
            }
        }
        ran
    }

    fn refusal(&self) -> Option<String> {
        self.refused
            .load(Ordering::SeqCst)
            .then(|| "retired".to_string())
    }
}

/// The server's store with one store call failing: the `fail_in`th work from now is dropped
/// unrun, as a store error would leave it, and every other work runs.
struct Flaky {
    local: Arc<Local>,
    fail_in: AtomicU64,
}

impl StoreAccess for Flaky {
    fn run(&self, work: StoreWork) -> BoxFuture<'static, ()> {
        let left = self.fail_in.load(Ordering::SeqCst);
        if left > 0 {
            self.fail_in.store(left - 1, Ordering::SeqCst);
            if left == 1 {
                drop(work);
                return Box::pin(async {});
            }
        }
        self.local.run(work)
    }
}

impl Harness {
    /// The same account through a session store that retires the engine once `trigger` holds.
    fn retiring(
        &self,
        trigger: impl Fn(&SqlitePaperStore) -> bool + Send + 'static,
    ) -> (Harness, Arc<Retiring>) {
        let store = Arc::new(Retiring {
            local: self.store.clone(),
            trigger: Mutex::new(Some(Box::new(trigger))),
            engine: Mutex::new(Weak::new()),
            retired: Mutex::new(Vec::new()),
            refused: AtomicBool::new(false),
        });
        let engine = engine_with_store(
            &self.venue,
            store.clone(),
            &self.clock,
            &self.last,
            &self.quote_ts,
            &self.armed,
            &self.ids,
        );
        *store.engine.lock().unwrap() = Arc::downgrade(&engine);
        (
            Harness {
                engine,
                ..self.restart()
            },
            store,
        )
    }

    /// The same account through a store whose calls can be made to fail (see [`Flaky`]).
    fn flaky(&self) -> (Harness, Arc<Flaky>) {
        let store = Arc::new(Flaky {
            local: self.store.clone(),
            fail_in: AtomicU64::new(0),
        });
        let engine = engine_with_store(
            &self.venue,
            store.clone(),
            &self.clock,
            &self.last,
            &self.quote_ts,
            &self.armed,
            &self.ids,
        );
        (
            Harness {
                engine,
                ..self.restart()
            },
            store,
        )
    }

    /// Finalizes what the retirement handed over against the store, as the runtime does.
    fn finalize(&self, retired: &[UnsentOrder], now: i64) -> Vec<Option<Order>> {
        let local = self.store.0.lock().unwrap();
        let rows = Rows {
            store: &local.0,
            instruments: &local.1,
            removed: &[],
        };
        retired
            .iter()
            .map(|unsent| unsent.finalize(&rows, ACCOUNT, now).unwrap())
            .collect()
    }
}

/// A market buy of 0.002 BTC, 0.2 contracts on the fake.
fn order() -> OrderRequest {
    market_buy(ACCOUNT, "0.002", Some("74000"))
}

fn limit() -> OrderRequest {
    OrderRequest {
        order_type: EntryOrderType::Limit,
        price: Some("74990".into()),
        ..order()
    }
}

fn trailing(kind: TrailingKind, callback: &str) -> TrailingStopSpec {
    TrailingStopSpec {
        kind,
        callback: callback.into(),
        activation_price: None,
    }
}

const PENDING_STOP: &str = "Pending entry fill: stop loss not yet sent";
const CROSSED: &str = "Pending fresh quote: stop loss was already crossed when sent";
/// How a fill is reported from the first refusal of its stop as crossed until a fresh quote
/// decides.
const CROSSED_REPORT: &str =
    "TESTX refused the stop loss for a fill as already triggered; it waits for a fresh quote";
/// How a fill is reported once its stop is gone from the exchange while the position is held.
const GONE_REPORT: &str =
    "The stop loss for a fill is no longer on TESTX, while its position is still held";
const SPREAD_REFUSED: &str =
    "UNSUPPORTED_PROTECTION: TESTX does not hold trailing stops by price distance";

impl Harness {
    async fn sync(&self) {
        self.engine.sync().await.unwrap();
    }

    /// A new process over the same store and exchange: nothing is carried over in memory.
    fn restart(&self) -> Harness {
        Harness {
            okx: self.okx.clone(),
            venue: self.venue.clone(),
            engine: engine_over(
                &self.venue,
                &self.store,
                &self.clock,
                &self.last,
                &self.quote_ts,
                &self.armed,
                &self.ids,
            ),
            store: self.store.clone(),
            clock: self.clock.clone(),
            last: self.last.clone(),
            quote_ts: self.quote_ts.clone(),
            armed: self.armed.clone(),
            ids: self.ids.clone(),
        }
    }

    fn advance(&self, seconds: i64) {
        self.clock.fetch_add(seconds * 1000, Ordering::SeqCst);
    }

    fn calls(&self) -> Vec<String> {
        self.okx.state().calls.clone()
    }

    fn algo_placed(&self) -> Vec<Value> {
        self.okx.state().algo_placed.clone()
    }

    fn order_row(&self, id: &str) -> Order {
        self.store
            .0
            .lock()
            .unwrap()
            .0
            .get_order(id)
            .unwrap()
            .unwrap()
    }

    /// The stop rows sent for `entry`'s fills, oldest first.
    fn fill_stops(&self, entry: &Order) -> Vec<Order> {
        let prefix = format!("{}:fill:", entry.id);
        let mut rows: Vec<Order> = self
            .store
            .0
            .lock()
            .unwrap()
            .0
            .list_orders(ACCOUNT, 500)
            .unwrap()
            .into_iter()
            .filter(|row| row.id.starts_with(&prefix) && row.id.ends_with(":sl"))
            .collect();
        rows.sort_by_key(|row| row.created_at);
        rows
    }

    fn stop_loss(&self) -> Option<String> {
        self.engine.protection_of("BTCUSDT").stop_loss
    }

    /// Why BTCUSDT is reported without a working stop, if it is.
    fn unprotected(&self) -> Option<String> {
        let found = self.engine.unprotected_fills();
        assert!(found.len() <= 1, "{found:?}");
        found.into_iter().next().map(|record| {
            assert_eq!(record.symbol, "BTCUSDT");
            record.reason
        })
    }

    fn post_count(&self, path: &str) -> usize {
        self.calls()
            .iter()
            .filter(|c| **c == format!("POST /api/v5/trade/{path}"))
            .count()
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A market entry's fill gets its stop inside the same `place_order` call, before that call's
/// own sync reads the account, sized to the fill; the entry itself carries no leg.
#[tokio::test]
async fn unattached_market_entry_stop_in_same_call() {
    let h = connect().await;
    h.okx.state().calls.clear();
    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);

    let sent = h.okx.state().placed.last().cloned().unwrap();
    assert!(sent.get("attachAlgoOrds").is_none(), "{sent}");

    let calls = h.calls();
    let entry = calls
        .iter()
        .position(|c| c.ends_with("/trade/order"))
        .unwrap_or_else(|| panic!("{calls:?}"));
    let stop = calls
        .iter()
        .position(|c| c.ends_with("/trade/order-algo"))
        .unwrap_or_else(|| panic!("{calls:?}"));
    let first_read = calls
        .iter()
        .position(|c| c.contains("/account/balance"))
        .unwrap_or_else(|| panic!("{calls:?}"));
    assert!(entry < stop && stop < first_read, "{calls:?}");

    let stops = h.fill_stops(&opened.order);
    assert_eq!(stops.len(), 1);
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 1);
    assert_eq!(text(&placed[0], "slTriggerPx"), Some("74000"));
    assert_eq!(text(&placed[0], "sz"), Some("0.2"));
    assert_eq!(text(&placed[0], "side"), Some("sell"));
    assert_eq!(placed[0].get("reduceOnly"), Some(&Value::Bool(true)));
    assert_eq!(
        text(&placed[0], "algoClOrdId"),
        Some(to_algo_cl_ord_id(&stops[0].id).as_str())
    );
    assert!(stops[0].exchange_order_id.is_some());

    // The entry's pending stop is done, and the stop is in force.
    let pending = h.order_row(&format!("{}:sl", opened.order.id));
    assert_eq!(pending.status, OrderStatus::Canceled);
    assert_eq!(
        pending.reject_reason.as_deref(),
        Some("Sent as a stop for each fill")
    );
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));

    // Later syncs send nothing more.
    h.advance(5);
    h.sync().await;
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 1);
}

/// A limit entry that fills over several syncs gets a stop for each newly filled part, never a
/// second one for a part already guarded; sync's cover then merges them into one.
#[tokio::test]
async fn unattached_partial_fill_gets_per_fill_stop() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    let entry = h.engine.place_order(limit()).await.unwrap().order;
    assert_eq!(entry.status, OrderStatus::Open, "{:?}", entry.reject_reason);
    assert!(h.algo_placed().is_empty());
    let pending_id = format!("{}:sl", entry.id);
    let pending = h.order_row(&pending_id);
    assert_eq!(pending.status, OrderStatus::Open);
    assert_eq!(pending.reject_reason.as_deref(), Some(PENDING_STOP));

    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 1);
    assert_eq!(text(&placed[0], "sz"), Some("0.1"));
    assert_eq!(text(&placed[0], "slTriggerPx"), Some("74000"));
    assert_eq!(h.order_row(&pending_id).status, OrderStatus::Open);

    // Nothing new filled: nothing new is sent.
    h.advance(1);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 1);
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));

    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 2);
    assert_eq!(text(&placed[1], "sz"), Some("0.1"));
    let pending = h.order_row(&pending_id);
    assert_eq!(pending.status, OrderStatus::Canceled);
    assert_eq!(h.fill_stops(&entry).len(), 2);

    // Two per-fill stops guard the position between them; the cover replaces both with one
    // sized to the whole position, placed before either is cancelled.
    h.advance(1);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 3, "{placed:?}");
    assert_eq!(text(&placed[2], "sz"), Some("0.2"));
    assert!(h.okx.state().canceled_algo_ids.is_empty());
    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().canceled_algo_ids.len(), 2);
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert_eq!(h.algo_placed().len(), 3);
}

/// The stop is always sent before the take profit and the trailing stop, for a market entry and
/// for a limit entry filled between syncs.
#[tokio::test]
async fn unattached_stop_before_tp() {
    for request in [order(), limit()] {
        let h = connect().await;
        h.okx.state().rest_limit_orders = true;
        let request = OrderRequest {
            take_profit: Some("76000".into()),
            trailing_stop: Some(trailing(TrailingKind::Ratio, "0.01")),
            ..request
        };
        let entry = h.engine.place_order(request).await.unwrap().order;
        h.okx.state().fill_resting();
        for _ in 0..3 {
            h.advance(1);
            h.sync().await;
        }
        let placed = h.algo_placed();
        let kinds: Vec<&str> = placed
            .iter()
            .map(|algo| {
                if algo.get("slTriggerPx").is_some() {
                    "sl"
                } else if algo.get("tpTriggerPx").is_some() {
                    "tp"
                } else {
                    "trail"
                }
            })
            .collect();
        assert_eq!(kinds, ["sl", "tp", "trail"], "{:?}", entry.order_type);
        let protection = h.engine.protection_of("BTCUSDT");
        assert_eq!(protection.stop_loss.as_deref(), Some("74000"));
        assert_eq!(protection.take_profit.as_deref(), Some("76000"));
        assert!(protection.trailing_stop.is_some());
    }
}

/// `stop_row_awaited` and `holds_back_targets`, which the web's "Waiting for the stop" label is
/// built from, name a take profit and trailing stop as held exactly while the engine holds them:
/// while a limit entry is still filling, even with a part filled and its stop sent, and no longer
/// once the entry is done and they are placed.
#[tokio::test]
async fn unattached_targets_held_while_the_entry_fills() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    let request = OrderRequest {
        take_profit: Some("76000".into()),
        trailing_stop: Some(trailing(TrailingKind::Ratio, "0.01")),
        ..limit()
    };
    let entry = h.engine.place_order(request).await.unwrap().order;
    let held = |h: &Harness| {
        [
            format!("{}:deferred:tp", entry.id),
            format!("{}:trail", entry.id),
        ]
        .map(|id| {
            let row = h.order_row(&id);
            stop_row_awaited(&row).is_some_and(|stop| holds_back_targets(&h.order_row(&stop)))
        })
    };
    assert_eq!(
        stop_row_awaited(&h.order_row(&format!("{}:deferred:tp", entry.id))),
        Some(format!("{}:sl", entry.id))
    );
    assert_eq!(held(&h), [true, true]);

    // A part fills and gets its stop: the entry is still open, so both still wait.
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 1);
    assert_eq!(held(&h), [true, true]);

    h.okx.state().fill_resting();
    for _ in 0..3 {
        h.advance(1);
        h.sync().await;
    }
    assert_eq!(held(&h), [false, false]);
    let target = h.order_row(&format!("{}:deferred:tp", entry.id));
    assert!(target.exchange_order_id.is_some(), "{target:?}");
    let trail = h.order_row(&format!("{}:trail", entry.id));
    assert_eq!(trail.status, OrderStatus::Open, "{trail:?}");
    assert!(
        trail
            .exchange_order_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "{trail:?}"
    );
    // A stop row is never itself labelled.
    assert!(stop_row_awaited(&h.fill_stops(&entry)[0]).is_none());
}

/// A stop whose answer was lost is never sent again: sync finds it by its id and puts it in
/// force, even when the pending list does not show it.
#[tokio::test]
async fn unattached_unknown_stop_resolved_by_lookup() {
    let h = connect().await;
    {
        let mut okx = h.okx.state();
        okx.lose_next_algo_response = true;
    }
    h.venue.hide_pending.store(true, Ordering::SeqCst);
    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    assert_eq!(h.algo_placed().len(), 1);
    let stops = h.fill_stops(&opened.order);
    assert_eq!(stops.len(), 1);
    let id = stops[0].id.clone();

    h.venue.get_algo_calls.lock().unwrap().clear();
    h.advance(1);
    h.sync().await;
    assert!(h
        .venue
        .get_algo_calls
        .lock()
        .unwrap()
        .contains(&to_algo_cl_ord_id(&id)));
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row
        .exchange_order_id
        .as_deref()
        .is_some_and(|id| !id.is_empty()));
    assert_eq!(row.reject_reason, None);
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));

    // Past the never-arrived window, still one stop, still in force.
    h.advance(120);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 1);
    assert_eq!(h.order_row(&id).status, OrderStatus::Open);
}

/// A lost request that never reached the exchange: two lookups by its client id, the second at
/// least `FILL_STOP_REPLACE_AFTER_MS` after the first, find nothing, and the stop is placed once
/// more under a new id. The old row keeps its own id, so a late arrival of it stays ours.
#[tokio::test]
async fn unattached_lost_stop_placed_again_once_after_two_misses() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let entry = opened.order;
    let old = h.fill_stops(&entry)[0].id.clone();
    assert!(h
        .order_row(&old)
        .reject_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("Awaiting confirmation")));

    h.advance(30);
    h.sync().await;
    h.advance(30);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);
    assert_eq!(
        h.order_row(&old).reject_reason.as_deref(),
        Some("TESTX has no record of this algo")
    );
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );

    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let stops = h.fill_stops(&entry);
    assert_eq!(stops.len(), 2);
    let new = stops
        .iter()
        .find(|row| row.id != old)
        .expect("a new stop row")
        .clone();
    assert!(new.id.ends_with(":again:sl"), "{}", new.id);
    assert_eq!(new.status, OrderStatus::Open);
    assert!(new.exchange_order_id.is_some());
    let old_row = h.order_row(&old);
    assert_eq!(old_row.status, OrderStatus::Canceled);
    assert_eq!(
        old_row.reject_reason.as_deref(),
        Some("TESTX has no record of this algo; placed again under a new id")
    );
    let placed = h.algo_placed();
    let last = placed.last().unwrap();
    assert_eq!(
        text(last, "algoClOrdId"),
        Some(to_algo_cl_ord_id(&new.id).as_str())
    );
    assert_ne!(to_algo_cl_ord_id(&new.id), to_algo_cl_ord_id(&old));
    assert_eq!(text(last, "sz"), Some("0.2"));
    assert_eq!(text(last, "slTriggerPx"), Some("74000"));
    assert_eq!(text(last, "side"), Some("sell"));
    assert_eq!(last.get("reduceOnly"), Some(&Value::Bool(true)));

    h.advance(5);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert!(h.unprotected().is_none());

    h.advance(200);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
}

/// The wait counts from the first lookup that found nothing, not from the send: lookups that
/// failed say nothing about whether the stop arrived.
#[tokio::test]
async fn unattached_lost_stop_wait_counts_from_the_first_miss() {
    let h = connect().await;
    h.okx.state().algo_lookup_down = true;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(61);
    assert!(h.engine.sync().await.is_err());
    h.okx.state().algo_lookup_down = false;

    // The first miss, at +62, then +122: under 65 s apart.
    h.advance(1);
    h.sync().await;
    h.advance(60);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);

    // +128: 66 s after the first miss.
    h.advance(6);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
}

/// A failed lookup never confirms the stop absent, however long since the first miss.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_while_lookups_fail() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.okx.state().algo_lookup_down = true;

    h.advance(65);
    assert!(h.engine.sync().await.is_err());
    assert_eq!(h.post_count("order-algo"), 1);

    h.okx.state().algo_lookup_down = false;
    h.advance(1);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
}

/// A stop sent by an earlier process may still have been in flight when it stopped: it is only
/// reported, never placed again.
#[tokio::test]
async fn unattached_lost_stop_from_before_a_restart_is_not_placed_again() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let h = h.restart();
    for _ in 0..4 {
        h.advance(60);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// At most once per fill: a replacement that is lost too is only reported.
#[tokio::test]
async fn unattached_lost_replacement_is_not_placed_a_third_time() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);

    for _ in 0..4 {
        h.advance(60);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 2);
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// A position seen closed after the stop was written may have been closed and reopened: the
/// position held now is not the one the lost stop was for.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_once_its_position_was_seen_closed() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    let p = h.okx.state().position.take();
    h.advance(1);
    h.sync().await;

    h.okx.state().position = p;
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A stop guards a position already held, so it is placed again while disarmed too.
#[tokio::test]
async fn unattached_lost_stop_placed_again_while_disarmed() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    h.armed.store(false, Ordering::SeqCst);
    h.advance(60);
    h.sync().await;
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let new = h
        .fill_stops(&opened.order)
        .into_iter()
        .find(|row| row.id.ends_with(":again:sl"))
        .expect("a stop placed again");
    assert_eq!(new.status, OrderStatus::Open);
    assert!(new.exchange_order_id.is_some());
}

/// A stop the owner removed after the loss is not placed again: removing it takes the arming a
/// removal always takes, and then supersedes it.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_once_the_stop_is_removed() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    let none = Protection {
        trailing_stages: Vec::new(),
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
    };

    h.armed.store(false, Ordering::SeqCst);
    let refused = h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", none.clone(), None, None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("NOT_ARMED"), "{refused}");

    h.armed.store(true, Ordering::SeqCst);
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", none, None, None)
        .await
        .unwrap();
    assert!(h.unprotected().is_none());
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);
    assert!(h.unprotected().is_none());
}

/// A stop changed after the loss supersedes the lost one: only the new level is placed.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_at_an_old_level_after_a_stop_change() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("73000".into()),
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(h.post_count("order-algo"), 2);
    h.advance(65);
    h.sync().await;
    h.advance(5);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let levels: Vec<String> = h
        .algo_placed()
        .iter()
        .filter_map(|algo| text(algo, "slTriggerPx").map(str::to_owned))
        .collect();
    // The lost request never reached the exchange, so the only stop it ever received is the new
    // level.
    assert_eq!(levels, ["73000"]);
    assert_eq!(h.stop_loss().as_deref(), Some("73000"));
}

/// A stop change supersedes the lost stop from the moment it is sent, not once it is confirmed:
/// with the new stop's answer lost, it may be in force, so the old level is never placed again,
/// neither by the readback inside the change nor by a later sync.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_after_a_stop_change_with_an_unknown_outcome() {
    // Syncs at these seconds after the fill, then the change. The entry's own readback is the
    // first miss, so a change at 65 s runs its readback itself past the wait.
    for (syncs, change_at) in [(&[60][..], 60), (&[60][..], 65)] {
        let wait = change_at;
        let h = connect().await;
        h.okx.state().drop_next_algo_request = true;
        h.engine.place_order(order()).await.unwrap();
        let mut elapsed = 0;
        for at in syncs {
            h.advance(at - elapsed);
            elapsed = *at;
            h.sync().await;
        }
        h.advance(change_at - elapsed);
        h.okx.state().drop_next_algo_request = true;
        let result = h
            .engine
            .set_protection(
                ACCOUNT,
                "BTCUSDT",
                Protection {
                    trailing_stages: Vec::new(),
                    stop_loss: Some("73000".into()),
                    take_profit: None,
                    trailing_stop: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(result.pending, "change at {wait}");
        assert_eq!(h.post_count("order-algo"), 2, "change at {wait}");
        for _ in 0..3 {
            h.advance(65);
            h.sync().await;
        }
        assert_eq!(h.post_count("order-algo"), 2, "change at {wait}");
        assert!(h.algo_placed().is_empty(), "change at {wait}");
        // Nothing reached the exchange: the fill stays reported.
        assert!(h.unprotected().is_some(), "change at {wait}");
    }
}

/// A sync that sees the position on the other side has seen another position, even within
/// POSITION_MISSING_MS of the stop: only an empty position list may be a lagging one.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_once_its_position_was_seen_turned() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let long = h.okx.state().position.clone();
    h.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("pos".into(), Value::String("-0.2".into()));
    h.advance(5);
    h.sync().await;

    h.okx.state().position = long;
    h.advance(55);
    h.sync().await;
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
}

/// The owner removing a lost stop is kept in the store: a restart with the position still held
/// does not report the fill again.
#[tokio::test]
async fn unattached_lost_stop_removal_survives_a_restart() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(60);
    h.sync().await;
    assert!(h.unprotected().is_some());
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: None,
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(h.unprotected().is_none());
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("TESTX has no record of this algo; the stop loss was removed")
    );

    let h = h.restart();
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
    }
    assert!(h.okx.state().position.is_some());
    assert!(h.unprotected().is_none());
    assert_eq!(h.post_count("order-algo"), 1);
}

/// An exchange that does not declare the owner's exception never places a lost stop again: it
/// stays reported instead.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_without_the_capability() {
    let h = connect().await;
    h.venue.keeps_lost_stops.store(true, Ordering::SeqCst);
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    for _ in 0..4 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// A lost stop waiting for its second lookup is still placed again once newer orders push it out
/// of the newest 500 rows: it is tracked by its id, not found by its rank.
#[tokio::test]
async fn unattached_lost_stop_placed_again_past_500_newer_orders() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    {
        let store = h.store.0.lock().unwrap();
        for n in 0..600 {
            let mut newer = opened.order.clone();
            newer.id = format!("newer-{n}");
            newer.client_order_id = format!("newer-{n}");
            newer.exchange_order_id = None;
            newer.status = OrderStatus::Canceled;
            newer.created_at = START + 61_000 + n;
            newer.updated_at = newer.created_at;
            store.0.insert_order(&newer).unwrap();
        }
    }
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    assert!(h
        .fill_stops(&opened.order)
        .iter()
        .any(|row| row.id.ends_with(":again:sl")));
}

/// A replacement placed in a pass is not in that pass's rows, so the pass sends no whole-position
/// cover over its pair: the replacement may already guard part of it.
#[tokio::test]
async fn unattached_no_cover_in_the_pass_that_places_a_replacement() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    h.engine
        .place_order(OrderRequest {
            quantity: "0.003".into(),
            ..limit()
        })
        .await
        .unwrap();
    // Disarmed, no cover is sent: each fill keeps its own stop.
    h.armed.store(false, Ordering::SeqCst);
    h.okx.state().drop_next_algo_request = true;
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 3);
    assert_eq!(h.algo_placed().len(), 2);
    h.advance(60);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 3);

    h.armed.store(true, Ordering::SeqCst);
    h.okx.state().lose_next_algo_response = true;
    h.advance(5);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 3, "{placed:?}");
    assert_eq!(text(&placed[2], "sz"), Some("0.1"));
}

/// A cover placed over the whole position while a lost stop waits for its second lookup guards
/// that fill: the lost stop is not placed again beside it.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_once_a_cover_guards_the_position() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    h.engine
        .place_order(OrderRequest {
            quantity: "0.003".into(),
            ..limit()
        })
        .await
        .unwrap();
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    // The unanswered stop holds back any cover until a pass reads it as never arrived.
    h.advance(60);
    h.sync().await;
    h.advance(1);
    h.sync().await;
    let covers = h
        .algo_placed()
        .iter()
        .filter(|body| text(body, "sz") == Some("0.3"))
        .count();
    assert_eq!(covers, 1, "{:?}", h.algo_placed());
    let posted = h.post_count("order-algo");

    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), posted);
    assert!(h.unprotected().is_none());
}

/// The position read at the start of a pass may be gone by the time the replacement is ready:
/// it is read again just before, and a position no longer held forfeits the stop.
#[tokio::test]
async fn unattached_lost_stop_not_placed_again_when_its_position_closes_during_the_pass() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.advance(65);
    let hold = h.okx.hold_next("GET", "/trade/order-algo");
    let engine = h.engine.clone();
    let sync = tokio::spawn(async move { engine.sync().await });
    hold.reached().await;
    let position = h.okx.state().position.take();
    hold.release();
    let _ = sync.await.unwrap();
    assert_eq!(h.post_count("order-algo"), 1);

    // Back on the same side later: still never placed.
    h.okx.state().position = position;
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A position seen turned is kept even when the same pass then fails an algo lookup.
#[tokio::test]
async fn unattached_turn_seen_by_a_failed_pass_still_forfeits_the_lost_stop() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let long = h.okx.state().position.clone();
    {
        let mut okx = h.okx.state();
        okx.position
            .as_mut()
            .unwrap()
            .insert("pos".into(), Value::String("-0.2".into()));
        okx.algo_lookup_error_code = Some("50011".into());
    }
    h.advance(5);
    assert!(h.engine.sync().await.is_err());
    {
        let mut okx = h.okx.state();
        okx.position = long;
        okx.algo_lookup_error_code = None;
    }
    h.advance(55);
    h.sync().await;
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A removal whose record could not be written fails, keeps the fill reported, and can be
/// retried; the retry records it.
#[tokio::test]
async fn unattached_lost_stop_removal_that_failed_to_record_can_be_retried() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(60);
    h.sync().await;
    let reported = h.unprotected().expect("reported");
    let none = Protection {
        trailing_stages: Vec::new(),
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
    };
    h.store
        .0
        .lock()
        .unwrap()
        .0
        .connection()
        .execute_batch(
            "CREATE TRIGGER refuse_removed BEFORE UPDATE ON orders
             WHEN NEW.reject_reason LIKE '%the stop loss was removed'
             BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;",
        )
        .unwrap();
    assert!(h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", none.clone(), None, None)
        .await
        .is_err());
    assert_eq!(h.unprotected(), Some(reported));
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo")
    );

    h.store
        .0
        .lock()
        .unwrap()
        .0
        .connection()
        .execute_batch("DROP TRIGGER refuse_removed;")
        .unwrap();
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", none, None, None)
        .await
        .unwrap();
    assert!(h.unprotected().is_none());
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo; the stop loss was removed")
    );
    // Removal still suppresses the re-placement.
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A retried removal still finds its stop once more than 500 newer orders came after it and a
/// sync stopped tracking it.
#[tokio::test]
async fn unattached_lost_stop_removal_retried_past_500_newer_orders() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(60);
    h.sync().await;
    let connection = |sql: &str| {
        h.store
            .0
            .lock()
            .unwrap()
            .0
            .connection()
            .execute_batch(sql)
            .unwrap();
    };
    connection(
        "CREATE TRIGGER refuse_removed BEFORE UPDATE ON orders
         WHEN NEW.reject_reason LIKE '%the stop loss was removed'
         BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;",
    );
    assert!(h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .is_err());
    connection("DROP TRIGGER refuse_removed;");
    {
        let store = h.store.0.lock().unwrap();
        for n in 0..600 {
            let mut newer = opened.order.clone();
            newer.id = format!("newer-{n}");
            newer.client_order_id = format!("newer-{n}");
            newer.exchange_order_id = None;
            newer.status = OrderStatus::Canceled;
            newer.created_at = START + 61_000 + n;
            newer.updated_at = newer.created_at;
            store.0.insert_order(&newer).unwrap();
        }
    }
    h.advance(65);
    h.sync().await;
    assert!(h.unprotected().is_some());

    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    assert!(h.unprotected().is_none());
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo; the stop loss was removed")
    );
}

/// A replacement that never arrives either is never placed a third time, but the owner can still
/// remove it, which clears the report.
#[tokio::test]
async fn unattached_lost_replacement_can_be_removed() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let again = h
        .fill_stops(&opened.order)
        .into_iter()
        .find(|row| row.id.ends_with(":again:sl"))
        .expect("placed again");
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 2);
    assert!(h.unprotected().is_some());

    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    assert!(h.unprotected().is_none());
    assert_eq!(
        h.order_row(&again.id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo; the stop loss was removed")
    );
}

fn no_protection() -> Protection {
    Protection {
        trailing_stages: Vec::new(),
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
    }
}

fn stop_at(level: &str) -> Protection {
    Protection {
        trailing_stages: Vec::new(),
        stop_loss: Some(level.into()),
        take_profit: None,
        trailing_stop: None,
    }
}

/// A stop change that fails before it is sent (its row could not be written) supersedes
/// nothing: the lost stop is still placed again.
#[tokio::test]
async fn unattached_stop_change_that_never_left_does_not_supersede_the_lost_stop() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    let connection = |sql: &str| {
        h.store
            .0
            .lock()
            .unwrap()
            .0
            .connection()
            .execute_batch(sql)
            .unwrap();
    };
    connection(
        "CREATE TRIGGER refuse_new_stop BEFORE INSERT ON orders
         WHEN NEW.trigger_price = '73000'
         BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;",
    );
    assert!(h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", stop_at("73000"), None, None)
        .await
        .is_err());
    connection("DROP TRIGGER refuse_new_stop;");
    assert_eq!(h.post_count("order-algo"), 1);
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let placed = h.algo_placed();
    assert_eq!(text(&placed[0], "slTriggerPx"), Some("74000"));
}

/// Removing a lost stop clears only what it retires: another fill's refused stop on the same
/// position stays reported.
#[tokio::test]
async fn unattached_removing_a_lost_stop_keeps_another_fills_failure_reported() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    h.engine.place_order(limit()).await.unwrap();
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    h.advance(60);
    h.sync().await;
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    let reported = h.unprotected().expect("the refused stop is still reported");
    assert!(
        reported.starts_with("TESTX refused the stop loss"),
        "{reported}"
    );
    // As a restart reads it.
    let h = h.restart();
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
    }
    assert_eq!(h.unprotected(), Some(reported));
}

/// A stop the owner removed that reaches the exchange late is cancelled, never taken up.
#[tokio::test]
async fn unattached_removed_lost_stop_arriving_late_is_cancelled() {
    let h = connect().await;
    {
        let mut okx = h.okx.state();
        okx.lose_next_algo_response = true;
        okx.algo_lookup_down = true;
    }
    h.engine.place_order(order()).await.unwrap();
    let arrived = {
        let mut okx = h.okx.state();
        okx.algo_lookup_down = false;
        let key = okx.algos.keys().next().cloned().unwrap();
        okx.algos.shift_remove_entry(&key).unwrap()
    };
    h.advance(60);
    h.sync().await;
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();

    h.okx.state().algos.insert(arrived.0, arrived.1);
    h.advance(1);
    h.sync().await;
    assert!(h.stop_loss().is_none());
    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().canceled_algo_ids.len(), 1);
    assert!(h.stop_loss().is_none());
}

/// A removal that also cancels a stop in force still records the lost stop removed: the cancelled
/// stop does not hide it, and the lost stop arriving late is cancelled, never taken up.
#[tokio::test]
async fn unattached_removal_cancelling_a_live_stop_records_the_lost_stop_removed() {
    let h = connect().await;
    {
        let mut okx = h.okx.state();
        okx.lose_next_algo_response = true;
        okx.algo_lookup_down = true;
    }
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    let arrived = {
        let mut okx = h.okx.state();
        okx.algo_lookup_down = false;
        let key = okx.algos.keys().next().cloned().unwrap();
        okx.algos.shift_remove_entry(&key).unwrap()
    };
    h.advance(60);
    h.sync().await;
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", stop_at("73000"), None, None)
        .await
        .unwrap();
    assert!(h.stop_loss().is_some());
    h.advance(1);
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo; the stop loss was removed")
    );

    h.okx.state().algos.insert(arrived.0, arrived.1);
    for _ in 0..2 {
        h.advance(1);
        h.sync().await;
    }
    assert!(h.stop_loss().is_none());
    assert_eq!(h.okx.state().canceled_algo_ids.len(), 2);
}

/// A lost stop already seen without its position is forfeited before any lookup, so a lookup
/// that keeps failing never fails the sync for it.
#[tokio::test]
async fn unattached_forfeited_lost_stop_is_not_looked_up() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let long = h.okx.state().position.clone();
    h.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("pos".into(), Value::String("-0.2".into()));
    h.advance(5);
    h.sync().await;
    h.okx.state().position = long;
    h.advance(55);
    h.sync().await;

    h.okx.state().algo_lookup_error_code = Some("50011".into());
    h.advance(65);
    h.engine.sync().await.unwrap();
    assert_eq!(h.post_count("order-algo"), 1);
}

/// What the position read just before one stop is placed again shows applies to every lost stop
/// after it in the pass.
#[tokio::test]
async fn unattached_fresh_position_read_counts_for_every_lost_stop() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    h.engine.place_order(limit()).await.unwrap();
    h.okx.state().drop_next_algo_request = true;
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    h.advance(60);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);

    h.advance(65);
    let first = h.okx.hold_next("GET", "/trade/order-algo");
    let engine = h.engine.clone();
    let mut sync = tokio::spawn(async move { engine.sync().await });
    first.reached().await;
    let long = h.okx.state().position.clone();
    h.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("pos".into(), Value::String("-0.2".into()));
    let second = h.okx.hold_next("GET", "/trade/order-algo");
    first.release();
    tokio::select! {
        _ = second.reached() => {
            h.okx.state().position = long.clone();
            second.release();
            let _ = (&mut sync).await;
        }
        _ = &mut sync => {
            second.release();
        }
    }
    h.okx.state().position = long;
    assert_eq!(h.post_count("order-algo"), 2);
    for _ in 0..2 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 2);
}

/// A restart while the stop placed again is still unconfirmed keeps the fill reported.
#[tokio::test]
async fn unattached_unconfirmed_replacement_keeps_the_report_across_a_restart() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    h.okx.state().drop_next_algo_request = true;
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// A report the connection candidate's read-only pass would rebuild is not kept once the active
/// session has removed that stop before registration.
#[tokio::test]
async fn unattached_candidate_rebuild_does_not_outlive_a_removal_before_registration() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    assert!(h.unprotected().is_some());

    let next = h.restart();
    next.advance(1);
    next.engine.sync_before_registration().await.unwrap();
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    next.advance(1);
    next.sync().await;
    assert!(next.unprotected().is_none());
}

/// A fill's stop the connection candidate's read-only pass finds never arrived is not kept
/// reported once the active session has removed that stop before registration.
#[tokio::test]
async fn unattached_candidate_expiry_does_not_outlive_a_removal_before_registration() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(1);
    h.sync().await;

    let next = h.restart();
    next.advance(60);
    next.engine.sync_before_registration().await.unwrap();
    assert_eq!(
        next.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
    h.sync().await;
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
        .await
        .unwrap();
    next.advance(1);
    next.sync().await;
    assert!(next.unprotected().is_none());
}

/// A first registered sync that fails before its rebuild reads the stored rows keeps what the
/// read-only pass reported, and the next sync rebuilds it.
#[tokio::test]
async fn unattached_candidate_report_survives_a_failed_first_registered_sync() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(1);
    h.sync().await;

    let next = h.restart();
    next.advance(60);
    next.engine.sync_before_registration().await.unwrap();
    let reported = next.unprotected().expect("reported");
    next.okx.state().algo_lookup_down = true;
    next.advance(1);
    assert!(next.engine.sync().await.is_err());
    assert_eq!(next.unprotected(), Some(reported.clone()));
    next.okx.state().algo_lookup_down = false;
    next.advance(1);
    next.sync().await;
    assert_eq!(next.unprotected(), Some(reported));
}

/// A fill's stop the connection candidate's read-only pass finds never arrived is still
/// reported on the first registered sync.
#[tokio::test]
async fn unattached_candidate_expiry_is_reported_after_registration() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(1);
    h.sync().await;

    let next = h.restart();
    next.advance(60);
    next.engine.sync_before_registration().await.unwrap();
    next.advance(1);
    next.sync().await;
    assert_eq!(
        next.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// A stop removal that fails before it removes anything leaves the lost fill stop to be placed
/// again. The removal's fifth store call reads the open stops to cancel, its sixth writes the
/// (empty) cancel, its seventh reads the stops refused as crossed; nothing is sent or recorded
/// before any of them. Its eighth records the lost stops removed, where the removal takes
/// effect: failing there, the stop stays retired. That boundary pins the count, so a store call
/// added before these cannot leave the test checking nothing.
#[tokio::test]
async fn unattached_removal_failing_before_it_takes_effect_does_not_supersede_the_lost_stop() {
    for (failing, placed) in [(5, 2), (6, 2), (7, 2), (8, 1)] {
        let (h, store) = connect().await.flaky();
        h.sync().await;
        h.okx.state().drop_next_algo_request = true;
        h.engine.place_order(order()).await.unwrap();
        h.advance(60);
        h.sync().await;
        assert_eq!(h.post_count("order-algo"), 1);

        h.advance(1);
        store.fail_in.store(failing, Ordering::SeqCst);
        let removal = h
            .engine
            .set_protection(ACCOUNT, "BTCUSDT", no_protection(), None, None)
            .await;
        assert!(matches!(removal, Err(EngineError::Stopped)), "{failing}");
        assert_eq!(store.fail_in.load(Ordering::SeqCst), 0, "{failing}");
        assert_eq!(h.post_count("cancel-algos"), 0, "{failing}");
        h.advance(65);
        h.sync().await;
        assert_eq!(h.post_count("order-algo"), placed, "{failing}");
    }
}

/// An edit that removes the stop and adds a take profit, whose take profit is refused, removed
/// nothing: the lost fill stop is still placed again.
#[tokio::test]
async fn unattached_refused_take_profit_with_a_stop_removal_does_not_supersede_the_lost_stop() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(60);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 1);

    h.advance(1);
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    let edit = h
        .engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                take_profit: Some("80000".into()),
                ..no_protection()
            },
            None,
            None,
        )
        .await;
    assert!(edit.is_err());
    assert_eq!(h.post_count("order-algo"), 2);
    h.advance(65);
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 3);
}

/// A sync that sees the position turned but cannot read the pending algos still records the
/// turn.
#[tokio::test]
async fn unattached_turn_seen_while_the_algo_list_fails_still_forfeits_the_lost_stop() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let long = h.okx.state().position.clone();
    {
        let mut okx = h.okx.state();
        okx.position
            .as_mut()
            .unwrap()
            .insert("pos".into(), Value::String("-0.2".into()));
        okx.algo_lookup_down = true;
    }
    h.advance(5);
    assert!(h.engine.sync().await.is_err());
    {
        let mut okx = h.okx.state();
        okx.position = long;
        okx.algo_lookup_down = false;
    }
    h.advance(55);
    h.sync().await;
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A sync that sees the position gone but cannot read the pending algos still records the
/// absence: the position back on the same side may be another one.
#[tokio::test]
async fn unattached_absence_seen_while_the_algo_list_fails_still_forfeits_the_lost_stop() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    let long = {
        let mut okx = h.okx.state();
        okx.algo_lookup_down = true;
        okx.position.take()
    };
    h.advance(61);
    assert!(h.engine.sync().await.is_err());
    {
        let mut okx = h.okx.state();
        okx.position = long;
        okx.algo_lookup_down = false;
    }
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert!(h.okx.state().position.is_some());
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A lost stop found by a later lookup after all is never placed again, however long after.
#[tokio::test]
async fn unattached_lost_stop_found_late_is_not_placed_again() {
    let h = connect().await;
    h.venue.hide_pending.store(true, Ordering::SeqCst);
    {
        let mut okx = h.okx.state();
        okx.lose_next_algo_response = true;
        okx.algo_lookup_down = true;
    }
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    // Applied by the exchange but not yet visible to a lookup.
    let arrived = {
        let mut okx = h.okx.state();
        okx.algo_lookup_down = false;
        let key = okx.algos.keys().next().cloned().unwrap();
        okx.algos.shift_remove_entry(&key).unwrap()
    };
    h.advance(60);
    h.sync().await;
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("TESTX has no record of this algo")
    );

    h.okx.state().algos.insert(arrived.0, arrived.1);
    h.venue.get_algo_calls.lock().unwrap().clear();
    for _ in 0..3 {
        h.advance(65);
        h.sync().await;
    }
    assert!(h
        .venue
        .get_algo_calls
        .lock()
        .unwrap()
        .contains(&to_algo_cl_ord_id(&id)));
    assert_eq!(h.post_count("order-algo"), 1);
    assert!(!h
        .fill_stops(&opened.order)
        .iter()
        .any(|row| row.id.ends_with(":again:sl")));
}

/// A stop refused as already crossed waits for a quote seen after the refusal; still crossed,
/// the position is closed reduce-only.
#[tokio::test]
async fn unattached_stop_would_fire_closes() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    let id = h.fill_stops(&opened.order)[0].id.clone();
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert_eq!(row.reject_reason.as_deref(), Some(CROSSED));
    assert!(h.okx.state().position.is_some());

    // The quote that came with the refusal decides nothing, however long the engine waits.
    *h.quote_ts.lock().unwrap() = Some(START);
    *h.last.lock().unwrap() = "73900".into();
    h.sync().await;
    assert!(h.okx.state().position.is_some());
    assert_eq!(h.okx.state().placed.len(), 1);
    h.advance(1);
    h.sync().await;
    assert!(h.okx.state().position.is_some());
    assert_eq!(h.okx.state().placed.len(), 1);

    // A quote newer than the refusal decides, with no further time passing on this machine.
    *h.quote_ts.lock().unwrap() = Some(START + 1000);
    h.sync().await;
    let placed = h.okx.state().placed.clone();
    assert_eq!(placed.len(), 2, "{placed:?}");
    let exit = &placed[1];
    assert_eq!(exit.get("reduceOnly"), Some(&Value::Bool(true)));
    assert_eq!(text(exit, "side"), Some("sell"));
    assert_eq!(text(exit, "ordType"), Some("market"));
    assert_eq!(text(exit, "sz"), Some("0.2"));
    assert!(h.okx.state().position.is_none());
    let row = h.order_row(&id);
    assert_eq!(row.order_type, OrderType::Market);
    assert_eq!(row.status, OrderStatus::Filled);
    // One refused stop, nothing more.
    assert_eq!(h.algo_placed().len(), 1);

    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().placed.len(), 2);
}

/// Back on the right side of a fresh quote, a stop refused as crossed is placed again.
#[tokio::test]
async fn unattached_crossed_stop_placed_again_once_the_price_returns() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(1);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 2);
    assert_eq!(placed[0], placed[1]);
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row.exchange_order_id.is_some());
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert_eq!(h.okx.state().placed.len(), 1);
}

/// A trailing stop by price distance is refused whoever asks, on an entry and as a protection
/// change, and nothing is sent; one by ratio is placed after the fill.
#[tokio::test]
async fn spread_trailing_refused_without_support() {
    let h = connect().await;
    h.okx.state().calls.clear();
    for agent in [None, Some("agent".to_string())] {
        let request = OrderRequest {
            trailing_stop: Some(trailing(TrailingKind::Spread, "100")),
            agent_id: agent.clone(),
            decision_id: agent.clone(),
            ..order()
        };
        let refused = h.engine.place_order(request).await.unwrap();
        assert_eq!(refused.order.status, OrderStatus::Rejected);
        assert_eq!(refused.order.reject_reason.as_deref(), Some(SPREAD_REFUSED));
    }
    assert!(
        !h.calls().iter().any(|c| c.starts_with("POST")),
        "{:?}",
        h.calls()
    );

    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.advance(1);
    h.sync().await;
    h.okx.state().calls.clear();
    let spread = Protection {
        trailing_stages: Vec::new(),
        stop_loss: Some("74000".into()),
        take_profit: None,
        trailing_stop: Some(trailing(TrailingKind::Spread, "100")),
    };
    let by_hand = h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", spread.clone(), None, None)
        .await
        .unwrap_err();
    assert_eq!(by_hand.to_string(), SPREAD_REFUSED);
    let by_agent = h
        .engine
        .set_protection_order(
            ACCOUNT,
            "BTCUSDT",
            spread,
            ProtectionOrderOptions {
                retain: Default::default(),
                stages: None,
                agent_id: Some("agent".into()),
                decision_id: Some("decision".into()),
                checked: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(by_agent.to_string(), SPREAD_REFUSED);
    assert!(
        !h.calls().iter().any(|c| c.starts_with("POST")),
        "{:?}",
        h.calls()
    );

    // By ratio it is held, and the way out stays open.
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74000".into()),
                take_profit: None,
                trailing_stop: Some(trailing(TrailingKind::Ratio, "0.01")),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(h.engine.protection_of("BTCUSDT").trailing_stop.is_some());
    let closed = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-unattached")
        .await
        .unwrap();
    assert_eq!(closed.order.status, OrderStatus::Filled);
}

/// A crossed stop placed again starts a new never-arrived window: a lookup that misses right
/// after the re-send does not expire it, however long it waited as crossed.
#[tokio::test]
async fn unattached_crossed_stop_resend_gets_a_fresh_lookup_window() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    // Crossed for well over a minute, then the price is back; the re-send never arrives.
    h.advance(120);
    h.okx.state().drop_next_algo_request = true;
    h.sync().await;
    assert_eq!(h.post_count("order-algo"), 2);
    let row = h.order_row(&id);
    assert!(row
        .reject_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("Awaiting confirmation")));
    h.advance(1);
    h.sync().await;
    assert_eq!(h.order_row(&id).status, OrderStatus::Open);
    // Not expired: still the report from the crossed refusal, since nothing confirms the stop.
    assert_eq!(h.unprotected().as_deref(), Some(CROSSED_REPORT));
    // Past its own window it expires, is reported, and is still never sent again.
    h.advance(61);
    h.sync().await;
    assert_eq!(h.order_row(&id).status, OrderStatus::Canceled);
    assert_eq!(h.post_count("order-algo"), 2);
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
}

/// The same, with the answer lost and the pending list hidden: found by lookup more than a
/// minute after the stop was first sent.
#[tokio::test]
async fn unattached_crossed_stop_resend_found_by_lookup() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(120);
    h.okx.state().lose_next_algo_response = true;
    h.venue.hide_pending.store(true, Ordering::SeqCst);
    h.sync().await;
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row.exchange_order_id.is_some());
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert_eq!(h.algo_placed().len(), 2);
}

/// A fill's stop refused for good is reported, and cleared once a stop guards the whole
/// position again.
#[tokio::test]
async fn unattached_refused_stop_is_reported_until_covered() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    assert_eq!(
        h.order_row(&h.fill_stops(&opened.order)[0].id).status,
        OrderStatus::Rejected
    );
    let reason = h.unprotected().expect("reported");
    assert!(
        reason.starts_with("TESTX refused the stop loss for a fill:"),
        "{reason}"
    );
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_some());
    assert_eq!(h.algo_placed().len(), 1);

    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74500".into()),
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74500"));
    assert!(h.unprotected().is_none());
}

/// A stop that never reached the exchange is reported once it expires, and cleared when the
/// position closes.
#[tokio::test]
async fn unattached_lost_stop_is_reported_until_the_position_closes() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    h.engine.place_order(order()).await.unwrap();
    h.advance(30);
    h.sync().await;
    assert!(h.unprotected().is_none());
    h.advance(31);
    h.sync().await;
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
    h.engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-lost")
        .await
        .unwrap();
    assert!(h.okx.state().position.is_none());
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
    }
    assert!(h.unprotected().is_none());
}

/// A stop the exchange refuses as triggered is reported from the first refusal, since until a
/// fresh quote decides the fill has no stop; refused again while the price says otherwise, the
/// report says so. It is still only placed again after each definite refusal.
#[tokio::test]
async fn unattached_stop_refused_as_crossed_again_is_reported() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    h.engine.place_order(order()).await.unwrap();
    assert_eq!(h.unprotected().as_deref(), Some(CROSSED_REPORT));
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    h.advance(1);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 2);
    let reason = h.unprotected().expect("reported");
    assert!(reason.starts_with("TESTX keeps refusing"), "{reason}");
    // Accepted on the next try, it guards the position and the report clears.
    h.advance(1);
    h.sync().await;
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert!(h.unprotected().is_none());
}

/// Changing the stop retires a fill's stop still waiting as crossed at the old level, so it is
/// never placed or executed at that level afterwards.
#[tokio::test]
async fn unattached_crossed_stop_retired_by_a_stop_change() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    assert_eq!(h.order_row(&id).reject_reason.as_deref(), Some(CROSSED));
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("73000".into()),
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(row.reject_reason.as_deref(), Some("Replaced"));
    // The old level crossed now: nothing closes the position on its account.
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    assert!(h.okx.state().position.is_some());
    assert_eq!(h.stop_loss().as_deref(), Some("73000"));
    assert_eq!(h.algo_placed().len(), 2);
}

/// Disarmed, a fill still gets its stop: protection never needs arming. The cover, which
/// changes which algo guards the older fills, waits until armed.
#[tokio::test]
async fn unattached_disarmed_fill_still_gets_its_stop() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    let entry = h.engine.place_order(limit()).await.unwrap().order;
    assert_eq!(entry.status, OrderStatus::Open);
    h.armed.store(false, Ordering::SeqCst);
    h.okx.state().partially_fill_resting("0.1");
    h.advance(1);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 1);
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.algo_placed().len(), 2);
    for _ in 0..2 {
        h.advance(1);
        h.sync().await;
    }
    assert_eq!(h.algo_placed().len(), 2, "no cover while disarmed");
    assert!(h.okx.state().canceled_algo_ids.is_empty());

    h.armed.store(true, Ordering::SeqCst);
    h.advance(1);
    h.sync().await;
    let placed = h.algo_placed();
    assert_eq!(placed.len(), 3);
    assert_eq!(text(&placed[2], "sz"), Some("0.2"));
}

/// Declaring legs named by their entry means nothing without attached legs: every stop is
/// looked up by its own id, never by a parent.
#[tokio::test]
async fn unattached_stops_are_never_matched_by_parent() {
    let h = connect().await;
    h.venue.names_attached.store(true, Ordering::SeqCst);
    h.okx.state().lose_next_algo_response = true;
    h.venue.hide_pending.store(true, Ordering::SeqCst);
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(1);
    h.sync().await;
    assert!(h.order_row(&id).exchange_order_id.is_some());
    assert!(h.venue.attached_calls.lock().unwrap().is_empty());
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
}

/// A lagging position list that leaves out a position for one sync does not clear its report,
/// even long after the report began; only the real close does.
#[tokio::test]
async fn unattached_report_survives_a_lagging_position_list() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    assert!(h.unprotected().is_some());
    h.advance(11);
    h.sync().await;
    assert!(h.unprotected().is_some());

    let position = h.okx.state().position.take();
    h.advance(11);
    h.sync().await;
    h.okx.state().position = position;
    assert!(h.unprotected().is_some());
    h.advance(11);
    h.sync().await;
    assert!(h.unprotected().is_some());
    // A single miss again: the earlier one was reset by the read that showed the position.
    let position = h.okx.state().position.take();
    h.advance(11);
    h.sync().await;
    h.okx.state().position = position;
    assert!(h.unprotected().is_some());

    h.engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-lagging")
        .await
        .unwrap();
    assert!(h.okx.state().position.is_none());
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_some());
    h.advance(11);
    h.sync().await;
    assert!(h.unprotected().is_none());
}

/// A restart rebuilds the report from the stored rows, without sending anything.
#[tokio::test]
async fn unattached_report_survives_a_restart() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    let before = h.unprotected().expect("reported");
    let calls = h.calls().len();

    let h = h.restart();
    assert!(h.unprotected().is_none());
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(before));
    assert!(h.calls()[calls..]
        .iter()
        .all(|call| call.starts_with("GET ")));
    assert_eq!(h.algo_placed().len(), 1);
}

/// After a restart, a position its live stops fully guard is not reported, however its
/// earlier stop fared.
#[tokio::test]
async fn unattached_covered_position_not_reported_after_a_restart() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74500".into()),
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_none());

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74500"));
    assert!(h.unprotected().is_none());
}

/// A stop the exchange refused as crossed, whose reduce-only exit is then refused too, leaves
/// the position reported, and still after a restart.
#[tokio::test]
async fn unattached_refused_crossed_exit_is_reported() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    *h.last.lock().unwrap() = "73900".into();
    h.okx.state().reject_next = Some(Refusal::new("51008", "Insufficient margin"));
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.order_type, OrderType::Market);
    assert_eq!(row.status, OrderStatus::Rejected);
    assert!(h.okx.state().position.is_some());
    let reason = h.unprotected().expect("reported");
    assert!(
        reason.starts_with("The exit for a stop loss already crossed was not sent:"),
        "{reason}"
    );

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(reason));
}

/// A stop whose request was lost when the process stopped is looked up by the next process,
/// expired once its window passes, and reported; it is never sent again.
#[tokio::test]
async fn unattached_stop_lost_across_a_restart_is_reported() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    assert!(h
        .order_row(&id)
        .reject_reason
        .is_some_and(|reason| reason.starts_with("Awaiting confirmation")));

    let h = h.restart();
    h.advance(30);
    h.sync().await;
    assert!(h.unprotected().is_none());
    h.advance(31);
    h.sync().await;
    assert_eq!(h.order_row(&id).status, OrderStatus::Canceled);
    assert_eq!(
        h.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
    assert_eq!(h.post_count("order-algo"), 1);
}

/// A restart whose first position list leaves the position out still rebuilds the report once
/// a later list shows it.
#[tokio::test]
async fn unattached_report_rebuilt_after_a_lagging_first_read() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    let before = h.unprotected().expect("reported");

    let h = h.restart();
    let position = h.okx.state().position.take();
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_none());
    h.okx.state().position = position;
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(before));
}

/// After a restart, a position confirmed closed by the same two-syncs-and-10-s rule is not
/// reported.
#[tokio::test]
async fn unattached_report_not_rebuilt_for_a_closed_position() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    assert!(h.unprotected().is_some());
    h.engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-before-restart")
        .await
        .unwrap();

    let h = h.restart();
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
        assert!(h.unprotected().is_none());
    }
    // A new position on the same side, opened without a stop so that no stop could hide an old
    // report: nothing old is reported for it.
    let opened = h
        .engine
        .place_order(market_buy(ACCOUNT, "0.002", None))
        .await
        .unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    assert!(h.okx.state().position.is_some());
    h.advance(1);
    h.sync().await;
    assert!(h.stop_loss().is_none());
    assert!(h.unprotected().is_none());
}

/// Legs retired without their position say nothing about it closing: a take profit the owner
/// removed alone, or a leg gone from the pending list. A fill whose stop was refused before
/// them is still reported after a restart. (Removing the take profit alone through
/// `set_protection` here would place the missing stop first, so the retired rows are written
/// as the engine writes them.)
#[tokio::test]
async fn unattached_report_rebuilt_after_other_legs_retire() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    let request = OrderRequest {
        take_profit: Some("76000".into()),
        ..order()
    };
    h.engine.place_order(request).await.unwrap();
    h.advance(1);
    h.sync().await;
    let before = h.unprotected().expect("reported");
    let tp = {
        let store = h.store.0.lock().unwrap();
        let rows = store.0.list_orders(ACCOUNT, 500).unwrap();
        rows.into_iter()
            .find(|row| row.order_type == OrderType::TakeProfitMarket)
            .expect("a take profit row")
    };
    h.advance(1);
    for (suffix, reason) in [("removed", "Removed"), ("gone", "Gone from TESTX")] {
        let mut retired = tp.clone();
        retired.id = format!("{}-{suffix}", tp.id);
        retired.client_order_id = format!("{}-{suffix}", tp.client_order_id);
        retired.exchange_order_id = None;
        retired.status = OrderStatus::Canceled;
        retired.reject_reason = Some(reason.into());
        retired.updated_at = h.clock.load(Ordering::SeqCst);
        h.store.0.lock().unwrap().0.insert_order(&retired).unwrap();
    }

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(before));
}

/// A fill's failed stop is rebuilt however many orders were written after it: the rebuild
/// reads the fill stops themselves, not a window of the newest rows.
#[tokio::test]
async fn unattached_report_survives_a_restart_past_500_newer_orders() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let before = h.unprotected().expect("reported");
    {
        let store = h.store.0.lock().unwrap();
        for n in 0..600 {
            let mut old = opened.order.clone();
            old.id = format!("old-{n}");
            old.client_order_id = format!("old-{n}");
            old.exchange_order_id = None;
            old.status = OrderStatus::Canceled;
            old.created_at = START + 10_000 + n;
            store.0.insert_order(&old).unwrap();
        }
    }

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(before));
}

/// A crossed stop's reduce-only exit lost on the way and then expired leaves the position
/// reported, after a restart too; the exit is never sent again.
#[tokio::test]
async fn unattached_lost_crossed_exit_is_reported() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    *h.last.lock().unwrap() = "73900".into();
    h.okx.state().drop_next_request = true;
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.order_type, OrderType::Market);
    assert_eq!(row.status, OrderStatus::Open);
    // The exit's outcome is unknown: the report from the crossed refusal stands.
    assert_eq!(h.unprotected().as_deref(), Some(CROSSED_REPORT));
    h.advance(61);
    h.sync().await;
    assert_eq!(h.order_row(&id).status, OrderStatus::Canceled);
    let reason = h.unprotected().expect("reported");
    assert!(
        reason.starts_with("The exit for a stop loss already crossed was not sent:"),
        "{reason}"
    );
    assert_eq!(h.post_count("order"), 2);

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected(), Some(reason));
    assert_eq!(h.post_count("order"), 2);
}

/// A first refusal as crossed is reported even when no newer quote ever comes, and the report
/// is rebuilt after a restart; nothing is sent again meanwhile.
#[tokio::test]
async fn unattached_crossed_stop_reported_without_a_fresh_quote() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    h.engine.place_order(order()).await.unwrap();
    *h.quote_ts.lock().unwrap() = Some(START);
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected().as_deref(), Some(CROSSED_REPORT));

    let h = h.restart();
    assert!(h.unprotected().is_none());
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected().as_deref(), Some(CROSSED_REPORT));
    assert_eq!(h.algo_placed().len(), 1);
    assert_eq!(h.okx.state().placed.len(), 1);
}

/// An exchange that reports no position identity cannot tell a reopened position from the one
/// a crossed stop was for, so the stop is dropped once syncs have seen that position gone, quote
/// or not: a later fresh quote must not send its market exit at the new position.
#[tokio::test]
async fn unattached_crossed_stop_retired_when_its_position_closes_without_a_fresh_quote() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    *h.quote_ts.lock().unwrap() = Some(START);
    let position = h.okx.state().position.take();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.order_row(&id).reject_reason.as_deref(), Some(CROSSED));
    h.advance(10);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("Stop loss canceled: the position is no longer present")
    );

    h.okx.state().position = position;
    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().placed.len(), 1);
    assert_eq!(h.post_count("order-algo"), 1);
}

/// With only a crossed stop waiting, the effective stop reads as none; leaving the stop empty
/// removes that stop too, which needs the account armed. Removed, it never closes the position.
#[tokio::test]
async fn unattached_crossed_stop_retired_by_removing_the_stop() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    assert!(h.stop_loss().is_none());
    let none = Protection {
        trailing_stages: Vec::new(),
        stop_loss: None,
        take_profit: None,
        trailing_stop: None,
    };

    h.armed.store(false, Ordering::SeqCst);
    let refused = h
        .engine
        .set_protection(ACCOUNT, "BTCUSDT", none.clone(), None, None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("NOT_ARMED"), "{refused}");
    assert_eq!(h.order_row(&id).status, OrderStatus::Open);

    h.armed.store(true, Ordering::SeqCst);
    h.engine
        .set_protection(ACCOUNT, "BTCUSDT", none, None, None)
        .await
        .unwrap();
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(row.reject_reason.as_deref(), Some("Removed"));
    assert!(h.unprotected().is_none());
    // The old level crossed now: nothing closes the position.
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    assert!(h.okx.state().position.is_some());
    assert_eq!(h.okx.state().placed.len(), 1);
    assert_eq!(h.algo_placed().len(), 1);
}

/// A live stop the exchange lists for less than the position does not clear the report, even
/// when its row records the whole position.
#[tokio::test]
async fn unattached_report_kept_while_a_stop_covers_part() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51000", "Parameter error"));
    h.engine.place_order(order()).await.unwrap();
    let before = h.unprotected().expect("reported");
    *h.venue.listed_size.lock().unwrap() = Some(("74500".into(), "0.1".into()));
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74500".into()),
                take_profit: None,
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74500"));
    assert_eq!(h.unprotected(), Some(before));

    // Listed for the whole position, it clears.
    *h.venue.listed_size.lock().unwrap() = None;
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_none());
}

/// A lookup that misses while the active session retires the stop does not report a stop that
/// never arrived: only its own expiry says that.
#[tokio::test]
async fn unattached_expiry_raced_by_a_retirement_is_not_reported() {
    let h = connect().await;
    h.okx.state().drop_next_algo_request = true;
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(61);
    let hold = h.okx.hold_next("GET", "/trade/order-algo");
    let engine = h.engine.clone();
    let sync = tokio::spawn(async move { engine.sync().await });
    hold.reached().await;
    {
        let store = h.store.0.lock().unwrap();
        let mut row = store.0.get_order(&id).unwrap().unwrap();
        row.status = OrderStatus::Canceled;
        row.reject_reason = Some("Replaced".into());
        row.updated_at = h.clock.load(Ordering::SeqCst);
        store.0.save_order(&row).unwrap();
    }
    hold.release();
    sync.await.unwrap().unwrap();
    assert_eq!(h.order_row(&id).reject_reason.as_deref(), Some("Replaced"));
    assert!(h.unprotected().is_none());
}

/// A fill's stop canceled on the exchange while its position is held is reported, after a
/// restart too, and cleared once the position closes.
#[tokio::test]
async fn unattached_stop_canceled_on_the_exchange_is_reported() {
    let h = connect().await;
    h.engine.place_order(order()).await.unwrap();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    assert!(h.unprotected().is_none());

    // The owner cancels it in the exchange's app.
    h.okx.state().algos.clear();
    h.advance(1);
    h.sync().await;
    assert!(h.stop_loss().is_none());
    assert_eq!(h.unprotected().as_deref(), Some(GONE_REPORT));

    let h = h.restart();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.unprotected().as_deref(), Some(GONE_REPORT));
    assert_eq!(h.algo_placed().len(), 1);

    h.engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-canceled")
        .await
        .unwrap();
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
    }
    assert!(h.unprotected().is_none());
}

/// A fill's stop that triggered and closed its position is not reported, after a restart
/// either.
#[tokio::test]
async fn unattached_triggered_stop_is_not_reported() {
    let h = connect().await;
    h.engine.place_order(order()).await.unwrap();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.stop_loss().as_deref(), Some("74000"));
    {
        let mut okx = h.okx.state();
        okx.algos.clear();
        okx.position = None;
    }
    h.advance(1);
    h.sync().await;
    assert!(h.unprotected().is_none());

    let h = h.restart();
    for _ in 0..2 {
        h.advance(11);
        h.sync().await;
        assert!(h.unprotected().is_none());
    }
}

/// A fill's stop written but retired before it was sent: the session's store refuses the
/// rollback, so the proof of non-dispatch goes to the runtime, which records the stop as never
/// sent and gives the fill back to the pending stop. The next session sends it once.
#[tokio::test]
async fn unattached_fill_stop_unsent_at_retirement_is_kept_for_the_runtime() {
    let h = connect().await;
    h.okx.state().rest_limit_orders = true;
    let entry = h.engine.place_order(limit()).await.unwrap().order;
    h.okx.state().partially_fill_resting("0.1");
    let (session, store) = h.retiring(|s| {
        s.list_orders(ACCOUNT, 50).unwrap().iter().any(|r| {
            r.id.contains(":fill:")
                && r.status == OrderStatus::Open
                && r.exchange_order_id.is_none()
                && r.reject_reason.is_none()
        })
    });
    h.advance(1);
    assert!(session.engine.sync().await.is_err());
    assert_eq!(h.post_count("order-algo"), 0);
    let retired = std::mem::take(&mut *store.retired.lock().unwrap());
    assert_eq!(retired.len(), 1);

    let finalized = h.finalize(&retired, START + 2000);
    let stop = finalized[0].clone().unwrap();
    assert!(stop.id.contains(":fill:"), "{}", stop.id);
    assert_eq!(stop.status, OrderStatus::Rejected);
    assert_eq!(
        stop.reject_reason.as_deref(),
        Some(EngineError::SessionRetired.to_string().as_str())
    );
    assert_eq!(h.order_row(&stop.id), stop);
    let pending = h.order_row(&format!("{}:sl", entry.id));
    assert_eq!(pending.filled_quantity, "0");
    assert_eq!(pending.status, OrderStatus::Open);
    assert_eq!(pending.reject_reason.as_deref(), Some(PENDING_STOP));

    let next = h.restart();
    next.advance(1);
    next.sync().await;
    let placed = next.algo_placed();
    assert_eq!(placed.len(), 1, "{placed:?}");
    assert_eq!(text(&placed[0], "sz"), Some("0.1"));
    assert_eq!(text(&placed[0], "slTriggerPx"), Some("74000"));
    assert_eq!(next.unprotected(), None);
}

/// A crossed stop marked as being placed again, retired before it was sent: the proof goes to
/// the runtime, which puts the row back as it was, still waiting for a fresh quote.
#[tokio::test]
async fn unattached_crossed_resend_unsent_at_retirement_is_kept_for_the_runtime() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();
    let watched = id.clone();
    let (session, store) = h.retiring(move |s| {
        s.get_order(&watched).unwrap().is_some_and(|row| {
            row.reject_reason.as_deref().is_some_and(|reason| {
                reason.starts_with("Awaiting confirmation: deferred sl submission started")
            })
        })
    });
    h.advance(1);
    assert!(session.engine.sync().await.is_err());
    assert_eq!(h.post_count("order-algo"), 1);
    let retired = std::mem::take(&mut *store.retired.lock().unwrap());
    assert_eq!(retired.len(), 1);

    h.finalize(&retired, START + 2000);
    let row = h.order_row(&id);
    assert_eq!(row.reject_reason.as_deref(), Some(CROSSED));
    assert_eq!(row.status, OrderStatus::Open);
    assert_eq!(row.created_at, START);
    assert_eq!(row.exchange_order_id, None);
}

/// A lost stop's replacement written but retired before it was sent: the runtime records the
/// replacement as never sent and puts the old row back as never arrived. A successor whose
/// first, read-only, sync ran before that still reports the fill once registered.
#[tokio::test]
async fn unattached_lost_stop_replacement_unsent_at_retirement_is_kept_for_the_runtime() {
    let h = connect().await;
    let (session, store) = h.retiring(|s| {
        s.list_orders(ACCOUNT, 50)
            .unwrap()
            .iter()
            .any(|r| r.id.ends_with(":again:sl"))
    });
    session.engine.sync().await.unwrap();
    h.okx.state().drop_next_algo_request = true;
    let opened = session.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    let old = h.fill_stops(&opened.order)[0].id.clone();
    h.advance(60);
    session.engine.sync().await.unwrap();
    let lost = h.order_row(&old);
    assert_eq!(
        lost.reject_reason.as_deref(),
        Some("TESTX has no record of this algo")
    );
    h.advance(65);
    assert!(session.engine.sync().await.is_err());
    assert_eq!(h.post_count("order-algo"), 1);
    let retired = std::mem::take(&mut *store.retired.lock().unwrap());
    assert_eq!(retired.len(), 1);

    // The successor reads the account before the runtime finalizes the old session's proof.
    let next = h.restart();
    next.advance(1);
    next.engine.sync_before_registration().await.unwrap();

    let finalized = h.finalize(&retired, h.clock.load(Ordering::SeqCst));
    let stop = finalized[0].clone().unwrap();
    assert!(stop.id.ends_with(":again:sl"), "{}", stop.id);
    assert_eq!(stop.status, OrderStatus::Rejected);
    assert_eq!(
        stop.reject_reason.as_deref(),
        Some(EngineError::SessionRetired.to_string().as_str())
    );
    assert_eq!(h.order_row(&old), lost);

    next.advance(1);
    next.sync().await;
    assert_eq!(
        next.unprotected().as_deref(),
        Some("The stop loss for a fill never reached TESTX")
    );
    // Sent by an earlier session, so it is never placed again by this one.
    for _ in 0..2 {
        next.advance(65);
        next.sync().await;
    }
    assert_eq!(next.post_count("order-algo"), 1);
}

/// A turn seen by a pass that failed still drops a crossed stop once its position is back on the
/// same side: that position is another one, which the stop's market exit must not reach.
#[tokio::test]
async fn unattached_crossed_stop_retired_by_a_turn_seen_in_a_failed_pass() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    let long = h.okx.state().position.clone();
    {
        let mut okx = h.okx.state();
        okx.position
            .as_mut()
            .unwrap()
            .insert("pos".into(), Value::String("-0.2".into()));
        okx.algo_lookup_down = true;
    }
    h.advance(1);
    assert!(h.engine.sync().await.is_err());
    {
        let mut okx = h.okx.state();
        okx.position = long;
        okx.algo_lookup_down = false;
    }
    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("Stop loss canceled: position changed side")
    );
    assert_eq!(h.okx.state().placed.len(), 1);
}

/// Likewise a position seen gone by passes that failed: back on the same side, it is another one.
#[tokio::test]
async fn unattached_crossed_stop_retired_by_an_absence_seen_in_a_failed_pass() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    let long = {
        let mut okx = h.okx.state();
        okx.algo_lookup_down = true;
        okx.position.take()
    };
    h.advance(1);
    assert!(h.engine.sync().await.is_err());
    h.advance(10);
    assert!(h.engine.sync().await.is_err());
    {
        let mut okx = h.okx.state();
        okx.position = long;
        okx.algo_lookup_down = false;
    }
    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("Stop loss canceled: the position is no longer present")
    );
    assert_eq!(h.okx.state().placed.len(), 1);
}

/// One position list that leaves the position out, as one lagging behind a fill can, does not
/// drop a crossed stop: it still waits for a fresh quote.
#[tokio::test]
async fn unattached_crossed_stop_kept_through_one_empty_position_list() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    *h.quote_ts.lock().unwrap() = Some(START);
    let position = h.okx.state().position.take();
    h.advance(11);
    h.sync().await;
    h.okx.state().position = position;
    h.advance(11);
    h.sync().await;
    h.advance(11);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert_eq!(row.reject_reason.as_deref(), Some(CROSSED));
}

/// With a fresh quote too, one empty position list does not drop a crossed stop: no exit is sent
/// for a position not listed, and the stop waits for the syncs to decide.
#[tokio::test]
async fn unattached_crossed_stop_kept_through_one_empty_list_with_a_fresh_quote() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    let position = h.okx.state().position.take();
    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "73900".into();
    h.advance(11);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert_eq!(row.reject_reason.as_deref(), Some(CROSSED));
    assert_eq!(h.okx.state().placed.len(), 1);
    h.okx.state().position = position;
}

/// A crossed stop stored before a restart counts the first sync after it: two empty syncs 10
/// seconds apart drop it, before a position back on the same side can take its exit.
#[tokio::test]
async fn unattached_crossed_stop_retired_after_a_restart_by_two_empty_syncs() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    let h = h.restart();
    *h.quote_ts.lock().unwrap() = Some(START);
    let position = h.okx.state().position.take();
    h.advance(11);
    h.sync().await;
    h.advance(10);
    h.sync().await;
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("Stop loss canceled: the position is no longer present")
    );

    h.okx.state().position = position;
    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "73900".into();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().placed.len(), 1);
}

/// A streak of syncs that saw the pair flat before an entry fills says nothing about the position
/// it opens: one lagging list after the fill does not drop that fill's crossed stop, and two
/// after it do.
#[tokio::test]
async fn unattached_crossed_stop_kept_despite_an_absence_streak_from_before_its_fill() {
    let h = connect().await;
    h.engine.place_order(order()).await.unwrap();
    // Flat for a while: every sync's read misses the position.
    h.okx.state().position.take();
    for _ in 0..4 {
        h.advance(11);
        h.sync().await;
    }

    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    // From the fill's stop on, the list lags behind the fill; the sync right after the order
    // cannot read it at all.
    h.venue.lag_after_next_algo.store(true, Ordering::SeqCst);
    let opened = h.engine.place_order(order()).await.unwrap();
    h.venue.positions_down.store(false, Ordering::SeqCst);
    let stops = h.fill_stops(&opened.order);
    let id = stops.last().expect("a fill stop").id.clone();
    assert_eq!(h.order_row(&id).reject_reason.as_deref(), Some(CROSSED));

    *h.quote_ts.lock().unwrap() = Some(START);
    h.advance(11);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Open);
    assert_eq!(row.reject_reason.as_deref(), Some(CROSSED));

    // A second miss after the fill, 10 seconds on, counts: the streak from before it does not
    // keep the stop waiting forever.
    h.advance(10);
    h.sync().await;
    assert_eq!(
        h.order_row(&id).reject_reason.as_deref(),
        Some("Stop loss canceled: the position is no longer present")
    );
}

/// A crossed stop whose position turned side is dropped on the pass that sees it, at once: the
/// position held now is another one.
#[tokio::test]
async fn unattached_crossed_stop_retired_when_its_position_turns_side() {
    let h = connect().await;
    h.okx.state().reject_next_algo = Some(Refusal::new("51279", "TP/SL would trigger at once"));
    let opened = h.engine.place_order(order()).await.unwrap();
    let id = h.fill_stops(&opened.order)[0].id.clone();

    *h.quote_ts.lock().unwrap() = Some(START);
    h.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("pos".into(), Value::String("-0.2".into()));
    h.advance(1);
    h.sync().await;
    let row = h.order_row(&id);
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("Stop loss canceled: position changed side")
    );

    *h.quote_ts.lock().unwrap() = None;
    *h.last.lock().unwrap() = "75500".into();
    h.advance(1);
    h.sync().await;
    assert_eq!(h.okx.state().placed.len(), 1);
    assert_eq!(h.post_count("order-algo"), 1);
}
