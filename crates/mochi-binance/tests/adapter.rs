//! `BinanceAdapter` against the fake Binance: every mapping of rulings 1-11 into the vocabulary the
//! engine reads (docs/PLUGIN_PROTOCOL.md, "Values the core reads"). Nothing here contacts Binance.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use mochi_binance::fake::{self, FakeBinance};
use mochi_binance::*;
use mochi_domain::OrderSide;
use mochi_exchange::venue::{
    AccountModeIssue, AlgoKind, RejectKind, VenueAdapter, VenueAlgoOrderType, VenueAttachedAlgo,
    VenueCancelAlgo, VenueError, VenueField, VenueMarginMode, VenueOrderType, VenuePlaceAlgo,
    VenuePlaceOrder,
};

const BTC: &str = "BTCUSDT";
const ETH: &str = "ETHUSDT";
const SOL: &str = "SOLUSDT";
const DAY_MS: i64 = 86_400_000;

fn setup() -> (Arc<FakeBinance>, BinanceAdapter) {
    let fake = FakeBinance::new();
    let adapter = BinanceAdapter::new(fake.client());
    (fake, adapter)
}

fn live(fake: &Arc<FakeBinance>) -> BinanceAdapter {
    BinanceAdapter::new(BinanceClient::new(
        BinanceEnv::Live,
        fake::credentials(),
        Some(fake.transport()),
    ))
}

fn text(value: &str) -> Option<VenueField> {
    Some(VenueField::Text(value.into()))
}

fn strict_text(field: &Option<VenueField>) -> &str {
    match field {
        Some(VenueField::Text(text)) => text,
        other => panic!("expected a string field, got {other:?}"),
    }
}

fn market(
    adapter: &BinanceAdapter,
    symbol: &str,
    local: &str,
    side: OrderSide,
    size: &str,
) -> VenuePlaceOrder {
    VenuePlaceOrder {
        symbol: symbol.into(),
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

fn order(adapter: &BinanceAdapter, local: &str, side: OrderSide, size: &str) -> VenuePlaceOrder {
    market(adapter, BTC, local, side, size)
}

fn closing(adapter: &BinanceAdapter, local: &str, side: OrderSide, size: &str) -> VenuePlaceOrder {
    VenuePlaceOrder {
        reduce_only: Some(true),
        ..order(adapter, local, side, size)
    }
}

fn limit(
    adapter: &BinanceAdapter,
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

fn stop(
    adapter: &BinanceAdapter,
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

fn trailing(
    adapter: &BinanceAdapter,
    local: &str,
    ratio: &str,
    activation: Option<&str>,
) -> VenuePlaceAlgo {
    VenuePlaceAlgo {
        order_type: VenueAlgoOrderType::Trailing,
        sl_trigger_price: None,
        sl_order_price: None,
        callback_ratio: Some(ratio.into()),
        activation_price: activation.map(str::to_string),
        ..stop(adapter, local, OrderSide::Sell, "0", false)
    }
}

/// How many requests of `method` reached `path`.
fn sent(fake: &FakeBinance, method: &str, path: &str) -> usize {
    fake.state()
        .requests
        .iter()
        .filter(|request| request.method == method && request.path == path)
        .count()
}

fn last_body(fake: &FakeBinance, path: &str) -> String {
    fake.state()
        .requests
        .iter()
        .rev()
        .find(|request| request.method == "POST" && request.path == path)
        .expect("the request was sent")
        .body
        .clone()
}

fn rejection_code(error: VenueError) -> String {
    match error {
        VenueError::Rejection { code, .. } => code,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

// ---- identity ---------------------------------------------------------------------------------

#[tokio::test]
async fn identity_and_capabilities() {
    let (_fake, adapter) = setup();
    assert_eq!(adapter.name(), "Binance");
    let capabilities = adapter.capabilities();
    assert!(!capabilities.attached_protection);
    assert!(capabilities.replaces_lost_stops);
    assert!(capabilities.attached_algo_ids);
    assert!(capabilities.native_protection.stop_loss);
    assert!(capabilities.native_protection.take_profit);
    assert!(capabilities.native_protection.trailing);
    assert!(!capabilities.native_protection.trailing_spread);
    assert!(capabilities.key_permissions);
    assert!(capabilities.demo);
    assert_eq!(capabilities.client_order_lookup_window_secs, None);
    assert_eq!(adapter.instrument_id(BTC), BTC);

    // Client ids fit Binance's 36 characters of `[.A-Z:/a-z0-9_-]`, and an order never shares
    // one with its algo.
    let order_id = adapter.client_order_id("ord_1:local/id");
    let algo_id = adapter.client_algo_id("ord_1:local/id");
    for id in [&order_id, &algo_id] {
        assert!(!id.is_empty() && id.len() <= 36, "{id}");
        assert!(id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".:/_-".contains(c)));
    }
    assert_ne!(order_id, algo_id);
    assert_eq!(order_id, adapter.client_order_id("ord_1:local/id"));
}

#[tokio::test]
async fn attached_algos_are_refused() {
    let (fake, adapter) = setup();
    let mut entry = order(&adapter, "e", OrderSide::Buy, "0.01");
    entry.attached_algos = Some(vec![VenueAttachedAlgo {
        client_algo_id: Some(adapter.client_algo_id("e:sl")),
        sl_trigger_price: Some("70000".into()),
        sl_order_price: Some("-1".into()),
        ..Default::default()
    }]);
    assert!(matches!(
        adapter.place_order(entry).await,
        Err(VenueError::Invalid(_))
    ));
    assert_eq!(sent(&fake, "POST", "/fapi/v1/order"), 0);
}

// ---- ruling 5: states -------------------------------------------------------------------------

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
    assert_eq!(live.trade_id, None);

    fake.fill_resting(&link, "0.004");
    let partial = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(partial.state, text("partially_filled"));
    assert_eq!(partial.filled_size, text("0.004"));
    assert_eq!(partial.average_price, text("70000"));
    // Maker fee 70000 * 0.004 * 0.0002.
    assert_eq!(partial.fee, text("0.056"));

    adapter.cancel_order(BTC, &link).await.unwrap();
    let canceled = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(canceled.state, text("canceled"));
    // executedQty is kept on a cancel: a cancelled order may have filled in part.
    assert_eq!(canceled.filled_size, text("0.004"));
    // A second cancel: Binance's -2011 on a cancel is a not-found rejection.
    match adapter.cancel_order(BTC, &link).await {
        Err(VenueError::Rejection { kind, display, .. }) => {
            assert_eq!(kind, Some(RejectKind::NotFound));
            assert!(display.starts_with("Binance -2011: "), "{display}");
        }
        other => panic!("expected a not-found rejection, got {other:?}"),
    }

    let entry = order(&adapter, "mkt", OrderSide::Buy, "0.01");
    let entry_link = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    let filled = adapter.get_order(BTC, &entry_link).await.unwrap().unwrap();
    assert_eq!(filled.state, text("filled"));
    assert_eq!(filled.filled_size, text("0.01"));
    assert_eq!(filled.average_price, text("75000"));
    // Taker fee 75000 * 0.01 * 0.0005; an opening fill realises nothing.
    assert_eq!(filled.fee, text("0.375"));
    assert_eq!(filled.realized_pnl, text("0"));
    assert!(strict_text(&filled.trade_id).parse::<i64>().unwrap() > 0);
    assert!(strict_text(&filled.fill_ms).parse::<i64>().unwrap() > 0);

    // A reduce-only order larger than the position fills what it can and expires: canceled,
    // with what it filled kept.
    fake.set_price(BTC, "76000");
    let close = closing(&adapter, "close", OrderSide::Sell, "0.05");
    let close_link = close.client_order_id.clone();
    adapter.place_order(close).await.unwrap();
    assert_eq!(fake.order_status(&close_link).as_deref(), Some("EXPIRED"));
    let expired = adapter.get_order(BTC, &close_link).await.unwrap().unwrap();
    assert_eq!(expired.state, text("canceled"));
    assert_eq!(expired.filled_size, text("0.014"));
    // Realised on 0.004 bought at 70000 and 0.01 at 75000, sold at 76000: 24 + 10. The fake
    // averages the entry with a repeating decimal, so compare to 6 places.
    let realized = mochi_decimal::Dec::parse(strict_text(&expired.realized_pnl)).unwrap();
    assert_eq!(realized.to_fixed_dp(6), "34.000000");
}

#[tokio::test]
async fn algo_states_map() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e1", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let sl = stop(&adapter, "s1", OrderSide::Sell, "70000", false);
    let sl_id = sl.client_algo_id.clone();
    adapter.place_algo(sl).await.unwrap();
    let tp = stop(&adapter, "t1", OrderSide::Sell, "80000", true);
    let tp_id = tp.client_algo_id.clone();
    adapter.place_algo(tp).await.unwrap();
    let waiting = adapter.get_algo(&sl_id).await.unwrap().unwrap();
    assert_eq!(waiting.state, text("live"));
    assert_eq!(waiting.order_type, text("conditional"));
    assert_eq!(waiting.sl_trigger_price, text("70000"));
    assert_eq!(waiting.sl_order_price, text("-1"));
    let target = adapter.get_algo(&tp_id).await.unwrap().unwrap();
    assert_eq!(target.tp_trigger_price, text("80000"));
    assert_eq!(target.tp_order_price, text("-1"));

    // The stop fires and places its market order: FINISHED, effective. The take profit then
    // finds nothing to reduce when it fires: FINISHED too, still effective (not alive).
    fake.set_price(BTC, "69000");
    assert_eq!(fake.algo_status(&sl_id).as_deref(), Some("FINISHED"));
    let fired = adapter.get_algo(&sl_id).await.unwrap().unwrap();
    assert_eq!(fired.state, text("effective"));
    fake.set_price(BTC, "81000");
    let spent = adapter.get_algo(&tp_id).await.unwrap().unwrap();
    assert_eq!(spent.state, text("effective"));

    // A cancelled one is canceled.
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

// ---- ruling 6: fills and ids ------------------------------------------------------------------

#[tokio::test]
async fn fill_sub_types() {
    let (fake, adapter) = setup();
    // Each step moves the price, so a fill that closes something realises a profit or loss.
    let steps: [(&str, &str, OrderSide, bool, &str); 6] = [
        ("75000", "open-long", OrderSide::Buy, false, "0.01"),
        ("76000", "close-long", OrderSide::Sell, true, "0.01"),
        ("76000", "open-short", OrderSide::Sell, false, "0.01"),
        ("75500", "close-short", OrderSide::Buy, true, "0.01"),
        ("75500", "open-short-2", OrderSide::Sell, false, "0.01"),
        // Not reduce-only, and it closes the short at a loss and opens a long: Binance has no
        // closed size, so it carries no sub type.
        ("76500", "flip", OrderSide::Buy, false, "0.02"),
    ];
    for (price, local, side, reduce_only, size) in steps {
        fake.set_price(BTC, price);
        let mut body = order(&adapter, local, side, size);
        body.reduce_only = reduce_only.then_some(true);
        adapter.place_order(body).await.unwrap();
    }
    // A trade made outside MochiPrep (on Binance's site) is not ours: no evidence either way.
    fake.cross_position(ETH, "BUY", "0.1");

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

    let external = adapter.recent_fills(ETH).await.unwrap();
    assert_eq!(external.len(), 1);
    assert_eq!(external[0].sub_type, None);
    assert!(strict_text(&external[0].client_order_id).starts_with("web_"));
}

#[tokio::test]
async fn trade_and_bill_ids() {
    let (_fake, adapter) = setup();
    let entry = order(&adapter, "e", OrderSide::Buy, "0.01");
    let link = entry.client_order_id.clone();
    let order_id = adapter.place_order(entry).await.unwrap();
    adapter
        .place_order(closing(&adapter, "x", OrderSide::Sell, "0.01"))
        .await
        .unwrap();

    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(fills.len(), 2);
    let ids: Vec<i64> = fills
        .iter()
        .map(|fill| strict_text(&fill.trade_id).parse().unwrap())
        .collect();
    assert!(ids.iter().all(|id| *id > 0));
    assert!(ids[0] > ids[1], "newest first: {ids:?}");

    // The order's last trade and its time, as an order lookup reports them.
    let looked_up = adapter.get_order(BTC, &link).await.unwrap().unwrap();
    assert_eq!(looked_up.trade_id, fills[1].trade_id);
    assert_eq!(looked_up.fill_ms, fills[1].fill_ms);

    let bills = adapter.execution_history(None).await.unwrap();
    assert_eq!(bills.len(), 2);
    for (bill, fill) in bills.iter().zip(&fills) {
        let time: u64 = strict_text(&fill.fill_ms).parse().unwrap();
        let id: u64 = strict_text(&fill.trade_id).parse().unwrap();
        assert_eq!(bill.bill_id, text(&(time * 1000 + id % 1000).to_string()));
        assert_eq!(bill.trade_id, fill.trade_id);
        assert_eq!(bill.fill_ms, fill.fill_ms);
        assert_eq!(bill.position_side, text("net"));
        assert_eq!(bill.symbol, text(BTC));
    }
    assert_eq!(bills[1].exchange_order_id, text(&order_id));
    assert_eq!(bills[1].side, text("buy"));
    assert_eq!(bills[0].side, text("sell"));
}

#[tokio::test]
async fn liquidation_trade_ids_negative() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e1", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    fake.liquidate(BTC);
    adapter
        .place_order(order(&adapter, "e2", OrderSide::Sell, "0.01"))
        .await
        .unwrap();
    fake.auto_deleverage(BTC);

    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(fills.len(), 4);
    let ids: Vec<i64> = fills
        .iter()
        .map(|fill| strict_text(&fill.trade_id).parse().unwrap())
        .collect();
    // Newest first: ADL close, our short, the liquidation, our long.
    assert!(
        ids[0] < 0 && ids[1] > 0 && ids[2] < 0 && ids[3] > 0,
        "{ids:?}"
    );
    assert_eq!(fills[0].client_order_id, text("adl_autoclose"));
    assert!(strict_text(&fills[2].client_order_id).starts_with("autoclose-"));
    // Both close a position: Binance marks them reduce-only.
    assert_eq!(fills[0].sub_type, text("6"));
    assert_eq!(fills[2].sub_type, text("5"));

    // Each order's client id is read once per order id and then kept: a second read of the same
    // fills asks for no order again.
    let lookups = sent(&fake, "GET", "/fapi/v1/order");
    let again = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(again, fills);
    assert_eq!(sent(&fake, "GET", "/fapi/v1/order"), lookups);

    let bills = adapter.execution_history(None).await.unwrap();
    let bill_ids: Vec<&Option<VenueField>> = bills.iter().map(|bill| &bill.trade_id).collect();
    let fill_ids: Vec<&Option<VenueField>> = fills.iter().map(|fill| &fill.trade_id).collect();
    assert_eq!(bill_ids, fill_ids);
}

// ---- ruling 6: history ------------------------------------------------------------------------

#[tokio::test]
async fn execution_history_spans_symbols_and_descends() {
    let (fake, adapter) = setup();
    {
        let mut state = fake.state();
        state.add_symbol("XYZUSDT", "0.01", "1", "1");
        state.add_symbol("ABCUSDT", "0.01", "1", "1");
    }
    // Older than the 7 days one userTrades window covers: a pair outside the default pairs that
    // MochiPrep traded, and one with only a position opened elsewhere.
    adapter
        .place_order(order(&adapter, "old", OrderSide::Buy, "0.001"))
        .await
        .unwrap();
    adapter
        .place_order(market(&adapter, "XYZUSDT", "xyz", OrderSide::Buy, "1"))
        .await
        .unwrap();
    fake.cross_position("ABCUSDT", "BUY", "1");
    fake.advance_time(8 * DAY_MS);
    adapter.client().sync_time().await.unwrap();

    for n in 0..105 {
        let (symbol, size) = [(BTC, "0.001"), (ETH, "0.01"), (SOL, "1")][n % 3];
        let side = if (n / 3) % 2 == 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        adapter
            .place_order(market(&adapter, symbol, &format!("n{n}"), side, size))
            .await
            .unwrap();
    }

    let first = adapter.execution_history(None).await.unwrap();
    assert_eq!(first.len(), adapter.execution_history_page());
    assert_eq!(first.len(), 100);
    let ids = |page: &[mochi_exchange::venue::VenueBill]| -> Vec<u64> {
        page.iter()
            .map(|bill| strict_text(&bill.bill_id).parse().unwrap())
            .collect()
    };
    let first_ids = ids(&first);
    assert!(first_ids.windows(2).all(|pair| pair[0] > pair[1]));
    let symbols: std::collections::BTreeSet<&str> =
        first.iter().map(|bill| strict_text(&bill.symbol)).collect();
    assert_eq!(symbols.len(), 3, "{symbols:?}");

    let after = *first_ids.last().unwrap();
    let second = adapter.execution_history(Some(after)).await.unwrap();
    let second_ids = ids(&second);
    assert_eq!(second.len(), 8);
    assert!(second_ids.iter().all(|id| *id < after));
    assert!(second_ids.windows(2).all(|pair| pair[0] > pair[1]));
    let old: Vec<&str> = second[5..]
        .iter()
        .map(|bill| strict_text(&bill.symbol))
        .collect();
    let mut old_sorted = old.clone();
    old_sorted.sort_unstable();
    assert_eq!(old_sorted, vec!["ABCUSDT", BTC, "XYZUSDT"]);

    let last = *second_ids.last().unwrap();
    assert!(adapter
        .execution_history(Some(last))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn positions_history_is_empty() {
    let (_fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    adapter
        .place_order(closing(&adapter, "x", OrderSide::Sell, "0.01"))
        .await
        .unwrap();
    assert!(adapter.positions_history(None).await.unwrap().is_empty());
    assert!(adapter
        .positions_history(Some(i64::MAX))
        .await
        .unwrap()
        .is_empty());
}

// ---- ruling 8: lookups ------------------------------------------------------------------------

#[tokio::test]
async fn get_order_not_found_is_none() {
    let (fake, adapter) = setup();
    let unknown = adapter.client_order_id("never-sent");
    assert_eq!(adapter.get_order(BTC, &unknown).await.unwrap(), None);

    // Binance forgets a cancelled order without fills after 3 days: "does not exist", safe.
    let resting = limit(&adapter, "rest", OrderSide::Buy, "0.01", "70000");
    let link = resting.client_order_id.clone();
    adapter.place_order(resting).await.unwrap();
    adapter.cancel_order(BTC, &link).await.unwrap();
    assert!(adapter.get_order(BTC, &link).await.unwrap().is_some());
    fake.advance_time(4 * DAY_MS);
    adapter.client().sync_time().await.unwrap();
    assert_eq!(adapter.get_order(BTC, &link).await.unwrap(), None);

    // Any other failure is an error, never "does not exist".
    fake.state().next_read_fault = Some(fake::Fault::Http5xx);
    assert!(matches!(
        adapter.get_order(BTC, &unknown).await,
        Err(VenueError::Unknown(_))
    ));
}

#[tokio::test]
async fn algo_round_trip_by_client_id() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let sl = stop(&adapter, "e:sl", OrderSide::Sell, "70000", false);
    let client_id = sl.client_algo_id.clone();
    let algo_id = adapter.place_algo(sl).await.unwrap();

    let body = last_body(&fake, "/fapi/v1/algoOrder");
    for part in [
        "algoType=CONDITIONAL",
        "type=STOP_MARKET",
        "side=SELL",
        "quantity=0.01",
        "triggerPrice=70000",
        "workingType=CONTRACT_PRICE",
        "reduceOnly=true",
    ] {
        assert!(body.contains(part), "{part} in {body}");
    }
    assert!(body.contains(&format!("clientAlgoId={client_id}")));
    assert!(!body.contains("closePosition") && !body.contains("priceProtect"));

    let found = adapter.get_algo(&client_id).await.unwrap().unwrap();
    assert_eq!(found.exchange_algo_id, text(&algo_id));
    assert_eq!(found.client_algo_id, text(&client_id));
    assert_eq!(found.symbol, text(BTC));
    assert_eq!(found.size, text("0.01"));

    let pending = adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].client_algo_id, text(&client_id));
    assert!(adapter
        .pending_algos(AlgoKind::Trailing)
        .await
        .unwrap()
        .is_empty());
    assert!(adapter
        .pending_algos(AlgoKind::Oco)
        .await
        .unwrap()
        .is_empty());

    let cancel = || {
        vec![VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: algo_id.clone(),
        }]
    };
    adapter.cancel_algos(cancel()).await.unwrap();
    assert_eq!(fake.algo_status(&client_id).as_deref(), Some("CANCELED"));
    // Already gone: nothing left to cancel, which is what was asked.
    adapter.cancel_algos(cancel()).await.unwrap();
    assert!(adapter
        .pending_algos(AlgoKind::Conditional)
        .await
        .unwrap()
        .is_empty());

    // An algo Binance does not know is a not-found rejection, as the trait asks.
    match adapter.get_algo(&adapter.client_algo_id("nope")).await {
        Err(VenueError::Rejection { kind, .. }) => assert_eq!(kind, Some(RejectKind::NotFound)),
        other => panic!("expected a not-found rejection, got {other:?}"),
    }

    // A take profit is TAKE_PROFIT_MARKET.
    adapter
        .place_algo(stop(&adapter, "e:tp", OrderSide::Sell, "80000", true))
        .await
        .unwrap();
    assert!(last_body(&fake, "/fapi/v1/algoOrder").contains("type=TAKE_PROFIT_MARKET"));
}

// ---- ruling 4: trailing stops -----------------------------------------------------------------

#[tokio::test]
async fn trailing_ratio_to_percent() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let trail = trailing(&adapter, "e:trail", "0.015", Some("76000"));
    let client_id = trail.client_algo_id.clone();
    adapter.place_algo(trail).await.unwrap();
    let body = last_body(&fake, "/fapi/v1/algoOrder");
    for part in [
        "type=TRAILING_STOP_MARKET",
        "callbackRate=1.5",
        "activatePrice=76000",
        "reduceOnly=true",
    ] {
        assert!(body.contains(part), "{part} in {body}");
    }
    assert!(!body.contains("triggerPrice"));

    let pending = adapter.pending_algos(AlgoKind::Trailing).await.unwrap();
    assert_eq!(pending.len(), 1);
    let algo = &pending[0];
    assert_eq!(algo.client_algo_id, text(&client_id));
    assert_eq!(algo.order_type, text("move_order_stop"));
    assert_eq!(algo.callback_ratio, text("0.015"));
    assert_eq!(algo.activation_price, text("76000"));
    assert_eq!(algo.callback_spread, None);
    assert_eq!(algo.state, text("live"));
    assert!(adapter
        .pending_algos(AlgoKind::Conditional)
        .await
        .unwrap()
        .is_empty());

    // Without an activation price it trails at once; the maximum of 20% is allowed.
    adapter
        .place_algo(trailing(&adapter, "e:trail2", "0.2", None))
        .await
        .unwrap();
    let body = last_body(&fake, "/fapi/v1/algoOrder");
    assert!(body.contains("callbackRate=20") && !body.contains("activatePrice"));
}

#[tokio::test]
async fn trailing_rate_out_of_range_invalid() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    // Binance documents 0.1% to 20%: a ratio of 0.0005 (0.05%) is below it.
    for (n, ratio) in [
        "0.25",
        "0.2000001",
        "0.0009",
        "0.0005",
        "0",
        "-0.01",
        "abc",
        "",
    ]
    .iter()
    .enumerate()
    {
        let result = adapter
            .place_algo(trailing(&adapter, &format!("t{n}"), ratio, None))
            .await;
        assert!(
            matches!(result, Err(VenueError::Invalid(_))),
            "{ratio}: {result:?}"
        );
    }
    // A spread (price distance) cannot be expressed on Binance.
    let mut spread = trailing(&adapter, "spread", "0.01", None);
    spread.callback_ratio = None;
    spread.callback_spread = Some("100".into());
    assert!(matches!(
        adapter.place_algo(spread).await,
        Err(VenueError::Invalid(_))
    ));
    // A protective algo only closes.
    let mut opening = stop(&adapter, "open", OrderSide::Sell, "70000", false);
    opening.reduce_only = false;
    assert!(matches!(
        adapter.place_algo(opening).await,
        Err(VenueError::Invalid(_))
    ));
    assert_eq!(sent(&fake, "POST", "/fapi/v1/algoOrder"), 0);
}

// ---- rulings 1, 2 and 11: account checks ------------------------------------------------------

#[tokio::test]
async fn api_restrictions_permissions() {
    let (fake, adapter) = setup();
    let config = adapter.account_config().await.unwrap();
    assert!(!config.can_withdraw);
    assert!(config.can_trade);
    assert!(!config.can_transfer);
    assert!(!config.permissions_unverified);
    assert!(config.one_way_mode);
    assert!(config.account_mode_ok);
    assert_eq!(config.account_mode_issue, None);
    assert_eq!(config.master_uid, None);

    fake.state().withdraw = true;
    assert!(adapter.account_config().await.unwrap().can_withdraw);
    fake.state().withdraw = false;

    fake.state().futures = false;
    assert!(!adapter.account_config().await.unwrap().can_trade);
    fake.state().futures = true;

    fake.state().internal_transfer = true;
    assert!(adapter.account_config().await.unwrap().can_transfer);
    fake.state().internal_transfer = false;
    fake.state().universal_transfer = true;
    assert!(adapter.account_config().await.unwrap().can_transfer);
}

#[tokio::test]
async fn hedge_detected() {
    let (fake, adapter) = setup();
    fake.state().hedge_mode = true;
    let config = adapter.account_config().await.unwrap();
    assert!(!config.one_way_mode);
}

#[tokio::test]
async fn multi_assets_issue() {
    let (fake, adapter) = setup();
    fake.state().multi_assets = true;
    let config = adapter.account_config().await.unwrap();
    assert!(!config.account_mode_ok);
    assert_eq!(
        config.account_mode_issue,
        Some(AccountModeIssue::MultiAssets)
    );
}

#[tokio::test]
async fn portfolio_margin_issue() {
    let fake = FakeBinance::new();
    fake.state().portfolio_margin = true;
    let config = live(&fake).account_config().await.unwrap();
    assert!(!config.account_mode_ok);
    assert_eq!(
        config.account_mode_issue,
        Some(AccountModeIssue::PortfolioMargin)
    );
}

#[tokio::test]
async fn uid_from_spot_account() {
    let (fake, adapter) = setup();
    let config = adapter.account_config().await.unwrap();
    assert_eq!(config.uid.as_deref(), Some(fake::UID.to_string().as_str()));
    let asked =
        fake.state().requests.iter().any(|request| {
            request.host == "demo-api.binance.com" && request.path == "/api/v3/account"
        });
    assert!(asked);

    // Without a uid the key is not connected: an empty uid would merge accounts.
    fake.state().uid = 0;
    assert!(matches!(
        adapter.account_config().await,
        Err(VenueError::Unknown(_))
    ));
}

/// Owner decision A: Demo's spot host may have no `/sapi`. The key connects with its permissions
/// marked unverified; Demo funds are not real.
#[tokio::test]
async fn demo_without_sapi_reports_unverified() {
    let (fake, adapter) = setup();
    {
        let mut state = fake.state();
        state.sapi_missing = true;
        // Hidden behind the 404: the adapter cannot see these and must not claim to.
        state.internal_transfer = true;
        state.portfolio_margin = true;
    }
    let config = adapter.account_config().await.unwrap();
    assert!(config.permissions_unverified);
    assert!(!config.can_withdraw);
    assert!(!config.can_transfer);
    assert!(config.can_trade);
    assert!(config.account_mode_ok);
    assert_eq!(config.uid.as_deref(), Some(fake::UID.to_string().as_str()));
}

/// The adapter reports a missing permission endpoint on Live too, and decides nothing: the
/// core refuses a Live key whose permissions are unverified.
#[tokio::test]
async fn live_without_sapi_reports_unverified() {
    let fake = FakeBinance::new();
    let adapter = live(&fake);
    let config = adapter.account_config().await.unwrap();
    assert!(!config.permissions_unverified);

    fake.state().sapi_missing = true;
    let config = adapter.account_config().await.unwrap();
    assert!(config.permissions_unverified);
    assert!(!config.can_withdraw);
    assert!(!config.can_transfer);
}

// ---- ruling 1: margin -------------------------------------------------------------------------

#[tokio::test]
async fn cross_pair_refuses_leverage() {
    let (fake, adapter) = setup();
    // A pair never set is cross on Binance; set_leverage makes it isolated first.
    adapter.set_leverage(ETH, 10).await.unwrap();
    assert_eq!(fake.margin_type(ETH), "ISOLATED");
    assert_eq!(fake.leverage(ETH), 10);
    // Already isolated: -4046 ("no need to change") is success.
    adapter.set_leverage(ETH, 15).await.unwrap();
    assert_eq!(fake.leverage(ETH), 15);

    // A position held in cross cannot be made isolated: refused before any leverage is sent.
    fake.cross_position(BTC, "BUY", "0.01");
    let leverage_calls = sent(&fake, "POST", "/fapi/v1/leverage");
    let error = adapter.set_leverage(BTC, 10).await.unwrap_err();
    assert_eq!(rejection_code(error), "-4048");
    assert_eq!(sent(&fake, "POST", "/fapi/v1/leverage"), leverage_calls);
    assert_eq!(fake.margin_type(BTC), "CROSSED");
}

// ---- ruling 7: specs --------------------------------------------------------------------------

#[tokio::test]
async fn contract_carries_bracket() {
    let (_fake, adapter) = setup();
    let btc = adapter.contract(BTC).await.unwrap();
    assert_eq!(btc.contract_value, "1");
    assert_eq!(btc.lot_size, "0.001");
    assert_eq!(btc.max_leverage, Some(125));
    assert_eq!(btc.maintenance_margin_rate.as_deref(), Some("0.004"));
    let sol = adapter.contract(SOL).await.unwrap();
    assert_eq!(sol.lot_size, "1");
    assert_eq!(sol.max_leverage, Some(75));
    assert_eq!(sol.maintenance_margin_rate.as_deref(), Some("0.0065"));

    // Listed by Binance but not a USDT perpetual, or not listed at all.
    for symbol in ["BTCUSDT_261225", "BTCUSDC", "NOPEUSDT"] {
        assert!(
            matches!(adapter.contract(symbol).await, Err(VenueError::Invalid(_))),
            "{symbol}"
        );
    }
}

/// A connect checks each pair back to back: one `exchangeInfo` read serves them all, while each
/// pair's bracket is still read for that pair.
#[tokio::test]
async fn contract_reads_exchange_info_once_per_connect() {
    let (fake, adapter) = setup();
    for symbol in [BTC, SOL, BTC] {
        adapter.contract(symbol).await.unwrap();
    }
    assert!(adapter.contract("NOPEUSDT").await.is_err());
    assert_eq!(sent(&fake, "GET", "/fapi/v1/exchangeInfo"), 1);
    assert_eq!(sent(&fake, "GET", "/fapi/v1/leverageBracket"), 3);
}

// ---- positions and balance --------------------------------------------------------------------

#[tokio::test]
async fn positions_and_balance() {
    let (fake, adapter) = setup();
    assert!(adapter.positions().await.unwrap().is_empty());
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "long", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    // A pair left in cross (an outside trade): reported as cross, which the core never counts.
    fake.cross_position(ETH, "SELL", "0.1");
    fake.set_price(BTC, "76000");

    let positions = adapter.positions().await.unwrap();
    assert_eq!(positions.len(), 2);
    let btc = positions
        .iter()
        .find(|row| row.symbol == text(BTC))
        .unwrap();
    assert_eq!(btc.size, text("0.01"));
    assert_eq!(btc.entry_price, text("75000"));
    assert_eq!(btc.mark_price, text("76000"));
    assert_eq!(btc.unrealized_pnl, text("10"));
    assert_eq!(btc.leverage, text("10"));
    assert_eq!(btc.margin_mode, text("isolated"));
    assert_eq!(btc.position_side, text("net"));
    assert_eq!(btc.position_id, text(BTC));
    // The position's last trade: in one-way mode, the newest trade on the pair.
    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert_eq!(btc.trade_id, fills[0].trade_id);
    assert!(strict_text(&btc.updated_ms).parse::<i64>().unwrap() > 0);
    let eth = positions
        .iter()
        .find(|row| row.symbol == text(ETH))
        .unwrap();
    assert_eq!(eth.size, text("-0.1"));
    assert_eq!(eth.margin_mode, text("cross"));

    // Equity is the wallet plus every position's unrealised PnL: Binance's crossUnPnl leaves
    // isolated positions out.
    let balance = adapter.balance().await.unwrap().unwrap();
    let wallet = fake.state().wallet_balance.to_fixed();
    let upl = "10";
    assert_eq!(balance.unrealized_pnl, text(upl));
    let equity = mochi_decimal::Dec::parse(&wallet)
        .unwrap()
        .add(&mochi_decimal::Dec::parse(upl).unwrap())
        .to_fixed();
    assert_eq!(balance.equity, text(&equity));
    assert!(balance.available_balance.is_some());
}

// ---- unreadable answers -----------------------------------------------------------------------

/// Answers from a queue.
struct Canned {
    replies: Mutex<VecDeque<Result<HttpReply, String>>>,
}

impl Transport for Canned {
    fn send(&self, _request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a canned reply is left");
        Box::pin(async move { reply })
    }
}

fn canned_adapter(bodies: &[&str]) -> BinanceAdapter {
    let replies = bodies
        .iter()
        .map(|body| {
            Ok(HttpReply {
                status: 200,
                body: body.as_bytes().to_vec(),
            })
        })
        .collect();
    BinanceAdapter::new(BinanceClient::new(
        BinanceEnv::Demo,
        fake::credentials(),
        Some(Arc::new(Canned {
            replies: Mutex::new(replies),
        })),
    ))
}

/// A position or balance field the engine relies on that is missing or not a number is
/// unreadable, never zero: a zero size would read as "no position".
#[tokio::test]
async fn unreadable_positions_and_balances_are_unknown() {
    let missing_amount = r#"[{"symbol":"BTCUSDT","positionSide":"BOTH","entryPrice":"75000","markPrice":"75000","unRealizedProfit":"0","marginAsset":"USDT"}]"#;
    let adapter = canned_adapter(&[missing_amount]);
    assert!(matches!(
        adapter.positions().await,
        Err(VenueError::Unknown(_))
    ));

    let bad_entry = r#"[{"symbol":"BTCUSDT","positionSide":"BOTH","positionAmt":"0.01","entryPrice":"","markPrice":"75000","unRealizedProfit":"0","marginAsset":"USDT"}]"#;
    let configs = r#"[{"symbol":"BTCUSDT","marginType":"ISOLATED","leverage":10}]"#;
    let adapter = canned_adapter(&[bad_entry, configs]);
    assert!(matches!(
        adapter.positions().await,
        Err(VenueError::Unknown(_))
    ));

    let no_wallet = r#"[{"asset":"USDT","availableBalance":"10"}]"#;
    let adapter = canned_adapter(&[no_wallet]);
    assert!(matches!(
        adapter.balance().await,
        Err(VenueError::Unknown(_))
    ));

    // Without the wallet's update time two snapshots cannot be told apart.
    for update_time in ["", r#","updateTime":"x""#, r#","updateTime":0"#] {
        let wallet =
            format!(r#"[{{"asset":"USDT","balance":"100","availableBalance":"90"{update_time}}}]"#);
        let positions = r#"[]"#;
        let adapter = canned_adapter(&[&wallet, positions, &wallet]);
        assert!(matches!(
            adapter.balance().await,
            Err(VenueError::Unknown(_))
        ));
    }

    // A later read without a readable time is refused at once, even when the value moved.
    let first =
        r#"[{"asset":"USDT","balance":"100","availableBalance":"90","updateTime":1700000000000}]"#;
    let moved = r#"[{"asset":"USDT","balance":"101","availableBalance":"91"}]"#;
    let adapter = canned_adapter(&[first, "[]", moved]);
    assert!(matches!(
        adapter.balance().await,
        Err(VenueError::Unknown(_))
    ));

    let wallet =
        r#"[{"asset":"USDT","balance":"100","availableBalance":"90","updateTime":1700000000000}]"#;
    let bad_upl = r#"[{"symbol":"BTCUSDT","positionAmt":"0.01","unRealizedProfit":"x","marginAsset":"USDT"}]"#;
    let adapter = canned_adapter(&[wallet, bad_upl]);
    assert!(matches!(
        adapter.balance().await,
        Err(VenueError::Unknown(_))
    ));

    // No USDT asset at all is no balance, as on every exchange.
    let adapter = canned_adapter(&[r#"[{"asset":"BNB","balance":"0","availableBalance":"0"}]"#]);
    assert_eq!(adapter.balance().await.unwrap(), None);
}

// ---- fix round 1: request weight, system trades, unreadable fees ------------------------------

/// What the engine's steady state costs: a history pass every minute, and on each 5 s sync the
/// conditional and trailing lists back to back plus the positions. A quiet pass reads at most one
/// `userTrades` window per listed pair (weight 5 each), the two algo lists share one
/// `openAlgoOrders` read (weight 40 without a symbol), and an unchanged position reads no trades.
#[tokio::test]
async fn quiet_passes_reuse_reads() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let trades = |fake: &FakeBinance| sent(fake, "GET", "/fapi/v1/userTrades");

    let first = adapter.execution_history(None).await.unwrap();
    let before = trades(&fake);
    let second = adapter.execution_history(None).await.unwrap();
    // BTC, ETH and SOL are the listed pairs the session knows; the unlisted default pairs were
    // learned on the first pass and are skipped.
    let listed = 3;
    assert!(
        trades(&fake) - before <= listed,
        "{} windows read",
        trades(&fake) - before
    );
    assert_eq!(first, second);

    // A trade made since is never lost to the cache.
    adapter
        .place_order(closing(&adapter, "x", OrderSide::Sell, "0.005"))
        .await
        .unwrap();
    let third = adapter.execution_history(None).await.unwrap();
    assert_eq!(third.len(), first.len() + 1);

    // Positions: the second read of an unchanged position reads no trades.
    adapter.positions().await.unwrap();
    let before = trades(&fake);
    adapter.positions().await.unwrap();
    assert_eq!(trades(&fake), before);

    // Back-to-back algo lists share one read; the same kind twice reads twice.
    adapter
        .place_algo(stop(&adapter, "e:sl", OrderSide::Sell, "70000", false))
        .await
        .unwrap();
    let reads = |fake: &FakeBinance| sent(fake, "GET", "/fapi/v1/openAlgoOrders");
    let before = reads(&fake);
    assert_eq!(
        adapter
            .pending_algos(AlgoKind::Conditional)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(adapter
        .pending_algos(AlgoKind::Trailing)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(reads(&fake), before + 1);
    adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    assert_eq!(reads(&fake), before + 3);

    // A write between the two lists is never answered from the earlier read.
    adapter.pending_algos(AlgoKind::Conditional).await.unwrap();
    adapter
        .place_algo(trailing(&adapter, "e:trail", "0.01", None))
        .await
        .unwrap();
    assert_eq!(
        adapter
            .pending_algos(AlgoKind::Trailing)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reads(&fake), before + 5);
}

/// A position's trade id is its last ordinary trade: a partial liquidation after it is passed
/// over (the engine reads liquidation fills as negative ids).
#[tokio::test]
async fn position_trade_id_skips_system_trades() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.02"))
        .await
        .unwrap();
    let ours = adapter.recent_fills(BTC).await.unwrap()[0].trade_id.clone();
    fake.liquidate_partly(BTC, "0.01");
    let fills = adapter.recent_fills(BTC).await.unwrap();
    assert!(strict_text(&fills[0].trade_id).starts_with('-'));

    let positions = adapter.positions().await.unwrap();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].size, text("0.01"));
    assert_eq!(positions[0].trade_id, ours);
}

/// A USDT commission that does not read is unreadable, never a fee of 0.
#[tokio::test]
async fn unreadable_commission_is_unknown() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let order = format!(
        r#"{{"orderId":7,"symbol":"BTCUSDT","status":"FILLED","clientOrderId":"abc","executedQty":"0.01","avgPrice":"75000","reduceOnly":false,"time":{t},"updateTime":{u}}}"#,
        t = now - 2000,
        u = now - 1000
    );
    let trade = |commission: &str| {
        format!(
            r#"[{{"id":9,"orderId":7,"symbol":"BTCUSDT","side":"BUY","qty":"0.01","price":"75000","realizedPnl":"0","commission":"{commission}","commissionAsset":"USDT","time":{t}}}]"#,
            t = now - 1500
        )
    };
    let unreadable = trade("x");
    let adapter = canned_adapter(&[&order, &unreadable]);
    assert!(matches!(
        adapter.get_order(BTC, "abc").await,
        Err(VenueError::Unknown(_))
    ));
    let readable = trade("0.375");
    let adapter = canned_adapter(&[&order, &readable]);
    let found = adapter.get_order(BTC, "abc").await.unwrap().unwrap();
    assert_eq!(found.fee, text("0.375"));
}

/// Binance may show a fill on the position before its trade list has it. The older trade id is
/// then not kept for the new position row: once the trade shows, the next read reports it.
#[tokio::test]
async fn position_trade_id_waits_for_the_trade_list() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "a", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let first = adapter.recent_fills(BTC).await.unwrap()[0].trade_id.clone();
    assert_eq!(adapter.positions().await.unwrap()[0].trade_id, first);

    // Two minutes on, a second fill moves the position, but the trade list does not show it yet.
    fake.advance_time(120_000);
    adapter.client().sync_time().await.unwrap();
    fake.state().hide_newest_trades = 1;
    adapter
        .place_order(order(&adapter, "b", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let lagging = adapter.positions().await.unwrap();
    assert_eq!(lagging[0].size, text("0.02"));
    assert_eq!(lagging[0].trade_id, first);

    fake.state().hide_newest_trades = 0;
    let caught_up = adapter.positions().await.unwrap();
    let second = adapter.recent_fills(BTC).await.unwrap()[0].trade_id.clone();
    assert_ne!(second, first);
    assert_eq!(caught_up[0].trade_id, second);
}

/// An agent closes and re-enters seconds apart while the trade list lags: the close's trade id is
/// not kept for the new position, and once the list catches up the entry's id is reported.
#[tokio::test]
async fn a_quick_re_entry_does_not_keep_the_close_id() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "a", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    assert_eq!(adapter.positions().await.unwrap().len(), 1);
    adapter
        .place_order(closing(&adapter, "c", OrderSide::Sell, "0.01"))
        .await
        .unwrap();
    let close = adapter.recent_fills(BTC).await.unwrap()[0].trade_id.clone();
    assert!(adapter.positions().await.unwrap().is_empty());

    fake.state().hide_newest_trades = 1;
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let lagging = adapter.positions().await.unwrap();
    assert_eq!(lagging[0].trade_id, close);

    fake.state().hide_newest_trades = 0;
    let entry = adapter.recent_fills(BTC).await.unwrap()[0].trade_id.clone();
    assert_ne!(entry, close);
    assert_eq!(adapter.positions().await.unwrap()[0].trade_id, entry);
}

// ---- consistent reads -------------------------------------------------------------------------

/// The query of an order and the read of its trades are two requests. A fill between them must
/// not leave the order's quantity from the first and its fee from both: the order is read again.
#[tokio::test]
async fn an_order_and_its_trades_describe_the_same_fills() {
    let (fake, adapter) = setup();
    let entry = limit(&adapter, "e", OrderSide::Buy, "0.02", "74000");
    let client_id = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    fake.fill_resting(&client_id, "0.005");
    let resting = client_id.clone();
    fake.after_answer("/fapi/v1/order", move |fake| {
        fake.fill_resting(&resting, "0.005")
    });
    let found = adapter.get_order(BTC, &client_id).await.unwrap().unwrap();
    assert_eq!(found.filled_size, text("0.01"));
    // Two maker fills of 0.005 at 74000, 0.0002 each.
    assert_eq!(found.fee, text("0.148"));

    // A trade list that never catches up is unknown, not an order with a short fee.
    fake.fill_resting(&client_id, "0.005");
    fake.state().hide_newest_trades = 1;
    assert!(matches!(
        adapter.get_order(BTC, &client_id).await,
        Err(VenueError::Unknown(_))
    ));
}

/// A fill that reached the trade list only after the cache had kept its range as read shows
/// once a read notices it, without a reconnect.
#[tokio::test]
async fn a_late_fill_is_not_cached_as_absent() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    fake.state().hide_newest_trades = 1;
    let entry = order(&adapter, "e", OrderSide::Buy, "0.01");
    let client_id = entry.client_order_id.clone();
    adapter.place_order(entry).await.unwrap();
    // Eleven minutes on, the fill is still missing from the trade list, and a history pass
    // keeps its range as read.
    fake.advance_time(11 * 60_000);
    adapter.client().sync_time().await.unwrap();
    assert!(adapter.execution_history(None).await.unwrap().is_empty());

    fake.state().hide_newest_trades = 0;
    // The order says it filled: its trades are read afresh, not taken from the cache.
    let found = adapter.get_order(BTC, &client_id).await.unwrap().unwrap();
    assert_eq!(found.filled_size, text("0.01"));
    assert!(found.trade_id.is_some());
    assert_eq!(adapter.execution_history(None).await.unwrap().len(), 1);
}

/// A position read before a fill, with the trades read after it: the newer trade is not given
/// as the older position's trade id, and is reported once the position shows it.
#[tokio::test]
async fn a_position_is_not_given_a_trade_newer_than_its_row() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "a", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    fake.after_answer("/fapi/v3/positionRisk", |fake| {
        fake.outside_trade(BTC, "BUY", "0.01")
    });
    let behind = adapter.positions().await.unwrap();
    let fills = adapter.recent_fills(BTC).await.unwrap();
    let (add, first) = (fills[0].trade_id.clone(), fills[1].trade_id.clone());
    assert_eq!(behind[0].size, text("0.01"));
    assert_eq!(behind[0].trade_id, first);

    let caught_up = adapter.positions().await.unwrap();
    assert_eq!(caught_up[0].size, text("0.02"));
    assert_eq!(caught_up[0].trade_id, add);
}

/// A close between the wallet read and the positions read moves the loss into the wallet: the
/// balance is read again rather than reported with the loss counted nowhere.
#[tokio::test]
async fn balance_does_not_mix_two_snapshots() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "a", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    fake.set_price(BTC, "74000");
    fake.after_answer("/fapi/v3/balance", |fake| {
        fake.outside_trade(BTC, "SELL", "0.01")
    });
    let balance = adapter.balance().await.unwrap().unwrap();
    let wallet = fake.state().wallet_balance.to_fixed();
    assert_eq!(fake.position(BTC), None);
    assert_eq!(balance.unrealized_pnl, text("0"));
    assert_eq!(balance.equity, text(&wallet));
}

/// A loss and a gain that settle on either side of the positions read leave the wallet's value
/// as it was. Its `updateTime` still moves, so the balance is read again and the position's
/// unrealised PnL, already settled, is not counted twice.
#[tokio::test]
async fn balance_sees_offsetting_wallet_changes() {
    let (fake, adapter) = setup();
    adapter.set_leverage(BTC, 10).await.unwrap();
    adapter
        .place_order(order(&adapter, "a", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    fake.set_price(BTC, "74000");
    let before = fake.state().wallet_balance.clone();
    fake.after_answer("/fapi/v3/positionRisk", move |fake| {
        fake.advance_time(1000);
        fake.outside_trade(BTC, "SELL", "0.01");
        // An offsetting settlement brings the wallet back to its old value.
        fake.state().wallet_balance = before;
    });
    let balance = adapter.balance().await.unwrap().unwrap();
    let wallet = fake.state().wallet_balance.to_fixed();
    assert_eq!(fake.position(BTC), None);
    assert_eq!(balance.unrealized_pnl, text("0"));
    assert_eq!(balance.equity, text(&wallet));
}

/// An order whose time does not read cannot have its trades checked against its fill, so the
/// read is unknown rather than reported with fees that may be partial.
#[tokio::test]
async fn an_order_without_a_time_is_unknown() {
    let order = r#"{"orderId":7,"symbol":"BTCUSDT","status":"FILLED","clientOrderId":"abc","executedQty":"0.01","avgPrice":"75000","reduceOnly":false}"#;
    let adapter = canned_adapter(&[order]);
    assert!(matches!(
        adapter.get_order(BTC, "abc").await,
        Err(VenueError::Unknown(_))
    ));
}

/// Binance numbers algos per pair and its cancel names no pair: an algo is cancelled by its
/// clientAlgoId, found in its own pair's list, so an id of another pair is never cancelled.
#[tokio::test]
async fn an_algo_is_cancelled_on_its_own_pair_only() {
    let (fake, adapter) = setup();
    adapter
        .place_order(order(&adapter, "e", OrderSide::Buy, "0.01"))
        .await
        .unwrap();
    let sl = stop(&adapter, "e:sl", OrderSide::Sell, "70000", false);
    let client_id = sl.client_algo_id.clone();
    let algo_id = adapter.place_algo(sl).await.unwrap();

    // The same number on ETHUSDT names no algo there: nothing is cancelled.
    adapter
        .cancel_algos(vec![VenueCancelAlgo {
            symbol: ETH.into(),
            exchange_algo_id: algo_id.clone(),
        }])
        .await
        .unwrap();
    assert_eq!(fake.algo_status(&client_id).as_deref(), Some("NEW"));
    assert_eq!(sent(&fake, "DELETE", "/fapi/v1/algoOrder"), 0);

    adapter
        .cancel_algos(vec![VenueCancelAlgo {
            symbol: BTC.into(),
            exchange_algo_id: algo_id,
        }])
        .await
        .unwrap();
    assert_eq!(fake.algo_status(&client_id).as_deref(), Some("CANCELED"));
    let cancel = fake
        .state()
        .requests
        .iter()
        .rev()
        .find(|request| request.method == "DELETE")
        .unwrap()
        .query
        .clone();
    assert!(cancel.contains(&format!("clientAlgoId={client_id}")));
    assert!(!cancel.contains("algoId="));
}
