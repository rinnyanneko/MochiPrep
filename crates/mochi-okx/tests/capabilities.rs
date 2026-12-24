//! The engine acting on an exchange's capabilities, run against the fake OKX through an adapter
//! that declares less than OKX does: no trailing stops held by the exchange, and attached legs
//! that the exchange names itself, linked to their entry only by the entry's client id (Bybit's
//! `parentOrderLinkId`). OKX's own behaviour is pinned by the rest of this directory, unchanged.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mochi_core::paper::PaperStore;
use mochi_domain::{
    default_live_limits, DataSource, EntryOrderType, OrderRequest, OrderStatus, PaperAccount,
    PositionSide, Protection, Quote, RiskSettings, TrailingKind, TrailingStopSpec,
};
use mochi_exchange::engine::{
    EngineDeps, EngineError, ExchangeEngine, GonePosition, OpenPositionResult,
};
use mochi_exchange::venue::{
    AlgoKind, AttachedRef, Capabilities, VenueAdapter, VenueAlgo, VenueClosedPosition, VenueError,
    VenueField, VenuePlaceOrder,
};
use mochi_okx::fake::{self, FakeOkx};
use mochi_okx::{to_cl_ord_id, BoxFuture, OkxAdapter, OkxClient, Venue};
use mochi_store::{open_in_memory, SqlitePaperStore};

#[macro_use]
mod common;

use common::engine::{ids_of, market_buy, now_of, testx_account, Local};

const ACCOUNT: &str = "acct_capped";
const START: i64 = 1_800_000_000_000;

/// One attached leg as the entry sent it: our client id for it, its entry's client id, its leg.
#[derive(Clone)]
struct Attached {
    client_algo_id: String,
    parent: String,
    leg: &'static str,
}

/// OKX with fewer capabilities. With `attached_algo_ids` false it hides our client id on every
/// attached leg and names the entry it hangs from instead, and a plain lookup by our id finds
/// nothing, as on an exchange that names such legs itself.
struct Capped {
    inner: OkxAdapter,
    /// Changeable mid-test, to reach a placement path that the entry checks never saw.
    capabilities: Mutex<Capabilities>,
    attached: Mutex<Vec<Attached>>,
    /// Client ids the plain lookup was asked for.
    get_algo_calls: Mutex<Vec<String>>,
    attached_calls: Mutex<Vec<(String, AttachedRef)>>,
    /// Leaves the attached legs out of the next pending lists, so sync looks each one up.
    hide_attached: AtomicBool,
    /// Algos listed with their own client id kept beside a parent and leg: (client id, parent,
    /// leg). Someone else's, naming our entry.
    named_parent: Mutex<Vec<(String, String, &'static str)>>,
    /// Lists an attached leg's parent as a number-like scalar instead of a string.
    scalar_parent: AtomicBool,
    /// Ends this session once its closed positions have been read, as a disconnect then would.
    retire_after_history: Mutex<Option<Arc<ExchangeEngine>>>,
}

impl Capped {
    fn attached_of(&self, client_algo_id: &str) -> Option<Attached> {
        if self.capabilities.lock().unwrap().attached_algo_ids {
            return None;
        }
        self.attached
            .lock()
            .unwrap()
            .iter()
            .find(|a| a.client_algo_id == client_algo_id)
            .cloned()
    }

    /// The exchange's view of a leg: no client id of ours, only its parent and leg.
    fn renamed(&self, mut algo: VenueAlgo) -> VenueAlgo {
        let id = algo.client_algo_id.as_ref().and_then(|f| match f {
            VenueField::Text(text) => Some(text.clone()),
            _ => None,
        });
        if let Some((_, parent, leg)) = id.as_ref().and_then(|id| {
            self.named_parent
                .lock()
                .unwrap()
                .iter()
                .find(|(client, _, _)| client == id)
                .cloned()
        }) {
            algo.parent_client_order_id = Some(VenueField::Text(parent));
            algo.leg = Some(VenueField::Text(leg.into()));
            return algo;
        }
        if let Some(found) = id.and_then(|id| self.attached_of(&id)) {
            algo.client_algo_id = None;
            algo.parent_client_order_id = Some(if self.scalar_parent.load(Ordering::SeqCst) {
                VenueField::Scalar(found.parent)
            } else {
                VenueField::Text(found.parent)
            });
            algo.leg = Some(VenueField::Text(found.leg.into()));
        }
        algo
    }
}

impl VenueAdapter for Capped {
    fn name(&self) -> &str {
        "TESTX"
    }
    fn capabilities(&self) -> Capabilities {
        self.capabilities.lock().unwrap().clone()
    }
    pass_to_inner!(
        account_config,
        contract,
        balance,
        positions,
        execution_history,
        recent_fills,
        set_leverage,
    );
    fn positions_history(
        &self,
        after: Option<i64>,
    ) -> BoxFuture<'_, Result<Vec<VenueClosedPosition>, VenueError>> {
        Box::pin(async move {
            let rows = self.inner.positions_history(after).await;
            if let Some(engine) = self.retire_after_history.lock().unwrap().take() {
                engine.retire();
            }
            rows
        })
    }
    fn place_order(&self, order: VenuePlaceOrder) -> BoxFuture<'_, Result<String, VenueError>> {
        for leg in order.attached_algos.iter().flatten() {
            let kind = if leg.sl_trigger_price.is_some() {
                "sl"
            } else if leg.tp_trigger_price.is_some() {
                "tp"
            } else {
                continue;
            };
            self.attached.lock().unwrap().push(Attached {
                client_algo_id: leg.client_algo_id.clone().unwrap_or_default(),
                parent: order.client_order_id.clone(),
                leg: kind,
            });
        }
        self.inner.place_order(order)
    }
    pass_to_inner!(get_order, cancel_order, place_algo);
    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>> {
        Box::pin(async move {
            let hide = self.hide_attached.load(Ordering::SeqCst);
            let listed = self.inner.pending_algos(kind).await?;
            Ok(listed
                .into_iter()
                .map(|algo| self.renamed(algo))
                .filter(|algo| !(hide && algo.parent_client_order_id.is_some()))
                .collect())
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
        if self.attached_of(client_algo_id).is_some() {
            // Our id is not on the leg, so the exchange has nothing under it.
            return Box::pin(async { Ok(None) });
        }
        self.inner.get_algo(client_algo_id)
    }
    fn get_attached_algo(
        &self,
        client_algo_id: &str,
        attached: AttachedRef,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        self.attached_calls
            .lock()
            .unwrap()
            .push((client_algo_id.to_string(), attached.clone()));
        let found = self
            .attached
            .lock()
            .unwrap()
            .iter()
            .find(|a| a.parent == attached.parent_client_order_id && a.leg == attached.leg)
            .cloned();
        Box::pin(async move {
            let Some(found) = found else {
                return Ok(None);
            };
            let algo = self.inner.get_algo(&found.client_algo_id).await?;
            Ok(algo.map(|algo| self.renamed(algo)))
        })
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
    venue: Arc<Capped>,
    engine: Arc<ExchangeEngine>,
    store: Arc<Local>,
    clock: Arc<AtomicI64>,
}

fn account() -> PaperAccount {
    testx_account(
        ACCOUNT,
        // A take profit alone must be allowed, to attach one without a stop.
        RiskSettings {
            require_stop_loss: false,
            ..default_live_limits()
        },
        START,
    )
}

/// OKX's capabilities with `edit` applied.
fn capabilities(edit: impl FnOnce(&mut Capabilities)) -> Capabilities {
    let mut capabilities = OkxAdapter::new(OkxClient::new(
        fake::credentials(),
        Venue::OkxLive,
        FakeOkx::new().transport(),
    ))
    .capabilities();
    edit(&mut capabilities);
    capabilities
}

async fn connect(capabilities: Capabilities) -> Harness {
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
    let venue = Arc::new(Capped {
        inner: OkxAdapter::new(client),
        capabilities: Mutex::new(capabilities),
        attached: Mutex::new(Vec::new()),
        get_algo_calls: Mutex::new(Vec::new()),
        attached_calls: Mutex::new(Vec::new()),
        hide_attached: AtomicBool::new(false),
        named_parent: Mutex::new(Vec::new()),
        scalar_parent: AtomicBool::new(false),
        retire_after_history: Mutex::new(None),
    });
    let ids = Arc::new(AtomicU64::new(0));
    let engine = ExchangeEngine::new(EngineDeps {
        account_id: ACCOUNT.into(),
        venue: venue.clone(),
        store: store.clone(),
        get_quote: {
            let clock = clock.clone();
            Arc::new(move |symbol: &str| {
                Some(Quote {
                    source: DataSource::Live,
                    symbol: symbol.into(),
                    bid: "74999".into(),
                    ask: "75001".into(),
                    mark: "75000".into(),
                    last: "75000".into(),
                    mark_estimated: false,
                    funding_rate: Some("0".into()),
                    next_funding_time: None,
                    ts: clock.load(Ordering::SeqCst),
                })
            })
        },
        now: now_of(&clock),
        is_armed: Arc::new(|| true),
        new_id: ids_of(ids),
    });
    engine.sync().await.unwrap();
    Harness {
        okx,
        venue,
        engine,
        store,
        clock,
    }
}

fn order() -> OrderRequest {
    market_buy(ACCOUNT, "0.001", None)
}

fn trailing() -> TrailingStopSpec {
    TrailingStopSpec {
        kind: TrailingKind::Ratio,
        callback: "0.01".into(),
        activation_price: None,
    }
}

impl Harness {
    fn posts(&self) -> Vec<String> {
        self.okx
            .state()
            .calls
            .iter()
            .filter(|c| c.starts_with("POST"))
            .cloned()
            .collect()
    }

    fn view(&self) -> mochi_domain::PositionView {
        self.engine
            .positions()
            .into_iter()
            .find(|p| p.position.symbol == "BTCUSDT")
            .unwrap()
    }

    fn order_row(&self, id: &str) -> mochi_domain::Order {
        self.store
            .0
            .lock()
            .unwrap()
            .0
            .get_order(id)
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn trailing_refused_without_native_support() {
    let h = connect(capabilities(|c| c.native_protection.trailing = false)).await;
    h.okx.state().calls.clear();

    // An entry carrying a trailing stop never reaches the exchange.
    let mut entry = order();
    entry.trailing_stop = Some(trailing());
    let refused = h.engine.place_order(entry).await.unwrap();
    assert_eq!(refused.order.status, OrderStatus::Rejected);
    assert_eq!(
        refused.order.reject_reason.as_deref(),
        Some("UNSUPPORTED_PROTECTION: TESTX does not hold trailing stops")
    );
    assert!(h.posts().is_empty(), "{:?}", h.posts());

    // A position with a stop: adding a trailing stop to it is refused too, and nothing is sent.
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    h.okx.state().calls.clear();
    let error = h
        .engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74000".into()),
                take_profit: None,
                trailing_stop: Some(trailing()),
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "UNSUPPORTED_PROTECTION: TESTX does not hold trailing stops"
    );
    assert!(h.posts().is_empty(), "{:?}", h.posts());

    // The kinds it does hold still work, and the way out stays open.
    h.engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74500".into()),
                take_profit: Some("76000".into()),
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let closed = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-capped")
        .await
        .unwrap();
    assert_eq!(closed.order.status, OrderStatus::Filled);
}

#[tokio::test]
async fn stop_loss_and_take_profit_refused_without_native_support() {
    let h = connect(capabilities(|c| {
        c.native_protection.stop_loss = false;
        c.native_protection.take_profit = false;
    }))
    .await;
    h.okx.state().calls.clear();
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let refused = h.engine.place_order(entry).await.unwrap();
    assert_eq!(
        refused.order.reject_reason.as_deref(),
        Some("UNSUPPORTED_PROTECTION: TESTX does not hold stop losses")
    );
    let mut entry = order();
    entry.take_profit = Some("76000".into());
    let refused = h.engine.place_order(entry).await.unwrap();
    assert_eq!(
        refused.order.reject_reason.as_deref(),
        Some("UNSUPPORTED_PROTECTION: TESTX does not hold take profits")
    );
    assert!(h.posts().is_empty(), "{:?}", h.posts());

    // On an open position, adding either is refused as a protection change, and nothing is sent.
    let opened = h.engine.place_order(order()).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    h.okx.state().calls.clear();
    for (protection, missing) in [
        (
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74000".into()),
                take_profit: None,
                trailing_stop: None,
            },
            "stop losses",
        ),
        (
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: None,
                take_profit: Some("76000".into()),
                trailing_stop: None,
            },
            "take profits",
        ),
    ] {
        let error = h
            .engine
            .set_protection(ACCOUNT, "BTCUSDT", protection, None, None)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("UNSUPPORTED_PROTECTION: TESTX does not hold {missing}")
        );
    }
    assert!(h.posts().is_empty(), "{:?}", h.posts());
}

/// A take profit re-placed only because it no longer covers the position (the same target as
/// before, so the entry gate saw no change) is still refused when the venue does not hold take
/// profits: the gate sits at the placement itself, and nothing is sent.
#[tokio::test]
async fn an_uncovered_take_profit_is_not_replaced_on_a_venue_without_them() {
    let h = connect(capabilities(|_| {})).await;
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    entry.take_profit = Some("76000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    // The live take profit now covers less than the position.
    {
        let mut state = h.okx.state();
        let tp = state
            .algos
            .values_mut()
            .find(|algo| {
                algo.get("tpTriggerPx")
                    .and_then(|v| v.as_str())
                    .is_some_and(|px| !px.is_empty())
            })
            .expect("the take profit is live");
        let size: f64 = tp["sz"].as_str().unwrap().parse().unwrap();
        tp.insert("sz".into(), serde_json::json!((size / 2.0).to_string()));
    }

    h.venue
        .capabilities
        .lock()
        .unwrap()
        .native_protection
        .take_profit = false;
    h.okx.state().calls.clear();
    let error = h
        .engine
        .set_protection(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74000".into()),
                take_profit: Some("76000".into()),
                trailing_stop: None,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("UNSUPPORTED_PROTECTION: TESTX does not hold take profits"),
        "{error}"
    );
    assert!(
        !h.posts().iter().any(|post| post.contains("order-algo")),
        "{:?}",
        h.posts()
    );
}

#[tokio::test]
async fn attached_legs_match_by_parent() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    let parent = to_cl_ord_id(&opened.order.client_order_id);
    h.engine.sync().await.unwrap();

    // The leg is listed with no client id of ours, yet it is our stop, in force, not external.
    let leg_id = format!("{}:sl", opened.order.id);
    let row = h.order_row(&leg_id);
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row
        .exchange_order_id
        .as_deref()
        .is_some_and(|id| !id.is_empty()));
    assert_eq!(
        h.engine.protection_of("BTCUSDT").stop_loss.as_deref(),
        Some("74000")
    );
    assert!(h.view().external_protection.is_empty());

    // Missing from the pending list, the leg is looked up by its parent and leg, never by an id
    // the exchange does not know, and it stays in force past the never-arrived window.
    h.venue.hide_attached.store(true, Ordering::SeqCst);
    h.venue.get_algo_calls.lock().unwrap().clear();
    h.clock.fetch_add(120_000, Ordering::SeqCst);
    h.engine.sync().await.unwrap();
    let calls = h.venue.attached_calls.lock().unwrap().clone();
    assert!(!calls.is_empty());
    for (_, attached) in &calls {
        assert_eq!(
            attached,
            &AttachedRef {
                symbol: "BTCUSDT".into(),
                parent_client_order_id: parent.clone(),
                leg: "sl".into(),
            }
        );
    }
    assert!(h.venue.get_algo_calls.lock().unwrap().is_empty());
    assert_eq!(h.order_row(&leg_id).status, OrderStatus::Open);
    assert_eq!(
        h.engine.protection_of("BTCUSDT").stop_loss.as_deref(),
        Some("74000")
    );

    // Nothing of ours was cancelled along the way.
    assert!(h.okx.state().canceled_algo_ids.is_empty());
}

#[tokio::test]
async fn attached_take_profit_matches_by_parent() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    let mut entry = order();
    entry.take_profit = Some("76000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    let row = h.order_row(&format!("{}:tp", opened.order.id));
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row.exchange_order_id.is_some());
    assert_eq!(
        h.engine.protection_of("BTCUSDT").take_profit.as_deref(),
        Some("76000")
    );
    assert!(h.view().external_protection.is_empty());
}

/// PLUGIN_PROTOCOL.md promises the parent is compared as exact text: a leg whose parent comes as
/// a scalar is not matched to the entry, so it is shown as external and never cancelled.
#[tokio::test]
async fn a_parent_that_is_not_text_is_not_matched() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    h.venue.scalar_parent.store(true, Ordering::SeqCst);
    let mut entry = order();
    entry.take_profit = Some("76000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    let external: Vec<_> = h
        .view()
        .external_protection
        .into_iter()
        .map(|e| e.trigger_price)
        .collect();
    assert_eq!(external, vec![Some("76000".to_string())]);
    assert!(h.okx.state().canceled_algo_ids.is_empty());
}

/// An algo no entry of ours sent, carrying a parent id we never used, is only reported.
#[tokio::test]
async fn a_foreign_attached_leg_stays_external() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    h.engine.place_order(entry).await.unwrap();
    h.venue.attached.lock().unwrap().push(Attached {
        client_algo_id: "foreign".into(),
        parent: "someone-else".into(),
        leg: "sl",
    });
    h.okx.add_algo(
        serde_json::json!({
            "instId": "BTC-USDT-SWAP", "algoId": "999", "algoClOrdId": "foreign",
            "ordType": "conditional", "state": "live", "side": "sell", "sz": "0.1",
            "slTriggerPx": "73000", "slOrdPx": "-1", "reduceOnly": "true",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    h.engine.sync().await.unwrap();
    let external: HashMap<_, _> = h
        .view()
        .external_protection
        .into_iter()
        .map(|e| (e.trigger_price.clone(), e))
        .collect();
    assert!(external.contains_key(&Some("73000".into())), "{external:?}");
    assert!(h.okx.state().canceled_algo_ids.is_empty());
}

/// The exchange's id of the algo it lists with stop trigger `trigger`.
fn algo_id_at(h: &Harness, trigger: &str) -> String {
    h.okx
        .state()
        .algos
        .values()
        .find(|algo| algo.get("slTriggerPx").and_then(|v| v.as_str()) == Some(trigger))
        .and_then(|algo| {
            algo.get("algoId")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("no algo at {trigger}"))
}

/// Two entries, each with its own attached stop, on an exchange that names attached legs itself:
/// each stop row is paired with its own entry's leg, never the other's.
#[tokio::test]
async fn two_attached_stops_pair_with_their_own_entries() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    // Two entries resting on one pair, then filled together into one position.
    h.okx.state().rest_limit_orders = true;
    let entry = |stop: &str| {
        let mut entry = order();
        entry.order_type = EntryOrderType::Limit;
        entry.price = Some("74990".into());
        entry.stop_loss = Some(stop.into());
        entry
    };
    let first = h.engine.place_order(entry("74000")).await.unwrap();
    let second = h.engine.place_order(entry("73500")).await.unwrap();
    assert_eq!(
        first.order.status,
        OrderStatus::Open,
        "{:?}",
        first.order.reject_reason
    );
    assert_eq!(
        second.order.status,
        OrderStatus::Open,
        "{:?}",
        second.order.reject_reason
    );
    h.okx.state().fill_resting();
    h.engine.sync().await.unwrap();

    let first_leg = h.order_row(&format!("{}:sl", first.order.id));
    let second_leg = h.order_row(&format!("{}:sl", second.order.id));
    assert_eq!(first_leg.status, OrderStatus::Open);
    assert_eq!(second_leg.status, OrderStatus::Open);
    assert_eq!(
        first_leg.exchange_order_id.as_deref(),
        Some(algo_id_at(&h, "74000").as_str())
    );
    assert_eq!(
        second_leg.exchange_order_id.as_deref(),
        Some(algo_id_at(&h, "73500").as_str())
    );
    assert!(h.view().external_protection.is_empty());
    assert!(h.okx.state().canceled_algo_ids.is_empty());
}

/// Replacing an attached stop on such an exchange places the new stop, and only once it is
/// accepted cancels the old leg, by the exchange's own id for it.
#[tokio::test]
async fn replacing_an_attached_stop_places_before_cancelling() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    h.engine.sync().await.unwrap();
    let old = h
        .order_row(&format!("{}:sl", opened.order.id))
        .exchange_order_id
        .unwrap();
    h.okx.state().calls.clear();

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
    let posts = h.posts();
    let placed = posts
        .iter()
        .position(|c| c.ends_with("/order-algo"))
        .unwrap_or_else(|| panic!("{posts:?}"));
    let cancelled = posts
        .iter()
        .position(|c| c.ends_with("/cancel-algos"))
        .unwrap_or_else(|| panic!("{posts:?}"));
    assert!(placed < cancelled, "{posts:?}");
    assert_eq!(h.okx.state().canceled_algo_ids, vec![old]);
    assert_eq!(
        h.engine.protection_of("BTCUSDT").stop_loss.as_deref(),
        Some("74500")
    );
}

/// An algo that carries someone else's client id stays external though it names our entry as
/// its parent, and is never cancelled.
#[tokio::test]
async fn a_foreign_client_id_naming_our_parent_stays_external() {
    let h = connect(capabilities(|c| c.attached_algo_ids = false)).await;
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let opened = h.engine.place_order(entry).await.unwrap();
    let parent = to_cl_ord_id(&opened.order.client_order_id);
    h.engine.sync().await.unwrap();
    h.venue
        .named_parent
        .lock()
        .unwrap()
        .push(("foreign".into(), parent, "sl"));
    h.okx.add_algo(
        serde_json::json!({
            "instId": "BTC-USDT-SWAP", "algoId": "999", "algoClOrdId": "foreign",
            "ordType": "conditional", "state": "live", "side": "sell", "sz": "0.1",
            "slTriggerPx": "73000", "slOrdPx": "-1", "reduceOnly": "true",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    h.engine.sync().await.unwrap();
    h.clock.fetch_add(120_000, Ordering::SeqCst);
    h.engine.sync().await.unwrap();
    let external: Vec<_> = h
        .view()
        .external_protection
        .into_iter()
        .filter_map(|e| e.trigger_price)
        .collect();
    assert!(external.contains(&"73000".to_string()), "{external:?}");
    // Our own stop is still ours.
    let row = h.order_row(&format!("{}:sl", opened.order.id));
    assert_eq!(row.status, OrderStatus::Open);
    assert_ne!(row.exchange_order_id.as_deref(), Some("999"));
    assert!(h.okx.state().canceled_algo_ids.is_empty());
}

/// An exchange with room for one trailing stop per position would let each stage replace the last.
#[tokio::test]
async fn stages_refused_without_native_support() {
    const REFUSED: &str = "UNSUPPORTED_PROTECTION: TESTX does not hold trailing stages";
    let stage = mochi_domain::StagePlan {
        kind: trailing().kind,
        callback: trailing().callback,
        size_pct: 100,
        start: mochi_domain::StageStart::AtOnce,
    };
    let h = connect(capabilities(|c| {
        c.native_protection.trailing_stages = false
    }))
    .await;
    h.okx.state().calls.clear();
    let mut entry = order();
    entry.stop_loss = Some("74000".into());
    let staged = OrderRequest {
        trailing_stages: vec![stage.clone()],
        ..entry.clone()
    };
    let refused = h.engine.place_order(staged).await.unwrap();
    assert_eq!(refused.order.reject_reason.as_deref(), Some(REFUSED));
    assert!(h.posts().is_empty(), "{:?}", h.posts());

    entry.client_order_id = "without-stages".into();
    let opened = h.engine.place_order(entry).await.unwrap();
    assert_eq!(opened.order.status, OrderStatus::Filled);
    h.engine.sync().await.unwrap();
    h.okx.state().calls.clear();
    let set = |stages| {
        h.engine.set_protection_order(
            ACCOUNT,
            "BTCUSDT",
            Protection {
                trailing_stages: Vec::new(),
                stop_loss: Some("74000".into()),
                take_profit: None,
                trailing_stop: None,
            },
            mochi_exchange::engine::ProtectionOrderOptions {
                retain: Default::default(),
                stages: Some(stages),
                agent_id: None,
                decision_id: None,
                checked: None,
            },
        )
    };
    assert_eq!(set(vec![stage]).await.unwrap_err().to_string(), REFUSED);
    // Asking for none is not asking for a stage.
    set(Vec::new()).await.unwrap();
    assert!(h.posts().is_empty(), "{:?}", h.posts());
}

/// Looking for what a closed position made takes two reads here. The owner disconnecting between
/// them ends it: a plugin asked again would open a new session with their key.
#[tokio::test]
async fn a_retired_session_is_not_read_for_a_close() {
    let h = connect(capabilities(|_| {})).await;
    let was = OpenPositionResult {
        symbol: "BTCUSDT".into(),
        pos_id: "p1".into(),
        opened_at: Some(START),
        updated_at: Some(START),
        opening_side: None,
        realized_pnl: None,
        unrealized_pnl: None,
    };
    let gone = [GonePosition::new(PositionSide::Long, "0.01".into(), was).unwrap()];
    let reads = |path: &str| {
        let state = h.okx.state();
        state.calls.iter().filter(|c| c.contains(path)).count()
    };
    assert_eq!(h.engine.closes(&gone).await.unwrap(), [None]);
    let (history, fills) = (reads("positions-history"), reads("/trade/fills"));
    assert!(history > 0 && fills > 0, "both are read while connected");

    *h.venue.retire_after_history.lock().unwrap() = Some(h.engine.clone());
    for _ in 0..2 {
        let ended = h.engine.closes(&gone).await;
        assert!(
            matches!(ended, Err(EngineError::SessionRetired)),
            "{ended:?}"
        );
    }
    assert_eq!(reads("positions-history"), history + 1);
    assert_eq!(reads("/trade/fills"), fills);
}
