//! `BybitAdapter` against the fake Bybit: every mapping of rulings 1-11 into the vocabulary the
//! engine reads (docs/PLUGIN_PROTOCOL.md, "Values the core reads"). Nothing here contacts Bybit.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use mochi_bybit::fake::{FakeBybit, Fault};
use mochi_bybit::*;
use mochi_decimal::Dec;
use mochi_domain::OrderSide;
use mochi_exchange::venue::{
    AccountModeIssue, AlgoKind, AttachedRef, VenueAdapter, VenueAlgo, VenueAlgoOrderType,
    VenueAttachedAlgo, VenueCancelAlgo, VenueError, VenueField, VenueMarginMode, VenueOrderType,
    VenuePlaceAlgo, VenuePlaceOrder,
};
use serde_json::Value;

const BTC: &str = "BTCUSDT";

fn setup() -> (Arc<FakeBybit>, BybitAdapter) {
    let fake = FakeBybit::new();
    let adapter = BybitAdapter::new(fake.client());
    (fake, adapter)
}

fn text(value: &str) -> Option<VenueField> {
    Some(VenueField::Text(value.into()))
}

fn order(adapter: &BybitAdapter, local: &str, side: OrderSide, size: &str) -> VenuePlaceOrder {
    VenuePlaceOrder {
        symbol: BTC.into(),
        margin_mode: VenueMarginMode::Isolated,
        side,
        order_type: VenueOrderType::Market,
        size: size.into(),
        client_order_id: adapter.client_order_id(local),
        price: None,
        reduce_only: None,
        attached_algos: None,
    }
}

fn limit(
    adapter: &BybitAdapter,
    local: &str,
    side: OrderSide,
    size: &str,
    price: &str,
) -> VenuePlaceOrder {
    VenuePlaceOrder {
        order_type: VenueOrderType::Limit,
        price: Some(price.into()),
        ..order(adapter, local, side, size)
    }
}

/// The legs exactly as the engine's `to_body` builds them.
fn with_legs(
    adapter: &BybitAdapter,
    mut body: VenuePlaceOrder,
    local: &str,
    sl: &str,
    tp: &str,
) -> VenuePlaceOrder {
    body.attached_algos = Some(vec![
        VenueAttachedAlgo {
            client_algo_id: Some(adapter.client_algo_id(&format!("{local}:sl"))),
            sl_trigger_price: Some(sl.into()),
            sl_order_price: Some("-1".into()),
            ..Default::default()
        },
        VenueAttachedAlgo {
            client_algo_id: Some(adapter.client_algo_id(&format!("{local}:tp"))),
            tp_trigger_price: Some(tp.into()),
            tp_order_price: Some("-1".into()),
            ..Default::default()
        },
    ]);
    body
}

fn stop(
    adapter: &BybitAdapter,
    local: &str,
    side: OrderSide,
    trigger: &str,
    take_profit: bool,
) -> VenuePlaceAlgo {
    VenuePlaceAlgo {
        symbol: BTC.into(),
        margin_mode: VenueMarginMode::Isolated,
        side,
        client_algo_id: adapter.client_algo_id(local),
        size: "0.01".into(),
        reduce_only: true,
        order_type: VenueAlgoOrderType::Conditional,
        sl_trigger_price: (!take_profit).then(|| trigger.into()),
        sl_order_price: (!take_profit).then(|| "-1".into()),
        tp_trigger_price: take_profit.then(|| trigger.into()),
        tp_order_price: take_profit.then(|| "-1".into()),
        callback_ratio: None,
        callback_spread: None,
        activation_price: None,
    }
}

fn last_body(fake: &FakeBybit, path: &str) -> Value {
    let state = fake.state();
    let request = state
        .requests
        .iter()
        .rev()
        .find(|request| request.path == path)
        .expect("the request was sent");
    serde_json::from_str(&request.body).unwrap()
}

fn paths(fake: &FakeBybit) -> Vec<(String, String)> {
    fake.state()
        .requests
        .iter()
        .map(|request| (request.path.clone(), request.query.clone()))
        .collect()
}

fn dec(field: &Option<VenueField>) -> Dec {
    Dec::parse(strict_text(field)).unwrap()
}

fn strict_text(field: &Option<VenueField>) -> &str {
    match field {
        Some(VenueField::Text(text)) => text,
        other => panic!("expected a string field, got {other:?}"),
    }
}

// ---- identity ---------------------------------------------------------------------------------

#[tokio::test]
async fn identity_and_contract() {
    let (fake, adapter) = setup();
    assert_eq!(adapter.name(), "Bybit");
    let capabilities = adapter.capabilities();
    assert!(capabilities.native_protection.stop_loss);
    assert!(capabilities.native_protection.take_profit);
    assert!(!capabilities.native_protection.trailing);
    assert!(capabilities.key_permissions && capabilities.demo);
    assert_eq!(capabilities.client_order_lookup_window_secs, None);
    assert!(!capabilities.attached_algo_ids);
    assert_eq!(adapter.instrument_id(BTC), BTC);
    assert_eq!(
        adapter.client_order_id("o1"),
        mochi_exchange::ids::to_cl_ord_id("o1")
    );
    assert_eq!(
        adapter.client_algo_id("o1"),
        mochi_exchange::ids::to_algo_cl_ord_id("o1")
    );
    assert_eq!(adapter.recent_fills_page(), 100);
    assert_eq!(adapter.execution_history_page(), 100);
    assert_eq!(adapter.positions_history_page(), 100);

    // Ruling 6: a contract is one base unit; the lot is qtyStep.
    let contract = adapter.contract("ETHUSDT").await.unwrap();
    assert_eq!(contract.contract_value, "1");
    assert_eq!(contract.lot_size, "0.01");
    assert!(adapter.contract("NOPEUSDT").await.is_err());
    let asked = paths(&fake);
    assert!(asked
        .iter()
        .any(|(path, query)| path == "/v5/market/instruments-info"
            && query.contains("symbol=ETHUSDT")));

    adapter.set_leverage(BTC, 20).await.unwrap();
    let body = last_body(&fake, "/v5/position/set-leverage");
    assert_eq!(body["buyLeverage"], "20");
    assert_eq!(body["sellLeverage"], "20");
    // Not modified (110043) is success.
    adapter.set_leverage(BTC, 20).await.unwrap();
}

// ---- ruling 9: states -----------------------------------------------------------------------

#[tokio::test]
async fn order_states_map() {
    let (fake, adapter) = setup();
    let resting = limit(&adapter, "rest", OrderSide::Buy, "0.01", "70000");
    let link = resting.client_order_id.clone();
    let order_id = adapter.place_order(resting).await.unwrap();

    let live = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(live.state, text("live"));
    assert_eq!(live.exchange_order_id, text(&order_id));
    assert_eq!(live.filled_size, text("0"));

    fake.fill_resting(&link, "0.004");
    let partial = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(partial.state, text("partially_filled"));
    assert_eq!(partial.filled_size, text("0.004"));
    assert_eq!(partial.average_price, text("70000"));

    adapter.cancel_order(BTC, &link).await.unwrap();
    let canceled = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(canceled.state, text("canceled"));
    // cumExecQty is kept as filled_size on a cancel.
    assert_eq!(canceled.filled_size, text("0.004"));
    // A second cancel: Bybit's "does not exist" is a not-found rejection.
    match adapter.cancel_order(BTC, &link).await {
        Err(VenueError::Rejection { kind, display, .. }) => {
            assert_eq!(kind, Some(mochi_exchange::venue::RejectKind::NotFound));
            assert!(display.starts_with("Bybit 110001: "));
        }
        other => panic!("expected a not-found rejection, got {other:?}"),
    }

    let market = order(&adapter, "mkt", OrderSide::Buy, "0.01");
    let market_link = market.client_order_id.clone();
    adapter.place_order(market).await.unwrap();
    let filled = adapter.get_order(BTC, &market_link).await.unwrap().unwrap();
    assert_eq!(filled.state, text("filled"));
    assert_eq!(filled.filled_size, text("0.01"));
    assert_eq!(filled.average_price, text("75000"));
    // cumFeeDetail.USDT: 75000 * 0.01 * 0.00055.
    assert_eq!(filled.fee, text("0.4125"));

    // A conditional order waiting for its trigger is live; one that found nothing to reduce is
    // Deactivated, which reads as canceled.
    let client = fake.client();
    let mut waiting = CreateOrder::market(BTC, Side::Sell, "0.01", "cond-wait");
    waiting.trigger_price = Some("90000".into());
    waiting.trigger_direction = Some(1);
    waiting.reduce_only = Some(true);
    waiting.close_on_trigger = Some(true);
    client.create_order(&waiting).await.unwrap();
    let untriggered = adapter.get_order(BTC, "cond-wait").await.unwrap().unwrap();
    assert_eq!(untriggered.state, text("live"));

    let mut dead = CreateOrder::market(BTC, Side::Buy, "0.01", "cond-dead");
    dead.trigger_price = Some("74000".into());
    dead.trigger_direction = Some(2);
    dead.reduce_only = Some(true);
    dead.close_on_trigger = Some(true);
    client.create_order(&dead).await.unwrap();
    fake.set_price(BTC, "73000");
    assert_eq!(
        fake.order_status("cond-dead").as_deref(),
        Some("Deactivated")
    );
    let deactivated = adapter.get_order(BTC, "cond-dead").await.unwrap().unwrap();
    assert_eq!(deactivated.state, text("canceled"));
}

#[tokio::test]
async fn algo_states_map() {
    let (fake, adapter) = setup();
    let entry = with_legs(
        &adapter,
        order(&adapter, "e1", OrderSide::Buy, "0.01"),
        "e1",
        "70000",
        "80000",
    );
    let parent = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    let leg = |name: &str| AttachedRef {
        symbol: BTC.into(),
        parent_client_order_id: parent.clone(),
        leg: name.into(),
    };

    let sl = adapter
        .get_attached_algo("ignored", leg("sl"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sl.state, text("live"));

    let standalone = stop(&adapter, "s1", OrderSide::Sell, "65000", false);
    let standalone_id = standalone.client_algo_id.clone();
    adapter.place_algo(standalone).await.unwrap();
    assert_eq!(
        adapter
            .get_algo(&standalone_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        text("live")
    );

    // The stop loss fires (Triggered, then Filled: effective); the take profit has nothing left
    // to close and is Deactivated, as is the standalone stop: canceled.
    fake.set_price(BTC, "69000");
    let fired = adapter
        .get_attached_algo("ignored", leg("sl"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fired.state, text("effective"));
    let tp = adapter
        .get_attached_algo("ignored", leg("tp"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tp.state, text("canceled"));
    let leftover = adapter.get_algo(&standalone_id).await.unwrap().unwrap();
    assert_eq!(leftover.state, text("canceled"));

    // A cancelled one is canceled too.
    adapter
        .place_order(order(&adapter, "e2", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let second = stop(&adapter, "s2", OrderSide::Sell, "60000", false);
    let second_id = second.client_algo_id.clone();
    let exchange_id = adapter.place_algo(second).await.unwrap();
    adapter
        .cancel_algos(vec![VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: exchange_id,
        }])
        .await
        .unwrap();
    assert_eq!(
        adapter.get_algo(&second_id).await.unwrap().unwrap().state,
        text("canceled")
    );
}

#[tokio::test]
async fn fill_sub_types() {
    let (_fake, adapter) = setup();
    for (local, side) in [
        ("open-long", OrderSide::Buy),
        ("close-long", OrderSide::Sell),
        ("open-short", OrderSide::Sell),
        ("close-short", OrderSide::Buy),
        ("open-short-2", OrderSide::Sell),
    ] {
        adapter
            .place_order(order(&adapter, local, side, "0.01"))
            .await
            .unwrap();
    }
    // Short 0.01, then a buy of 0.02 closes it and opens a long: neither an opening nor a
    // closing fill, so it carries no sub type.
    adapter
        .place_order(order(&adapter, "flip", OrderSide::Buy, "0.02"))
        .await
        .unwrap();

    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(fills.len(), 6);
    let sub_types: Vec<Option<VenueField>> =
        fills.iter().map(|fill| fill.sub_type.clone()).collect();
    assert_eq!(
        sub_types,
        vec![None, text("4"), text("6"), text("4"), text("5"), text("3")]
    );
    for fill in &fills {
        assert_eq!(fill.position_side, text("net"));
        assert_eq!(fill.symbol, text(BTC));
    }
    assert_eq!(
        fills[5].client_order_id,
        text(&adapter.client_order_id("open-long"))
    );
    assert_eq!(fills[5].fill_size, text("0.01"));
    assert_eq!(fills[0].fill_size, text("0.02"));
}

// ---- ruling 8: ids ----------------------------------------------------------------------------

#[tokio::test]
async fn trade_and_bill_ids() {
    let (fake, adapter) = setup();
    let entry = order(&adapter, "e", OrderSide::Buy, "0.01");
    let link = entry.client_order_id.clone();
    let order_id = adapter.place_order(entry).await.unwrap();
    fake.system_close(BTC, "BustTrade");
    adapter
        .place_order(order(&adapter, "e2", OrderSide::Sell, "0.01"))
        .await
        .unwrap();
    fake.system_close(BTC, "AdlTrade");

    let fills = adapter.recent_fills(BTC).await.unwrap();
    let ids: Vec<&str> = fills
        .iter()
        .map(|fill| strict_text(&fill.trade_id))
        .collect();
    // seq 1 Trade, 2 BustTrade, 3 Trade, 4 AdlTrade; newest first.
    assert_eq!(ids, vec!["-4", "3", "-2", "1"]);
    assert_eq!(fills[2].sub_type, text("5"));
    assert_eq!(fills[0].sub_type, text("6"));
    assert_eq!(fills[2].client_order_id, text(""));

    // The order's last trade and its time, as an order lookup reports them.
    let looked_up = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(looked_up.trade_id, text("1"));
    assert_eq!(looked_up.fill_ms, fills[3].fill_ms);
    // The order's executions are read by its id alone: Bybit ignores every other parameter,
    // the time included, when orderId is given.
    let created = {
        let state = fake.state();
        let asked = state
            .requests
            .iter()
            .rev()
            .find(|request| {
                request.path == "/v5/execution/list" && request.query.contains("orderId=")
            })
            .expect("the order's executions were read")
            .query
            .clone();
        asked
    };
    assert!(!created.contains("startTime="));

    let bills = adapter.execution_history(None).await.unwrap();
    assert_eq!(bills.len(), 4);
    for (bill, fill) in bills.iter().zip(&fills) {
        let time: u64 = strict_text(&fill.fill_ms).parse().unwrap();
        let seq: u64 = strict_text(&fill.trade_id)
            .trim_start_matches('-')
            .parse()
            .unwrap();
        assert_eq!(bill.bill_id, text(&(time * 1000 + seq % 1000).to_string()));
        assert_eq!(bill.trade_id, fill.trade_id);
        assert_eq!(bill.fill_ms, fill.fill_ms);
        assert_eq!(bill.position_side, text("net"));
        assert_eq!(bill.symbol, text(BTC));
    }
    assert_eq!(bills[3].exchange_order_id, text(&order_id));
    assert_eq!(bills[3].side, text("buy"));
    assert_eq!(bills[2].side, text("sell"));
}

#[tokio::test]
async fn execution_history_pages_descend() {
    let (fake, adapter) = setup();
    for n in 0..105 {
        let side = if n % 2 == 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        adapter
            .place_order(order(&adapter, &format!("p{n}"), side, "0.001"))
            .await
            .unwrap();
    }
    let bill_ids = |bills: &[mochi_exchange::venue::VenueBill]| -> Vec<u64> {
        bills
            .iter()
            .map(|bill| strict_text(&bill.bill_id).parse().unwrap())
            .collect()
    };
    let first = bill_ids(&adapter.execution_history(None).await.unwrap());
    assert_eq!(first.len(), 100);
    assert!(
        first.windows(2).all(|pair| pair[0] > pair[1]),
        "newest first"
    );
    let after = *first.last().unwrap();

    fake.state().requests.clear();
    let second = bill_ids(&adapter.execution_history(Some(after)).await.unwrap());
    assert_eq!(second.len(), 5);
    assert!(second.iter().all(|id| *id < after));
    let asked = paths(&fake);
    assert!(
        asked[0].0 == "/v5/execution/list"
            && asked[0].1.contains(&format!("endTime={}", after / 1000))
    );

    let mut all = first.clone();
    all.extend(&second);
    all.dedup();
    assert_eq!(all.len(), 105);
    // The oldest bill closes the history.
    assert!(adapter
        .execution_history(Some(*second.last().unwrap()))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn execution_history_tops_up_a_page_cut_at_after() {
    // Two executions in the same millisecond straddle `after`: the one at or above it is dropped
    // and the page is topped up from the next cursor, so a short page still means the end.
    let mut first = Vec::new();
    for seq in (1..=100).rev() {
        first.push(execution_row(1_000 + seq, seq));
    }
    let page1 = list_reply(&first, "next");
    let page2 = list_reply(&[execution_row(1_000, 0)], "");
    let transport = Canned::new(vec![page1, page2]);
    let adapter = BybitAdapter::new(BybitClient::new(
        BybitEnv::Demo,
        mochi_bybit::fake::credentials(),
        Some(transport.clone()),
    ));
    // after = the bill of (time 1100, seq 100): the row (1100, 100) itself is excluded.
    let after = 1_100 * 1000 + 100;
    let bills = adapter.execution_history(Some(after)).await.unwrap();
    assert_eq!(bills.len(), 100);
    assert_eq!(bills[0].bill_id, text(&(1_099 * 1000 + 99).to_string()));
    assert_eq!(bills[99].bill_id, text(&(1_000 * 1000).to_string()));
    let seen = transport.seen.lock().unwrap().clone();
    assert!(seen[0].contains("endTime=1100"));
    assert!(seen[1].contains("cursor=next"));
}

#[tokio::test]
async fn positions_history_after_is_exclusive() {
    let (fake, adapter) = setup();
    for n in 0..3 {
        adapter
            .place_order(order(&adapter, &format!("o{n}"), OrderSide::Buy, "0.01"))
            .await
            .unwrap();
        fake.set_price(BTC, &format!("{}", 75_100 + n * 100));
        adapter
            .place_order(order(&adapter, &format!("c{n}"), OrderSide::Sell, "0.01"))
            .await
            .unwrap();
    }
    let all = adapter.positions_history(None).await.unwrap();
    assert_eq!(all.len(), 3);
    let updated: Vec<i64> = all
        .iter()
        .map(|row| strict_text(&row.updated_ms).parse().unwrap())
        .collect();
    assert!(
        updated.windows(2).all(|pair| pair[0] > pair[1]),
        "newest first"
    );
    for row in &all {
        assert_eq!(row.symbol, text(BTC));
        assert_eq!(row.margin_mode, text("isolated"));
        assert_eq!(row.position_side, text("net"));
        assert!(!strict_text(&row.position_id).is_empty());
        assert!(!strict_text(&row.realized_pnl).is_empty());
        assert!(strict_text(&row.created_ms).parse::<i64>().unwrap() > 0);
        // No position open time on Bybit's closed PnL: the arena is not given a lifetime.
        assert_eq!(row.direction, None);
        assert_eq!(row.close_type, None);
        // Bybit's side is the closing order's: a sell closed a long.
        assert_eq!(row.side, text("long"));
        assert_eq!(row.size, text("0.01"));
        assert_eq!(row.funding_paid, None);
        assert!(dec(&row.fees_paid).gt(&Dec::parse("0").unwrap()));
        // Bybit's closed PnL takes off funding it does not report, so adding the fees back would
        // not give the gross.
        assert_eq!(row.gross_pnl, None);
    }
    // Each entry filled at the price the round before it left.
    let prices: Vec<(&str, &str)> = all
        .iter()
        .map(|row| (strict_text(&row.entry_price), strict_text(&row.exit_price)))
        .collect();
    assert_eq!(
        prices,
        [("75200", "75300"), ("75100", "75200"), ("75000", "75100")]
    );

    let older = adapter.positions_history(Some(updated[0])).await.unwrap();
    assert_eq!(older.len(), 2);
    assert_eq!(older[0].updated_ms, all[1].updated_ms);
    let oldest = adapter.positions_history(Some(updated[1])).await.unwrap();
    assert_eq!(oldest.len(), 1);
    assert_eq!(oldest[0].updated_ms, all[2].updated_ms);
}

// ---- ruling 10: lookups -----------------------------------------------------------------------

#[tokio::test]
async fn get_order_reads_realtime_then_history() {
    let (fake, adapter) = setup();
    let entry = order(&adapter, "old", OrderSide::Buy, "0.01");
    let link = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    {
        let mut state = fake.state();
        state.realtime_closed_kept = 0;
        state.requests.clear();
    }
    let found = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(found.state, text("filled"));
    let asked: Vec<String> = paths(&fake).into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        &asked[..3],
        &[
            "/v5/order/realtime",
            "/v5/order/realtime",
            "/v5/order/history"
        ]
    );
    let queries = paths(&fake);
    assert!(queries[0].1.contains(&format!("orderLinkId={link}")));
    assert!(queries[1].1.contains("openOnly=1"));
    assert!(queries[2].1.contains(&format!("orderLinkId={link}")));

    // Still in realtime: history is never read.
    let fresh = order(&adapter, "new", OrderSide::Buy, "0.01");
    let fresh_link = fresh.client_order_id.clone();
    fake.state().realtime_closed_kept = 500;
    adapter.place_order(fresh).await.unwrap();
    fake.state().requests.clear();
    adapter.get_order(BTC, &fresh_link).await.unwrap().unwrap();
    assert!(paths(&fake)
        .iter()
        .all(|(path, _)| path != "/v5/order/history"));
}

#[tokio::test]
async fn get_order_none_only_when_both_empty() {
    let (fake, adapter) = setup();
    let absent = adapter.client_order_id("never-sent");
    assert!(adapter.get_order(BTC, &absent).await.unwrap().is_none());
    let asked: Vec<String> = paths(&fake).into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        asked,
        vec![
            "/v5/order/realtime",
            "/v5/order/realtime",
            "/v5/order/history"
        ]
    );

    // A failed read is an error, never "does not exist".
    fake.state().next_read_fault = Some(Fault::RetCode(10016));
    assert!(matches!(
        adapter.get_order(BTC, &absent).await,
        Err(VenueError::Unknown(_))
    ));
    fake.state().next_read_fault = Some(Fault::DropRequest);
    assert!(matches!(
        adapter.get_order(BTC, &absent).await,
        Err(VenueError::Unknown(_))
    ));
    // The same for algos.
    fake.state().next_read_fault = Some(Fault::Http5xx);
    assert!(adapter.get_algo("nothing").await.is_err());
    assert!(adapter.get_algo("nothing").await.unwrap().is_none());
}

// ---- ruling 3: attached and standalone algos --------------------------------------------------

#[tokio::test]
async fn attached_legs_reported_with_parent() {
    let (fake, adapter) = setup();
    let entry = with_legs(
        &adapter,
        order(&adapter, "e1", OrderSide::Buy, "0.01"),
        "e1",
        "70000",
        "80000",
    );
    let parent = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    let body = last_body(&fake, "/v5/order/create");
    assert_eq!(body["stopLoss"], "70000");
    assert_eq!(body["takeProfit"], "80000");
    assert_eq!(body["tpslMode"], "Partial");
    assert_eq!(body["slOrderType"], "Market");
    assert_eq!(body["tpOrderType"], "Market");
    assert_eq!(body["slTriggerBy"], "LastPrice");
    assert_eq!(body["tpTriggerBy"], "LastPrice");
    assert_eq!(body["orderLinkId"], parent.as_str());
    assert_eq!(body["positionIdx"], 0);
    assert!(body.get("reduceOnly").is_none());

    let pending = adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    assert_eq!(pending.len(), 2);
    let by_leg = |leg: &str| -> VenueAlgo {
        pending
            .iter()
            .find(|algo| algo.leg == text(leg))
            .cloned()
            .expect("the leg is listed")
    };
    let sl = by_leg("sl");
    let tp = by_leg("tp");
    for algo in [&sl, &tp] {
        assert_eq!(algo.client_algo_id, None);
        assert_eq!(algo.parent_client_order_id, text(&parent));
        assert_eq!(algo.symbol, text(BTC));
        assert_eq!(algo.state, text("live"));
        assert_eq!(algo.size, text("0.01"));
        assert!(!strict_text(&algo.exchange_algo_id).is_empty());
    }
    assert_eq!(sl.sl_trigger_price, text("70000"));
    assert_eq!(sl.sl_order_price, text("-1"));
    assert_eq!(sl.tp_trigger_price, None);
    assert_eq!(tp.tp_trigger_price, text("80000"));
    assert_eq!(tp.tp_order_price, text("-1"));
    assert_eq!(tp.sl_trigger_price, None);
    assert!(adapter
        .pending_algos(AlgoKind::Oco)
        .await
        .unwrap()
        .is_empty());
    assert!(adapter
        .pending_algos(AlgoKind::Trailing)
        .await
        .unwrap()
        .is_empty());

    let attached = |leg: &str| AttachedRef {
        symbol: BTC.into(),
        parent_client_order_id: parent.clone(),
        leg: leg.into(),
    };
    let found = adapter
        .get_attached_algo("ignored", attached("sl"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, sl);
    let found = adapter
        .get_attached_algo("ignored", attached("tp"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, tp);
    let other = AttachedRef {
        parent_client_order_id: adapter.client_order_id("someone-else"),
        ..attached("sl")
    };
    assert!(adapter
        .get_attached_algo("ignored", other)
        .await
        .unwrap()
        .is_none());

    // Once fired and gone from realtime, history still finds it.
    fake.set_price(BTC, "69000");
    fake.state().realtime_closed_kept = 0;
    let fired = adapter
        .get_attached_algo("ignored", attached("sl"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fired.state, text("effective"));
    assert_eq!(fired.exchange_algo_id, sl.exchange_algo_id);

    // A trailing leg is refused before anything is sent.
    let sent = fake.state().requests.len();
    let mut trailing = order(&adapter, "e2", OrderSide::Buy, "0.01");
    trailing.attached_algos = Some(vec![VenueAttachedAlgo {
        client_algo_id: Some(adapter.client_algo_id("e2:trail")),
        callback_ratio: Some("0.01".into()),
        ..Default::default()
    }]);
    assert!(matches!(
        adapter.place_order(trailing).await,
        Err(VenueError::Invalid(_))
    ));
    assert_eq!(fake.state().requests.len(), sent);
}

#[tokio::test]
async fn standalone_algo_round_trip() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "long", OrderSide::Buy, "0.01"))
        .await
        .unwrap();

    let sl = stop(&adapter, "long:sl", OrderSide::Sell, "70000", false);
    let sl_link = sl.client_algo_id.clone();
    let sl_id = adapter.place_algo(sl).await.unwrap();
    let body = last_body(&fake, "/v5/order/create");
    assert_eq!(body["orderLinkId"], sl_link.as_str());
    assert_eq!(body["side"], "Sell");
    assert_eq!(body["orderType"], "Market");
    assert_eq!(body["qty"], "0.01");
    assert_eq!(body["triggerPrice"], "70000");
    // A long's stop loss: the price falls to it.
    assert_eq!(body["triggerDirection"], 2);
    assert_eq!(body["triggerBy"], "LastPrice");
    assert_eq!(body["reduceOnly"], true);
    assert_eq!(body["closeOnTrigger"], true);
    assert_eq!(body["positionIdx"], 0);

    let tp = stop(&adapter, "long:tp", OrderSide::Sell, "80000", true);
    let tp_link = tp.client_algo_id.clone();
    adapter.place_algo(tp).await.unwrap();
    assert_eq!(last_body(&fake, "/v5/order/create")["triggerDirection"], 1);

    // A short's: the stop rises, the target falls.
    adapter
        .place_algo(stop(&adapter, "short:sl", OrderSide::Buy, "80000", false))
        .await
        .unwrap();
    assert_eq!(last_body(&fake, "/v5/order/create")["triggerDirection"], 1);
    adapter
        .place_algo(stop(&adapter, "short:tp", OrderSide::Buy, "70000", true))
        .await
        .unwrap();
    assert_eq!(last_body(&fake, "/v5/order/create")["triggerDirection"], 2);

    let looked_up = adapter.get_algo(&sl_link).await.unwrap().unwrap();
    assert_eq!(looked_up.exchange_algo_id, text(&sl_id));
    assert_eq!(looked_up.client_algo_id, text(&sl_link));
    assert_eq!(looked_up.sl_trigger_price, text("70000"));
    assert_eq!(looked_up.sl_order_price, text("-1"));
    assert_eq!(looked_up.tp_trigger_price, None);
    assert_eq!(looked_up.parent_client_order_id, None);
    assert_eq!(looked_up.leg, None);
    assert_eq!(looked_up.state, text("live"));
    let target = adapter.get_algo(&tp_link).await.unwrap().unwrap();
    assert_eq!(target.tp_trigger_price, text("80000"));
    assert_eq!(target.tp_order_price, text("-1"));
    assert_eq!(target.sl_trigger_price, None);

    let pending = adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    assert_eq!(pending.len(), 4);
    assert!(pending.iter().any(|algo| algo == &looked_up));

    adapter
        .cancel_algos(vec![VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: sl_id.clone(),
        }])
        .await
        .unwrap();
    let body = last_body(&fake, "/v5/order/cancel-batch");
    assert_eq!(body["request"][0]["orderId"], sl_id.as_str());
    assert_eq!(
        adapter.get_algo(&sl_link).await.unwrap().unwrap().state,
        text("canceled")
    );
    assert_eq!(
        adapter
            .pending_algos(AlgoKind::Conditional)
            .await
            .unwrap()
            .len(),
        3
    );
    // Already gone (110001) is fine.
    adapter
        .cancel_algos(vec![VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: sl_id,
        }])
        .await
        .unwrap();

    // A trailing algo is refused before anything is sent.
    let sent = fake.state().requests.len();
    let mut trailing = stop(&adapter, "long:trail", OrderSide::Sell, "70000", false);
    trailing.order_type = VenueAlgoOrderType::Trailing;
    trailing.sl_trigger_price = None;
    trailing.sl_order_price = None;
    trailing.callback_ratio = Some("0.01".into());
    assert!(matches!(
        adapter.place_algo(trailing).await,
        Err(VenueError::Invalid(_))
    ));
    assert_eq!(fake.state().requests.len(), sent);
}

#[tokio::test]
async fn a_cancel_without_a_status_is_unknown() {
    // One item answered, one with no status: unknown, never read as cancelled.
    let reply = Ok(HttpReply {
        status: 200,
        body: br#"{"retCode":0,"retMsg":"OK","result":{"list":[{"orderId":"a"},{"orderId":"b"}]},"retExtInfo":{"list":[{"code":0,"msg":"OK"},{"msg":"?"}]},"time":1}"#.to_vec(),
    });
    let adapter = BybitAdapter::new(BybitClient::new(
        BybitEnv::Demo,
        mochi_bybit::fake::credentials(),
        Some(Canned::new(vec![reply])),
    ));
    let items = ["a", "b"]
        .iter()
        .map(|id| VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: (*id).into(),
        })
        .collect();
    assert!(matches!(
        adapter.cancel_algos(items).await,
        Err(VenueError::Unknown(_))
    ));
}

// ---- balance and the connect checks -----------------------------------------------------------

#[tokio::test]
async fn balance_reads_unified_usdt() {
    let (fake, adapter) = setup();
    let balance = adapter.balance().await.unwrap().unwrap();
    assert_eq!(balance.equity, text("10000"));
    assert_eq!(balance.unrealized_pnl, text("0"));
    assert_eq!(balance.available_balance, text("10000"));
    assert_eq!(balance.available_equity, None);
    let asked = paths(&fake);
    assert_eq!(asked[0].0, "/v5/account/wallet-balance");
    assert!(asked[0].1.contains("accountType=UNIFIED") && asked[0].1.contains("coin=USDT"));

    adapter
        .place_order(order(&adapter, "long", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    fake.set_price(BTC, "76000");
    let balance = adapter.balance().await.unwrap().unwrap();
    // Wallet 10000 - 0.4125 fee; UPL (76000 - 75000) * 0.01; IM 750 / 10.
    assert_eq!(balance.equity, text("10009.5875"));
    assert_eq!(balance.unrealized_pnl, text("10"));
    // Isolated margin: the wallet less margin held, unrealised profit not counted.
    assert_eq!(balance.available_balance, text("9924.5875"));

    let positions = adapter.positions().await.unwrap();
    assert_eq!(positions.len(), 1);
    let position = &positions[0];
    assert_eq!(position.symbol, text(BTC));
    assert_eq!(position.size, text("0.01"));
    assert_eq!(position.entry_price, text("75000"));
    assert_eq!(position.mark_price, text("76000"));
    assert_eq!(position.margin, text("75"));
    assert_eq!(position.unrealized_pnl, text("10"));
    assert_eq!(position.margin_mode, text("isolated"));
    assert_eq!(position.position_side, text("net"));
    assert_eq!(position.trade_id, text("1"));
    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(position.updated_ms, fills[0].fill_ms);

    // A short is negative in one-way mode.
    adapter
        .place_order(order(&adapter, "flat", OrderSide::Sell, "0.01"))
        .await
        .unwrap();
    adapter
        .place_order(order(&adapter, "short", OrderSide::Sell, "0.02"))
        .await
        .unwrap();
    let positions = adapter.positions().await.unwrap();
    assert_eq!(positions[0].size, text("-0.02"));
    assert_eq!(positions[0].trade_id, text("3"));
}

#[tokio::test]
async fn query_api_permissions() {
    let (fake, adapter) = setup();
    let config = adapter.account_config().await.unwrap();
    assert_eq!(config.uid.as_deref(), Some("1001"));
    assert_eq!(config.master_uid, None);
    assert!(config.can_trade);
    assert!(!config.can_withdraw);
    assert!(!config.can_transfer);
    assert!(config.one_way_mode);
    assert!(config.account_mode_ok);
    assert_eq!(config.account_mode_issue, None);

    fake.state().withdraw = true;
    assert!(adapter.account_config().await.unwrap().can_withdraw);
    fake.state().withdraw = false;
    fake.state().transfer = true;
    let config = adapter.account_config().await.unwrap();
    assert!(config.can_transfer && !config.can_withdraw);
    fake.state().transfer = false;

    fake.state().read_only = true;
    assert!(!adapter.account_config().await.unwrap().can_trade);
    fake.state().read_only = false;
    fake.state().can_trade = false;
    assert!(!adapter.account_config().await.unwrap().can_trade);
    fake.state().can_trade = true;

    fake.state().parent_uid = "777".into();
    assert_eq!(
        adapter
            .account_config()
            .await
            .unwrap()
            .master_uid
            .as_deref(),
        Some("777")
    );
}

#[tokio::test]
async fn classic_account_refused_issue() {
    let (fake, adapter) = setup();
    fake.state().uta_status = 1;
    let config = adapter.account_config().await.unwrap();
    assert!(!config.account_mode_ok);
    assert_eq!(
        config.account_mode_issue,
        Some(AccountModeIssue::NotUnified)
    );
    for status in [3, 4, 6] {
        fake.state().uta_status = status;
        let config = adapter.account_config().await.unwrap();
        assert!(config.account_mode_ok);
        assert_eq!(config.account_mode_issue, None);
    }
}

#[tokio::test]
async fn cross_margin_issue() {
    let (fake, adapter) = setup();
    for mode in ["REGULAR_MARGIN", "PORTFOLIO_MARGIN"] {
        fake.state().margin_mode = mode.into();
        let config = adapter.account_config().await.unwrap();
        assert!(!config.account_mode_ok);
        assert_eq!(
            config.account_mode_issue,
            Some(AccountModeIssue::NotIsolatedMargin)
        );
    }
}

#[tokio::test]
async fn hedge_mode_detected() {
    let (fake, adapter) = setup();
    assert!(adapter.account_config().await.unwrap().one_way_mode);
    // One-way is read from the default pairs' positions and from every open position.
    let asked = paths(&fake);
    assert!(asked
        .iter()
        .any(|(path, query)| path == "/v5/position/list" && query.contains("symbol=BTCUSDT")));
    assert!(asked
        .iter()
        .any(|(path, query)| path == "/v5/position/list" && query.contains("settleCoin=USDT")));

    fake.state().hedge_mode = true;
    assert!(!adapter.account_config().await.unwrap().one_way_mode);
}

/// A key restricted to some symbols is refused (`10029`) the pairs outside its whitelist. Those
/// say nothing about the position mode, so the pairs that read decide; a contract outside the
/// whitelist is read unsigned, as the public data it is.
#[tokio::test]
async fn a_symbol_whitelisted_key_connects() {
    let (fake, adapter) = setup();
    fake.state().symbol_whitelist = Some(vec![BTC.to_string()]);
    assert!(adapter.account_config().await.unwrap().one_way_mode);
    let contract = adapter.contract("ETHUSDT").await.unwrap();
    assert_eq!(contract.lot_size, "0.01");
    let unsigned = fake
        .state()
        .requests
        .iter()
        .filter(|request| request.path == "/v5/market/instruments-info")
        .count();
    assert_eq!(unsigned, 2, "the signed read, then the unsigned one");

    // Hedge mode on the pairs that read still refuses.
    fake.state().hedge_mode = true;
    assert!(!adapter.account_config().await.unwrap().one_way_mode);

    // No pair reads and no position is open: nothing shows one-way, so it is not.
    fake.state().hedge_mode = false;
    fake.state().symbol_whitelist = Some(Vec::new());
    assert!(!adapter.account_config().await.unwrap().one_way_mode);
}

// ---- canned answers ---------------------------------------------------------------------------

struct Canned {
    replies: Mutex<VecDeque<Result<HttpReply, String>>>,
    seen: Mutex<Vec<String>>,
}

impl Canned {
    fn new(replies: Vec<Result<HttpReply, String>>) -> Arc<Self> {
        Arc::new(Canned {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
        })
    }
}

impl Transport for Canned {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        self.seen.lock().unwrap().push(request.url.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a canned reply is left");
        Box::pin(async move { reply })
    }
}

fn execution_row(time: i64, seq: i64) -> Value {
    serde_json::json!({
        "symbol": BTC, "orderId": format!("o{time}-{seq}"), "orderLinkId": "", "side": "Buy",
        "execQty": "0.001", "execType": "Trade", "execTime": time.to_string(),
        "closedSize": "0", "seq": seq,
    })
}

fn list_reply(rows: &[Value], cursor: &str) -> Result<HttpReply, String> {
    let body = serde_json::json!({
        "retCode": 0, "retMsg": "OK",
        "result": { "list": rows, "nextPageCursor": cursor },
        "retExtInfo": {}, "time": 1,
    });
    Ok(HttpReply {
        status: 200,
        body: body.to_string().into_bytes(),
    })
}

fn ok_reply(result: Value) -> Result<HttpReply, String> {
    let body = serde_json::json!({
        "retCode": 0, "retMsg": "OK", "result": result, "retExtInfo": {}, "time": 1,
    });
    Ok(HttpReply {
        status: 200,
        body: body.to_string().into_bytes(),
    })
}

fn refused_reply(code: i64) -> Result<HttpReply, String> {
    let body = serde_json::json!({
        "retCode": code, "retMsg": "refused", "result": {}, "retExtInfo": {}, "time": 1,
    });
    Ok(HttpReply {
        status: 200,
        body: body.to_string().into_bytes(),
    })
}

fn canned_adapter(replies: Vec<Result<HttpReply, String>>) -> BybitAdapter {
    BybitAdapter::new(BybitClient::new(
        BybitEnv::Demo,
        mochi_bybit::fake::credentials(),
        Some(Canned::new(replies)),
    ))
}

fn key_and_account() -> Vec<Result<HttpReply, String>> {
    vec![
        ok_reply(serde_json::json!({
            "readOnly": 0, "permissions": {"ContractTrade": ["Order", "Position"]},
            "userID": 1, "parentUid": "0",
        })),
        ok_reply(serde_json::json!({ "unifiedMarginStatus": 5, "marginMode": "ISOLATED_MARGIN" })),
    ]
}

#[tokio::test]
async fn a_success_without_a_list_is_unknown_not_absent() {
    let adapter = canned_adapter(vec![ok_reply(serde_json::json!({}))]);
    assert!(matches!(
        adapter.get_order(BTC, "abc").await,
        Err(VenueError::Unknown(_))
    ));
    let adapter = canned_adapter(vec![ok_reply(serde_json::json!({ "list": "no" }))]);
    assert!(matches!(
        adapter.positions().await,
        Err(VenueError::Unknown(_))
    ));
    let adapter = canned_adapter(vec![ok_reply(serde_json::json!({}))]);
    assert!(matches!(
        adapter.get_algo("abc").await,
        Err(VenueError::Unknown(_))
    ));
    let adapter = canned_adapter(vec![ok_reply(serde_json::json!({}))]);
    assert!(matches!(
        adapter.balance().await,
        Err(VenueError::Unknown(_))
    ));
}

#[tokio::test]
async fn account_config_skips_only_unlisted_pairs() {
    // A rate limit on a pair's position read is an error, not a skipped pair.
    let mut replies = key_and_account();
    replies.push(refused_reply(10006));
    let adapter = canned_adapter(replies);
    assert!(adapter.account_config().await.is_err());

    // An unlisted pair (10001) is skipped; a row whose positionIdx does not read is not one-way.
    let row = |idx: Value| serde_json::json!({ "list": [{ "symbol": BTC, "positionIdx": idx }] });
    let mut replies = key_and_account();
    replies.push(ok_reply(row(serde_json::json!(0))));
    replies.push(refused_reply(10001));
    replies.push(ok_reply(
        serde_json::json!({ "list": [{ "symbol": "BNBUSDT" }] }),
    ));
    for _ in 3..mochi_domain::DEFAULT_SYMBOLS.len() {
        replies.push(ok_reply(row(serde_json::json!(0))));
    }
    replies.push(ok_reply(
        serde_json::json!({ "list": [], "nextPageCursor": "" }),
    ));
    let adapter = canned_adapter(replies);
    assert!(!adapter.account_config().await.unwrap().one_way_mode);

    let mut replies = key_and_account();
    replies.push(ok_reply(row(serde_json::json!(0))));
    replies.push(refused_reply(10001));
    for _ in 2..mochi_domain::DEFAULT_SYMBOLS.len() {
        replies.push(ok_reply(row(serde_json::json!("0"))));
    }
    replies.push(ok_reply(
        serde_json::json!({ "list": [], "nextPageCursor": "" }),
    ));
    let adapter = canned_adapter(replies);
    assert!(adapter.account_config().await.unwrap().one_way_mode);
}

#[tokio::test]
async fn a_fill_without_closed_size_has_no_sub_type() {
    let rows = vec![serde_json::json!({
        "symbol": BTC, "orderId": "o1", "orderLinkId": "", "side": "Buy", "execQty": "0.01",
        "execType": "Trade", "execTime": "1000", "seq": 1,
    })];
    let adapter = canned_adapter(vec![list_reply(&rows, "")]);
    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].sub_type, None);
}

/// Bybit's documented opening fill writes `closedSize` as `""`: an opening fill, not an unknown
/// one. Only a value that does not read leaves the type out.
#[tokio::test]
async fn an_empty_closed_size_is_an_opening_fill() {
    let fill = |side: &str, closed: &str, seq: i64| {
        serde_json::json!({
            "symbol": BTC, "orderId": format!("o{seq}"), "orderLinkId": "", "side": side,
            "execQty": "0.01", "execType": "Trade", "execTime": "1000", "seq": seq,
            "closedSize": closed,
        })
    };
    let rows = vec![
        fill("Buy", "", 3),
        fill("Sell", "", 2),
        fill("Sell", "not a number", 1),
    ];
    let adapter = canned_adapter(vec![list_reply(&rows, "")]);
    let fills = adapter.recent_fills(BTC).await.unwrap();
    let sub_types: Vec<Option<VenueField>> =
        fills.iter().map(|fill| fill.sub_type.clone()).collect();
    assert_eq!(sub_types, vec![text("3"), text("4"), None]);
}

/// A `closedSize` sent as null is no evidence: it must not read as an opening fill.
#[tokio::test]
async fn a_null_closed_size_has_no_sub_type() {
    let rows = vec![serde_json::json!({
        "symbol": BTC, "orderId": "o1", "orderLinkId": "", "side": "Sell", "execQty": "0.01",
        "execType": "Trade", "execTime": "1000", "seq": 1, "closedSize": null,
    })];
    let adapter = canned_adapter(vec![list_reply(&rows, "")]);
    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].sub_type, None);
}

#[tokio::test]
async fn closing_order_reports_gross_realized_pnl() {
    let (fake, adapter) = setup();
    let entry = order(&adapter, "open", OrderSide::Buy, "0.01");
    let entry_link = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    fake.set_price(BTC, "76000");
    let exit = VenuePlaceOrder {
        reduce_only: Some(true),
        ..order(&adapter, "close", OrderSide::Sell, "0.01")
    };
    let exit_link = exit.client_order_id.clone();
    adapter.place_order(exit).await.unwrap();

    // Opening closed nothing: no PnL.
    let opened = adapter.get_order(BTC, &entry_link).await.unwrap().unwrap();
    assert_eq!(opened.realized_pnl, None);
    // (76000 - 75000) * 0.01, before fees: closedPnl + openFee + closeFee.
    let closed = adapter.get_order(BTC, &exit_link).await.unwrap().unwrap();
    assert_eq!(closed.realized_pnl, text("10"));
    let asked = paths(&fake);
    assert!(asked
        .iter()
        .any(|(path, query)| path == "/v5/position/closed-pnl" && query.contains("startTime=")));
}

/// A stop or take profit whose trigger the price has already passed is refused by Bybit, not
/// fired, and the refusal says so: the engine then waits for a fresh quote.
#[tokio::test]
async fn a_trigger_already_passed_is_refused() {
    let (fake, adapter) = setup();
    fake.set_price(BTC, "75000");
    for (local, trigger, take_profit, code) in [
        ("sl-past", "76000", false, "110093"),
        ("tp-past", "74000", true, "110092"),
    ] {
        let algo = stop(&adapter, local, OrderSide::Sell, trigger, take_profit);
        match adapter.place_algo(algo).await.unwrap_err() {
            VenueError::Rejection {
                code: got, kind, ..
            } => {
                assert_eq!(got, code);
                assert_eq!(
                    kind,
                    Some(mochi_exchange::venue::RejectKind::TriggerWouldFireNow)
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(fake.order_status(&adapter.client_algo_id(local)).is_none());
    }
}
