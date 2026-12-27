//! Staged trailing stops: several trailing stops on one position, each an algo of its own. What
//! these prove is MochiPrep's side against the fake; OKX's own behaviour is the owner's to check
//! on a Demo account first (docs/EXCHANGES.md).

use super::*;
use mochi_domain::{EndedStage, PositionSide, StagePlan, StageStart, TrailingStage};

fn plan(callback: &str, size_pct: u32, start: StageStart) -> StagePlan {
    StagePlan {
        kind: TrailingKind::Ratio,
        callback: callback.into(),
        size_pct,
        start,
    }
}

/// The owner's own three: wide on everything, half from break-even, tight on everything from a
/// price.
fn plans() -> Vec<StagePlan> {
    vec![
        plan("0.02", 100, StageStart::AtOnce),
        plan("0.012", 50, StageStart::Breakeven),
        plan("0.005", 100, StageStart::Price("79000".into())),
    ]
}

/// Where stage 1's trigger has reached 75000 plus 0.12% of costs plus a tenth of its 2%: 75240 /
/// 0.98, on the tick.
const BREAKEVEN: &str = "76775.6";

fn staged_order() -> OrderRequest {
    OrderRequest {
        trailing_stages: plans(),
        ..market_buy(ACCOUNT, "0.001", Some("73350"))
    }
}

/// An open long with all three stages resting on OKX.
async fn with_stages() -> (Harness, String) {
    let h = connect(Vec::new()).await;
    let entry = h.engine.place_order(staged_order()).await.unwrap().order;
    h.sync().await;
    assert_eq!(h.engine.protection_of("BTCUSDT").trailing_stages.len(), 3);
    h.okx.state().calls.clear();
    (h, entry.id)
}

fn stage_id(entry: &str, stage: u32) -> String {
    format!("{entry}:stage{stage}")
}

impl Harness {
    fn trails_placed(&self) -> Vec<Value> {
        let mut placed = self.algo_placed();
        placed.retain(|algo| algo["ordType"] == "move_order_stop");
        placed
    }

    /// The numbers of the stages in force.
    fn stages(&self) -> Vec<u32> {
        let stages = self.engine.protection_of("BTCUSDT").trailing_stages;
        stages.iter().map(|s| s.stage).collect()
    }

    fn algo_id(&self, id: &str) -> String {
        self.okx.state().algos[&to_algo_cl_ord_id(id)]["algoId"]
            .as_str()
            .unwrap()
            .into()
    }

    /// OKX reports the stage as triggered, and what is left of the position after it.
    fn trigger(&self, id: &str, left: Option<&str>) {
        let mut okx = self.okx.state();
        okx.algos[&to_algo_cl_ord_id(id)].insert("state".into(), json!("effective"));
        match left {
            Some(left) => {
                let position = okx.position.as_mut().unwrap();
                position.insert("pos".into(), json!(left));
            }
            None => okx.position = None,
        }
    }

    /// As the web sends it: a trailing stop that is not mentioned is kept.
    async fn set_stages(
        &self,
        stop_loss: Option<&str>,
        stages: Option<Vec<StagePlan>>,
        trailing_stop: Option<TrailingStopSpec>,
    ) -> Result<mochi_core::paper::ProtectionResult, EngineError> {
        let options = ProtectionOrderOptions {
            retain: mochi_exchange::engine::ProtectionRetention {
                trailing_stop: trailing_stop.is_none(),
                ..Default::default()
            },
            stages,
            agent_id: None,
            decision_id: None,
            checked: None,
        };
        let change = Protection {
            stop_loss: stop_loss.map(Into::into),
            trailing_stop,
            ..none()
        };
        self.engine
            .set_protection_order(ACCOUNT, "BTCUSDT", change, options)
            .await
    }
}

// ---- an entry with stages ---------------------------------------------------------------------

#[tokio::test]
async fn an_entry_sends_its_fixed_stop_then_its_stages_in_order() {
    let (h, entry) = with_stages().await;
    let sent = h.okx.state().placed[0].clone();
    assert_eq!(
        sent["attachAlgoOrds"].as_array().unwrap().len(),
        1,
        "{sent}"
    );
    assert_eq!(sent["attachAlgoOrds"][0]["slTriggerPx"], "73350");

    let placed = h.trails_placed();
    let of = |key: &str| -> Vec<Value> {
        let read = |a: &Value| a.get(key).cloned().unwrap_or(Value::Null);
        placed.iter().map(read).collect()
    };
    assert_eq!(of("callbackRatio"), ["0.02", "0.012", "0.005"]);
    assert_eq!(of("sz"), ["0.1", "0.05", "0.1"]);
    assert_eq!(
        of("activePx"),
        [Value::Null, json!(BREAKEVEN), json!("79000")]
    );
    assert_eq!(of("reduceOnly"), [true, true, true]);
    let ids: Vec<Value> = (1..=3)
        .map(|n| json!(to_algo_cl_ord_id(&stage_id(&entry, n))))
        .collect();
    assert_eq!(of("algoClOrdId"), ids);

    let view = h.view();
    assert_eq!(view.stop_loss.as_deref(), Some("73350"));
    assert_eq!(view.trailing_stop, None);
    let shown: Vec<_> = view
        .trailing_stages
        .iter()
        .map(|s| (s.stage, s.size_pct, s.quantity.as_str()))
        .collect();
    assert_eq!(
        shown,
        [(1, 100, "0.001"), (2, 50, "0.0005"), (3, 100, "0.001")]
    );
    assert_eq!(
        view.trailing_stages[1]
            .view
            .spec
            .activation_price
            .as_deref(),
        Some(BREAKEVEN)
    );
}

/// OKX documents two ways to type a fill and not which one a one-way account gets: bought or
/// sold, or which side it opened or closed. Read as only the second, no exit that waits for its
/// entry was ever sent on a real account.
#[tokio::test]
async fn stages_are_sent_however_okx_types_the_entrys_fill() {
    for says_open_or_close in [false, true] {
        for side in [OrderSide::Buy, OrderSide::Sell] {
            let h = connect(Vec::new()).await;
            h.okx.state().fills_say_open_or_close = says_open_or_close;
            let mut request = staged_order();
            request.side = side;
            if side == OrderSide::Sell {
                request.stop_loss = Some("76650".into());
                request.trailing_stages[2].start = StageStart::Price("71000".into());
            }
            h.engine.place_order(request).await.unwrap();
            h.sync().await;
            assert_eq!(h.stages(), [1, 2, 3], "{side:?} {says_open_or_close}");
            assert!(h.engine.take_dropped_exits().is_empty());
        }
    }
}

/// Without it nobody can tell what OKX sent: MochiPrep keeps no fill as it arrived. Only an entry
/// that added to a position is proven by its fills.
#[tokio::test]
async fn a_fill_type_mochiprep_does_not_know_is_named_in_the_reason() {
    for (kind, named) in [(json!("324"), "324"), (Value::Null, "none")] {
        let h = connect(Vec::new()).await;
        h.okx.state().rest_limit_orders = true;
        let mut request = staged_order();
        request.order_type = EntryOrderType::Limit;
        request.price = Some("74500".into());
        h.engine.place_order(request).await.unwrap();
        {
            let mut okx = h.okx.state();
            okx.position = Some(row(json!({ "pos": "0.1" })));
            okx.fill_resting();
            okx.recent_fills[0].insert("subType".into(), kind);
        }
        h.sync().await;
        assert!(h.trails_placed().is_empty());
        let dropped = h.engine.take_dropped_exits();
        assert_eq!(
            dropped[0].reason,
            format!("entry position lifetime cannot be confirmed (fill type {named})")
        );
    }
}

/// Seen on a real account: now and then an entry lost its stages because, it seems, OKX had not
/// listed its fill ten seconds later. The position itself shows whose it is when the entry made
/// all of it.
#[tokio::test]
async fn stages_do_not_wait_for_okx_to_list_the_fill_of_an_entry_that_made_the_position() {
    for side in [OrderSide::Buy, OrderSide::Sell] {
        let h = connect(Vec::new()).await;
        h.okx.state().rest_limit_orders = true;
        let mut request = staged_order();
        request.order_type = EntryOrderType::Limit;
        request.price = Some("74500".into());
        request.side = side;
        if side == OrderSide::Sell {
            request.price = Some("75500".into());
            request.stop_loss = Some("76650".into());
            request.trailing_stages[2].start = StageStart::Price("71000".into());
        }
        h.engine.place_order(request).await.unwrap();
        {
            let mut okx = h.okx.state();
            okx.fill_resting();
            okx.recent_fills.clear();
        }
        h.sync().await;
        assert_eq!(h.stages(), [1, 2, 3], "{side:?}");
        assert!(h.engine.take_dropped_exits().is_empty());
    }
}

/// A pair traded often fills the page OKX lists, which then proves nothing on its own.
#[tokio::test]
async fn stages_are_sent_on_a_pair_whose_page_of_fills_is_full() {
    let h = connect(Vec::new()).await;
    let older = (1..=100).map(|trade: i64| {
        row(json!({
            "instId": "BTC-USDT-SWAP", "ordId": format!("old-{trade}"),
            "tradeId": trade.to_string(), "fillTime": (START - 1_000 + trade).to_string(),
            "posSide": "net", "subType": "1", "fillSz": "0.1",
        }))
    });
    h.okx.state().recent_fills.extend(older);
    h.okx.state().trade_seq = 100;
    h.engine.place_order(staged_order()).await.unwrap();
    h.sync().await;
    assert_eq!(h.stages(), [1, 2, 3]);
}

/// The position vouches for the entry only as the entry left it: not after a later trade, a
/// reduction that made no trade of its own, or any change at another time.
#[tokio::test]
async fn a_position_changed_since_the_entry_does_not_stand_in_for_its_unlisted_fill() {
    let later = (START + 2).to_string();
    for (field, value) in [("tradeId", "9"), ("pos", "0.05"), ("uTime", later.as_str())] {
        let h = connect(Vec::new()).await;
        h.okx.state().rest_limit_orders = true;
        let mut request = staged_order();
        request.order_type = EntryOrderType::Limit;
        request.price = Some("74500".into());
        h.engine.place_order(request).await.unwrap();
        {
            let mut okx = h.okx.state();
            okx.fill_resting();
            okx.recent_fills.clear();
            let position = okx.position.as_mut().unwrap();
            position.insert(field.into(), json!(value));
        }
        h.sync().await;
        h.advance(60_000);
        h.sync().await;
        assert!(h.trails_placed().is_empty(), "{field}");
        assert_eq!(h.engine.take_dropped_exits().len(), 3, "{field}");
    }
}

/// Closed and bought again by hand between two fills of the entry, the position is as large as the
/// entry once more, and only half of it is the entry's. A forced reduction hides the same way.
#[tokio::test]
async fn a_position_another_order_changed_during_the_entry_does_not_vouch_for_it() {
    let by_hand = [
        ("entry", "1", "1"),
        ("sold", "2", "2"),
        ("bought", "3", "1"),
        ("entry", "4", "1"),
    ];
    let forced = [("adl", "-7", "2")];
    for fills in [&by_hand[..], &forced[..]] {
        let h = connect(Vec::new()).await;
        h.okx.state().rest_limit_orders = true;
        let mut request = staged_order();
        request.order_type = EntryOrderType::Limit;
        request.price = Some("74500".into());
        let entry = h.engine.place_order(request).await.unwrap().order;
        {
            let mut okx = h.okx.state();
            okx.fill_resting();
            okx.recent_fills.clear();
            let key = mochi_okx::to_cl_ord_id(&entry.client_order_id);
            let order = okx.orders.get_mut(&key).unwrap();
            order.insert("tradeId".into(), json!("4"));
            let entry_id = order["ordId"].clone();
            let position = okx.position.as_mut().unwrap();
            position.insert("tradeId".into(), json!("4"));
            for (order, trade, kind) in fills {
                let order = if *order == "entry" {
                    entry_id.clone()
                } else {
                    json!(order)
                };
                okx.recent_fills.push(row(json!({
                    "instId": "BTC-USDT-SWAP", "ordId": order, "tradeId": trade,
                    "fillTime": START.to_string(), "posSide": "net", "subType": kind,
                    "fillSz": "0.05",
                })));
            }
        }
        h.sync().await;
        h.advance(60_000);
        h.sync().await;
        assert!(h.trails_placed().is_empty(), "{fills:?}");
        assert_eq!(h.engine.take_dropped_exits().len(), 3, "{fills:?}");
    }
}

/// A staged entry that filled on top of a position opened in the OKX app while it rested, and its
/// fill, which OKX has yet to list.
async fn added_with_late_fill() -> (Harness, String, mochi_okx::Row) {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    let entry = h.engine.place_order(request).await.unwrap().order;
    let late = {
        let mut okx = h.okx.state();
        okx.position = Some(row(json!({ "pos": "0.1" })));
        okx.fill_resting();
        okx.recent_fills.pop().unwrap()
    };
    assert_eq!(h.okx.state().position.as_ref().unwrap()["pos"], "0.2");
    h.sync().await;
    h.advance(30_000);
    h.sync().await;
    assert!(h.trails_placed().is_empty(), "not proven yet");
    let row = h.order_row(&stage_id(&entry.id, 1));
    assert_eq!(row.status, OrderStatus::Open, "not given up yet");
    (h, entry.id, late)
}

#[tokio::test]
async fn stages_added_to_a_position_are_sent_once_okx_lists_their_fill() {
    let (h, _, late) = added_with_late_fill().await;
    h.okx.state().recent_fills.push(late);
    h.sync().await;
    assert_eq!(h.stages(), [1, 2, 3]);
    assert!(h.engine.take_dropped_exits().is_empty());
}

#[tokio::test]
async fn stages_whose_fill_okx_never_lists_are_given_up_with_that_reason() {
    let (h, entry, _) = added_with_late_fill().await;
    h.advance(30_000);
    h.sync().await;
    assert!(h.trails_placed().is_empty());
    let row = h.order_row(&stage_id(&entry, 1));
    assert_eq!(row.status, OrderStatus::Canceled);
    let dropped = h.engine.take_dropped_exits();
    assert_eq!(dropped.len(), 3);
    assert_eq!(
        dropped[0].reason,
        "OKX did not list all of the entry's fills in time"
    );
}

/// Seen on a real account: about one position in six is stamped a millisecond after the fill that
/// opened it. Taken for a change of its own, its exits would wait for good.
#[tokio::test]
async fn a_position_stamped_a_millisecond_after_its_fill_gets_its_stages() {
    for (later, sent) in [(1, 3), (2, 0)] {
        let h = connect(Vec::new()).await;
        h.okx.state().rest_limit_orders = true;
        let mut request = staged_order();
        request.order_type = EntryOrderType::Limit;
        request.price = Some("74500".into());
        h.engine.place_order(request).await.unwrap();
        {
            let mut okx = h.okx.state();
            okx.fill_resting();
            let position = okx.position.as_mut().unwrap();
            position.insert("uTime".into(), json!((START + later).to_string()));
        }
        h.advance(60_000);
        h.sync().await;
        h.sync().await;
        assert_eq!(h.trails_placed().len(), sent, "{later} ms later");
    }
}

/// The entry was closed and the pair bought again, all by MochiPrep: a sale typed only as sold
/// ends the entry's position as one typed as a close does.
#[tokio::test]
async fn stages_never_go_to_a_position_opened_after_their_entry_closed() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    let entry = h.engine.place_order(request).await.unwrap().order;
    h.okx.state().fill_resting();
    for (id, trade, sold) in [("closed", "2", true), ("again", "3", false)] {
        let mut own = entry.clone();
        own.id = id.into();
        own.client_order_id = id.into();
        own.status = OrderStatus::Filled;
        own.exchange_order_id = Some(id.into());
        h.store(|s| s.insert_order(&own).unwrap());
        h.okx.state().recent_fills.push(row(json!({
            "instId": "BTC-USDT-SWAP", "ordId": id, "tradeId": trade,
            "fillTime": START.to_string(), "posSide": "net",
            "subType": if sold { "2" } else { "1" }, "fillSz": "0.1",
        })));
    }
    h.okx
        .state()
        .position
        .as_mut()
        .unwrap()
        .insert("tradeId".into(), json!("3"));
    h.sync().await;
    assert!(h.trails_placed().is_empty());
    for stage in 1..=3 {
        let row = h.order_row(&stage_id(&entry.id, stage));
        assert_eq!(row.status, OrderStatus::Canceled);
    }
    let dropped = h.engine.take_dropped_exits();
    let told: Vec<_> = dropped
        .iter()
        .map(|d| (d.symbol.as_str(), d.side, d.exit))
        .collect();
    assert_eq!(
        told,
        [1, 2, 3].map(|n| ("BTCUSDT", PositionSide::Long, ExitLeg::TrailingStage(n)))
    );
    assert_eq!(
        dropped[0].reason,
        "entry position lifetime cannot be confirmed"
    );
    // The position open now is another one, so the entry they belonged to has to be told from it.
    let filled = h.order_row(&entry.id).avg_fill_price;
    assert!(filled.is_some());
    assert_eq!(dropped[0].entry_price, filled);
    assert!(h.engine.take_dropped_exits().is_empty(), "told once");
}

#[tokio::test]
async fn a_stage_that_never_reached_okx_is_told_once_okx_has_no_record_of_it() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    let entry = h.engine.place_order(request).await.unwrap().order;
    {
        let mut okx = h.okx.state();
        okx.fill_resting();
        okx.drop_next_algo_request = true;
    }
    h.sync().await;
    h.sync().await;
    // Its outcome is still open, and it may yet turn out to be there.
    let lost = h.order_row(&stage_id(&entry.id, 1));
    assert_eq!(lost.status, OrderStatus::Open);
    assert!(h.engine.take_dropped_exits().is_empty());
    h.backdate();
    h.sync().await;
    assert_eq!(h.order_row(&lost.id).status, OrderStatus::Canceled);
    let dropped = h.engine.take_dropped_exits();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0].exit, ExitLeg::TrailingStage(1));
    assert_eq!(dropped[0].reason, "OKX has no record of this algo");
    h.sync().await;
    assert!(h.engine.take_dropped_exits().is_empty(), "told once");
}

/// It was never part of an entry: whoever set it was shown the outcome.
#[tokio::test]
async fn an_exit_set_by_hand_that_never_reached_okx_is_not_told_as_an_entrys() {
    let h = Harness::with_position().await;
    h.okx.state().drop_next_algo_request = true;
    let mut target = stop("74000");
    target.take_profit = Some("78000".into());
    assert!(h.set(target).await.unwrap().pending);
    h.backdate();
    h.sync().await;
    assert!(h
        .protection_rows()
        .iter()
        .any(|row| row.reject_reason.as_deref() == Some("OKX has no record of this algo")));
    assert!(h.engine.take_dropped_exits().is_empty());
}

#[tokio::test]
async fn a_stop_is_only_the_stop_of_the_side_it_closes() {
    let h = Harness::with_position().await;
    let stop_of = |side| h.engine.stop_loss_of("BTCUSDT", side);
    assert_eq!(stop_of(PositionSide::Long).as_deref(), Some("74000"));
    assert_eq!(stop_of(PositionSide::Short), None);
}

#[tokio::test]
async fn a_break_even_start_is_worked_out_from_the_real_fill() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    // Rests below the market; the fake fills it at 75000 all the same.
    request.price = Some("74500".into());
    h.engine.place_order(request).await.unwrap();
    h.sync().await;
    assert!(h.algo_placed().is_empty(), "nothing before the fill");
    h.okx.state().fill_resting();
    h.sync().await;
    h.sync().await;
    assert_eq!(h.trails_placed()[1]["activePx"], BREAKEVEN);
    assert_eq!(h.stages(), [1, 2, 3]);
}

#[tokio::test]
async fn a_refused_stage_is_shown_and_not_sent_again() {
    let h = connect(Vec::new()).await;
    h.okx.state().reject_algo_if = Some(Box::new(|algo| algo["callbackRatio"] == "0.012"));
    let entry = h.engine.place_order(staged_order()).await.unwrap().order;
    h.sync().await;
    h.sync().await;
    assert_eq!(h.trails_placed().len(), 3, "each sent once");
    let refused = h.order_row(&stage_id(&entry.id, 2));
    assert_eq!(refused.status, OrderStatus::Rejected);
    assert!(refused.reject_reason.unwrap().contains("Parameter error"));
    assert_eq!(h.stages(), [1, 3]);
    assert_eq!(
        h.view().ended_stages,
        [EndedStage {
            stage: 2,
            status: OrderStatus::Rejected
        }]
    );
    assert_eq!(h.view().stop_loss.as_deref(), Some("73350"));
    assert!(h.canceled().is_empty());
}

#[tokio::test]
async fn a_stage_without_an_answer_is_looked_up_never_resent() {
    // Applied, then the answer is lost.
    let h = connect(Vec::new()).await;
    h.okx.state().lose_next_algo_response = true;
    h.engine.place_order(staged_order()).await.unwrap();
    h.sync().await;
    assert_eq!(h.trails_placed().len(), 3);
    assert_eq!(h.stages(), [1, 2, 3]);

    // Lost before it arrived: never sent again, and the others are.
    let h = connect(Vec::new()).await;
    h.okx.state().drop_next_algo_request = true;
    let entry = h.engine.place_order(staged_order()).await.unwrap().order;
    h.sync().await;
    h.advance(61_000);
    h.sync().await;
    h.sync().await;
    assert_eq!(h.trails_placed().len(), 2);
    assert_eq!(
        h.order_row(&stage_id(&entry.id, 1)).status,
        OrderStatus::Canceled
    );
    assert_eq!(h.stages(), [2, 3]);
}

#[tokio::test]
async fn a_stage_below_the_minimum_size_is_left_out() {
    let h = connect(Vec::new()).await;
    let mut request = staged_order();
    // One step: half of it cannot be ordered.
    request.quantity = "0.0001".into();
    let entry = h.engine.place_order(request).await.unwrap().order;
    h.sync().await;
    assert_eq!(h.stages(), [1, 3]);
    assert_eq!(h.trails_placed().len(), 2);
    let left_out = h.order_row(&stage_id(&entry.id, 2));
    assert_eq!(left_out.status, OrderStatus::Rejected);
    assert!(left_out.reject_reason.unwrap().contains("minimum size"));
    let dropped = h.engine.take_dropped_exits();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].exit, ExitLeg::TrailingStage(2));
    assert!(dropped[0].reason.contains("minimum size"));
}

/// The price went past stage 2's start while its entry rested, and not past stage 3's.
#[tokio::test]
async fn a_start_the_price_has_passed_tracks_at_once() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    h.engine.place_order(request).await.unwrap();
    *h.prices.lock().unwrap() = ("77999".into(), "78001".into(), "78000".into());
    h.okx.state().fill_resting();
    h.advance(1);
    h.sync().await;
    h.sync().await;
    let starts: Vec<_> = h
        .trails_placed()
        .iter()
        .map(|a| a.get("activePx").cloned())
        .collect();
    assert_eq!(starts, [None, None, Some(json!("79000"))]);
}

#[tokio::test]
async fn a_partly_filled_then_canceled_entry_gets_stages_for_what_filled() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    h.engine.place_order(request).await.unwrap();
    h.okx.state().cancel_resting_after_partial_fill("0.06");
    h.sync().await;
    h.sync().await;
    let sizes: Vec<_> = h.trails_placed().iter().map(|a| a["sz"].clone()).collect();
    assert_eq!(sizes, ["0.06", "0.03", "0.06"]);
}

#[tokio::test]
async fn a_restart_between_stages_sends_only_the_rest() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    let entry = h.engine.place_order(request).await.unwrap().order;
    h.okx.state().fill_resting();
    // The process stopped with stage 1 handed over: whether it left is not known.
    h.store(|s| {
        s.connection()
            .execute(
                "UPDATE orders SET reject_reason=? WHERE id=?",
                (
                    "Awaiting confirmation: deferred stage1 submission started",
                    stage_id(&entry.id, 1),
                ),
            )
            .unwrap()
    });
    let engine = restart(&h);
    engine.sync().await.unwrap();
    engine.sync().await.unwrap();
    let sent: Vec<_> = h
        .trails_placed()
        .iter()
        .map(|a| a["callbackRatio"].clone())
        .collect();
    assert_eq!(sent, ["0.012", "0.005"]);
}

#[tokio::test]
async fn stages_without_a_fixed_stop_are_refused_before_sending() {
    let h = connect(Vec::new()).await;
    h.set_limits(no_stop_required());
    let refusal = |mut change: Box<dyn FnMut(&mut OrderRequest)>| {
        let mut request = staged_order();
        change(&mut request);
        let h = &h;
        async move {
            let order = h.engine.place_order(request).await.unwrap().order;
            assert_eq!(order.status, OrderStatus::Rejected);
            order.reject_reason.unwrap()
        }
    };
    assert_eq!(
        refusal(Box::new(|r| r.stop_loss = None)).await,
        "INVALID_PROTECTION: trailing stages need a stop loss sent with the entry"
    );
    assert_eq!(
        refusal(Box::new(|r| r.trailing_stop = Some(ratio("0.01")))).await,
        "INVALID_PROTECTION: a trailing stop and trailing stages cannot be set together"
    );
    assert_eq!(
        refusal(Box::new(|r| r.trailing_stages[1].size_pct = 5)).await,
        "INVALID_PROTECTION: stage 2 size must be 10% to 100%"
    );
    let wide = refusal(Box::new(|r| r.trailing_stages[0].callback = "0.9".into())).await;
    assert!(wide.starts_with("INVALID_PROTECTION: stage 1: "), "{wide}");
    assert!(h.okx.state().placed.is_empty());
    assert!(h.protection_rows().is_empty());
}

// ---- sync keeps them apart --------------------------------------------------------------------

#[tokio::test]
async fn stages_do_not_replace_each_other_on_sync() {
    let (h, _) = with_stages().await;
    let before = h.view();
    for _ in 0..3 {
        h.advance(20_000);
        h.sync().await;
    }
    assert!(h.canceled().is_empty());
    assert_eq!(h.trails_placed().len(), 3);
    let after = h.view();
    assert_eq!(after.trailing_stages, before.trailing_stages);
    assert!(after.external_protection.is_empty());
    assert!(after.ended_stages.is_empty());
}

#[tokio::test]
async fn only_an_older_row_of_the_same_stage_is_replaced() {
    let (h, entry) = with_stages().await;
    let old = h.algo_id(&stage_id(&entry, 2));
    h.okx.state().cancel_fails = true;
    let mut wanted = plans();
    wanted[1].callback = "0.01".into();
    h.set_stages(Some("73350"), Some(wanted), None)
        .await
        .unwrap();
    assert_eq!(h.trails_placed().len(), 4);
    assert!(h.canceled().is_empty(), "the fake refused the cancel");
    assert_eq!(h.stages(), [1, 2, 3]);
    let stage = h.engine.protection_of("BTCUSDT").trailing_stages.remove(1);
    assert_eq!(stage.spec.callback, "0.01");

    h.okx.state().cancel_fails = false;
    h.sync().await;
    h.sync().await;
    assert_eq!(h.canceled(), [old], "the old stage 2 and nothing else");
    assert_eq!(h.stages(), [1, 2, 3]);
}

#[tokio::test]
async fn a_partial_stage_that_triggered_leaves_the_others() {
    let (h, entry) = with_stages().await;
    h.trigger(&stage_id(&entry, 2), Some("0.05"));
    h.sync().await;
    h.sync().await;
    assert!(h.canceled().is_empty());
    assert_eq!(h.trails_placed().len(), 3, "nothing is placed again");
    let view = h.view();
    assert_eq!(h.stages(), [1, 3]);
    // Each closes no more than is left.
    let left: Vec<_> = view
        .trailing_stages
        .iter()
        .map(|s| s.quantity.as_str())
        .collect();
    assert_eq!(left, ["0.0005", "0.0005"]);
    assert_eq!(
        view.ended_stages,
        [EndedStage {
            stage: 2,
            status: OrderStatus::Filled
        }]
    );
    assert_eq!(view.stop_loss.as_deref(), Some("73350"));
    assert_eq!(
        h.order_row(&stage_id(&entry, 2)).reject_reason.as_deref(),
        Some("Triggered on OKX")
    );
}

#[tokio::test]
async fn closing_the_position_cancels_every_stage() {
    let (h, entry) = with_stages().await;
    let ids: Vec<String> = [1, 3]
        .map(|n| h.algo_id(&stage_id(&entry, n)))
        .into_iter()
        .collect();
    h.trigger(&stage_id(&entry, 2), None);
    h.sync().await;
    assert!(h.canceled().is_empty(), "one miss proves nothing");
    h.advance(10_000);
    h.sync().await;
    let canceled = h.canceled();
    assert!(ids.iter().all(|id| canceled.contains(id)), "{canceled:?}");
    assert_eq!(canceled.len(), 3, "both stages and the fixed stop");
}

// ---- the owner's edits ------------------------------------------------------------------------

#[tokio::test]
async fn stages_set_by_hand_are_placed_before_the_old_trailing_stop_is_cancelled() {
    let h = Harness::with_position().await;
    h.set(Protection {
        trailing_stop: Some(ratio("0.03")),
        ..stop("74000")
    })
    .await
    .unwrap();
    h.okx.state().calls.clear();
    let result = h
        .set_stages(Some("74000"), Some(plans()), None)
        .await
        .unwrap();
    assert!(!result.pending);
    assert_eq!(result.after.trailing_stop, None);
    let stage = |stage, callback: &str, size_pct, start: Option<&str>| TrailingStage {
        stage,
        spec: TrailingStopSpec {
            activation_price: start.map(Into::into),
            ..ratio(callback)
        },
        size_pct,
    };
    assert_eq!(
        result.after.trailing_stages,
        [
            stage(1, "0.02", 100, None),
            stage(2, "0.012", 50, Some(BREAKEVEN)),
            stage(3, "0.005", 100, Some("79000")),
        ]
    );
    assert_eq!(
        h.posts(),
        [
            "POST /api/v5/trade/order-algo",
            "POST /api/v5/trade/order-algo",
            "POST /api/v5/trade/order-algo",
            "POST /api/v5/trade/cancel-algos",
        ]
    );
    let sizes: Vec<_> = h.trails_placed().iter().map(|a| a["sz"].clone()).collect();
    assert_eq!(sizes, ["0.1", "0.1", "0.05", "0.1"]);
}

/// The edit stops at a stage OKX does not answer for: nothing records the later ones or the removal
/// of the old trailing stop, so confirming that stage does not finish the edit. Making it again does,
/// and sends only what is missing. The dialog and docs/EXCHANGES.md tell the owner to.
#[tokio::test]
async fn an_unanswered_stage_leaves_the_rest_of_the_edit_to_be_made_again() {
    let h = Harness::with_position().await;
    h.set(Protection {
        trailing_stop: Some(ratio("0.03")),
        ..stop("74000")
    })
    .await
    .unwrap();
    let mut rows = h.protection_rows().into_iter();
    let trail = rows
        .find(|row| row.order_type == OrderType::TrailingStopMarket)
        .unwrap();
    {
        let mut okx = h.okx.state();
        okx.lose_next_algo_response = true;
        okx.algo_lookup_down = true;
    }
    let wanted = || Some(plans());
    let result = h.set_stages(Some("74000"), wanted(), None).await.unwrap();
    assert!(result.pending);
    let again = h.set_stages(Some("74000"), wanted(), None).await;
    assert!(message(again.unwrap_err()).starts_with("PROTECTION_PENDING"));

    h.okx.state().algo_lookup_down = false;
    h.sync().await;
    h.sync().await;
    let held = h.engine.protection_of("BTCUSDT");
    assert_eq!(h.stages(), [1]);
    assert_eq!(held.trailing_stop, Some(ratio("0.03")));
    assert_eq!(held.stop_loss.as_deref(), Some("74000"));
    assert_eq!(h.trails_placed().len(), 2, "the old one and stage 1");
    assert!(h.canceled().is_empty());

    let result = h.set_stages(Some("74000"), wanted(), None).await.unwrap();
    assert!(!result.pending);
    assert_eq!(h.stages(), [1, 2, 3]);
    assert_eq!(result.after.trailing_stop, None);
    assert_eq!(h.trails_placed().len(), 4, "stage 1 is not sent again");
    assert_eq!(h.canceled(), [trail.exchange_order_id.unwrap()]);
}

#[tokio::test]
async fn editing_one_stage_leaves_the_others_alone() {
    let (h, entry) = with_stages().await;
    let old = h.algo_id(&stage_id(&entry, 3));
    let mut wanted = plans();
    wanted[2].start = StageStart::Price("80000".into());
    let result = h
        .set_stages(Some("73350"), Some(wanted), None)
        .await
        .unwrap();
    assert!(!result.pending);
    assert_eq!(h.trails_placed().len(), 4, "one placement");
    assert_eq!(h.canceled(), [old], "one cancel");
    for kept in [1, 2] {
        assert_eq!(h.algo_state(&stage_id(&entry, kept)), "live");
    }
    let starts: Vec<_> = result
        .after
        .trailing_stages
        .iter()
        .map(|s| s.spec.activation_price.as_deref())
        .collect();
    assert_eq!(starts, [None, Some(BREAKEVEN), Some("80000")]);
}

#[tokio::test]
async fn removing_the_stages_cancels_all_of_them_and_keeps_the_stop() {
    let (h, _) = with_stages().await;
    let result = h
        .set_stages(Some("73350"), Some(Vec::new()), None)
        .await
        .unwrap();
    assert_eq!(result.after, stop("73350"));
    assert_eq!(h.canceled().len(), 3);
    assert_eq!(h.trails_placed().len(), 3);
    h.sync().await;
    assert_eq!(h.canceled().len(), 3);
}

/// The fixed stop shrank on OKX: the stages are then what holds the position.
#[tokio::test]
async fn stages_are_not_removed_behind_a_stop_that_no_longer_covers_the_position() {
    let (h, entry) = with_stages().await;
    h.okx.state().algos[&to_algo_cl_ord_id(&format!("{entry}:sl"))]
        .insert("sz".into(), json!("0.05"));
    let refused = message(
        h.set_stages(Some("73350"), Some(Vec::new()), None)
            .await
            .unwrap_err(),
    );
    assert!(refused.contains("does not cover the entire"), "{refused}");
    assert!(h.canceled().is_empty());
}

/// The owner moves only the fixed stop while an agent's stages still wait to be sent.
#[tokio::test]
async fn a_stop_edit_keeps_stages_that_wait_to_be_sent() {
    let h = connect(Vec::new()).await;
    // A quote from before the fill's age limit: nothing optional is sent on it.
    let entry = h.engine.place_order(order()).await.unwrap().order;
    let resting = OrderRequest {
        order_type: EntryOrderType::Limit,
        price: Some("74500".into()),
        ..staged_order()
    };
    drop(entry);
    h.close().await;
    h.advance(10_000);
    h.sync().await;
    h.advance(10_000);
    h.sync().await;
    h.okx.state().rest_limit_orders = true;
    let entry = h.engine.place_order(resting).await.unwrap().order;
    let already = h.trails_placed().len();
    // Fills partly: the position shows, and the stages wait for the entry to finish.
    h.okx.state().partially_fill_resting("0.05");
    h.sync().await;
    assert_eq!(h.trails_placed().len(), already);
    h.set_stages(Some("73400"), None, None).await.unwrap();
    for n in 1..=3 {
        let waiting = h.order_row(&stage_id(&entry.id, n));
        assert_eq!(waiting.status, OrderStatus::Open, "stage {n}");
    }
    h.advance(2);
    h.okx.state().fill_resting();
    h.sync().await;
    h.sync().await;
    assert_eq!(h.stages(), [1, 2, 3]);
}

#[tokio::test]
async fn removing_the_stages_also_drops_those_that_wait_to_be_sent() {
    let h = connect(Vec::new()).await;
    h.okx.state().rest_limit_orders = true;
    let mut request = staged_order();
    request.order_type = EntryOrderType::Limit;
    request.price = Some("74500".into());
    let entry = h.engine.place_order(request).await.unwrap().order;
    h.okx.state().partially_fill_resting("0.05");
    h.sync().await;
    h.set_stages(Some("73350"), Some(Vec::new()), None)
        .await
        .unwrap();
    h.okx.state().fill_resting();
    h.sync().await;
    h.sync().await;
    assert!(h.trails_placed().is_empty());
    for n in 1..=3 {
        let row = h.order_row(&stage_id(&entry.id, n));
        assert_eq!(row.reject_reason.as_deref(), Some("Removed"), "stage {n}");
    }
}

#[tokio::test]
async fn a_trailing_stop_replaces_the_stages() {
    let (h, _) = with_stages().await;
    let result = h
        .set_stages(Some("73350"), None, Some(ratio("0.01")))
        .await
        .unwrap();
    assert_eq!(result.after.trailing_stop, Some(ratio("0.01")));
    assert!(result.after.trailing_stages.is_empty());
    assert_eq!(h.canceled().len(), 3);
    h.sync().await;
    assert_eq!(h.canceled().len(), 3);
    assert_eq!(
        h.engine.protection_of("BTCUSDT").trailing_stop,
        Some(ratio("0.01"))
    );
}

/// "No stages" says nothing of a single trailing stop, which stays when it is not mentioned.
#[tokio::test]
async fn removing_stages_that_are_not_there_keeps_the_trailing_stop() {
    let (h, _) = with_stages().await;
    let single = Some(ratio("0.03"));
    h.set_stages(Some("73350"), None, single).await.unwrap();
    let before = h.trails_placed().len();
    let kept = h.set_stages(Some("73400"), Some(vec![]), None).await;
    let after = kept.unwrap().after;
    assert_eq!(after.trailing_stop.unwrap().callback, "0.03");
    assert!(after.trailing_stages.is_empty());
    assert_eq!(h.trails_placed().len(), before);
}

#[tokio::test]
async fn a_refused_stage_in_an_edit_cancels_nothing() {
    let h = Harness::with_position().await;
    h.set(Protection {
        trailing_stop: Some(ratio("0.03")),
        ..stop("74000")
    })
    .await
    .unwrap();
    h.okx.state().reject_algo_if = Some(Box::new(|algo| algo["callbackRatio"] == "0.012"));
    let failure = h
        .set_stages(Some("74000"), Some(plans()), None)
        .await
        .unwrap_err();
    let EngineError::ProtectionChange { after, .. } = failure else {
        panic!("{failure:?}");
    };
    let after = after.expect("what is in force");
    assert_eq!(
        after.trailing_stop,
        Some(ratio("0.03")),
        "the old one stays"
    );
    assert_eq!(after.trailing_stages.len(), 1, "stage 1 was accepted");
    assert!(h.canceled().is_empty());
}

#[tokio::test]
async fn stages_that_cannot_work_are_refused_before_anything_is_sent() {
    let (h, _) = with_stages().await;
    let sent = h.algo_placed().len();
    for (case, stages, trailing, expected) in [
        (
            "both kinds",
            Some(plans()),
            Some(ratio("0.01")),
            "cannot be set together",
        ),
        (
            "too many",
            Some(vec![plan("0.02", 100, StageStart::AtOnce); 6]),
            None,
            "at most 5 trailing stages",
        ),
        (
            "too small a share",
            Some(vec![plan("0.02", 5, StageStart::AtOnce)]),
            None,
            "stage 1 size must be 10% to 100%",
        ),
        (
            "a start behind the price",
            Some(vec![plan("0.02", 100, StageStart::Price("74000".into()))]),
            None,
            "stage 1: ",
        ),
    ] {
        let refused = h
            .set_stages(Some("73350"), stages, trailing)
            .await
            .unwrap_err();
        assert!(message(refused).contains(expected), "{case}");
    }
    assert_eq!(h.algo_placed().len(), sent);
    assert!(h.canceled().is_empty());
}

#[tokio::test]
async fn disarmed_stages_can_be_added_or_tightened_but_not_removed() {
    let (h, _) = with_stages().await;
    h.disarm();
    let refused = h
        .set_stages(Some("73350"), Some(plans()[..2].to_vec()), None)
        .await
        .unwrap_err();
    assert_eq!(message(refused), "NOT_ARMED: this change increases risk");
    assert!(h.canceled().is_empty());
    let mut tighter = plans();
    tighter[1].callback = "0.01".into();
    h.set_stages(Some("73350"), Some(tighter), None)
        .await
        .unwrap();
    assert_eq!(h.stages(), [1, 2, 3]);
}

#[tokio::test]
async fn a_shorts_stages_mirror_a_longs() {
    let h = connect(Vec::new()).await;
    let mut request = staged_order();
    request.side = mochi_domain::OrderSide::Sell;
    request.stop_loss = Some("76650".into());
    request.trailing_stages[2].start = StageStart::Price("71000".into());
    h.engine.place_order(request).await.unwrap();
    h.sync().await;
    let placed = h.trails_placed();
    assert!(placed.iter().all(|a| a["side"] == "buy"), "{placed:?}");
    let starts: Vec<_> = placed.iter().map(|a| a.get("activePx").cloned()).collect();
    // 75000 less 0.12% of costs less a tenth of 2%, then 2% below that: 74760 / 1.02.
    assert_eq!(starts, [None, Some(json!("73294.1")), Some(json!("71000"))]);
    assert_eq!(h.stages(), [1, 2, 3]);
}

/// OKX does not document the trigger it reports before the activation price. Taken for a tracking
/// one, a waiting stage would lose its activation price at its next edit and start too soon.
#[tokio::test]
async fn a_stage_shows_a_trigger_only_once_its_start_was_reached() {
    // Stage 2 trails by 1.2% from break-even: 76775.6 for a long, 73294.1 for a short.
    let cases = [
        (mochi_domain::OrderSide::Buy, "75854.1", "75854.2"),
        (mochi_domain::OrderSide::Sell, "74173.8", "74173.7"),
    ];
    for (side, waiting, tracking) in cases {
        let h = connect(Vec::new()).await;
        let mut request = staged_order();
        if side == mochi_domain::OrderSide::Sell {
            request.side = side;
            request.stop_loss = Some("76650".into());
            request.trailing_stages[2].start = StageStart::Price("71000".into());
        }
        let entry = h.engine.place_order(request).await.unwrap().order;
        h.sync().await;
        let shown = || -> Vec<Option<String>> {
            let stages = h.view().trailing_stages;
            stages.into_iter().map(|s| s.view.trigger_price).collect()
        };
        // The fake reports 74250 for all three. Stage 1 tracks from the start.
        assert_eq!(shown(), [Some("74250".into()), None, None], "{side:?}");
        for (reported, expected) in [(waiting, None), (tracking, Some(tracking.to_string()))] {
            h.okx.state().algos[&to_algo_cl_ord_id(&stage_id(&entry.id, 2))]
                .insert("moveTriggerPx".into(), json!(reported));
            h.sync().await;
            assert_eq!(shown()[1], expected, "{side:?} {reported}");
        }
    }
}

/// An agent moves the fixed stop, checked against what it saw: the stages stay as they are.
#[tokio::test]
async fn an_agents_stop_move_keeps_the_stages() {
    let (h, _) = with_stages().await;
    let position = h.view().position;
    let before = h.engine.protection_of("BTCUSDT");
    let options = ProtectionOrderOptions {
        retain: Default::default(),
        stages: None,
        agent_id: Some("agent".into()),
        decision_id: Some("checked".into()),
        checked: Some(CheckedProtection {
            position_id: position.id,
            quantity: position.quantity,
            before: before.clone(),
        }),
    };
    let target = Protection {
        stop_loss: Some("74000".into()),
        ..before.clone()
    };
    let result = h
        .engine
        .set_protection_order(ACCOUNT, "BTCUSDT", target, options)
        .await
        .unwrap();
    assert_eq!(result.after.stop_loss.as_deref(), Some("74000"));
    assert_eq!(result.after.trailing_stages, before.trailing_stages);
    assert_eq!(h.trails_placed().len(), 3);
    assert_eq!(h.canceled().len(), 1, "the old stop alone");
}

/// The process stopped between placing the new stage 2 and cancelling the old one: both rows are
/// open, and the newer half covers what the older did.
#[tokio::test]
async fn a_restart_retires_the_older_row_of_a_partial_stage() {
    let (h, entry) = with_stages().await;
    let id = stage_id(&entry, 2);
    let old = h.algo_id(&id);
    h.okx.state().cancel_fails = true;
    let mut wanted = plans();
    wanted[1].callback = "0.01".into();
    h.set_stages(Some("73350"), Some(wanted), None)
        .await
        .unwrap();
    h.store(|s| {
        s.connection()
            .execute(
                "UPDATE orders SET status='OPEN', reject_reason=NULL WHERE id=?",
                [&id],
            )
            .unwrap()
    });
    h.okx.state().cancel_fails = false;
    let engine = restart(&h);
    engine.sync().await.unwrap();
    assert_eq!(h.canceled(), [old]);
    assert_eq!(h.order_row(&id).reject_reason.as_deref(), Some("Replaced"));
    let stages = engine.protection_of("BTCUSDT").trailing_stages;
    assert_eq!(stages.len(), 3);
    assert_eq!(stages[1].spec.callback, "0.01");
}
