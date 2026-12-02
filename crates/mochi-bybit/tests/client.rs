//! The client against canned answers and against the fake Bybit. Nothing here contacts Bybit.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use mochi_bybit::fake::{self, FakeBybit, Fault};
use mochi_bybit::*;
use mochi_exchange::venue::{RejectKind, VenueError};

type Seen = (String, String, Vec<(String, String)>, Option<String>);

/// Answers from a queue and keeps what it was sent.
struct Canned {
    replies: Mutex<VecDeque<Result<HttpReply, String>>>,
    seen: Mutex<Vec<Seen>>,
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
        let headers = request
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect();
        self.seen.lock().unwrap().push((
            request.method.to_string(),
            request.url.clone(),
            headers,
            request.body.clone(),
        ));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a canned reply is left");
        Box::pin(async move { reply })
    }
}

fn json_reply(status: u16, body: &str) -> Result<HttpReply, String> {
    Ok(HttpReply {
        status,
        body: body.as_bytes().to_vec(),
    })
}

fn ok_reply(result: &str) -> Result<HttpReply, String> {
    json_reply(
        200,
        &format!(
            r#"{{"retCode":0,"retMsg":"OK","result":{result},"retExtInfo":{{}},"time":1700000000123}}"#
        ),
    )
}

fn code_reply(code: i64, msg: &str) -> Result<HttpReply, String> {
    json_reply(
        200,
        &format!(
            r#"{{"retCode":{code},"retMsg":"{msg}","result":{{}},"retExtInfo":{{}},"time":1700000000123}}"#
        ),
    )
}

fn canned_client(replies: Vec<Result<HttpReply, String>>) -> (BybitClient, Arc<Canned>) {
    let transport = Canned::new(replies);
    let client = BybitClient::new(
        BybitEnv::Live,
        Credentials::new("bybit-test-key", "bybit-test-secret"),
        Some(transport.clone()),
    )
    .with_clock(|| 1_700_000_000_000);
    (client, transport)
}

fn buy(link: &str) -> CreateOrder {
    CreateOrder::market("BTCUSDT", Side::Buy, "0.01", link)
}

fn history(symbol: &str) -> HistoryQuery {
    HistoryQuery {
        symbol: Some(symbol.into()),
        ..Default::default()
    }
}

#[test]
fn signature_matches_bybit_example() {
    // Expected values come from Node, independent of this crate:
    //   node -e "console.log(require('crypto').createHmac('sha256','bybit-test-secret')
    //     .update('1700000000000'+'bybit-test-key'+'5000'+PAYLOAD).digest('hex'))"
    // with PAYLOAD the JSON body (POST) or the query string (GET) below.
    let body = r#"{"category":"linear","symbol":"BTCUSDT","side":"Buy","orderType":"Market","qty":"0.01","orderLinkId":"mp-abc","positionIdx":0}"#;
    assert_eq!(
        sign(
            "bybit-test-secret",
            "1700000000000",
            "bybit-test-key",
            "5000",
            body
        ),
        "b0feb92ca8daeda8bf0642dc49fbaeb6c97916d759a026310c9700caffc8eb1e"
    );
    let query = "category=linear&symbol=BTCUSDT&limit=200";
    assert_eq!(
        sign(
            "bybit-test-secret",
            "1700000000000",
            "bybit-test-key",
            "5000",
            query
        ),
        "bbb6b77b8fa81e8a27f36ff1cb5799ec171f7d753d9e55acdfdc4ee4e2aa3567"
    );
}

#[tokio::test]
async fn the_request_carries_the_signed_bytes_and_headers() {
    let (client, transport) = canned_client(vec![
        ok_reply(r#"{"orderId":"1","orderLinkId":"mp-abc"}"#),
        ok_reply(r#"{"list":[],"nextPageCursor":""}"#),
    ]);
    client.create_order(&buy("mp-abc")).await.unwrap();
    client
        .positions(PositionTarget::Symbol("BTCUSDT"), None)
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    let (method, url, headers, body) = &seen[0];
    let header = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(
        (method.as_str(), url.as_str()),
        ("POST", "https://api.bybit.com/v5/order/create")
    );
    assert_eq!(
        body.as_deref(),
        Some(
            r#"{"category":"linear","symbol":"BTCUSDT","side":"Buy","orderType":"Market","qty":"0.01","orderLinkId":"mp-abc","positionIdx":0}"#
        )
    );
    assert_eq!(header("X-BAPI-API-KEY"), Some("bybit-test-key"));
    assert_eq!(header("X-BAPI-TIMESTAMP"), Some("1700000000000"));
    assert_eq!(header("X-BAPI-RECV-WINDOW"), Some("5000"));
    assert_eq!(
        header("X-BAPI-SIGN"),
        Some("b0feb92ca8daeda8bf0642dc49fbaeb6c97916d759a026310c9700caffc8eb1e")
    );
    let (method, url, headers, body) = &seen[1];
    assert_eq!(method, "GET");
    assert_eq!(
        url,
        "https://api.bybit.com/v5/position/list?category=linear&symbol=BTCUSDT&limit=200"
    );
    assert!(body.is_none());
    assert_eq!(
        headers
            .iter()
            .find(|(n, _)| n == "X-BAPI-SIGN")
            .map(|(_, v)| v.as_str()),
        Some("bbb6b77b8fa81e8a27f36ff1cb5799ec171f7d753d9e55acdfdc4ee4e2aa3567")
    );
}

#[tokio::test]
async fn lost_answer_is_unknown() {
    // Each cause of a write with no usable answer, against canned answers.
    let causes: Vec<(&str, Result<HttpReply, String>)> = vec![
        ("transport error", Err("fetch failed".into())),
        (
            "timeout",
            Err("The operation was aborted due to timeout".into()),
        ),
        ("http 502", json_reply(502, "<html>Bad Gateway</html>")),
        ("http 500 with json", json_reply(500, r#"{"retCode":0}"#)),
        ("retCode 10000", code_reply(10000, "Server Timeout")),
        ("retCode 10016", code_reply(10016, "Server error")),
        (
            "retCode 10002",
            code_reply(10002, "invalid request, please check your server timestamp"),
        ),
        ("retCode 10006", code_reply(10006, "Too many visits")),
        ("unreadable body", json_reply(200, "not json")),
        ("empty body", json_reply(200, "")),
        ("no retCode", json_reply(200, r#"{"result":{}}"#)),
    ];
    for (name, reply) in causes {
        let (client, _) = canned_client(vec![reply]);
        let error = client.create_order(&buy("mp-abc")).await.unwrap_err();
        assert!(matches!(error, BybitError::Unknown(_)), "{name}: {error:?}");
        assert!(
            !matches!(VenueError::from(error), VenueError::Rejection { .. }),
            "{name}"
        );
    }
    // On a read, 10002 and 10006 are plain rejections: nothing was written.
    let (client, _) = canned_client(vec![code_reply(10006, "Too many visits")]);
    assert!(matches!(
        client.account_info().await.unwrap_err(),
        BybitError::Rejection { code: 10006, .. }
    ));
}

#[tokio::test]
async fn lost_answer_after_the_write_leaves_the_order_to_find_by_link_id() {
    let fake = FakeBybit::new();
    let client = fake.client();
    fake.state().next_write_fault = Some(Fault::LostAnswer);
    let error = client.create_order(&buy("mp-lost")).await.unwrap_err();
    assert!(matches!(error, BybitError::Unknown(_)));
    let found = client
        .order_realtime(&OrderQuery::by_link_id("BTCUSDT", "mp-lost"))
        .await
        .unwrap();
    assert_eq!(found.list.len(), 1);
    assert_eq!(found.list[0].order_status, "Filled");

    // The other injected faults: a 5xx and retCode 10000 apply the write; 10006 does not.
    fake.state().next_write_fault = Some(Fault::Http5xx);
    assert!(matches!(
        client.create_order(&buy("mp-5xx")).await,
        Err(BybitError::Unknown(_))
    ));
    fake.state().next_write_fault = Some(Fault::RetCode(10000));
    assert!(matches!(
        client.create_order(&buy("mp-10000")).await,
        Err(BybitError::Unknown(_))
    ));
    fake.state().next_write_fault = Some(Fault::RetCode(10006));
    assert!(matches!(
        client.create_order(&buy("mp-10006")).await,
        Err(BybitError::Unknown(_))
    ));
    fake.state().next_write_fault = Some(Fault::DropRequest);
    assert!(matches!(
        client.create_order(&buy("mp-drop")).await,
        Err(BybitError::Unknown(_))
    ));
    assert!(fake.order_status("mp-5xx").is_some());
    assert!(fake.order_status("mp-10000").is_some());
    assert!(fake.order_status("mp-10006").is_none());
    assert!(fake.order_status("mp-drop").is_none());
    // An injected 110001 is a rejection that did not apply.
    fake.state().next_write_fault = Some(Fault::RetCode(110001));
    let error = client.create_order(&buy("mp-110001")).await.unwrap_err();
    assert!(error.is_not_found());
    assert!(fake.order_status("mp-110001").is_none());
}

#[tokio::test]
async fn rejection_display() {
    let (client, _) = canned_client(vec![code_reply(110007, "Insufficient available balance")]);
    let error = client.create_order(&buy("mp-abc")).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Bybit 110007: Insufficient available balance"
    );
    match VenueError::from(error) {
        VenueError::Rejection {
            code,
            message,
            display,
            kind,
        } => {
            assert_eq!(code, "110007");
            assert_eq!(message, "Insufficient available balance");
            assert_eq!(display, "Bybit 110007: Insufficient available balance");
            assert_eq!(kind, None);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn not_found_kind() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let error = client
        .cancel_order("BTCUSDT", "mp-nothing")
        .await
        .unwrap_err();
    assert!(error.is_not_found());
    assert_eq!(error.to_string(), "Bybit 110001: Order does not exist");
    match VenueError::from(error) {
        VenueError::Rejection { kind, .. } => assert_eq!(kind, Some(RejectKind::NotFound)),
        other => panic!("{other:?}"),
    }
    // Only 110001 is a not-found.
    let (client, _) = canned_client(vec![code_reply(110072, "OrderLinkedID is duplicate")]);
    let error = client.create_order(&buy("mp-abc")).await.unwrap_err();
    assert!(!error.is_not_found());
}

#[tokio::test]
async fn leverage_unchanged_is_ok() {
    let fake = FakeBybit::new();
    let client = fake.client();
    client.set_leverage("BTCUSDT", 5).await.unwrap();
    // The same value again: Bybit says 110043, which is success.
    client.set_leverage("BTCUSDT", 5).await.unwrap();
    let rows = client
        .positions(PositionTarget::Symbol("BTCUSDT"), None)
        .await
        .unwrap();
    assert_eq!(rows.list[0].leverage, "5");
    // Out of range is still a rejection.
    assert!(matches!(
        client.set_leverage("BTCUSDT", 500).await,
        Err(BybitError::Rejection { code: 110013, .. })
    ));
    let (client, _) = canned_client(vec![code_reply(110043, "leverage not modified")]);
    client.set_leverage("BTCUSDT", 5).await.unwrap();
}

#[tokio::test]
async fn query_api_permissions() {
    let fake = FakeBybit::new();
    let client = fake.client();

    let info = client.query_api().await.unwrap();
    assert!(info.can_trade() && !info.can_withdraw() && !info.can_transfer());
    assert!(!info.read_only && info.is_master && info.uta);
    assert_eq!(info.parent_uid, "0");
    assert_eq!(info.user_id, "1001");

    fake.state().withdraw = true;
    let info = client.query_api().await.unwrap();
    assert!(info.can_withdraw() && !info.can_transfer());

    {
        let mut state = fake.state();
        state.withdraw = false;
        state.transfer = true;
    }
    let info = client.query_api().await.unwrap();
    assert!(info.can_transfer() && !info.can_withdraw() && info.can_trade());

    {
        let mut state = fake.state();
        state.transfer = false;
        state.read_only = true;
    }
    let info = client.query_api().await.unwrap();
    assert!(info.read_only && !info.can_trade());
    // A read-only key is refused for writes.
    assert!(matches!(
        client.create_order(&buy("mp-abc")).await,
        Err(BybitError::Rejection { code: 10005, .. })
    ));

    {
        let mut state = fake.state();
        state.read_only = false;
        state.can_trade = false;
    }
    let info = client.query_api().await.unwrap();
    assert!(!info.read_only && !info.can_trade());

    // The sub-account transfer permissions count as transfer too.
    let (client, _) = canned_client(vec![ok_reply(
        r#"{"readOnly":0,"permissions":{"ContractTrade":["Order"],"Wallet":["SubMemberTransferList"]},"userID":7,"parentUid":"3","isMaster":false,"uta":0}"#,
    )]);
    let info = client.query_api().await.unwrap();
    assert!(info.can_transfer() && info.can_trade() && !info.uta && !info.is_master);
    assert_eq!(info.parent_uid, "3");
}

#[tokio::test]
async fn account_info_and_wallet() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let info = client.account_info().await.unwrap();
    assert!(info.is_unified());
    assert_eq!(info.margin_mode, "ISOLATED_MARGIN");
    {
        let mut state = fake.state();
        state.uta_status = 1;
        state.margin_mode = "REGULAR_MARGIN".into();
    }
    let info = client.account_info().await.unwrap();
    assert!(!info.is_unified());
    assert_eq!(info.margin_mode, "REGULAR_MARGIN");
    let wallet = client.wallet_balance().await.unwrap();
    assert_eq!(wallet.total_equity, "10000");
    assert_eq!(wallet.coin("USDT").unwrap().wallet_balance, "10000");
}

#[tokio::test]
async fn instruments_pages_until_cursor_empty() {
    let fake = FakeBybit::new();
    {
        let mut state = fake.state();
        state.add_instrument("XRPUSDT", "1", "1", "0.0001", "75");
        state.add_instrument("DOGEUSDT", "1", "1", "0.00001", "75");
        state.instruments_page_size = Some(2);
    }
    let client = fake.client();
    let first = client.instruments(None).await.unwrap();
    assert_eq!(first.list.len(), 2);
    assert!(!first.next_page_cursor.is_empty());
    let all = client.all_instruments().await.unwrap();
    let symbols: Vec<&str> = all.iter().map(|row| row.symbol.as_str()).collect();
    assert_eq!(
        symbols,
        ["BTCUSDT", "ETHUSDT", "SOLUSDT", "XRPUSDT", "DOGEUSDT"]
    );
    // The single first page, then three pages of two, two and one.
    let requests = fake
        .state()
        .requests
        .iter()
        .filter(|r| r.path.ends_with("instruments-info"))
        .count();
    assert_eq!(requests, 1 + 3);
    let btc = &all[0];
    assert_eq!(
        (
            btc.qty_step.as_str(),
            btc.min_order_qty.as_str(),
            btc.tick_size.as_str(),
            btc.max_leverage.as_str()
        ),
        ("0.001", "0.001", "0.1", "100")
    );
    assert_eq!(btc.contract_type, "LinearPerpetual");
}

#[tokio::test]
async fn a_missing_cancel_status_is_unknown_not_cancelled() {
    let items: Vec<CancelItem> = ["mp-a", "mp-b", "mp-c"]
        .iter()
        .map(|id| CancelItem {
            symbol: "BTCUSDT".into(),
            order_link_id: (*id).into(),
            order_id: None,
        })
        .collect();
    // Bybit answers for one order only, and that one's status has no code.
    let reply = json_reply(
        200,
        r#"{"retCode":0,"retMsg":"OK","result":{"list":[{"symbol":"BTCUSDT","orderId":"1","orderLinkId":"mp-a"}]},"retExtInfo":{"list":[{"msg":"OK"}]},"time":1700000000123}"#,
    );
    let (client, _) = canned_client(vec![reply]);
    let results = client.cancel_batch(&items).await.unwrap();
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|result| result.code.is_none()));
    assert_eq!(results[2].order_link_id, "mp-c");
    assert_eq!(results[0].order_id, "1");
}

#[tokio::test]
async fn a_time_answer_without_a_time_is_unknown_and_sync_uses_the_midpoint() {
    let reply = json_reply(
        200,
        r#"{"retCode":0,"retMsg":"OK","result":{"timeSecond":"1"},"retExtInfo":{}}"#,
    );
    let (client, _) = canned_client(vec![reply]);
    assert!(matches!(
        client.server_time().await,
        Err(BybitError::Unknown(_))
    ));
    // The clock reads ...000 before the call and ...200 after: the midpoint is ...100, Bybit
    // said ...123, so the offset is 23.
    let readings = Arc::new(Mutex::new(vec![1_700_000_000_200_i64, 1_700_000_000_000]));
    let transport = Canned::new(vec![ok_reply("{}")]);
    let client = BybitClient::new(BybitEnv::Live, Credentials::new("k", "s"), Some(transport))
        .with_clock(move || readings.lock().unwrap().pop().unwrap());
    assert_eq!(client.sync_time().await.unwrap(), 23);
    assert_eq!(client.time_offset_ms(), 23);
}

#[tokio::test]
async fn sequence_numbers_are_per_symbol() {
    let fake = FakeBybit::new();
    let client = fake.client();
    client.create_order(&buy("mp-b1")).await.unwrap();
    client
        .create_order(&CreateOrder::market("ETHUSDT", Side::Buy, "0.1", "mp-e1"))
        .await
        .unwrap();
    client.create_order(&buy("mp-b2")).await.unwrap();
    let seqs = |rows: Vec<Execution>| -> Vec<String> {
        rows.into_iter().rev().map(|row| row.seq).collect()
    };
    let btc = client.executions(&history("BTCUSDT")).await.unwrap().list;
    let eth = client.executions(&history("ETHUSDT")).await.unwrap().list;
    assert_eq!(seqs(btc), ["1", "2"]);
    assert_eq!(seqs(eth), ["1"]);
}

#[tokio::test]
async fn invalid_requests_are_refused_before_sending() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let long = "x".repeat(37);
    assert!(matches!(
        client.create_order(&buy(&long)).await,
        Err(BybitError::Invalid(_))
    ));
    assert!(matches!(
        client.create_order(&buy("bad id!")).await,
        Err(BybitError::Invalid(_))
    ));
    let mut reduce = buy("mp-r");
    reduce.reduce_only = Some(true);
    reduce.stop_loss = Some("70000".into());
    assert!(matches!(
        client.create_order(&reduce).await,
        Err(BybitError::Invalid(_))
    ));
    let items: Vec<CancelItem> = (0..21)
        .map(|n| CancelItem {
            symbol: "BTCUSDT".into(),
            order_link_id: format!("mp-{n}"),
            order_id: None,
        })
        .collect();
    assert!(matches!(
        client.cancel_batch(&items).await,
        Err(BybitError::Invalid(_))
    ));
    assert!(fake.state().requests.is_empty());
}

#[test]
fn credentials_never_show() {
    let credentials = Credentials::new("api-key-value", "secret-value");
    let text = format!("{credentials:?}");
    assert!(!text.contains("api-key-value") && !text.contains("secret-value"));
    let client = BybitClient::new(BybitEnv::Demo, credentials, None);
    let text = format!("{client:?}");
    assert!(!text.contains("api-key-value") && !text.contains("secret-value"));
}

#[tokio::test]
async fn a_wrong_key_secret_or_clock_is_refused_and_sync_time_fixes_the_clock() {
    let fake = FakeBybit::new();
    let wrong_key = BybitClient::new(
        BybitEnv::Demo,
        Credentials::new("nope", fake::SECRET_KEY),
        Some(fake.transport()),
    );
    assert!(matches!(
        wrong_key.account_info().await,
        Err(BybitError::Rejection { code: 10003, .. })
    ));
    let wrong_secret = BybitClient::new(
        BybitEnv::Demo,
        Credentials::new(fake::API_KEY, "nope"),
        Some(fake.transport()),
    );
    assert!(matches!(
        wrong_secret.account_info().await,
        Err(BybitError::Rejection { code: 10004, .. })
    ));

    // Bybit's clock is 30 s ahead: the window check fails, and a write is Unknown.
    fake.state().clock_skew_ms = 30_000;
    let client = fake.client();
    assert!(matches!(
        client.account_info().await,
        Err(BybitError::Rejection { code: 10002, .. })
    ));
    assert!(matches!(
        client.create_order(&buy("mp-skew")).await,
        Err(BybitError::Unknown(_))
    ));
    let offset = client.sync_time().await.unwrap();
    assert!((29_000..=31_000).contains(&offset), "{offset}");
    client.account_info().await.unwrap();
    client.create_order(&buy("mp-skew")).await.unwrap();
}

#[tokio::test]
async fn a_market_order_fills_and_shows_in_every_view() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let flat = client
        .positions(PositionTarget::Symbol("BTCUSDT"), None)
        .await
        .unwrap();
    assert_eq!(flat.list.len(), 1);
    assert_eq!(
        (
            flat.list[0].position_idx,
            flat.list[0].side.as_str(),
            flat.list[0].size.as_str()
        ),
        (Some(0), "", "0")
    );
    assert!(client
        .positions(PositionTarget::SettleCoin("USDT"), None)
        .await
        .unwrap()
        .list
        .is_empty());

    let ack = client.create_order(&buy("mp-e1")).await.unwrap();
    assert_eq!(ack.order_link_id, "mp-e1");
    let held = client
        .positions(PositionTarget::SettleCoin("USDT"), None)
        .await
        .unwrap();
    assert_eq!(held.list.len(), 1);
    assert_eq!(
        (
            held.list[0].side.as_str(),
            held.list[0].size.as_str(),
            held.list[0].avg_price.as_str()
        ),
        ("Buy", "0.01", "75000")
    );
    let order = &client
        .order_realtime(&OrderQuery::by_link_id("BTCUSDT", "mp-e1"))
        .await
        .unwrap()
        .list[0];
    assert_eq!(order.order_status, "Filled");
    assert_eq!(
        (order.avg_price.as_str(), order.cum_exec_qty.as_str()),
        ("75000", "0.01")
    );

    // Close it higher: two executions with increasing seq, and one closed-pnl row.
    fake.set_price("BTCUSDT", "76000");
    let mut close = CreateOrder::market("BTCUSDT", Side::Sell, "0.01", "mp-x1");
    close.reduce_only = Some(true);
    client.create_order(&close).await.unwrap();
    assert!(fake.position("BTCUSDT").is_none());
    let executions = client.executions(&history("BTCUSDT")).await.unwrap();
    assert_eq!(executions.list.len(), 2);
    let (newest, oldest) = (&executions.list[0], &executions.list[1]);
    assert_eq!(newest.order_link_id, "mp-x1");
    assert_eq!(
        (newest.closed_size.as_deref(), oldest.closed_size.as_deref()),
        (Some("0.01"), Some(""))
    );
    assert!(newest.seq.parse::<i64>().unwrap() > oldest.seq.parse::<i64>().unwrap());
    assert!(newest.exec_time.parse::<i64>().unwrap() > oldest.exec_time.parse::<i64>().unwrap());
    assert_eq!(newest.exec_type, "Trade");
    let pnl = client.closed_pnl(&history("BTCUSDT")).await.unwrap();
    assert_eq!(pnl.list.len(), 1);
    assert_eq!(
        (
            pnl.list[0].avg_entry_price.as_str(),
            pnl.list[0].avg_exit_price.as_str()
        ),
        ("75000", "76000")
    );
    // 0.01 * 1000 = 10, less the closing fee (76000 * 0.01 * 0.00055 = 0.418).
    assert_eq!(pnl.list[0].closed_pnl, "9.582");
    // The wallet moved by that and the entry fee (75000 * 0.01 * 0.00055 = 0.4125).
    let wallet = client.wallet_balance().await.unwrap();
    assert_eq!(wallet.coin("USDT").unwrap().wallet_balance, "10009.1695");
    // A duplicate link id is a rejection.
    assert!(matches!(
        client.create_order(&buy("mp-e1")).await,
        Err(BybitError::Rejection { code: 110072, .. })
    ));
}

#[tokio::test]
async fn attached_legs_are_created_on_fill_and_linked_to_the_entry() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let mut entry = buy("mp-entry");
    entry.take_profit = Some("80000".into());
    entry.stop_loss = Some("70000".into());
    entry.tpsl_mode = Some("Partial".into());
    entry.tp_order_type = Some("Market".into());
    entry.sl_order_type = Some("Market".into());
    client.create_order(&entry).await.unwrap();

    let legs = client
        .order_realtime(&OrderQuery {
            symbol: Some("BTCUSDT".into()),
            order_filter: Some("tpslOrder".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(legs.list.len(), 2);
    for leg in &legs.list {
        assert_eq!(leg.parent_order_link_id, "mp-entry");
        assert_ne!(leg.order_link_id, "mp-entry");
        assert!(leg.order_link_id.starts_with("fake-leg-"));
        assert_eq!(
            (
                leg.order_status.as_str(),
                leg.side.as_str(),
                leg.qty.as_str()
            ),
            ("Untriggered", "Sell", "0.01")
        );
        assert!(leg.reduce_only && leg.close_on_trigger);
    }
    let tp = legs
        .list
        .iter()
        .find(|leg| leg.stop_order_type == "PartialTakeProfit")
        .unwrap();
    let sl = legs
        .list
        .iter()
        .find(|leg| leg.stop_order_type == "PartialStopLoss")
        .unwrap();
    assert_eq!(
        (tp.trigger_price.as_str(), tp.trigger_direction),
        ("80000", 1)
    );
    assert_eq!(
        (sl.trigger_price.as_str(), sl.trigger_direction),
        ("70000", 2)
    );
    assert_eq!(fake.leg_ids("mp-entry").len(), 2);

    // The stop is hit: the leg fills, the position closes, the other leg is deactivated.
    fake.set_price("BTCUSDT", "69000");
    assert!(fake.position("BTCUSDT").is_none());
    assert_eq!(
        fake.order_status(&sl.order_link_id).as_deref(),
        Some("Filled")
    );
    assert_eq!(
        fake.order_status(&tp.order_link_id).as_deref(),
        Some("Deactivated")
    );
}

#[tokio::test]
async fn conditional_orders_trigger_on_the_price_set_in_the_fake() {
    let fake = FakeBybit::new();
    let client = fake.client();
    client.create_order(&buy("mp-e")).await.unwrap();
    let mut stop = CreateOrder::market("BTCUSDT", Side::Sell, "0.01", "mp-stop");
    stop.reduce_only = Some(true);
    stop.close_on_trigger = Some(true);
    stop.trigger_price = Some("74000".into());
    stop.trigger_direction = Some(2);
    stop.trigger_by = Some("LastPrice".into());
    client.create_order(&stop).await.unwrap();
    let order = &client
        .order_realtime(&OrderQuery::by_link_id("BTCUSDT", "mp-stop"))
        .await
        .unwrap()
        .list[0];
    assert_eq!(
        (
            order.order_status.as_str(),
            order.stop_order_type.as_str(),
            order.trigger_price.as_str()
        ),
        ("Untriggered", "Stop", "74000")
    );
    fake.set_price("BTCUSDT", "74500");
    assert_eq!(fake.order_status("mp-stop").as_deref(), Some("Untriggered"));
    fake.set_price("BTCUSDT", "73900");
    assert_eq!(fake.order_status("mp-stop").as_deref(), Some("Filled"));
    assert!(fake.position("BTCUSDT").is_none());

    // One that is cancelled never fires.
    fake.set_price("BTCUSDT", "75000");
    client.create_order(&buy("mp-e2")).await.unwrap();
    let mut late = CreateOrder::market("BTCUSDT", Side::Sell, "0.01", "mp-late");
    late.reduce_only = Some(true);
    late.trigger_price = Some("70000".into());
    late.trigger_direction = Some(2);
    client.create_order(&late).await.unwrap();
    let results = client
        .cancel_batch(&[
            CancelItem {
                symbol: "BTCUSDT".into(),
                order_link_id: "mp-late".into(),
                order_id: None,
            },
            CancelItem {
                symbol: "BTCUSDT".into(),
                order_link_id: "mp-missing".into(),
                order_id: None,
            },
        ])
        .await
        .unwrap();
    assert_eq!((results[0].code, results[1].code), (Some(0), Some(110001)));
    assert_eq!(results[1].msg, "Order does not exist");
    fake.set_price("BTCUSDT", "60000");
    assert_eq!(fake.order_status("mp-late").as_deref(), Some("Cancelled"));
    assert!(fake.position("BTCUSDT").is_some());
}

#[tokio::test]
async fn realtime_and_history_visibility() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let mut limit = buy("mp-rest");
    limit.order_type = OrderType::Limit;
    limit.price = Some("70000".into());
    client.create_order(&limit).await.unwrap();
    assert_eq!(fake.order_status("mp-rest").as_deref(), Some("New"));
    client.cancel_order("BTCUSDT", "mp-rest").await.unwrap();

    let query = OrderQuery::by_link_id("BTCUSDT", "mp-rest");
    // A cancelled order is in realtime (recent closed) and in history.
    assert_eq!(
        client.order_realtime(&query).await.unwrap().list[0].order_status,
        "Cancelled"
    );
    assert_eq!(client.order_history(&query).await.unwrap().list.len(), 1);
    // After 25 hours an unfilled cancelled order is gone from history.
    // Bybit's clock moves on; the client re-reads it, as the plugin does at session start.
    fake.advance_time(25 * 3_600_000);
    client.sync_time().await.unwrap();
    assert!(client.order_history(&query).await.unwrap().list.is_empty());
    // A filled one is still there after 3 days.
    client.create_order(&buy("mp-filled")).await.unwrap();
    fake.advance_time(3 * 86_400_000);
    client.sync_time().await.unwrap();
    let filled = OrderQuery::by_link_id("BTCUSDT", "mp-filled");
    assert_eq!(
        client.order_history(&filled).await.unwrap().list[0].order_status,
        "Filled"
    );
    // Linear needs a symbol.
    assert!(matches!(
        client.order_realtime(&OrderQuery::default()).await,
        Err(BybitError::Rejection { code: 10001, .. })
    ));
}

/// Bybit's `openOnly`: 0 (the default) lists open orders only, 1 the recent closed ones; a query
/// by `orderLinkId` ignores it.
#[tokio::test]
async fn open_only_zero_is_open_orders_and_one_is_recent_closed() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let mut resting = buy("mp-resting");
    resting.order_type = OrderType::Limit;
    resting.price = Some("70000".into());
    client.create_order(&resting).await.unwrap();
    client.create_order(&buy("mp-done")).await.unwrap();
    let links = |open_only: Option<u8>| {
        let client = &client;
        async move {
            let query = OrderQuery {
                symbol: Some("BTCUSDT".into()),
                open_only,
                ..Default::default()
            };
            let page = client.order_realtime(&query).await.unwrap();
            page.list
                .into_iter()
                .map(|row| row.order_link_id)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(links(None).await, vec!["mp-resting".to_string()]);
    assert_eq!(links(Some(0)).await, vec!["mp-resting".to_string()]);
    assert_eq!(links(Some(1)).await, vec!["mp-done".to_string()]);
    let mut by_link = OrderQuery::by_link_id("BTCUSDT", "mp-done");
    by_link.open_only = Some(0);
    assert_eq!(
        client.order_realtime(&by_link).await.unwrap().list[0].order_status,
        "Filled"
    );
}

#[tokio::test]
async fn a_partial_fill_and_a_system_close() {
    let fake = FakeBybit::new();
    let client = fake.client();
    let mut limit = CreateOrder::market("ETHUSDT", Side::Buy, "1", "mp-part");
    limit.order_type = OrderType::Limit;
    limit.price = Some("2900".into());
    client.create_order(&limit).await.unwrap();
    fake.fill_resting("mp-part", "0.4");
    let row = &client
        .order_realtime(&OrderQuery::by_link_id("ETHUSDT", "mp-part"))
        .await
        .unwrap()
        .list[0];
    assert_eq!(
        (
            row.order_status.as_str(),
            row.cum_exec_qty.as_str(),
            row.avg_price.as_str()
        ),
        ("PartiallyFilled", "0.4", "2900")
    );
    fake.system_close("ETHUSDT", "BustTrade");
    assert!(fake.position("ETHUSDT").is_none());
    let executions = client
        .executions(&HistoryQuery {
            exec_type: Some("BustTrade".into()),
            ..history("ETHUSDT")
        })
        .await
        .unwrap();
    assert_eq!(executions.list.len(), 1);
    assert_eq!(executions.list[0].order_link_id, "");
    assert_eq!(executions.list[0].side, "Sell");
}

#[tokio::test]
async fn account_modes_the_fake_can_report() {
    let fake = FakeBybit::new();
    let client = fake.client();
    fake.state().hedge_mode = true;
    let rows = client
        .positions(PositionTarget::Symbol("BTCUSDT"), None)
        .await
        .unwrap();
    let mut idx: Vec<Option<i64>> = rows.list.iter().map(|row| row.position_idx).collect();
    idx.sort();
    assert_eq!(idx, [Some(1), Some(2)]);
    // A one-way order is refused in hedge mode.
    assert!(matches!(
        client.create_order(&buy("mp-h")).await,
        Err(BybitError::Rejection { code: 10001, .. })
    ));
}

/// A conditional order whose trigger the price already passed (`110092`, `110093`) is refused
/// with the kind the engine waits on for a fresh quote, as with OKX's codes.
#[tokio::test]
async fn trigger_already_passed_kind() {
    for code in [110092, 110093] {
        let (client, _) = canned_client(vec![code_reply(code, "expect Rising")]);
        let error = client.create_order(&buy("mp-abc")).await.unwrap_err();
        match VenueError::from(error) {
            VenueError::Rejection { kind, .. } => {
                assert_eq!(kind, Some(RejectKind::TriggerWouldFireNow), "{code}")
            }
            other => panic!("{other:?}"),
        }
    }
}
