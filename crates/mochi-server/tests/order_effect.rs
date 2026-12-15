//! `effect` on the order and fill reads: whether each one opened or closed a position. A label built
//! on it must never call an exit an entry, so every way a position can change is covered.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_server::config::config_from;
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use serde_json::{json, Value};
use tower::ServiceExt;

fn state() -> AppState {
    let mut config = config_from(|_| None);
    config.data_dir = PathBuf::from(".");
    let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    AppState::new(Arc::new(config), RuntimeHandle::start(options).unwrap())
}

async fn send(state: &AppState, method: &str, path: &str, body: Option<Value>) -> Value {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost:8787")
        .header("authorization", format!("Bearer {}", state.token));
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let response = app(state.clone())
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(status.is_success(), "{method} {path}: {value}");
    value
}

async fn sql(state: &AppState, statements: &str) {
    let statements = statements.to_string();
    state
        .runtime
        .call(move |runtime| runtime.connection().execute_batch(&statements).unwrap())
        .await
        .unwrap();
}

async fn account(state: &AppState) -> String {
    let body = json!({ "name": "Effects", "source": "REPLAY", "initialBalance": "10000" });
    let account = send(state, "POST", "/api/accounts", Some(body)).await;
    send(state, "POST", "/api/replay", Some(json!({ "steps": 1 }))).await;
    account["id"].as_str().unwrap().to_string()
}

/// Places one order and returns its id.
async fn order(state: &AppState, account: &str, key: &str, fields: Value) -> String {
    let mut body = json!({
        "accountId": account, "clientOrderId": key, "symbol": "BTCUSDT", "type": "MARKET",
        "leverage": 3,
    });
    body.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let result = send(state, "POST", "/api/orders", Some(body)).await;
    assert_ne!(result["order"]["status"], "REJECTED", "{result}");
    result["order"]["id"].as_str().unwrap().to_string()
}

/// The effect of an order on both order reads, which must agree, and of its one fill.
async fn effects(state: &AppState, account: &str, id: &str) -> (Value, Value) {
    let orders = send(
        state,
        "GET",
        &format!("/api/accounts/{account}/orders"),
        None,
    )
    .await;
    let listed = find(&orders, "id", id)["effect"].clone();
    let read = send(state, "GET", &format!("/api/orders/{id}"), None).await;
    assert_eq!(read["effect"], listed, "both order reads agree");
    let fills = send(
        state,
        "GET",
        &format!("/api/accounts/{account}/fills"),
        None,
    )
    .await;
    (listed, find(&fills, "orderId", id)["effect"].clone())
}

fn find(list: &Value, key: &str, value: &str) -> Value {
    let rows = list.as_array().unwrap();
    rows.iter()
        .find(|row| row[key] == value)
        .cloned()
        .unwrap_or_default()
}

fn both(effect: &str) -> (Value, Value) {
    (json!(effect), json!(effect))
}

#[tokio::test]
async fn paper_orders_say_what_they_did_to_the_position() {
    let state = state();
    let id = account(&state).await;
    let buy = |quantity: &str| json!({ "side": "BUY", "quantity": quantity });
    let sell = |quantity: &str| json!({ "side": "SELL", "quantity": quantity });

    let opened = order(&state, &id, "ui:1", buy("0.1")).await;
    let added = order(&state, &id, "ui:2", buy("0.02")).await;
    let reduced = order(
        &state,
        &id,
        "ui:3",
        json!({ "side": "SELL", "quantity": "0.04", "reduceOnly": true }),
    )
    .await;
    // Not marked reduce-only, yet it only takes away from the long.
    let trimmed = order(&state, &id, "ui:4", sell("0.03")).await;
    let flipped = order(&state, &id, "ui:5", sell("0.1")).await;
    let closed = order(&state, &id, "ui:6", buy("0.05")).await;
    let short = order(&state, &id, "ui:7", sell("0.01")).await;

    assert_eq!(effects(&state, &id, &opened).await, both("OPEN"));
    assert_eq!(effects(&state, &id, &added).await, both("OPEN"));
    assert_eq!(effects(&state, &id, &reduced).await, both("CLOSE"));
    assert_eq!(effects(&state, &id, &trimmed).await, both("CLOSE"));
    assert_eq!(effects(&state, &id, &flipped).await, both("CLOSE_AND_OPEN"));
    assert_eq!(effects(&state, &id, &closed).await, both("CLOSE"));
    assert_eq!(effects(&state, &id, &short).await, both("OPEN"));
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_resting_order_opens_only_while_no_opposite_position_is_held() {
    let state = state();
    let id = account(&state).await;
    let limit = json!({ "side": "BUY", "type": "LIMIT", "price": "1000", "quantity": "0.01" });
    let resting = order(&state, &id, "ui:1", limit).await;
    assert_eq!(
        effects(&state, &id, &resting).await,
        (json!("OPEN"), Value::Null)
    );

    let long = json!({ "side": "BUY", "quantity": "0.01", "stopLoss": "1000" });
    order(&state, &id, "ui:2", long).await;
    assert_eq!(effects(&state, &id, &resting).await.0, "OPEN");
    // The position's stop only ever closes it.
    let orders = send(&state, "GET", &format!("/api/accounts/{id}/orders"), None).await;
    assert_eq!(find(&orders, "type", "STOP_MARKET")["effect"], "CLOSE");

    // Against a short, a buy closes, opens or both, depending on sizes when it fills.
    let short = json!({ "side": "SELL", "quantity": "0.02" });
    order(&state, &id, "ui:3", short).await;
    assert_eq!(effects(&state, &id, &resting).await.0, Value::Null);

    send(&state, "DELETE", &format!("/api/orders/{resting}"), None).await;
    assert_eq!(effects(&state, &id, &resting).await.0, Value::Null);
    state.runtime.shutdown().await;
}

/// Rows `orders` and `fills` alone, for cases a quote cannot be made to produce.
fn rows(account: &str, id: &str, reduce_only: u8, pnl: &str, liquidity: &str) -> String {
    format!(
        "INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,leverage,
           reduce_only,close_position,status,filled_quantity,reserved_margin,created_at,updated_at)
         VALUES ('o_{id}','{account}','c_{id}','BTCUSDT','SELL','MARKET','1',1,{reduce_only},0,
           'FILLED','1','0',5,5);
         INSERT INTO fills (id,order_id,account_id,symbol,side,quantity,price,fee,realized_pnl,
           liquidity,ts) VALUES
           ('f_{id}','o_{id}','{account}','BTCUSDT','SELL','1','100','0','{pnl}','{liquidity}',5);"
    )
}

#[tokio::test]
async fn a_break_even_close_and_a_liquidation_read_as_closes() {
    let state = state();
    let id = account(&state).await;
    sql(&state, &rows(&id, "even", 0, "0", "TAKER")).await;
    sql(&state, &rows(&id, "liq", 0, "-50", "LIQUIDATION")).await;
    sql(&state, &rows(&id, "bare", 0, "0", "TAKER")).await;
    // The ledger skips zero postings, so a close at the entry price leaves no REALIZED_PNL row.
    sql(
        &state,
        &format!(
            "INSERT INTO ledger_events (id,account_id,type,amount,margin_delta,wallet_after,
               fill_id,memo,ts) VALUES
               ('e1','{id}','MARGIN_RELEASE','0','-10','0','f_even','',5),
               ('e2','{id}','REALIZED_PNL','-40','0','0','f_liq','',5),
               ('e3','{id}','LIQUIDATION_PENALTY','-10','0','0','f_liq','',5),
               ('e4','{id}','MARGIN_RELEASE','0','-50','0','f_liq','',5);"
        ),
    )
    .await;
    assert_eq!(effects(&state, &id, "o_even").await, both("CLOSE"));
    assert_eq!(effects(&state, &id, "o_liq").await, both("CLOSE"));
    // With no ledger rows nothing is known, and nothing is claimed.
    assert_eq!(
        effects(&state, &id, "o_bare").await,
        (Value::Null, Value::Null)
    );
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn exchange_rows_follow_the_order_and_never_guess() {
    let state = state();
    let id = account(&state).await;
    sql(
        &state,
        &format!("UPDATE accounts SET venue='BYBIT_DEMO',source='LIVE' WHERE id='{id}';"),
    )
    .await;
    sql(&state, &rows(&id, "entry", 0, "0", "TAKER")).await;
    sql(&state, &rows(&id, "exit", 1, "12.5", "TAKER")).await;
    sql(&state, &rows(&id, "liq", 0, "0", "LIQUIDATION")).await;
    // An entry that realized PnL met a position the engine did not know of.
    sql(&state, &rows(&id, "odd", 0, "3", "TAKER")).await;
    sql(&state, &rows(&id, "waiting", 0, "0", "TAKER")).await;
    sql(
        &state,
        "DELETE FROM fills WHERE id='f_waiting';
         UPDATE orders SET status='OPEN',filled_quantity='0' WHERE id='o_waiting';",
    )
    .await;
    assert_eq!(effects(&state, &id, "o_entry").await, both("OPEN"));
    assert_eq!(effects(&state, &id, "o_exit").await, both("CLOSE"));
    assert_eq!(effects(&state, &id, "o_liq").await, both("CLOSE"));
    assert_eq!(
        effects(&state, &id, "o_odd").await,
        (Value::Null, Value::Null)
    );
    assert_eq!(
        effects(&state, &id, "o_waiting").await,
        (json!("OPEN"), Value::Null)
    );
    // One that ended unfilled did nothing to name.
    for status in ["CANCELED", "REJECTED"] {
        sql(
            &state,
            &format!("UPDATE orders SET status='{status}' WHERE id='o_waiting';"),
        )
        .await;
        assert_eq!(effects(&state, &id, "o_waiting").await.0, Value::Null);
    }
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn an_order_is_named_by_all_of_its_fills() {
    let state = state();
    let id = account(&state).await;
    sql(&state, &rows(&id, "many", 0, "0", "TAKER")).await;
    let second = "CREATE TEMP TABLE one AS SELECT * FROM fills WHERE id='f_many';
         UPDATE one SET id='f_more'; INSERT INTO fills SELECT * FROM one; DROP TABLE one;";
    sql(&state, second).await;
    let post = |row: &str, kind: &str, fill: &str| {
        format!(
            "INSERT INTO ledger_events (id,account_id,type,amount,margin_delta,wallet_after,
               fill_id,memo,ts) VALUES ('{row}','{id}','{kind}','0','1','0','{fill}','',5);"
        )
    };
    let read = "/api/orders/o_many";
    sql(&state, &post("m1", "MARGIN_RELEASE", "f_many")).await;
    // The second fill has no ledger row, so the order as a whole is not known.
    assert_eq!(send(&state, "GET", read, None).await["effect"], Value::Null);
    sql(&state, &post("m2", "MARGIN_LOCK", "f_more")).await;
    assert_eq!(
        send(&state, "GET", read, None).await["effect"],
        "CLOSE_AND_OPEN"
    );
    state.runtime.shutdown().await;
}
