//! Staged trailing stops on a paper position, from docs/superpowers/specs/2026-12-22.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mochi_core::paper::{CreateAccountArgs, PaperEngineDeps, PaperExecutionEngine, PaperStore};
use mochi_decimal::Dec;
use mochi_domain::registry::Instruments;
use mochi_domain::{DataSource, Order, OrderStatus, Protection, Quote, StageStart};
use mochi_store::{open_database, SqlitePaperStore};
use serde_json::{json, Value};

type Engine = PaperExecutionEngine<SqlitePaperStore>;

/// One account on one symbol, at the price last given to `at`.
struct World {
    engine: Engine,
    account: String,
    price: Arc<Mutex<Quote>>,
    ids: Arc<AtomicU64>,
    dir: tempfile::TempDir,
}

fn quote(price: &str, ts: i64) -> Quote {
    serde_json::from_value(json!({
        "source": "REPLAY", "symbol": "SOLUSDT", "bid": price, "ask": price, "last": price,
        "mark": price, "markEstimated": false, "fundingRate": "0", "nextFundingTime": null,
        "ts": ts,
    }))
    .unwrap()
}

fn open(path: &Path, price: &Arc<Mutex<Quote>>, ids: &Arc<AtomicU64>) -> Engine {
    let (q, clock, ids) = (price.clone(), price.clone(), ids.clone());
    let mut instruments = Instruments::with_defaults();
    let mut sol = instruments.get("SOLUSDT").unwrap().clone();
    sol.price_tick = "0.01".into();
    sol.quantity_step = "0.01".into();
    sol.min_quantity = "0.01".into();
    instruments.register(sol);
    PaperExecutionEngine::new(PaperEngineDeps {
        store: SqlitePaperStore::new(open_database(path).unwrap()),
        instruments,
        get_quote: Box::new(move |_, _| Some(q.lock().unwrap().clone())),
        now: Box::new(move |_| clock.lock().unwrap().ts),
        new_id: Box::new(move |prefix| {
            format!("{prefix}_{}", ids.fetch_add(1, Ordering::Relaxed) + 1)
        }),
        on_event: Box::new(|_| {}),
    })
}

/// `fees` false: no fees and no slippage, so results are the prices themselves.
fn world(fees: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let price = Arc::new(Mutex::new(quote("100", 1_000)));
    let ids = Arc::new(AtomicU64::new(0));
    let mut engine = open(&dir.path().join("state.sqlite"), &price, &ids);
    let config = if fees {
        json!({ "slippageBps": "1", "impactBpsPerMillion": "0" })
    } else {
        json!({ "takerFeeRate": "0", "makerFeeRate": "0", "slippageBps": "0", "impactBpsPerMillion": "0" })
    };
    let account = engine
        .create_account(CreateAccountArgs {
            name: "stages".into(),
            source: DataSource::Replay,
            market_exchange: None,
            initial_balance: Some("10000".into()),
            is_demo: None,
            config: serde_json::from_value(config).unwrap(),
        })
        .unwrap()
        .id;
    World {
        engine,
        account,
        price,
        ids,
        dir,
    }
}

fn stages() -> Value {
    json!([
        { "kind": "SPREAD", "callback": "2", "sizePct": 100, "start": null },
        { "kind": "SPREAD", "callback": "1.2", "sizePct": 50, "start": "102.32" },
        { "kind": "SPREAD", "callback": "0.5", "sizePct": 100, "start": "105" },
    ])
}

impl World {
    fn enter(&mut self, quantity: &str, stages: Value, more: Value) -> Order {
        let mut request = json!({
            "accountId": self.account, "clientOrderId": "open", "symbol": "SOLUSDT", "side": "BUY",
            "type": "MARKET", "quantity": quantity, "leverage": 3, "stopLoss": "97.8",
            "trailingStages": stages,
        });
        for (key, value) in more.as_object().unwrap() {
            request[key] = value.clone();
        }
        self.engine
            .place_order(serde_json::from_value(request).unwrap())
            .unwrap()
            .order
    }
    fn at(&mut self, price: &str) {
        let ts = self.price.lock().unwrap().ts + 1;
        let quote = quote(price, ts);
        *self.price.lock().unwrap() = quote.clone();
        self.engine.on_quote(&quote).unwrap();
    }
    fn protection(&self) -> Protection {
        self.engine.protection_of(&self.account, "SOLUSDT").unwrap()
    }
    /// The open stage rows as (stage, id, extreme, quantity).
    fn rows(&self) -> Vec<(u32, String, Option<String>, String)> {
        let mut rows: Vec<_> = self
            .open_orders()
            .into_iter()
            .filter_map(|o| Some((o.trailing_stage?, o.id, o.trailing_extreme, o.quantity)))
            .collect();
        rows.sort();
        rows
    }
    fn open_orders(&self) -> Vec<Order> {
        self.engine.store().list_open_orders(&self.account).unwrap()
    }
    fn held(&self) -> Option<String> {
        let views = self.engine.position_views(&self.account).unwrap();
        views.first().map(|v| v.position.quantity.clone())
    }
    fn realized(&self) -> String {
        let store = self.engine.store();
        store
            .get_account(&self.account)
            .unwrap()
            .unwrap()
            .realized_pnl
    }
    fn set(&mut self, protection: &Protection) -> Result<(), String> {
        self.engine
            .set_protection(&self.account, "SOLUSDT", protection)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[test]
fn the_specs_table() {
    for (peak, result) in [
        ("100", "-2"),
        ("102.32", "0.72"),
        ("104", "2.4"),
        ("105", "4.5"),
    ] {
        let mut w = world(false);
        w.enter("1", stages(), json!({}));
        w.at(peak);
        let (mut price, step) = (Dec::parse(peak).unwrap(), Dec::parse("0.01").unwrap());
        while w.held().is_some() {
            price = price.sub(&step);
            assert!(
                price.gt(&Dec::parse("97").unwrap()),
                "never closed from {peak}"
            );
            w.at(&price.to_fixed());
        }
        assert_eq!(w.realized(), result, "peak {peak}");
        assert!(w.open_orders().is_empty());
    }
}

#[test]
fn breakeven_uses_the_fill_price() {
    let mut w = world(true);
    let mut plan = stages();
    plan[1]["start"] = json!("BREAKEVEN");
    w.enter(
        "1",
        plan,
        json!({ "type": "LIMIT", "price": "99", "stopLoss": "96.8" }),
    );
    assert!(w.rows().is_empty(), "nothing rests before the entry fills");
    w.at("99");
    // 99 + 2 * (0.0005 + 0.0001) of 99 + 0.2 is 99.3188, up to the tick, plus the callback of 2.
    let start = w.protection().trailing_stages[1]
        .spec
        .activation_price
        .clone();
    assert_eq!(start.as_deref(), Some("101.32"));
}

#[test]
fn a_gap_through_every_stage_closes_once() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("105");
    w.at("90");
    assert_eq!(w.held(), None);
    assert!(w.open_orders().is_empty());
    // One unit bought at 100 and one sold at 90, whatever stages fired.
    assert_eq!(w.realized(), "-10");
}

#[test]
fn editing_the_stop_keeps_the_stages() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    w.at("102.8");
    assert_eq!(w.held().as_deref(), Some("0.5"), "stage 2 closed half");
    let before = w.rows();
    assert_eq!(before.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(before[0].2.as_deref(), Some("104"));

    let mut protection = w.protection();
    protection.stop_loss = Some("99".into());
    w.set(&protection).unwrap();
    assert_eq!(w.rows(), before);
    assert_eq!(w.protection().stop_loss.as_deref(), Some("99"));
}

#[test]
fn changing_one_stage_restarts_only_it() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    w.at("103.5");
    let before = w.rows();
    let mut protection = w.protection();
    protection.trailing_stages[0].spec.callback = "3".into();
    w.set(&protection).unwrap();
    let after = w.rows();
    assert_eq!(
        after[0].2.as_deref(),
        Some("103.5"),
        "tracks from the current price"
    );
    assert_ne!(after[0].1, before[0].1);
    assert_eq!(after[1..], before[1..]);
}

#[test]
fn a_single_trailing_stop_keeps_its_best_price_when_a_stage_is_added() {
    let mut w = world(false);
    let single = json!({ "kind": "SPREAD", "callback": "2", "activationPrice": null });
    w.enter("1", json!([]), json!({ "trailingStop": single }));
    w.at("104");
    w.at("103");
    let mut protection = w.protection();
    let first = protection.trailing_stop.take().unwrap();
    let mut second = first.clone();
    second.callback = "0.5".into();
    second.activation_price = Some("105".into());
    protection.trailing_stages = [(1, first, 100), (2, second, 50)]
        .map(|(stage, spec, size_pct)| mochi_domain::TrailingStage {
            stage,
            spec,
            size_pct,
        })
        .into();
    w.set(&protection).unwrap();
    assert_eq!(w.rows()[0].2.as_deref(), Some("104"));
    assert_eq!(w.protection().trailing_stop, None);
}

#[test]
fn stages_resume_after_reopen() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    let before = w.rows();
    assert_eq!(before[1].2.as_deref(), Some("104"));
    w.engine = open(&w.dir.path().join("state.sqlite"), &w.price, &w.ids);
    assert_eq!(w.rows(), before);
    w.at("102.8");
    assert_eq!(w.held().as_deref(), Some("0.5"));
}

#[test]
fn an_odd_step_and_a_tiny_position() {
    let mut w = world(false);
    w.enter("0.03", stages(), json!({}));
    assert_eq!(w.rows()[1].3, "0.01", "half of 0.03, rounded down");

    let mut w = world(false);
    w.enter("0.01", stages(), json!({}));
    assert_eq!(w.rows().iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
    let orders = w.engine.store().list_orders(&w.account, 50).unwrap();
    let left_out = orders.iter().find(|o| o.trailing_stage == Some(2)).unwrap();
    assert_eq!(left_out.status, OrderStatus::Rejected);
    assert_eq!(
        left_out.reject_reason.as_deref(),
        Some("Stage 2 is below the minimum size")
    );
}

#[test]
fn several_partial_stages() {
    let mut w = world(false);
    let plan = json!([
        { "kind": "SPREAD", "callback": "4", "sizePct": 100, "start": null },
        { "kind": "SPREAD", "callback": "2", "sizePct": 30, "start": "104.4" },
        { "kind": "SPREAD", "callback": "1", "sizePct": 30, "start": "106" },
        { "kind": "SPREAD", "callback": "0.5", "sizePct": 100, "start": "110" },
    ]);
    w.enter("1", plan, json!({ "stopLoss": "95.6" }));
    w.at("108");
    w.at("107");
    assert_eq!(w.held().as_deref(), Some("0.7"));
    w.at("106");
    assert_eq!(w.held().as_deref(), Some("0.4"));
    w.at("104");
    assert_eq!(w.held(), None);
}

#[test]
fn both_kinds_of_trailing_are_refused() {
    let single = json!({ "kind": "SPREAD", "callback": "2", "activationPrice": null });
    let mut w = world(false);
    let order = w.enter("1", stages(), json!({ "trailingStop": single }));
    assert_eq!(order.status, OrderStatus::Rejected);
    assert!(order
        .reject_reason
        .unwrap()
        .starts_with("INVALID_PROTECTION"));

    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    let mut protection = w.protection();
    protection.trailing_stop = Some(protection.trailing_stages[0].spec.clone());
    assert!(w.set(&protection).is_err());
    assert_eq!(w.rows().len(), 3, "the refused change changed nothing");
}

#[test]
fn what_cannot_work_is_refused() {
    for (field, value) in [
        ("sizePct", json!(5)),
        ("callback", json!("40")),
        ("start", json!("99")),
    ] {
        let mut plan = stages();
        plan[1][field] = value;
        let order = world(false).enter("1", plan, json!({}));
        assert_eq!(order.status, OrderStatus::Rejected, "{field}");
    }
    let order = world(false).enter(
        "1",
        json!([{ "kind": "SPREAD", "callback": "2", "sizePct": 50, "start": "BREAKEVEN" }]),
        json!({}),
    );
    assert_eq!(
        order.status,
        OrderStatus::Filled,
        "size and order are the caller's to judge"
    );
    assert_eq!(
        order.attached_trailing_stages[0].start,
        StageStart::Breakeven
    );
}

impl World {
    fn add(&mut self, id: &str, side: &str, quantity: &str, more: Value) {
        let mut request = json!({
            "accountId": self.account, "clientOrderId": id, "symbol": "SOLUSDT", "side": side,
            "type": "MARKET", "quantity": quantity, "leverage": 3,
        });
        for (key, value) in more.as_object().unwrap() {
            request[key] = value.clone();
        }
        let order = serde_json::from_value(request).unwrap();
        let placed = self.engine.place_order(order).unwrap().order;
        assert_eq!(placed.status, OrderStatus::Filled, "{placed:?}");
    }
}

#[test]
fn adding_to_a_position_keeps_its_stages() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    let before = w.rows();
    // The order ticket has a stop loss but no way to restate the stages.
    w.add("more", "BUY", "1", json!({ "stopLoss": "99" }));
    assert_eq!(w.rows(), before);
    assert_eq!(w.protection().stop_loss.as_deref(), Some("99"));
    // An order that brings its own trailing stop replaces them.
    let single = json!({ "kind": "SPREAD", "callback": "2", "activationPrice": null });
    w.add("again", "BUY", "1", json!({ "trailingStop": single }));
    assert!(w.rows().is_empty());
}

#[test]
fn a_flip_leaves_the_old_stages_behind() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.add("flip", "SELL", "2", json!({ "stopLoss": "105" }));
    assert_eq!(w.held().as_deref(), Some("1"));
    assert!(w.rows().is_empty());
}

#[test]
fn a_callback_that_cannot_work_is_refused_before_breakeven_is_worked_out() {
    // 1 is 100%: no trigger price exists, and the break-even price would divide by zero.
    let plan = json!([
        { "kind": "RATIO", "callback": "1", "sizePct": 100, "start": null },
        { "kind": "RATIO", "callback": "0.01", "sizePct": 50, "start": "BREAKEVEN" },
    ]);
    let order = world(false).enter("1", plan, json!({}));
    assert_eq!(order.status, OrderStatus::Rejected);
    let reason = order.reject_reason.unwrap();
    assert!(reason.starts_with("INVALID_PROTECTION"), "{reason}");
}

#[test]
fn views_tell_what_ended_and_what_each_stage_still_closes() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    w.at("102.8");
    let view = w.engine.position_views(&w.account).unwrap().remove(0);
    let closes: Vec<_> = view
        .trailing_stages
        .iter()
        .map(|s| (s.stage, s.quantity.as_str()))
        .collect();
    assert_eq!(closes, [(1, "0.5"), (3, "0.5")]);
    let ended = |view: &mochi_domain::PositionView| {
        let ended = view.ended_stages.iter();
        ended.map(|s| (s.stage, s.status)).collect::<Vec<_>>()
    };
    assert_eq!(ended(&view), [(2, OrderStatus::Filled)]);

    let mut w = world(false);
    w.enter("0.01", stages(), json!({}));
    let view = w.engine.position_views(&w.account).unwrap().remove(0);
    assert_eq!(ended(&view), [(2, OrderStatus::Rejected)]);
}

#[test]
fn stages_by_hand_start_at_once_when_breakeven_has_passed() {
    let mut w = world(false);
    w.enter("1", json!([]), json!({}));
    let plans = |size: u32| -> Vec<mochi_domain::StagePlan> {
        serde_json::from_value(json!([
            { "kind": "SPREAD", "callback": "2", "sizePct": 100, "start": null },
            { "kind": "SPREAD", "callback": "1", "sizePct": size, "start": "BREAKEVEN" },
        ]))
        .unwrap()
    };
    let starts = |w: &World| -> Vec<Option<String>> {
        let stages = w.engine.stages_by_hand(&w.account, "SOLUSDT", &plans(50));
        let stages = stages.unwrap().into_iter();
        stages.map(|s| s.spec.activation_price).collect()
    };
    assert_eq!(starts(&w), [None, Some("102.2".into())]);
    w.at("104");
    assert_eq!(starts(&w), [None, None]);

    let mut tiny = world(false);
    tiny.enter("0.01", json!([]), json!({}));
    let refused = tiny
        .engine
        .stages_by_hand(&tiny.account, "SOLUSDT", &plans(50));
    assert!(refused
        .unwrap_err()
        .to_string()
        .contains("below the minimum size"));
}

/// A spread is held to the last price, as a plain trailing stop's is, not to where the position was
/// opened. One in force is not judged again, so a fallen price never blocks changing the others.
#[test]
fn a_spread_by_hand_is_held_to_the_last_price() {
    let mut w = world(false);
    w.enter("1", json!([]), json!({}));
    let by_hand = |w: &World, rows: Value| {
        let plans: Vec<mochi_domain::StagePlan> = serde_json::from_value(rows).unwrap();
        w.engine.stages_by_hand(&w.account, "SOLUSDT", &plans)
    };
    let wide = json!({ "kind": "SPREAD", "callback": "40", "sizePct": 100, "start": null });
    let refused = by_hand(&w, json!([wide])).unwrap_err().to_string();
    assert!(refused.contains("exceeds 0.3 of 100"), "{refused}");
    w.at("150");
    let mut protection = w.protection();
    protection.trailing_stages = by_hand(&w, json!([wide])).unwrap();
    w.set(&protection).unwrap();

    w.at("120");
    let narrow = json!({ "kind": "SPREAD", "callback": "1", "sizePct": 50, "start": "130" });
    let mut protection = w.protection();
    protection.trailing_stages = by_hand(&w, json!([wide, narrow])).unwrap();
    w.set(&protection).unwrap();
    let wider = json!({ "kind": "SPREAD", "callback": "37", "sizePct": 50, "start": "130" });
    let refused = by_hand(&w, json!([wide, wider])).unwrap_err().to_string();
    let why = "stage 2: trailing spread 37 exceeds 0.3 of 120";
    assert!(refused.contains(why), "{refused}");
}

/// A short that was added to far below where its wide spread was made has no price above zero at
/// which that spread locks in a profit, so a stage could never start there.
#[test]
fn a_breakeven_no_price_can_reach_is_refused() {
    let mut w = world(false);
    let short =
        |id: &str| json!({ "side": "SELL", "stopLoss": null, "leverage": 1, "clientOrderId": id });
    let by_hand = |w: &World, rows: Value| {
        let plans: Vec<mochi_domain::StagePlan> = serde_json::from_value(rows).unwrap();
        w.engine.stages_by_hand(&w.account, "SOLUSDT", &plans)
    };
    let wide = json!({ "kind": "SPREAD", "callback": "50", "sizePct": 100, "start": null });
    w.enter("1", json!([]), short("first"));
    w.at("180");
    let mut protection = w.protection();
    protection.trailing_stages = by_hand(&w, json!([wide])).unwrap();
    w.set(&protection).unwrap();
    w.at("40");
    w.enter("50", json!([]), short("more"));
    assert_eq!(w.held().as_deref(), Some("51"));
    assert_eq!(w.protection().trailing_stages.len(), 1);

    let later = json!({ "kind": "SPREAD", "callback": "1", "sizePct": 50, "start": "BREAKEVEN" });
    let refused = by_hand(&w, json!([wide, later])).unwrap_err().to_string();
    assert!(refused.contains("stage 2 can never start"), "{refused}");
}

/// The dialog sends every row it keeps. Removing one must leave the others as they were, even one
/// whose start price is behind the price now.
#[test]
fn removing_a_stage_by_hand_keeps_the_others_tracking() {
    let mut w = world(false);
    w.enter("1", stages(), json!({}));
    w.at("104");
    w.at("103.5");
    let before = w.rows();
    let plans: Vec<mochi_domain::StagePlan> = serde_json::from_value(json!([
        { "kind": "SPREAD", "callback": "1.2", "sizePct": 50, "start": "102.32" },
        { "kind": "SPREAD", "callback": "0.5", "sizePct": 100, "start": "105" },
    ]))
    .unwrap();
    let mut protection = w.protection();
    protection.trailing_stages = w
        .engine
        .stages_by_hand(&w.account, "SOLUSDT", &plans)
        .unwrap();
    w.set(&protection).unwrap();
    assert_eq!(w.rows(), before[1..]);
}

/// Asking again for a break-even stage that already follows the price is asking for the same stage:
/// it keeps its best price instead of starting over.
#[test]
fn a_tracking_breakeven_stage_asked_for_again_is_left_alone() {
    let mut w = world(false);
    let plans = json!([
        { "kind": "SPREAD", "callback": "2", "sizePct": 100, "start": null },
        { "kind": "SPREAD", "callback": "1", "sizePct": 50, "start": "BREAKEVEN" },
    ]);
    w.enter("1", plans.clone(), json!({}));
    w.at("104");
    w.at("103.5");
    let before = w.rows();
    assert_eq!(before[1].2.as_deref(), Some("104"));
    let plans: Vec<mochi_domain::StagePlan> = serde_json::from_value(plans).unwrap();
    let mut protection = w.protection();
    protection.trailing_stages = w
        .engine
        .stages_by_hand(&w.account, "SOLUSDT", &plans)
        .unwrap();
    w.set(&protection).unwrap();
    assert_eq!(w.rows(), before);
}
