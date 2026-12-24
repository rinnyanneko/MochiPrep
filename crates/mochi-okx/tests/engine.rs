//! The OKX engine against the in-process fake OKX, with an injected clock: ports of the
//! okx-live.test.ts groups "real-money safety", "added pairs" (the engine-level tests) and
//! "duplicate protection and ambiguous outcomes".

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mochi_core::paper::PaperStore;
use mochi_domain::{
    default_account_config, default_live_limits, AccountVenue, DataSource, EntryOrderType,
    InstrumentSpecification, OrderRequest, OrderSide, OrderStatus, PaperAccount, Quote,
    RiskSettings,
};
use mochi_exchange::engine::{EngineDeps, ExchangeEngine, Rows, StoreAccess, StoreWork};
use mochi_okx::fake::{self, FakeOkx, Refusal};
use mochi_okx::{BoxFuture, HttpReply, HttpRequest, OkxClient, Transport, Venue};
use mochi_store::{open_in_memory, SqlitePaperStore};
use serde_json::{json, Value};

mod common;

use common::engine::{armed_of, ids_of, market_buy, now_of};

const ACCOUNT: &str = "acct_okx";
/// 2027-01-15T08:00:00Z: far from a UTC day boundary, so the daily-loss base is stable.
const START: i64 = 1_800_000_000_000;

/// The store as the server's actor runs it: every piece of work alone, to completion.
struct Local {
    inner: Mutex<(SqlitePaperStore, Vec<InstrumentSpecification>)>,
    /// A pair that leaves the registry right after the next piece of work.
    leaving: Mutex<Option<String>>,
}

impl StoreAccess for Local {
    fn run(&self, work: StoreWork) -> BoxFuture<'static, ()> {
        {
            let mut inner = self.inner.lock().unwrap();
            work(&Rows {
                store: &inner.0,
                instruments: &inner.1,
                removed: &[],
            });
            if let Some(symbol) = self.leaving.lock().unwrap().take() {
                inner.1.retain(|spec| spec.symbol != symbol);
            }
        }
        Box::pin(async {})
    }
}

/// Answers the next order placement with JSON `null`, which the client reads as a plain error
/// (`OkxError::Invalid`), without letting it reach the fake.
struct NullNextOrder {
    inner: Arc<dyn Transport>,
    armed: AtomicBool,
}

impl Transport for NullNextOrder {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        if request.method == "POST"
            && request.url.ends_with("/trade/order")
            && self.armed.swap(false, Ordering::SeqCst)
        {
            return Box::pin(async {
                Ok(HttpReply {
                    status: 200,
                    body: b"null".to_vec(),
                })
            });
        }
        self.inner.send(request)
    }
}

/// The quote the engine sees: the fake's prices, or a pair's own, `age_ms` old.
#[derive(Clone)]
struct Prices {
    bid: String,
    ask: String,
    last: String,
}

struct Harness {
    okx: Arc<FakeOkx>,
    engine: Arc<ExchangeEngine>,
    store: Arc<Local>,
    clock: Arc<AtomicI64>,
    armed: Arc<AtomicBool>,
    quote_age_ms: Arc<AtomicI64>,
    prices: Arc<Mutex<Prices>>,
    null_next_order: Arc<NullNextOrder>,
}

fn account(limits: RiskSettings) -> PaperAccount {
    PaperAccount {
        id: ACCOUNT.into(),
        name: "OKX".into(),
        source: DataSource::Live,
        venue: AccountVenue::okx_live(),
        market_exchange: None,
        exchange_uid: Some("42".into()),
        master_uid: None,
        group_label: None,
        live_limits: Some(limits),
        is_demo: false,
        initial_balance: "1000".into(),
        wallet_balance: "0".into(),
        used_margin: "0".into(),
        realized_pnl: "0".into(),
        fees_paid: "0".into(),
        funding_paid: "0".into(),
        config: default_account_config(),
        created_at: START,
    }
}

fn pepe() -> InstrumentSpecification {
    mochi_okx::instrument_parse::parse_okx_instrument(&json!({
        "instId": "PEPE-USDT-SWAP", "settleCcy": "USDT", "ctType": "linear", "state": "live",
        "ruleType": "normal", "instCategory": "1", "ctValCcy": "PEPE", "ctVal": "10000000",
        "lotSz": "0.1", "minSz": "0.1", "tickSz": "0.0000000001", "lever": "50",
    }))
    .unwrap()
    .unwrap()
}

/// Node's `connect()`: the account row, then the engine and its first full sync.
async fn connect(limits: RiskSettings, extra: Vec<InstrumentSpecification>) -> Harness {
    let okx = FakeOkx::new();
    let store = SqlitePaperStore::new(open_in_memory().unwrap());
    store.insert_account(&account(limits)).unwrap();
    let mut instruments = mochi_domain::default_instruments();
    instruments.extend(extra);
    let store = Arc::new(Local {
        inner: Mutex::new((store, instruments)),
        leaving: Mutex::new(None),
    });
    let clock = Arc::new(AtomicI64::new(START));
    let armed = Arc::new(AtomicBool::new(false));
    let quote_age_ms = Arc::new(AtomicI64::new(0));
    let prices = Arc::new(Mutex::new(Prices {
        bid: "74999".into(),
        ask: "75001".into(),
        last: "75000".into(),
    }));
    let null_next_order = Arc::new(NullNextOrder {
        inner: okx.transport(),
        armed: AtomicBool::new(false),
    });
    let ticks = clock.clone();
    let client = OkxClient::new(fake::credentials(), Venue::OkxLive, null_next_order.clone())
        .with_base_url("https://okx.invalid")
        .with_clock(move || ticks.load(Ordering::SeqCst));
    let ids = Arc::new(AtomicU64::new(0));
    let engine = ExchangeEngine::new(EngineDeps {
        account_id: ACCOUNT.into(),
        venue: Arc::new(mochi_okx::OkxAdapter::new(client)),
        store: store.clone(),
        get_quote: {
            let (clock, age, prices) = (clock.clone(), quote_age_ms.clone(), prices.clone());
            Arc::new(move |symbol: &str| {
                let prices = prices.lock().unwrap().clone();
                Some(Quote {
                    source: DataSource::Live,
                    symbol: symbol.into(),
                    bid: prices.bid,
                    ask: prices.ask,
                    mark: prices.last.clone(),
                    last: prices.last,
                    mark_estimated: false,
                    funding_rate: Some("0".into()),
                    next_funding_time: None,
                    ts: clock.load(Ordering::SeqCst) - age.load(Ordering::SeqCst),
                })
            })
        },
        now: now_of(&clock),
        is_armed: armed_of(&armed),
        new_id: ids_of(ids),
    });
    engine.sync().await.unwrap();
    Harness {
        okx,
        engine,
        store,
        clock,
        armed,
        quote_age_ms,
        prices,
        null_next_order,
    }
}

async fn connect_default() -> Harness {
    connect(default_live_limits(), Vec::new()).await
}

/// Node's `order(accountId, overrides)`: a small BTC long with a stop, under a fresh key.
fn order() -> OrderRequest {
    market_buy(ACCOUNT, "0.001", Some("74000"))
}

impl Harness {
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn placed(&self) -> Vec<Value> {
        self.okx.state().placed.clone()
    }

    fn store<T>(&self, f: impl FnOnce(&SqlitePaperStore) -> T) -> T {
        f(&self.store.inner.lock().unwrap().0)
    }

    fn backdate(&self, order_id: &str, ms: i64) {
        self.store(|s| {
            s.connection()
                .execute(
                    "UPDATE orders SET created_at=? WHERE id=?",
                    (START - ms, order_id.to_string()),
                )
                .unwrap()
        });
    }
}

fn reason(result: &mochi_domain::OrderResult) -> String {
    result.order.reject_reason.clone().unwrap_or_default()
}

// ---- real-money safety ------------------------------------------------------------------------

/// The engine half of `sends nothing until armed, and only the exact phrase arms`: the phrase
/// itself is checked by the runtime's `arm`, which comes with connecting.
#[tokio::test]
async fn sends_nothing_until_armed() {
    let h = connect_default().await;
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Rejected);
    assert_eq!(
        reason(&result),
        "NOT_ARMED: real-money orders are switched off for this account"
    );
    assert!(h.placed().is_empty());
    h.arm();
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Filled);
}

/// An added pair the owner removes has no spec left. An entry that read the specs before that is
/// refused when it is recorded, and never sent.
#[tokio::test]
async fn an_entry_on_a_pair_that_left_the_registry_is_not_sent() {
    let h = connect(default_live_limits(), vec![pepe()]).await;
    h.arm();
    *h.prices.lock().unwrap() = Prices {
        bid: "0.0000099".into(),
        ask: "0.0000101".into(),
        last: "0.00001".into(),
    };
    let mut request = order();
    request.symbol = "PEPEUSDT".into();
    request.quantity = "3500000".into();
    request.stop_loss = Some("0.00000901234".into());
    *h.store.leaving.lock().unwrap() = Some("PEPEUSDT".into());
    let refused = h.engine.place_order(request).await;
    assert!(h.placed().is_empty(), "sent: {:?}", h.placed());
    assert_eq!(
        refused.unwrap_err().to_string(),
        "PEPEUSDT was removed. Add it in Settings first."
    );
}

#[tokio::test]
async fn sends_a_well_formed_isolated_order_with_exchange_side_protection() {
    let h = connect_default().await;
    h.arm();
    let mut request = order();
    request.take_profit = Some("77000".into());
    h.engine.place_order(request).await.unwrap();
    let sent = &h.placed()[0];
    assert_eq!(sent["instId"], "BTC-USDT-SWAP");
    assert_eq!(sent["tdMode"], "isolated");
    assert_eq!(sent["side"], "buy");
    assert_eq!(sent["ordType"], "market");
    assert_eq!(sent["sz"], "0.1");
    let hex32 = |v: &Value| {
        let s = v.as_str().unwrap();
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    assert!(hex32(&sent["clOrdId"]));
    let legs = sent["attachAlgoOrds"].as_array().unwrap();
    assert_eq!(legs.len(), 1);
    assert!(hex32(&legs[0]["attachAlgoClOrdId"]));
    assert_eq!(
        legs[0],
        json!({ "attachAlgoClOrdId": legs[0]["attachAlgoClOrdId"], "slTriggerPx": "74000", "slOrdPx": "-1" })
    );
    assert_eq!(
        h.engine.protection_of("BTCUSDT").take_profit.as_deref(),
        Some("77000")
    );
    // Key order on the wire, as Node builds the body.
    let keys: Vec<_> = sent.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "instId",
            "tdMode",
            "side",
            "ordType",
            "sz",
            "clOrdId",
            "attachAlgoOrds"
        ]
    );
}

type Patch = fn(&mut OrderRequest);

#[tokio::test]
async fn enforces_the_account_ceiling() {
    let cases: [(&str, Patch, &str); 4] = [
        (
            "a missing stop",
            |o| o.stop_loss = None,
            "LIMIT_STOP_REQUIRED: new positions must carry a stop loss",
        ),
        (
            "a stop on the wrong side",
            |o| o.stop_loss = Some("75500".into()),
            "LIMIT_STOP_INVALID: stop 75500 is on the wrong side of 75001",
        ),
        (
            "too much notional",
            |o| o.quantity = "0.01".into(),
            "LIMIT_NOTIONAL: 750.01 USDT exceeds 100 USDT",
        ),
        (
            "too much leverage",
            |o| o.leverage = 10,
            "LIMIT_LEVERAGE: 10x exceeds 3x",
        ),
    ];
    for (label, patch, expected) in cases {
        let h = connect_default().await;
        h.arm();
        let mut request = order();
        patch(&mut request);
        let result = h.engine.place_order(request).await.unwrap();
        assert_eq!(reason(&result), expected, "{label}");
        assert!(h.placed().is_empty(), "{label}");
    }
}

#[tokio::test]
async fn sets_isolated_leverage_before_an_opening_order() {
    let h = connect_default().await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    assert_eq!(
        h.okx.state().leverage_calls,
        vec![json!({ "instId": "BTC-USDT-SWAP", "lever": "3", "mgnMode": "isolated" })]
    );
    let calls = h.okx.state().calls.clone();
    let leverage = calls
        .iter()
        .position(|c| c == "POST /api/v5/account/set-leverage");
    let place = calls.iter().position(|c| c == "POST /api/v5/trade/order");
    assert!(leverage.unwrap() < place.unwrap());
}

#[tokio::test]
async fn enforces_the_open_position_limit_across_symbols() {
    let h = connect(
        RiskSettings {
            max_open_positions: 1.0,
            ..default_live_limits()
        },
        Vec::new(),
    )
    .await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    let mut eth = order();
    eth.symbol = "ETHUSDT".into();
    let result = h.engine.place_order(eth).await.unwrap();
    assert_eq!(reason(&result), "LIMIT_POSITIONS: 1 open, limit 1");
    assert_eq!(h.placed().len(), 1);
}

/// A limit entry below the market, so the fake leaves it resting.
fn resting_entry(symbol: &str) -> OrderRequest {
    let mut request = order();
    request.symbol = symbol.into();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    request
}

fn set_max_open_positions(h: &Harness, max: f64) {
    h.store(|s| {
        let limits = RiskSettings {
            max_open_positions: max,
            ..default_live_limits()
        };
        s.connection()
            .execute(
                "UPDATE accounts SET live_limits=? WHERE id=?",
                (serde_json::to_string(&limits).unwrap(), ACCOUNT.to_string()),
            )
            .unwrap();
    });
}

/// Positions are only read back on sync, so a resting entry must take its slot at once: two
/// resting limits on different pairs would otherwise both pass and both fill.
#[tokio::test]
async fn a_resting_entry_counts_toward_the_open_position_limit() {
    let h = connect(
        RiskSettings {
            max_open_positions: 1.0,
            ..default_live_limits()
        },
        Vec::new(),
    )
    .await;
    h.arm();
    h.okx.state().rest_limit_orders = true;
    let btc = h
        .engine
        .place_order(resting_entry("BTCUSDT"))
        .await
        .unwrap();
    assert_eq!(btc.order.status, OrderStatus::Open);
    assert!(h.engine.positions().is_empty());

    let eth = h
        .engine
        .place_order(resting_entry("ETHUSDT"))
        .await
        .unwrap();
    assert_eq!(reason(&eth), "LIMIT_POSITIONS: 1 open, limit 1");
    assert_eq!(h.placed().len(), 1);

    // Another entry on the pair already resting adds no new position, as before.
    let again = h
        .engine
        .place_order(resting_entry("BTCUSDT"))
        .await
        .unwrap();
    assert_eq!(again.order.status, OrderStatus::Open);
    assert_eq!(h.placed().len(), 2);
}

/// The slot a resting entry takes never blocks an exit.
#[tokio::test]
async fn a_resting_entry_on_another_pair_never_blocks_a_reduce_only_exit() {
    let h = connect(
        RiskSettings {
            max_open_positions: 2.0,
            ..default_live_limits()
        },
        Vec::new(),
    )
    .await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    h.okx.state().rest_limit_orders = true;
    let eth = h
        .engine
        .place_order(resting_entry("ETHUSDT"))
        .await
        .unwrap();
    assert_eq!(eth.order.status, OrderStatus::Open);
    // Now over the ceiling: a BTC position and a resting ETH entry against a limit of 1.
    set_max_open_positions(&h, 1.0);
    let exit = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "exit")
        .await
        .unwrap();
    assert_eq!(exit.order.status, OrderStatus::Filled, "{}", reason(&exit));
    assert!(h.okx.state().position.is_none());
}

#[tokio::test]
async fn refuses_an_order_larger_than_available_margin() {
    let h = connect(
        RiskSettings {
            max_notional: 1_000_000.0,
            ..default_live_limits()
        },
        Vec::new(),
    )
    .await;
    h.arm();
    let mut request = order();
    request.quantity = "0.1".into();
    let result = h.engine.place_order(request).await.unwrap();
    assert_eq!(reason(&result), "INSUFFICIENT_MARGIN: needs 2500.03 USDT");
    assert!(h.placed().is_empty());
}

#[tokio::test]
async fn refuses_an_unbound_reduce_only_order() {
    let h = connect_default().await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    let mut request = order();
    request.reduce_only = Some(true);
    request.stop_loss = None;
    let result = h.engine.place_order(request).await.unwrap_err();
    assert_eq!(
        result.to_string(),
        "Select an OKX position for this reduce-only order"
    );
    assert_eq!(h.placed().len(), 1);
}

#[tokio::test]
async fn refuses_new_exposure_on_a_stale_quote() {
    let h = connect_default().await;
    h.arm();
    h.quote_age_ms.store(20_000, Ordering::SeqCst);
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(reason(&result), "MARKET_DATA_STALE: quote is 20s old");
    assert!(h.placed().is_empty());
}

#[tokio::test]
async fn stops_new_positions_once_the_daily_loss_limit_is_reached() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().equity = "970".into();
    h.engine.sync().await.unwrap();
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(reason(&result), "LIMIT_DAILY_LOSS: down 30.00 USDT today");
}

#[tokio::test]
async fn still_lets_a_disarmed_account_fully_close_a_position() {
    let h = connect_default().await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    h.armed.store(false, Ordering::SeqCst);
    let mut eth = order();
    eth.symbol = "ETHUSDT".into();
    eth.stop_loss = Some("1".into());
    let blocked = h.engine.place_order(eth).await.unwrap();
    assert!(reason(&blocked).starts_with("NOT_ARMED"));
    let exit = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "exit")
        .await
        .unwrap();
    assert_eq!(exit.order.status, OrderStatus::Filled);
    assert_eq!(exit.order.quantity, "0.001");
    assert_eq!(h.placed()[1]["sz"], "0.1");
    assert_eq!(h.placed()[1]["reduceOnly"], true);
    assert!(h.okx.state().position.is_none());
}

/// Node's `closePosition`: a reduce-only market order for a fraction, sent while disarmed.
#[tokio::test]
async fn closes_a_fraction_of_the_position_while_disarmed() {
    let h = connect_default().await;
    h.arm();
    let mut request = order();
    request.quantity = "0.0013".into();
    h.engine.place_order(request).await.unwrap();
    h.armed.store(false, Ordering::SeqCst);
    let result = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 0.5, "close-1")
        .await
        .unwrap();
    assert_eq!(result.order.status, OrderStatus::Filled);
    assert_eq!(result.order.side, OrderSide::Sell);
    assert!(result.order.reduce_only);
    // 0.0013 BTC is 0.13 contracts; half, floored to the 0.0001 step, is 0.0006 BTC.
    assert_eq!(h.placed()[1]["sz"], "0.06");
    let error = h
        .engine
        .close_position(ACCOUNT, "ETHUSDT", 1.0, "close-2")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "No open ETHUSDT position");
}

/// Two half closes that overlap: the second is sized from what the first left, inside the
/// account's queue, so a quarter remains rather than nothing.
#[tokio::test]
async fn overlapping_fractional_closes_each_size_from_the_position_they_meet() {
    let h = connect_default().await;
    h.arm();
    let mut request = order();
    request.quantity = "0.0012".into();
    h.engine.place_order(request).await.unwrap();
    let hold = h.okx.hold_next("POST", "/trade/order");
    let first = {
        let engine = h.engine.clone();
        tokio::spawn(async move {
            engine
                .close_position(ACCOUNT, "BTCUSDT", 0.5, "close-a")
                .await
        })
    };
    hold.reached().await;
    // The second close is started (polled once) while the first is out on OKX.
    let mut second = Box::pin(h.engine.close_position(ACCOUNT, "BTCUSDT", 0.5, "close-b"));
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(second.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    hold.release();
    assert_eq!(
        first.await.unwrap().unwrap().order.status,
        OrderStatus::Filled
    );
    assert_eq!(second.await.unwrap().order.status, OrderStatus::Filled);
    // 0.12 contracts: half is 0.06, half of the 0.06 left is 0.03.
    let sizes: Vec<Value> = h.placed()[1..].iter().map(|o| o["sz"].clone()).collect();
    assert_eq!(sizes, [json!("0.06"), json!("0.03")]);
    assert_eq!(h.okx.state().position.as_ref().unwrap()["pos"], "0.03");
}

/// A fill that cannot be written rolls back the final status with it, so the order stays OPEN
/// and a later sync records the fill and the stop rows, instead of a FILLED order with neither.
#[tokio::test]
async fn a_failed_fill_write_leaves_the_order_open_for_the_next_sync() {
    let h = connect_default().await;
    h.arm();
    let fail_fills = |on: bool| {
        h.store(|s| {
            s.connection()
                .execute_batch(if on {
                    "CREATE TRIGGER no_fills BEFORE INSERT ON fills BEGIN SELECT RAISE(ABORT,'disk full'); END"
                } else {
                    "DROP TRIGGER no_fills"
                })
                .unwrap()
        })
    };
    fail_fills(true);
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Open);
    assert!(result.fills.is_empty());
    let id = result.order.id.clone();
    let legs = |h: &Harness| {
        h.store(|s| s.list_orders(ACCOUNT, 100).unwrap())
            .into_iter()
            .filter(|o| o.close_position)
            .count()
    };
    assert_eq!(legs(&h), 0);

    fail_fills(false);
    h.engine.sync().await.unwrap();
    let order = h.store(|s| s.get_order(&id).unwrap()).unwrap();
    assert_eq!(order.status, OrderStatus::Filled);
    assert_eq!(h.store(|s| s.list_fills_by_order(&id).unwrap()).len(), 1);
    assert_eq!(legs(&h), 1);
}

/// OKX reporting a fill without a usable average price leaves the order OPEN: a FILLED order
/// with no fill row would never be synced again, and would be missing from the ledger for good.
#[tokio::test]
async fn a_fill_without_a_price_leaves_the_order_open_until_okx_reports_one() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().rest_limit_orders = true;
    let placed = h
        .engine
        .place_order(resting_entry("BTCUSDT"))
        .await
        .unwrap()
        .order;
    assert_eq!(placed.status, OrderStatus::Open);
    let report = |h: &Harness, average: &str| {
        let mut state = h.okx.state();
        let remote = state.orders.values_mut().next().unwrap();
        remote.insert("state".into(), json!("filled"));
        remote.insert("accFillSz".into(), json!("1"));
        remote.insert("avgPx".into(), json!(average));
    };
    for missing in ["", "0"] {
        report(&h, missing);
        assert!(h.engine.sync().await.is_err());
        let row = h.store(|s| s.get_order(&placed.id).unwrap().unwrap());
        assert_eq!(row.status, OrderStatus::Open, "avgPx {missing:?}");
        assert!(h
            .store(|s| s.list_fills_by_order(&placed.id).unwrap())
            .is_empty());
    }

    report(&h, "74000");
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&placed.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Filled);
    let fills = h.store(|s| s.list_fills_by_order(&placed.id).unwrap());
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].price, "74000");
}

// ---- added pairs ------------------------------------------------------------------------------

#[tokio::test]
async fn converts_to_contracts_from_the_pair_spec_and_sends_prices_in_plain_decimals_on_the_tick() {
    let h = connect(default_live_limits(), vec![pepe()]).await;
    h.arm();
    *h.prices.lock().unwrap() = Prices {
        bid: "0.0000099".into(),
        ask: "0.0000101".into(),
        last: "0.00001".into(),
    };
    let mut request = order();
    request.symbol = "PEPEUSDT".into();
    request.quantity = "3500000".into();
    request.stop_loss = Some("0.00000901234".into());
    h.engine.place_order(request).await.unwrap();
    // 0.35 contracts, floored to this pair's 0.1 lot.
    let sent = &h.placed()[0];
    assert_eq!(sent["instId"], "PEPE-USDT-SWAP");
    assert_eq!(sent["sz"], "0.3");
    assert_eq!(sent["attachAlgoOrds"][0]["slTriggerPx"], "0.0000090123");
}

// ---- duplicate protection and ambiguous outcomes ----------------------------------------------

#[tokio::test]
async fn sends_one_order_for_one_idempotency_key() {
    let h = connect_default().await;
    h.arm();
    let request = order();
    let first = h.engine.place_order(request.clone()).await.unwrap();
    let second = h.engine.place_order(request).await.unwrap();
    assert!(second.duplicate);
    assert_eq!(second.order.id, first.order.id);
    assert_eq!(h.placed().len(), 1);
}

#[tokio::test]
async fn serializes_concurrent_orders_so_only_one_passes_the_position_check() {
    let h = connect_default().await;
    h.arm();
    let (a, b) = tokio::join!(h.engine.place_order(order()), h.engine.place_order(order()));
    let mut statuses = vec![a.unwrap().order.status, b.unwrap().order.status];
    statuses.sort_by_key(|s| format!("{s:?}"));
    assert_eq!(statuses, [OrderStatus::Filled, OrderStatus::Rejected]);
    assert_eq!(h.placed().len(), 1);
}

#[tokio::test]
async fn resolves_a_lost_response_by_lookup_and_never_resends() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().lose_next_response = true;
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(h.placed().len(), 1);
    assert_eq!(result.order.status, OrderStatus::Filled);
    assert_eq!(result.fills.len(), 1);
    assert_eq!(result.order.reject_reason, None);
}

#[tokio::test]
async fn keeps_an_order_that_never_arrived_open_then_closes_it_once_okx_has_no_record() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().drop_next_request = true;
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Open);
    assert_eq!(
        reason(&result),
        "Awaiting confirmation: No answer from OKX: socket hang up"
    );
    assert!(h.placed().is_empty());
    h.backdate(&result.order.id, 61_000);
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    // A local expiry, not an OKX cancellation: lookup continues.
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("OKX has no record of this order yet; check its outcome in OKX")
    );
    let lookups = || {
        h.okx
            .state()
            .calls
            .iter()
            .filter(|c| *c == "GET /api/v5/trade/order")
            .count()
    };
    let before = lookups();
    h.engine.sync().await.unwrap();
    assert_eq!(lookups(), before + 1);

    // A failed lookup three days after the expiry does not end the recovery.
    let expired_days_ago = |h: &Harness| {
        h.store(|s| {
            s.connection()
                .execute(
                    "UPDATE orders SET updated_at=? WHERE id=?",
                    (START - 3 * 24 * 60 * 60 * 1_000, result.order.id.clone()),
                )
                .unwrap()
        })
    };
    expired_days_ago(&h);
    h.okx.state().lookup_error_code = Some("50001".into());
    let _ = h.engine.sync().await;
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("OKX has no record of this order yet; check its outcome in OKX")
    );
    h.okx.state().lookup_error_code = None;

    // Three days after the expiry, OKX still has no record: the order never arrived.
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Canceled);
    assert_eq!(
        row.reject_reason.as_deref(),
        Some("OKX has no record of this order")
    );
    let before = lookups();
    h.engine.sync().await.unwrap();
    assert_eq!(lookups(), before);
    assert!(h.placed().is_empty());
}

#[tokio::test]
async fn an_order_expired_locally_returns_when_okx_later_reports_it_live() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().rest_limit_orders = true;
    let placed = h
        .engine
        .place_order(resting_entry("BTCUSDT"))
        .await
        .unwrap()
        .order;
    assert_eq!(placed.status, OrderStatus::Open);
    // OKX answers "order does not exist" for longer than the arrival window.
    h.okx.state().lookup_error_code = Some("51603".into());
    h.backdate(&placed.id, 61_000);
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&placed.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Canceled);

    h.okx.state().lookup_error_code = None;
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&placed.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Open);
    assert!(row.exchange_order_id.is_some());
    assert_eq!(row.reject_reason, None);
    assert_eq!(h.placed().len(), 1);
}

/// An order younger than a minute that OKX does not know is left alone: it may still arrive.
#[tokio::test]
async fn a_recent_order_okx_does_not_know_yet_stays_open() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().drop_next_request = true;
    let result = h.engine.place_order(order()).await.unwrap();
    h.clock.fetch_add(59_000, Ordering::SeqCst);
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Open);
    h.clock.fetch_add(1_000, Ordering::SeqCst);
    h.engine.sync().await.unwrap();
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Canceled);
}

#[tokio::test]
async fn does_not_give_up_on_an_order_when_the_lookup_itself_fails() {
    let h = connect_default().await;
    h.arm();
    {
        let mut okx = h.okx.state();
        okx.drop_next_request = true;
        okx.lookup_error_code = Some("50001".into());
    }
    let result = h.engine.place_order(order()).await.unwrap();
    h.backdate(&result.order.id, 61_000);
    let error = h.engine.sync().await.unwrap_err();
    assert_eq!(error.to_string(), "OKX 50001: Systems are busy");
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Open);
    // A failed sync marks the account unhealthy, and new exposure is refused with its reason.
    assert!(!h.engine.healthy());
    assert_eq!(
        h.engine.error().as_deref(),
        Some("OKX 50001: Systems are busy")
    );
    let refused = h.engine.place_order(order()).await.unwrap();
    assert_eq!(
        reason(&refused),
        "EXCHANGE_NOT_SYNCED: OKX 50001: Systems are busy"
    );
    assert!(h.placed().is_empty());
}

#[tokio::test]
async fn treats_a_per_order_refusal_inside_a_successful_response_as_rejected() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().reject_row_next = Some(Refusal::new(
        "51121",
        "Order quantity must be a multiple of the lot size",
    ));
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Rejected);
    assert_eq!(
        reason(&result),
        "OKX 51121: Order quantity must be a multiple of the lot size"
    );
}

#[tokio::test]
async fn records_an_explicit_refusal_from_okx() {
    let h = connect_default().await;
    h.arm();
    h.okx.state().reject_next = Some(Refusal::new("51008", "Insufficient balance"));
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Rejected);
    assert_eq!(reason(&result), "OKX 51008: Insufficient balance");
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Rejected);
}

/// An answer the client cannot read at all (Node's TypeError, Rust's `OkxError::Invalid`) is not a
/// refusal: the order may have reached OKX, so it stays OPEN and is never sent again.
#[tokio::test]
async fn an_unreadable_answer_to_an_order_keeps_it_open_and_never_resends() {
    let h = connect_default().await;
    h.arm();
    h.null_next_order.armed.store(true, Ordering::SeqCst);
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(result.order.status, OrderStatus::Open);
    assert_eq!(
        reason(&result),
        "Awaiting confirmation: Cannot read properties of null (reading 'code')"
    );
    h.engine.sync().await.unwrap();
    h.engine.sync().await.unwrap();
    let calls = h.okx.state().calls.clone();
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "POST /api/v5/trade/order")
            .count(),
        0
    );
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Open);
}

// ---- reads and the local rows -----------------------------------------------------------------

#[tokio::test]
async fn writes_the_order_row_before_sending_and_records_the_fill() {
    let h = connect_default().await;
    h.arm();
    let result = h.engine.place_order(order()).await.unwrap();
    let row = h.store(|s| s.get_order(&result.order.id).unwrap().unwrap());
    assert_eq!(row.status, OrderStatus::Filled);
    assert_eq!(row.exchange_order_id.as_deref(), Some("1"));
    assert_eq!(row.filled_quantity, "0.001");
    assert_eq!(row.avg_fill_price.as_deref(), Some("75000"));
    let fills = h.store(|s| s.list_fills_by_order(&result.order.id).unwrap());
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].id, "fill_okx_1");
    assert_eq!(fills[0].fee, "0.05");
    assert_eq!(fills[0].quantity, "0.001");
}

#[tokio::test]
async fn reads_positions_and_balance_from_okx() {
    let h = connect_default().await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    let positions = h.engine.positions();
    assert_eq!(positions.len(), 1);
    let view = serde_json::to_value(&positions[0]).unwrap();
    assert_eq!(view["id"], "okx:BTC-USDT-SWAP:isolated:LONG::1");
    assert_eq!(view["side"], "LONG");
    assert_eq!(view["quantity"], "0.001");
    assert_eq!(view["entryPrice"], "75000");
    assert_eq!(view["leverage"], 3);
    assert_eq!(view["liquidationPrice"], "50000");
    assert_eq!(view["markPrice"], "75000");
    let balance = h.engine.balance().unwrap();
    assert_eq!(balance.equity, "1000");
    assert_eq!(balance.available_balance, "1000");
    assert_eq!(balance.fees_paid, "0.05");
    assert_eq!(balance.initial_balance, "1000");
    assert_eq!(h.engine.cached_balance(), Some(balance));
    let daily = h.engine.daily_risk(ACCOUNT).await.unwrap();
    assert_eq!(daily.daily_pnl, "0");
    assert_eq!(daily.day_start_equity, "1000");
    assert_eq!(h.engine.last_sync(), Some(START));
    assert!(h.engine.healthy());
    // Without a sync for over 30 s the account is no longer healthy.
    h.clock.fetch_add(30_001, Ordering::SeqCst);
    assert!(!h.engine.healthy());
}

#[tokio::test]
async fn cancels_an_open_order_and_refuses_unknown_or_closed_ones() {
    let h = connect_default().await;
    h.arm();
    let error = h.engine.cancel_order("nope").await.unwrap_err();
    assert_eq!(error.to_string(), "Unknown order nope");
    let filled = h.engine.place_order(order()).await.unwrap();
    let error = h.engine.cancel_order(&filled.order.id).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Order {} is FILLED", filled.order.id)
    );
}

#[tokio::test]
async fn re_reads_live_limits_from_the_account_row_on_every_call() {
    let h = connect_default().await;
    h.arm();
    h.store(|s| {
        let mut row = s.get_account(ACCOUNT).unwrap().unwrap();
        row.live_limits = Some(RiskSettings {
            max_leverage: 2.0,
            ..default_live_limits()
        });
        s.connection()
            .execute(
                "UPDATE accounts SET live_limits=? WHERE id=?",
                (
                    serde_json::to_string(&row.live_limits).unwrap(),
                    ACCOUNT.to_string(),
                ),
            )
            .unwrap();
    });
    let result = h.engine.place_order(order()).await.unwrap();
    assert_eq!(reason(&result), "LIMIT_LEVERAGE: 3x exceeds 2x");
}

/// The owner can change the ceilings while the leverage request is out. The order has not been
/// sent, so it must fit the ones in force by then, and one that still does goes on.
#[tokio::test]
async fn ceilings_changed_while_the_leverage_is_being_set_apply_to_the_order() {
    let notional = |max_notional: f64| RiskSettings {
        max_notional,
        ..default_live_limits()
    };
    let risk = |max_risk_per_trade_pct: f64| RiskSettings {
        max_risk_per_trade_pct,
        ..default_live_limits()
    };
    for (id, sized_risk_pct, changed_to, refusal) in [
        // The order is 75.001 USDT.
        (
            "tighter",
            None,
            notional(50.0),
            Some("LIMIT_NOTIONAL: 75.00 USDT exceeds 50 USDT"),
        ),
        ("still-fits", None, notional(80.0), None),
        // The size of an agent's entry was worked out from the risk per trade.
        (
            "sized-for-more",
            Some(0.5),
            risk(0.2),
            Some("LIMIT_RISK: sized to risk 0.5% of the equity, and the account now allows 0.2% per trade"),
        ),
        ("sized-for-less", Some(0.2), risk(0.3), None),
        // The owner typed the size of this one.
        ("by-hand", None, risk(0.2), None),
    ] {
        let h = connect_default().await;
        h.arm();
        let hold = h.okx.hold_next("POST", "/account/set-leverage");
        let placing = {
            let engine = h.engine.clone();
            let mut request = order();
            request.client_order_id = id.into();
            tokio::spawn(async move {
                match sized_risk_pct {
                    Some(pct) => engine.place_sized_order(request, pct).await,
                    None => engine.place_order(request).await,
                }
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), hold.reached())
            .await
            .expect("the order passes the first check");
        h.store(|s| {
            s.connection()
                .execute(
                    "UPDATE accounts SET live_limits=? WHERE id=?",
                    (
                        serde_json::to_string(&changed_to).unwrap(),
                        ACCOUNT.to_string(),
                    ),
                )
                .unwrap()
        });
        hold.release();
        let result = placing.await.unwrap().unwrap();
        assert_eq!(result.order.reject_reason.as_deref(), refusal, "{id}");
        assert_eq!(h.placed().len(), usize::from(refusal.is_none()), "{id}");
    }
}

/// The owner can lower the risk per trade after an agent's entry was sized, before the engine
/// gets to it: it may wait for another order.
#[tokio::test]
async fn an_entry_sized_for_more_risk_than_the_account_allows_is_not_sent() {
    let h = connect_default().await;
    h.arm();
    let refused = h.engine.place_sized_order(order(), 0.6).await.unwrap();
    assert_eq!(
        reason(&refused),
        "LIMIT_RISK: sized to risk 0.6% of the equity, and the account now allows 0.5% per trade"
    );
    assert!(h.placed().is_empty());
    let sent = h.engine.place_sized_order(order(), 0.5).await.unwrap();
    assert_eq!(reason(&sent), "");
    assert_eq!(h.placed().len(), 1);
}

// ---- closed-position history -------------------------------------------------------------------

fn closed(
    pos_id: &str,
    inst_id: &str,
    c_time: i64,
    u_time: i64,
    realized: &str,
) -> serde_json::Map<String, Value> {
    json!({
        "posId": pos_id, "instId": inst_id, "cTime": c_time.to_string(),
        "uTime": u_time.to_string(), "realizedPnl": realized, "type": "2",
    })
    .as_object()
    .unwrap()
    .clone()
}

fn recorded(h: &Harness, inst_id: &str) -> Vec<mochi_domain::ExchangePositionRecord> {
    let inner = h.store.inner.lock().unwrap();
    inner.0.list_position_records(ACCOUNT, inst_id, 0).unwrap()
}

/// A sync, then the history pass the sync loop would start after it.
async fn sync_with_history(h: &Harness) {
    h.engine.sync().await.unwrap();
    h.engine.sync_position_history().await.unwrap_or(());
}

fn history_calls(h: &Harness) -> usize {
    h.okx
        .state()
        .calls
        .iter()
        .filter(|c| c.ends_with("/account/positions-history"))
        .count()
}

#[tokio::test]
async fn records_closed_positions_page_by_page_once_a_minute() {
    let h = connect_default().await;
    let before = history_calls(&h);
    {
        let mut okx = h.okx.state();
        // 205 BTC closes, three pages, and one on a pair the registry does not know.
        for i in 0..205 {
            okx.positions_history.push(closed(
                &format!("p{i}"),
                "BTC-USDT-SWAP",
                1000 + i,
                2000 + i,
                "1.5",
            ));
        }
        okx.positions_history
            .push(closed("x", "DOGE-USDT-SWAP", 1000, 9000, "9"));
    }
    sync_with_history(&h).await;
    assert_eq!(history_calls(&h), before + 3);
    assert_eq!(recorded(&h, "DOGE-USDT-SWAP").len(), 1);
    // Within the minute: not read again.
    sync_with_history(&h).await;
    assert_eq!(history_calls(&h), before + 3);
    let btc = recorded(&h, "BTC-USDT-SWAP");
    assert_eq!(btc.len(), 205);
    assert_eq!(btc[0].opened_at, 1000);
    assert_eq!(btc[0].closed_at, 2000);
    assert_eq!(btc[0].realized_pnl, "1.5");
    assert_eq!(btc[0].close_type, "2");

    // Next minute: one newer close, and a later update to an old one. Only the first page is read,
    // since it already reaches what is recorded.
    {
        let mut okx = h.okx.state();
        okx.positions_history
            .push(closed("new", "ETH-USDT-SWAP", 5000, 10_000, "-2"));
        okx.positions_history[0] = closed("p0", "BTC-USDT-SWAP", 1000, 10_001, "3");
    }
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    assert_eq!(history_calls(&h), before + 4);
    assert_eq!(recorded(&h, "ETH-USDT-SWAP")[0].realized_pnl, "-2");
    let btc = recorded(&h, "BTC-USDT-SWAP");
    assert_eq!(btc.len(), 205);
    assert_eq!(btc[0].realized_pnl, "3");
}

#[tokio::test]
async fn a_history_failure_leaves_the_sync_healthy_and_is_retried() {
    let h = connect_default().await;
    {
        let mut okx = h.okx.state();
        okx.history_down = true;
        okx.positions_history
            .push(closed("p", "BTC-USDT-SWAP", 1000, 2000, "1"));
    }
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    assert!(recorded(&h, "BTC-USDT-SWAP").is_empty());

    // Not throttled: the failed read did not count.
    h.okx.state().history_down = false;
    sync_with_history(&h).await;
    assert_eq!(recorded(&h, "BTC-USDT-SWAP").len(), 1);
}

fn add_btc_closes(h: &Harness, count: i64) {
    let mut okx = h.okx.state();
    for i in 0..count {
        okx.positions_history.push(closed(
            &format!("p{i}"),
            "BTC-USDT-SWAP",
            1000 + i,
            2000 + i,
            "1",
        ));
    }
}

#[tokio::test]
async fn a_long_history_is_read_over_several_passes_without_a_gap() {
    let h = connect_default().await;
    add_btc_closes(&h, 1105);
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    // The page budget: ten pages, each rereading the millisecond the last one ended on.
    assert_eq!(recorded(&h, "BTC-USDT-SWAP").len(), 991);

    // Next pass: one page meets the records, then the rest is read as backfill.
    let before = history_calls(&h);
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    assert_eq!(recorded(&h, "BTC-USDT-SWAP").len(), 1105);
    assert_eq!(history_calls(&h), before + 3);

    // Nothing left: one page a minute from now on.
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    assert_eq!(history_calls(&h), before + 4);
}

#[tokio::test]
async fn a_pass_that_fails_part_way_writes_nothing_and_the_next_reads_it_all() {
    let h = connect_default().await;
    add_btc_closes(&h, 205);
    h.okx.state().history_answers_left = Some(1);
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    sync_with_history(&h).await;
    assert!(recorded(&h, "BTC-USDT-SWAP").is_empty());

    h.okx.state().history_answers_left = None;
    sync_with_history(&h).await;
    assert_eq!(recorded(&h, "BTC-USDT-SWAP").len(), 205);
}

#[tokio::test]
async fn an_exit_is_not_held_up_by_a_history_read() {
    let h = connect_default().await;
    h.arm();
    h.engine.place_order(order()).await.unwrap();
    let hold = h.okx.hold_next("GET", "/account/positions-history");
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    let engine = h.engine.clone();
    let sync = tokio::spawn(async move { engine.sync_position_history().await });
    hold.reached().await;

    let closed = h
        .engine
        .close_position(ACCOUNT, "BTCUSDT", 1.0, "close-while-reading")
        .await
        .unwrap();
    assert_eq!(closed.order.status, OrderStatus::Filled);
    hold.release();
    sync.await.unwrap().unwrap();
}

#[tokio::test]
async fn open_results_carry_what_okx_reports_for_the_open_position() {
    let h = connect_default().await;
    h.okx.state().position = Some(
        json!({
            "instId": "BTC-USDT-SWAP", "pos": "1", "avgPx": "75000", "markPx": "75000", "upl": "4.2",
            "realizedPnl": "-0.3", "posId": "77", "cTime": "1700000000000", "lever": "3",
            "liqPx": "50000", "margin": "10", "mgnMode": "isolated",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    sync_with_history(&h).await;
    let open = h.engine.open_results();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].symbol, "BTCUSDT");
    assert_eq!(open[0].pos_id, "77");
    assert_eq!(open[0].opened_at, Some(1_700_000_000_000));
    assert_eq!(open[0].realized_pnl.as_deref(), Some("-0.3"));
    assert_eq!(open[0].unrealized_pnl.as_deref(), Some("4.2"));
}

#[tokio::test]
async fn malformed_arena_pnl_does_not_hide_open_positions_or_other_results() {
    let h = connect_default().await;
    let btc = json!({
        "instId": "BTC-USDT-SWAP", "pos": "1", "avgPx": "75000", "markPx": "75000",
        "upl": "4.2", "realizedPnl": "invalid", "posId": "77",
        "cTime": "1700000000000", "uTime": "1700000000010",
        "lever": "3", "mgnMode": "isolated", "posSide": "net",
    })
    .as_object()
    .unwrap()
    .clone();
    let mut eth = btc.clone();
    eth.insert("instId".into(), json!("ETH-USDT-SWAP"));
    eth.insert("posId".into(), json!("78"));
    eth.insert("realizedPnl".into(), json!("0.5"));
    {
        let mut okx = h.okx.state();
        okx.position = Some(btc);
        okx.other_positions.push(eth);
    }
    h.engine.sync().await.unwrap();
    let positions = h.engine.positions();
    assert_eq!(positions.len(), 2);
    assert!(positions.iter().any(|p| p.position.symbol == "BTCUSDT"));
    let results = h.engine.open_results();
    let btc = results.iter().find(|p| p.symbol == "BTCUSDT").unwrap();
    assert_eq!(btc.pos_id, "77");
    assert_eq!(btc.realized_pnl, None);
    let eth = results.iter().find(|p| p.symbol == "ETHUSDT").unwrap();
    assert_eq!(eth.realized_pnl.as_deref(), Some("0.5"));
    assert!(h.engine.healthy());

    for (upl, expected) in [("invalid", None), ("6", Some("6"))] {
        {
            let mut state = h.okx.state();
            let btc = state.position.as_mut().unwrap();
            btc.insert("pos".into(), json!("2"));
            btc.insert("upl".into(), json!(upl));
            btc.insert("realizedPnl".into(), json!("0.75"));
        }
        h.engine.sync().await.unwrap();
        let current = h.engine.positions();
        let btc = current
            .iter()
            .find(|p| p.position.symbol == "BTCUSDT")
            .unwrap();
        assert_eq!(btc.position.quantity, "0.02");
        let results = h.engine.open_results();
        let btc = results.iter().find(|p| p.symbol == "BTCUSDT").unwrap();
        assert_eq!(btc.realized_pnl.as_deref(), Some("0.75"));
        assert_eq!(btc.unrealized_pnl.as_deref(), expected);
    }
}

#[tokio::test]
async fn pages_of_pairs_outside_the_registry_still_move_the_read_on() {
    let h = connect_default().await;
    {
        let mut okx = h.okx.state();
        // An older BTC close behind more unknown-pair closes than one pass reads.
        okx.positions_history
            .push(closed("btc", "BTC-USDT-SWAP", 10, 20, "2"));
        for i in 0..1100 {
            okx.positions_history.push(closed(
                &format!("d{i}"),
                "DOGE-USDT-SWAP",
                1000 + i,
                2000 + i,
                "1",
            ));
        }
    }
    for _ in 0..2 {
        h.clock.fetch_add(60_000, Ordering::SeqCst);
        sync_with_history(&h).await;
    }
    assert_eq!(recorded(&h, "BTC-USDT-SWAP").len(), 1);
}

#[tokio::test]
async fn a_sync_leaves_the_history_to_its_own_pass() {
    let h = connect_default().await;
    let before = history_calls(&h);
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    h.engine.sync().await.unwrap();
    assert_eq!(history_calls(&h), before);
}

#[tokio::test]
async fn malformed_position_history_is_atomic_and_can_be_retried_immediately() {
    for (field, value) in [
        ("posId", json!("")),
        ("instId", json!("")),
        ("cTime", json!("0")),
        ("cTime", json!("1.5")),
        ("uTime", Value::Null),
        ("realizedPnl", json!("invalid")),
    ] {
        let h = connect_default().await;
        let good = closed("good", "BTC-USDT-SWAP", 1000, 3000, "1.25");
        let mut bad = closed("bad", "BTC-USDT-SWAP", 1000, 2000, "-2");
        bad.insert(field.into(), value.clone());
        h.okx.state().positions_history = vec![good.clone(), bad];
        assert!(
            h.engine.sync_position_history().await.is_err(),
            "{field}={value}"
        );
        assert!(recorded(&h, "BTC-USDT-SWAP").is_empty(), "{field}={value}");

        // A failed validation must release the running flag and leave the throttle unset.
        h.okx.state().positions_history = vec![good];
        h.engine.sync_position_history().await.unwrap();
        let records = recorded(&h, "BTC-USDT-SWAP");
        assert_eq!(records.len(), 1, "{field}={value}");
        assert_eq!(records[0].pos_id, "good");
        assert_eq!(records[0].realized_pnl, "1.25");
    }
}

#[tokio::test]
async fn history_only_attributes_verified_isolated_net_directions() {
    let h = connect_default().await;
    for (index, (mode, side, direction, expected)) in [
        ("isolated", "net", "long", Some("BUY")),
        ("isolated", "net", "short", Some("SELL")),
        ("cross", "net", "long", None),
        ("isolated", "long", "long", None),
        ("isolated", "net", "unknown", None),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("direction_{index}");
        let mut record = closed(&id, "BTC-USDT-SWAP", 1000, 2000, "-0.125");
        record.insert("mgnMode".into(), json!(mode));
        record.insert("posSide".into(), json!(side));
        record.insert("direction".into(), json!(direction));
        h.okx.state().positions_history = vec![record];
        h.clock.fetch_add(60_000, Ordering::SeqCst);
        h.engine.sync_position_history().await.unwrap();
        let records = recorded(&h, "BTC-USDT-SWAP");
        let saved = records.iter().find(|r| r.pos_id == id).unwrap();
        assert_eq!(
            saved.opening_side.as_deref(),
            expected,
            "{mode}/{side}/{direction}"
        );
        assert_eq!(saved.realized_pnl, "-0.125");
    }
}

/// `closed` with everything OKX reports for the closed-positions list.
fn detailed(pos_id: &str, c_time: i64, u_time: i64) -> serde_json::Map<String, Value> {
    let mut row = closed(pos_id, "BTC-USDT-SWAP", c_time, u_time, "1.5");
    for (key, value) in [
        ("mgnMode", "isolated"),
        ("posSide", "net"),
        ("direction", "short"),
        ("openMaxPos", "2"),
        ("openAvgPx", "75000"),
        ("closeAvgPx", "74900"),
        ("pnl", "2"),
        ("fee", "-0.6"),
        ("fundingFee", "0.1"),
    ] {
        row.insert(key.into(), json!(value));
    }
    row
}

#[tokio::test]
async fn a_closed_position_keeps_what_the_list_shows() {
    let h = connect_default().await;
    let mut unreadable = detailed("bad", 3000, 4000);
    unreadable.insert("openAvgPx".into(), json!("n/a"));
    unreadable.insert("fee".into(), json!(""));
    h.okx.state().positions_history = vec![detailed("p", 1000, 2000), unreadable];
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    h.engine.sync_position_history().await.unwrap();
    let records = recorded(&h, "BTC-USDT-SWAP");
    let kept = &records[0];
    assert_eq!(kept.symbol.as_deref(), Some("BTCUSDT"));
    assert_eq!(kept.side, Some(mochi_domain::PositionSide::Short));
    assert_eq!(kept.size.as_deref(), Some("2"));
    assert_eq!(kept.entry_price.as_deref(), Some("75000"));
    assert_eq!(kept.exit_price.as_deref(), Some("74900"));
    assert_eq!(kept.gross_pnl.as_deref(), Some("2"));
    assert_eq!(kept.fees_paid.as_deref(), Some("0.6"));
    assert_eq!(kept.funding_paid.as_deref(), Some("-0.1"));
    // A value only shown never costs the record, whose result the arena counts.
    assert_eq!(records[1].realized_pnl, "1.5");
    assert_eq!(records[1].entry_price, None);
    assert_eq!(records[1].fees_paid, None);
    assert_eq!(records[1].exit_price.as_deref(), Some("74900"));
}

/// Records from before the plugin reported the list's fields are read again once, when it does,
/// however long after MochiPrep itself was updated.
#[tokio::test]
async fn older_records_are_read_again_once_when_the_plugin_reports_the_details() {
    type Shown = fn(&mochi_domain::ExchangePositionRecord) -> &Option<String>;
    let fields: [(&str, Shown); 2] = [
        ("openAvgPx", |r| &r.entry_price),
        ("closeAvgPx", |r| &r.exit_price),
    ];
    for (field, reported) in fields {
        let h = connect_default().await;
        add_btc_closes(&h, 205);
        for _ in 0..2 {
            h.clock.fetch_add(60_000, Ordering::SeqCst);
            h.engine.sync_position_history().await.unwrap();
        }
        assert!(recorded(&h, "BTC-USDT-SWAP")
            .iter()
            .all(|r| reported(r).is_none()));

        for row in &mut h.okx.state().positions_history {
            row.insert(field.into(), json!("75000"));
        }
        h.clock.fetch_add(60_000, Ordering::SeqCst);
        h.engine.sync_position_history().await.unwrap();
        let records = recorded(&h, "BTC-USDT-SWAP");
        assert_eq!(records.len(), 205);
        assert!(records.iter().all(|r| reported(r).is_some()));

        // Only once: from now on the newest page is enough.
        let before = history_calls(&h);
        h.clock.fetch_add(60_000, Ordering::SeqCst);
        h.engine.sync_position_history().await.unwrap();
        assert_eq!(history_calls(&h), before + 1);
    }
}
