//! The client against canned answers and against the fake Binance. Nothing here contacts Binance.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use mochi_binance::fake::{self, FakeBinance, Fault};
use mochi_binance::*;
use mochi_exchange::venue::{RejectKind, VenueError};

const DAY_MS: i64 = 86_400_000;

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

fn code_reply(status: u16, code: i64, msg: &str) -> Result<HttpReply, String> {
    json_reply(status, &format!(r#"{{"code":{code},"msg":"{msg}"}}"#))
}

fn copy(reply: &Result<HttpReply, String>) -> Result<HttpReply, String> {
    match reply {
        Ok(reply) => json_reply(reply.status, &String::from_utf8_lossy(&reply.body)),
        Err(text) => Err(text.clone()),
    }
}

fn canned_client(replies: Vec<Result<HttpReply, String>>) -> (BinanceClient, Arc<Canned>) {
    let transport = Canned::new(replies);
    let client = BinanceClient::new(
        BinanceEnv::Live,
        Credentials::new("binance-test-key", "binance-test-secret"),
        Some(transport.clone()),
    )
    .with_clock(|| 1_700_000_000_000);
    (client, transport)
}

fn buy(client_id: &str) -> NewOrder {
    NewOrder::market("BTCUSDT", Side::Buy, "0.001", client_id)
}

fn stop(client_id: &str, side: Side, quantity: &str, trigger: &str) -> NewAlgo {
    NewAlgo {
        symbol: "BTCUSDT".into(),
        side,
        order_type: AlgoOrderType::StopMarket,
        quantity: quantity.into(),
        trigger_price: Some(trigger.into()),
        activate_price: None,
        callback_rate: None,
        client_algo_id: client_id.into(),
    }
}

fn rejection_kind(error: BinanceError) -> Option<RejectKind> {
    match VenueError::from(error) {
        VenueError::Rejection { kind, .. } => kind,
        other => panic!("not a rejection: {other:?}"),
    }
}

#[test]
fn signature_matches_binance_example() {
    // Binance's own documented example (secret and totalParams from its signing guide), and the
    // same with totalParams split between the query and the body. The expected values come from
    // Node, independent of this crate:
    //   node -e "console.log(require('crypto').createHmac('sha256',SECRET).update(PAYLOAD).digest('hex'))"
    let secret = "NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j";
    assert_eq!(
        sign(
            secret,
            "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559"
        ),
        "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71"
    );
    // Query then body, concatenated without a separator.
    assert_eq!(
        sign(
            secret,
            &format!(
                "{}{}",
                "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC",
                "quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559"
            )
        ),
        "0fd168b8ddb4876a0358a8d14d0c9f3da0e9b20c5d52b2a00fcf7d1c602f9a77"
    );
}

#[tokio::test]
async fn the_request_carries_the_signed_bytes_and_headers() {
    let (client, transport) = canned_client(vec![
        json_reply(
            200,
            r#"{"orderId":7,"clientOrderId":"mp-abc","status":"FILLED"}"#,
        ),
        json_reply(
            200,
            r#"{"orderId":7,"clientOrderId":"mp-abc","status":"FILLED"}"#,
        ),
        json_reply(
            200,
            r#"{"orderId":7,"clientOrderId":"mp-abc","status":"CANCELED"}"#,
        ),
        json_reply(
            200,
            r#"{"ipRestrict":false,"enableWithdrawals":false,"enableInternalTransfer":false,"enableFutures":true,"permitsUniversalTransfer":false}"#,
        ),
        json_reply(200, r#"{"serverTime":1700000000500}"#),
    ]);
    let order = client.new_order(&buy("mp-abc")).await.unwrap();
    assert_eq!((order.order_id, order.status.as_str()), (7, "FILLED"));
    client
        .query_order("BTCUSDT", OrderRef::Client("mp-abc"))
        .await
        .unwrap();
    client
        .cancel_order("BTCUSDT", OrderRef::Client("mp-abc"))
        .await
        .unwrap();
    client.api_restrictions().await.unwrap();
    client.server_time().await.unwrap();
    let seen = transport.seen.lock().unwrap();
    let header = |index: usize, name: &str| {
        seen[index]
            .2
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };

    // A POST: everything in the form body, signed as sent, the signature last.
    let (method, url, _, body) = &seen[0];
    assert_eq!(
        (method.as_str(), url.as_str()),
        ("POST", "https://fapi.binance.com/fapi/v1/order")
    );
    // node: createHmac('sha256','binance-test-secret').update(<the body before &signature>)
    assert_eq!(
        body.as_deref(),
        Some(
            "symbol=BTCUSDT&side=BUY&type=MARKET&quantity=0.001&newClientOrderId=mp-abc&newOrderRespType=RESULT&recvWindow=5000&timestamp=1700000000000&signature=df49ffcfaecfe6f54f3f52aa2048b2fca13f1c0a7589ee04d9c302bc6fc66b30"
        )
    );
    assert_eq!(
        header(0, "X-MBX-APIKEY").as_deref(),
        Some("binance-test-key")
    );
    assert_eq!(
        header(0, "Content-Type").as_deref(),
        Some("application/x-www-form-urlencoded")
    );

    // A GET and a DELETE: everything in the query, no body.
    // node: createHmac('sha256','binance-test-secret')
    //   .update('symbol=BTCUSDT&origClientOrderId=mp-abc&recvWindow=5000&timestamp=1700000000000')
    let signed = "symbol=BTCUSDT&origClientOrderId=mp-abc&recvWindow=5000&timestamp=1700000000000&signature=d0fdf7b4f83f9a2fa32e5e8440791821b0adb9fd3bd56eaa7cee588b2d3fc358";
    for (index, expected) in [(1, "GET"), (2, "DELETE")] {
        let (method, url, _, body) = &seen[index];
        assert_eq!(method, expected);
        assert_eq!(
            url,
            &format!("https://fapi.binance.com/fapi/v1/order?{signed}")
        );
        assert!(body.is_none());
        assert_eq!(
            header(index, "X-MBX-APIKEY").as_deref(),
            Some("binance-test-key")
        );
    }

    // The key's permissions come from the spot host; the clock is public and unsigned.
    assert!(seen[3].1.starts_with(
        "https://api.binance.com/sapi/v1/account/apiRestrictions?recvWindow=5000&timestamp="
    ));
    assert_eq!(seen[4].1, "https://fapi.binance.com/fapi/v1/time");
    assert!(seen[4].2.is_empty());
}

#[test]
fn hosts_per_environment() {
    assert_eq!(BinanceEnv::Live.futures_base(), "https://fapi.binance.com");
    assert_eq!(
        BinanceEnv::Demo.futures_base(),
        "https://demo-fapi.binance.com"
    );
    assert_eq!(BinanceEnv::Live.spot_base(), "https://api.binance.com");
    assert_eq!(BinanceEnv::Demo.spot_base(), "https://demo-api.binance.com");
    assert_eq!(BinanceEnv::Demo.as_str(), "BINANCE_DEMO");
    assert_eq!(BinanceEnv::Live.as_str(), "BINANCE_LIVE");
}

/// The engine places a fill's stop again only once a request signed with this recvWindow can no
/// longer be accepted: Binance's window, plus a minute for the plugin's queue and clock skew.
#[test]
fn fill_stop_wait_is_recv_window_plus_a_minute() {
    assert_eq!(
        mochi_binance::client::RECV_WINDOW.parse::<i64>().unwrap() + 60_000,
        mochi_exchange::engine::FILL_STOP_REPLACE_AFTER_MS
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
        ("http 500 with a code", code_reply(500, -1000, "An unknown error occurred")),
        ("http 503 -1008", code_reply(503, -1008, "Server is currently overloaded")),
        ("http 408", json_reply(408, "")),
        (
            "-1007",
            code_reply(
                400,
                -1007,
                "Timeout waiting for response from backend server. Send status unknown; execution status unknown.",
            ),
        ),
        ("-1006", code_reply(400, -1006, "Unexpected response. Execution status unknown.")),
        ("-1000", code_reply(400, -1000, "An unknown error occurred")),
        ("-1001", code_reply(400, -1001, "Internal error; unable to process your request.")),
        ("-1008 at 200", code_reply(200, -1008, "Server is currently overloaded")),
        ("http 429", code_reply(429, -1003, "Too many requests")),
        ("http 418", code_reply(418, -1003, "Way too many requests; IP banned")),
        ("http 429 without json", json_reply(429, "")),
        ("http 403 waf", json_reply(403, "<html>Forbidden</html>")),
        ("unreadable body", json_reply(200, "not json")),
        ("empty body", json_reply(200, "")),
    ];
    for (name, reply) in causes {
        for write in ["order", "algo", "cancel"] {
            let (client, _) = canned_client(vec![copy(&reply)]);
            let error = match write {
                "order" => client.new_order(&buy("mp-abc")).await.map(|_| ()),
                "algo" => client
                    .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
                    .await
                    .map(|_| ()),
                _ => client
                    .cancel_order("BTCUSDT", OrderRef::Client("mp-abc"))
                    .await
                    .map(|_| ()),
            }
            .unwrap_err();
            assert!(
                matches!(error, BinanceError::Unknown(_)),
                "{name} ({write}): {error:?}"
            );
            assert!(
                !matches!(VenueError::from(error), VenueError::Rejection { .. }),
                "{name} ({write})"
            );
        }
    }
    // On a read, a rate limit or an overload is a plain refusal: nothing was written.
    let (client, _) = canned_client(vec![code_reply(
        400,
        -1008,
        "Server is currently overloaded",
    )]);
    assert!(matches!(
        client.position_mode().await.unwrap_err(),
        BinanceError::Rejection { code: -1008, .. }
    ));
    let (client, _) = canned_client(vec![code_reply(429, -1003, "Too many requests")]);
    assert!(matches!(
        client.balance().await.unwrap_err(),
        BinanceError::Rejection { code: -1003, .. }
    ));
    // The codes whose execution status Binance calls unknown stay unknown on a read too.
    let (client, _) = canned_client(vec![code_reply(400, -1007, "Timeout")]);
    assert!(matches!(
        client.balance().await.unwrap_err(),
        BinanceError::Unknown(_)
    ));
}

#[tokio::test]
async fn lost_answer_after_the_write_leaves_the_order_to_find_by_client_id() {
    let fake = FakeBinance::new();
    let client = fake.client();
    fake.state().next_write_fault = Some(Fault::LostAnswer);
    let error = client.new_order(&buy("mp-lost")).await.unwrap_err();
    assert!(matches!(error, BinanceError::Unknown(_)));
    let found = client
        .query_order("BTCUSDT", OrderRef::Client("mp-lost"))
        .await
        .unwrap();
    assert_eq!(found.status, "FILLED");

    // Faults that apply the write first, and faults answered before anything happens.
    let cases = [
        ("mp-5xx", Fault::Http5xx, true),
        ("mp-1007", Fault::Code(-1007), true),
        ("mp-1006", Fault::Code(-1006), true),
        ("mp-1000", Fault::Code(-1000), true),
        ("mp-1001", Fault::Code(-1001), true),
        ("mp-408", Fault::Http408, false),
        ("mp-1008", Fault::Code(-1008), false),
        ("mp-429", Fault::RateLimited(429), false),
        ("mp-418", Fault::RateLimited(418), false),
        ("mp-drop", Fault::DropRequest, false),
    ];
    for (id, fault, applied) in cases {
        fake.state().next_write_fault = Some(fault.clone());
        let error = client.new_order(&buy(id)).await.unwrap_err();
        assert!(
            matches!(error, BinanceError::Unknown(_)),
            "{fault:?}: {error:?}"
        );
        assert_eq!(fake.order_status(id).is_some(), applied, "{fault:?}");
    }
    // The same for an algo.
    fake.state().next_write_fault = Some(Fault::LostAnswer);
    let error = client
        .new_algo(&stop("mp-sl-lost", Side::Sell, "0.001", "70000"))
        .await
        .unwrap_err();
    assert!(matches!(error, BinanceError::Unknown(_)));
    let algo = client
        .query_algo(OrderRef::Client("mp-sl-lost"))
        .await
        .unwrap();
    assert_eq!(algo.algo_status, "NEW");

    // An injected -2013 is a refusal that did not apply.
    fake.state().next_write_fault = Some(Fault::Code(-2013));
    let error = client.new_order(&buy("mp-2013")).await.unwrap_err();
    assert!(error.is_not_found());
    assert!(fake.order_status("mp-2013").is_none());
}

#[tokio::test]
async fn rejection_display() {
    let (client, _) = canned_client(vec![code_reply(400, -2019, "Margin is insufficient.")]);
    let error = client.new_order(&buy("mp-abc")).await.unwrap_err();
    assert_eq!(error.to_string(), "Binance -2019: Margin is insufficient.");
    match VenueError::from(error) {
        VenueError::Rejection {
            code,
            message,
            display,
            kind,
        } => {
            assert_eq!(code, "-2019");
            assert_eq!(message, "Margin is insufficient.");
            assert_eq!(display, "Binance -2019: Margin is insufficient.");
            assert_eq!(kind, None);
        }
        other => panic!("{other:?}"),
    }
    // A code without a message still reads.
    let (client, _) = canned_client(vec![json_reply(400, r#"{"code":-4164}"#)]);
    assert_eq!(
        client
            .new_order(&buy("mp-abc"))
            .await
            .unwrap_err()
            .to_string(),
        "Binance -4164: Request refused"
    );
    // A non-negative code is a success, as `marginType` answers one.
    let (client, _) = canned_client(vec![json_reply(200, r#"{"code":200,"msg":"success"}"#)]);
    client
        .set_margin_type("BTCUSDT", MarginType::Isolated)
        .await
        .unwrap();
}

#[tokio::test]
async fn not_found_kinds() {
    let fake = FakeBinance::new();
    let client = fake.client();
    // A lookup of an order or algo Binance does not have: -2013.
    let error = client
        .query_order("BTCUSDT", OrderRef::Client("mp-nothing"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Binance -2013: Order does not exist.");
    assert!(error.is_not_found());
    assert_eq!(rejection_kind(error), Some(RejectKind::NotFound));
    let error = client
        .query_algo(OrderRef::Client("mp-nothing"))
        .await
        .unwrap_err();
    assert_eq!(rejection_kind(error), Some(RejectKind::NotFound));
    // A cancel of one: -2011.
    let error = client
        .cancel_order("BTCUSDT", OrderRef::Client("mp-nothing"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Binance -2011: Unknown order sent.");
    assert_eq!(rejection_kind(error), Some(RejectKind::NotFound));
    let error = client
        .cancel_algo(OrderRef::Client("mp-nothing"))
        .await
        .unwrap_err();
    assert_eq!(rejection_kind(error), Some(RejectKind::NotFound));
    // -2011 is a not-found only on a cancel.
    let (client, _) = canned_client(vec![code_reply(400, -2011, "Unknown order sent.")]);
    let error = client.new_order(&buy("mp-abc")).await.unwrap_err();
    assert!(!error.is_not_found());
    assert_eq!(rejection_kind(error), None);
    // Other refusals carry no kind.
    let (client, _) = canned_client(vec![code_reply(400, -4116, "ClientOrderId is duplicated.")]);
    assert_eq!(
        rejection_kind(client.new_order(&buy("mp-abc")).await.unwrap_err()),
        None
    );
}

#[tokio::test]
async fn lookups_forget_unfilled_ends_after_3_days_and_everything_after_90() {
    let fake = FakeBinance::new();
    let client = fake.client();
    // Never filled, then cancelled: gone after 3 days.
    client
        .new_order(&NewOrder::limit(
            "BTCUSDT",
            Side::Buy,
            "0.001",
            "60000",
            "mp-rest",
        ))
        .await
        .unwrap();
    client
        .cancel_order("BTCUSDT", OrderRef::Client("mp-rest"))
        .await
        .unwrap();
    // Filled: kept until 90 days.
    client.new_order(&buy("mp-filled")).await.unwrap();
    // Partly filled, then cancelled: has a fill, so kept.
    client
        .new_order(&NewOrder::limit(
            "BTCUSDT",
            Side::Buy,
            "0.002",
            "60000",
            "mp-part",
        ))
        .await
        .unwrap();
    fake.fill_resting("mp-part", "0.001");
    client
        .cancel_order("BTCUSDT", OrderRef::Client("mp-part"))
        .await
        .unwrap();
    // An algo cancelled before triggering follows the same rule.
    client
        .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
        .await
        .unwrap();
    client.cancel_algo(OrderRef::Client("mp-sl")).await.unwrap();

    // Binance's clock moves on; the client re-reads it, as the plugin does at session start.
    fake.advance_time(3 * DAY_MS - 60_000);
    client.sync_time().await.unwrap();
    for id in ["mp-rest", "mp-filled", "mp-part"] {
        client
            .query_order("BTCUSDT", OrderRef::Client(id))
            .await
            .unwrap();
    }
    client.query_algo(OrderRef::Client("mp-sl")).await.unwrap();

    fake.advance_time(2 * 60_000);
    client.sync_time().await.unwrap();
    let gone = client
        .query_order("BTCUSDT", OrderRef::Client("mp-rest"))
        .await
        .unwrap_err();
    assert!(gone.is_not_found());
    assert!(client
        .query_algo(OrderRef::Client("mp-sl"))
        .await
        .unwrap_err()
        .is_not_found());
    let part = client
        .query_order("BTCUSDT", OrderRef::Client("mp-part"))
        .await
        .unwrap();
    assert_eq!(
        (part.status.as_str(), part.executed_qty.as_str()),
        ("CANCELED", "0.001")
    );

    fake.advance_time(88 * DAY_MS);
    client.sync_time().await.unwrap();
    for id in ["mp-filled", "mp-part"] {
        assert!(client
            .query_order("BTCUSDT", OrderRef::Client(id))
            .await
            .unwrap_err()
            .is_not_found());
    }
}

#[tokio::test]
async fn no_change_codes_are_ok() {
    let fake = FakeBinance::new();
    let client = fake.client();
    assert_eq!(fake.margin_type("BTCUSDT"), "CROSSED");
    client
        .set_margin_type("BTCUSDT", MarginType::Isolated)
        .await
        .unwrap();
    assert_eq!(fake.margin_type("BTCUSDT"), "ISOLATED");
    // Again: Binance says -4046, which is success.
    client
        .set_margin_type("BTCUSDT", MarginType::Isolated)
        .await
        .unwrap();
    // -4059 is about the position mode, not the margin type: it confirms nothing here.
    let (client, _) = canned_client(vec![
        code_reply(400, -4046, "No need to change margin type."),
        code_reply(400, -4059, "No need to change position side."),
    ]);
    client
        .set_margin_type("BTCUSDT", MarginType::Isolated)
        .await
        .unwrap();
    assert!(matches!(
        client
            .set_margin_type("BTCUSDT", MarginType::Isolated)
            .await,
        Err(BinanceError::Rejection { code: -4059, .. })
    ));
    // Open orders and a position stay refusals.
    let (client, _) = canned_client(vec![
        code_reply(
            400,
            -4047,
            "Margin type cannot be changed if there exists open orders.",
        ),
        code_reply(
            400,
            -4048,
            "Margin type cannot be changed if there exists position.",
        ),
    ]);
    for code in [-4047, -4048] {
        let error = client
            .set_margin_type("BTCUSDT", MarginType::Isolated)
            .await
            .unwrap_err();
        assert!(
            matches!(error, BinanceError::Rejection { code: c, kind: None, .. } if c == code),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn cross_pair_with_a_position_cannot_be_made_isolated() {
    let fake = FakeBinance::new();
    let client = fake.client();
    fake.cross_position("ETHUSDT", "SELL", "0.5");
    assert_eq!(fake.position("ETHUSDT").as_deref(), Some("-0.5"));
    let error = client
        .set_margin_type("ETHUSDT", MarginType::Isolated)
        .await
        .unwrap_err();
    assert!(matches!(error, BinanceError::Rejection { code: -4048, .. }));
    let config = client.symbol_config(Some("ETHUSDT")).await.unwrap();
    assert_eq!(config[0].margin_type, "CROSSED");
    // An open order on a pair: -4047.
    client
        .new_order(&NewOrder::limit(
            "BTCUSDT",
            Side::Buy,
            "0.001",
            "60000",
            "mp-rest",
        ))
        .await
        .unwrap();
    assert!(matches!(
        client
            .set_margin_type("BTCUSDT", MarginType::Isolated)
            .await,
        Err(BinanceError::Rejection { code: -4047, .. })
    ));
    // Multi-Assets Mode refuses isolated outright.
    fake.state().multi_assets = true;
    assert!(matches!(
        client
            .set_margin_type("SOLUSDT", MarginType::Isolated)
            .await,
        Err(BinanceError::Rejection { code: -4168, .. })
    ));
}

#[tokio::test]
async fn trigger_would_fire_kinds() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client.new_order(&buy("mp-long")).await.unwrap();
    // A sell stop above the price (75000) would fire at once.
    let error = client
        .new_algo(&stop("mp-sl", Side::Sell, "0.001", "76000"))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Binance -2021: Order would immediately trigger."
    );
    assert!(error.is_trigger_would_fire());
    assert_eq!(rejection_kind(error), Some(RejectKind::TriggerWouldFireNow));
    // A sell take profit below it too.
    let mut take_profit = stop("mp-tp", Side::Sell, "0.001", "74000");
    take_profit.order_type = AlgoOrderType::TakeProfitMarket;
    assert!(client
        .new_algo(&take_profit)
        .await
        .unwrap_err()
        .is_trigger_would_fire());
    // A trailing stop whose activation the price has passed.
    let trailing = NewAlgo {
        symbol: "BTCUSDT".into(),
        side: Side::Sell,
        order_type: AlgoOrderType::TrailingStopMarket,
        quantity: "0.001".into(),
        trigger_price: None,
        activate_price: Some("74000".into()),
        callback_rate: Some("1".into()),
        client_algo_id: "mp-tr".into(),
    };
    assert!(client
        .new_algo(&trailing)
        .await
        .unwrap_err()
        .is_trigger_would_fire());
    // The switch, whatever the price.
    fake.state().next_algo_would_fire = true;
    assert!(client
        .new_algo(&stop("mp-sl2", Side::Sell, "0.001", "70000"))
        .await
        .unwrap_err()
        .is_trigger_would_fire());
    // -4142 is the same refusal.
    let (client, _) = canned_client(vec![code_reply(
        400,
        -4142,
        "REJECT: take profit or stop order will be triggered immediately.",
    )]);
    let error = client
        .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
        .await
        .unwrap_err();
    assert_eq!(rejection_kind(error), Some(RejectKind::TriggerWouldFireNow));
}

#[tokio::test]
async fn invalid_requests_are_refused_before_sending() {
    let (client, transport) = canned_client(Vec::new());
    let too_long = "x".repeat(37);
    for id in ["", "has space", "bad#char", too_long.as_str()] {
        assert!(matches!(
            client.new_order(&buy(id)).await,
            Err(BinanceError::Invalid(_))
        ));
        assert!(matches!(
            client.new_algo(&stop(id, Side::Sell, "0.001", "1")).await,
            Err(BinanceError::Invalid(_))
        ));
        assert!(matches!(
            client.query_order("BTCUSDT", OrderRef::Client(id)).await,
            Err(BinanceError::Invalid(_))
        ));
    }
    // Binance's whole id alphabet passes the check.
    let mut order = buy("mp.a:b/c_d-E9");
    order.quantity = String::new();
    assert!(matches!(
        client.new_order(&order).await,
        Err(BinanceError::Invalid(msg)) if msg.contains("quantity")
    ));
    let mut limit = buy("mp-abc");
    limit.order_type = OrderType::Limit;
    assert!(matches!(
        client.new_order(&limit).await,
        Err(BinanceError::Invalid(_))
    ));
    let mut trailing = stop("mp-tr", Side::Sell, "0.001", "1");
    trailing.order_type = AlgoOrderType::TrailingStopMarket;
    assert!(matches!(
        client.new_algo(&trailing).await,
        Err(BinanceError::Invalid(_))
    ));
    assert!(transport.seen.lock().unwrap().is_empty());
}

#[test]
fn credentials_never_show() {
    let credentials = Credentials::new("binance-test-key", "binance-test-secret");
    assert_eq!(format!("{credentials:?}"), "Credentials { .. }");
    let client = BinanceClient::new(BinanceEnv::Demo, credentials, None);
    let shown = format!("{client:?}");
    assert!(!shown.contains("binance-test"), "{shown}");
}

#[tokio::test]
async fn a_wrong_key_secret_or_clock_is_refused_and_sync_time_fixes_the_clock() {
    let fake = FakeBinance::new();
    let wrong_key = BinanceClient::new(
        BinanceEnv::Demo,
        Credentials::new("other-key", fake::SECRET_KEY),
        Some(fake.transport()),
    );
    assert!(matches!(
        wrong_key.balance().await,
        Err(BinanceError::Rejection { code: -2015, .. })
    ));
    let wrong_secret = BinanceClient::new(
        BinanceEnv::Demo,
        Credentials::new(fake::API_KEY, "other-secret"),
        Some(fake.transport()),
    );
    assert!(matches!(
        wrong_secret.balance().await,
        Err(BinanceError::Rejection { code: -1022, .. })
    ));
    // Binance's clock is a minute ahead: a request stamped by ours is outside the window.
    fake.state().clock_skew_ms = 60_000;
    let client = fake.client();
    assert!(matches!(
        client.balance().await,
        Err(BinanceError::Rejection { code: -1021, .. })
    ));
    let offset = client.sync_time().await.unwrap();
    assert!((59_000..=61_000).contains(&offset), "{offset}");
    client.balance().await.unwrap();
    // A time answer without a usable time is unknown.
    let (client, _) = canned_client(vec![json_reply(200, r#"{"serverTime":0}"#)]);
    assert!(matches!(
        client.server_time().await,
        Err(BinanceError::Unknown(_))
    ));
}

#[tokio::test]
async fn api_restrictions_and_account_reads() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let key = client.api_restrictions().await.unwrap();
    assert!(key.can_trade() && !key.can_withdraw() && !key.can_transfer());
    {
        let mut state = fake.state();
        state.withdraw = true;
        state.futures = false;
    }
    let key = client.api_restrictions().await.unwrap();
    assert!(!key.can_trade() && key.can_withdraw());
    fake.state().internal_transfer = true;
    assert!(client.api_restrictions().await.unwrap().can_transfer());
    {
        let mut state = fake.state();
        state.internal_transfer = false;
        state.universal_transfer = true;
    }
    assert!(client.api_restrictions().await.unwrap().can_transfer());
    // Without futures permission, a write is refused; reads still work.
    assert!(matches!(
        client.new_order(&buy("mp-abc")).await,
        Err(BinanceError::Rejection { code: -2015, .. })
    ));
    client.balance().await.unwrap();

    // A permissions answer missing a flag connect decides on is unreadable, never "false".
    let (canned, _) = canned_client(vec![json_reply(
        200,
        r#"{"enableInternalTransfer":false,"enableFutures":true,"permitsUniversalTransfer":false}"#,
    )]);
    assert!(matches!(
        canned.api_restrictions().await,
        Err(BinanceError::Unknown(msg)) if msg.contains("enableWithdrawals")
    ));

    assert_eq!(
        client.spot_account_uid().await.unwrap(),
        fake::UID.to_string()
    );
    fake.state().uid = 0;
    assert!(matches!(
        client.spot_account_uid().await,
        Err(BinanceError::Unknown(_))
    ));

    assert!(
        !client
            .account_info_pm()
            .await
            .unwrap()
            .is_portfolio_margin_retail_enabled
    );
    fake.state().portfolio_margin = true;
    assert!(
        client
            .account_info_pm()
            .await
            .unwrap()
            .is_portfolio_margin_retail_enabled
    );

    assert!(!client.position_mode().await.unwrap());
    assert!(!client.multi_assets().await.unwrap());
    {
        let mut state = fake.state();
        state.hedge_mode = true;
        state.multi_assets = true;
    }
    assert!(client.position_mode().await.unwrap());
    assert!(client.multi_assets().await.unwrap());
    let (canned, _) = canned_client(vec![json_reply(200, "{}")]);
    assert!(matches!(
        canned.position_mode().await,
        Err(BinanceError::Unknown(_))
    ));
    // A Portfolio Margin flag that is missing is unreadable, never "not Portfolio Margin".
    let (canned, _) = canned_client(vec![json_reply(200, r#"{"vipLevel":0}"#)]);
    assert!(matches!(
        canned.account_info_pm().await,
        Err(BinanceError::Unknown(_))
    ));
}

#[tokio::test]
async fn a_spot_host_without_sapi_answers_404() {
    let fake = FakeBinance::new();
    let demo = fake.client();
    let live = BinanceClient::new(
        BinanceEnv::Live,
        fake::credentials(),
        Some(fake.transport()),
    );
    // Off by default: both environments read the key's permissions.
    demo.api_restrictions().await.unwrap();
    live.api_restrictions().await.unwrap();

    fake.state().sapi_missing = true;
    for client in [&demo, &live] {
        let error = client.api_restrictions().await.unwrap_err();
        assert!(error.is_missing_endpoint(), "{error:?}");
        assert_eq!(error.to_string(), "Binance returned HTTP 404");
        assert!(matches!(VenueError::from(error), VenueError::Unknown(_)));
        assert!(client
            .account_info_pm()
            .await
            .unwrap_err()
            .is_missing_endpoint());
        // `/api/v3` is not `/sapi`: the uid still reads.
        client.spot_account_uid().await.unwrap();
    }
    let recorded = fake.state().requests.clone();
    for host in ["demo-api.binance.com", "api.binance.com"] {
        assert!(recorded
            .iter()
            .any(|r| r.host == host && r.path == "/sapi/v1/account/apiRestrictions"));
    }
}

#[tokio::test]
async fn an_order_or_algo_answer_without_id_or_state_is_unknown() {
    // Writes: an acknowledgement that does not say which order, or in what state, is no outcome.
    let unreadable_orders = [
        r#"{"clientOrderId":"mp-abc","status":"FILLED"}"#,
        r#"{"orderId":0,"clientOrderId":"mp-abc","status":"FILLED"}"#,
        r#"{"orderId":7,"clientOrderId":"mp-abc"}"#,
        r#"{"orderId":7,"clientOrderId":"mp-abc","status":""}"#,
    ];
    for body in unreadable_orders {
        let (client, _) = canned_client(vec![json_reply(200, body)]);
        assert!(
            matches!(
                client.new_order(&buy("mp-abc")).await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
        let (client, _) = canned_client(vec![json_reply(200, body)]);
        assert!(
            matches!(
                client
                    .cancel_order("BTCUSDT", OrderRef::Client("mp-abc"))
                    .await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
        // Reads: never a row with id 0 or no state.
        let (client, _) = canned_client(vec![json_reply(200, body)]);
        assert!(
            matches!(
                client
                    .query_order("BTCUSDT", OrderRef::Client("mp-abc"))
                    .await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
        let (client, _) = canned_client(vec![json_reply(200, &format!("[{body}]"))]);
        assert!(
            matches!(
                client.open_orders(None).await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
    }
    let unreadable_algos = [
        r#"{"clientAlgoId":"mp-sl","algoStatus":"NEW"}"#,
        r#"{"algoId":9,"clientAlgoId":"mp-sl"}"#,
    ];
    for body in unreadable_algos {
        let (client, _) = canned_client(vec![json_reply(200, body)]);
        assert!(
            matches!(
                client
                    .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
                    .await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
        let (client, _) = canned_client(vec![json_reply(200, body)]);
        assert!(
            matches!(
                client.query_algo(OrderRef::Client("mp-sl")).await,
                Err(BinanceError::Unknown(_))
            ),
            "{body}"
        );
        let (client, _) = canned_client(vec![json_reply(200, &format!("[{body}]"))]);
        assert!(
            matches!(client.open_algos(None).await, Err(BinanceError::Unknown(_))),
            "{body}"
        );
    }
    // A full answer still reads.
    let (client, _) = canned_client(vec![json_reply(
        200,
        r#"{"algoId":9,"clientAlgoId":"mp-sl","algoStatus":"NEW"}"#,
    )]);
    assert_eq!(
        client
            .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
            .await
            .unwrap()
            .algo_id,
        9
    );
}

#[tokio::test]
async fn specs_brackets_and_funding() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let specs = client.exchange_info().await.unwrap();
    let btc = specs.iter().find(|spec| spec.symbol == "BTCUSDT").unwrap();
    assert_eq!(
        (
            btc.contract_type.as_str(),
            btc.status.as_str(),
            btc.quote_asset.as_str(),
            btc.tick_size.as_str(),
            btc.step_size.as_str(),
            btc.min_qty.as_str(),
            btc.min_notional.as_str(),
        ),
        (
            "PERPETUAL",
            "TRADING",
            "USDT",
            "0.10",
            "0.001",
            "0.001",
            "100"
        )
    );
    assert!(specs
        .iter()
        .any(|spec| spec.contract_type == "CURRENT_QUARTER"));
    assert!(specs.iter().any(|spec| spec.quote_asset == "USDC"));

    let brackets = client.leverage_bracket(Some("BTCUSDT")).await.unwrap();
    assert_eq!(brackets.len(), 1);
    let first = &brackets[0].brackets[0];
    assert_eq!(
        (
            first.initial_leverage,
            first.maint_margin_ratio.as_str(),
            first.notional_cap.as_str(),
            first.notional_floor.as_str(),
        ),
        (125, "0.004", "50000", "0")
    );
    assert_eq!(brackets[0].brackets[2].maint_margin_ratio, "0.0065");
    assert!(brackets[0].notional_coef.is_empty());
    fake.state().notional_coef = Some("1.5".into());
    let all = client.leverage_bracket(None).await.unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|row| row.notional_coef == "1.5"));
    // With one symbol, Binance may answer the object itself.
    let (canned, _) = canned_client(vec![json_reply(
        200,
        r#"{"symbol":"BTCUSDT","brackets":[{"bracket":1,"initialLeverage":125,"notionalCap":50000,"notionalFloor":0,"maintMarginRatio":0.00001,"cum":0.0}]}"#,
    )]);
    let one = canned.leverage_bracket(Some("BTCUSDT")).await.unwrap();
    assert_eq!(one[0].brackets[0].maint_margin_ratio, "0.00001");

    let funding = client.funding_info().await.unwrap();
    assert_eq!(funding.len(), 1);
    assert_eq!(
        (
            funding[0].symbol.as_str(),
            funding[0].funding_interval_hours
        ),
        ("SOLUSDT", 4)
    );
    // The public reads are unsigned.
    let recorded = fake.state().requests.clone();
    let info = recorded
        .iter()
        .find(|r| r.path == "/fapi/v1/exchangeInfo")
        .unwrap();
    assert!(info.query.is_empty());
}

#[tokio::test]
async fn leverage_range_and_isolated_reduction() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let ack = client.set_leverage("BTCUSDT", 10).await.unwrap();
    assert_eq!((ack.symbol.as_str(), ack.leverage), ("BTCUSDT", 10));
    assert_eq!(fake.leverage("BTCUSDT"), 10);
    assert!(matches!(
        client.set_leverage("BTCUSDT", 126).await,
        Err(BinanceError::Rejection { code: -4028, .. })
    ));
    client
        .set_margin_type("BTCUSDT", MarginType::Isolated)
        .await
        .unwrap();
    client.new_order(&buy("mp-long")).await.unwrap();
    assert!(matches!(
        client.set_leverage("BTCUSDT", 5).await,
        Err(BinanceError::Rejection { code: -4161, .. })
    ));
    client.set_leverage("BTCUSDT", 20).await.unwrap();
    let config = client.symbol_config(None).await.unwrap();
    let btc = config.iter().find(|row| row.symbol == "BTCUSDT").unwrap();
    assert_eq!(
        (btc.margin_type.as_str(), btc.leverage.as_str()),
        ("ISOLATED", "20")
    );
}

#[tokio::test]
async fn a_market_order_fills_and_shows_in_trades_positions_and_balance() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let order = client.new_order(&buy("mp-long")).await.unwrap();
    assert_eq!(
        (
            order.status.as_str(),
            order.executed_qty.as_str(),
            order.avg_price.as_str(),
            order.position_side.as_str(),
        ),
        ("FILLED", "0.001", "75000", "BOTH")
    );
    fake.set_price("BTCUSDT", "76000");
    let mut close = NewOrder::market("BTCUSDT", Side::Sell, "0.001", "mp-close");
    close.reduce_only = true;
    let closed = client.new_order(&close).await.unwrap();
    assert!(closed.reduce_only);

    let now = fake.state().now();
    let trades = client
        .user_trades(
            "BTCUSDT",
            TradeRange::Window {
                start: now - DAY_MS,
                end: now + 60_000,
            },
            100,
        )
        .await
        .unwrap();
    assert_eq!(trades.len(), 2);
    assert!(trades[0].id < trades[1].id, "oldest first");
    assert_eq!(trades[0].order_id, order.order_id);
    assert_eq!(trades[0].realized_pnl, "0");
    assert_eq!(trades[0].commission, "0.0375");
    assert_eq!(
        (trades[1].side.as_str(), trades[1].realized_pnl.as_str()),
        ("SELL", "1")
    );
    assert!(trades[0].buyer && !trades[1].buyer);
    let from = client
        .user_trades("BTCUSDT", TradeRange::FromId(trades[1].id), 100)
        .await
        .unwrap();
    assert_eq!(from.len(), 1);
    assert!(client.position_risk(None).await.unwrap().is_empty());

    // A short, then the views.
    let short = NewOrder::market("ETHUSDT", Side::Sell, "0.5", "mp-short");
    client.new_order(&short).await.unwrap();
    let risk = client.position_risk(Some("ETHUSDT")).await.unwrap();
    assert_eq!(
        (
            risk[0].position_amt.as_str(),
            risk[0].entry_price.as_str(),
            risk[0].position_side.as_str()
        ),
        ("-0.5", "3000", "BOTH")
    );
    let balance = client.balance().await.unwrap();
    let usdt = balance.iter().find(|row| row.asset == "USDT").unwrap();
    // 10000 + 1 realised - 0.0375 - 0.038 - 0.75 fees.
    assert_eq!(usdt.balance, "10000.1745");
    // A reduce-only order with nothing to reduce is refused.
    let mut nothing = NewOrder::market("SOLUSDT", Side::Sell, "1", "mp-none");
    nothing.reduce_only = true;
    assert!(matches!(
        client.new_order(&nothing).await,
        Err(BinanceError::Rejection { code: -2022, .. })
    ));
    // Conditional types on the order endpoint are gone since 2025-12-09.
    let (canned, _) = canned_client(vec![code_reply(
        400,
        -4120,
        "Order type not supported for this endpoint.",
    )]);
    assert!(matches!(
        canned.new_order(&buy("mp-abc")).await,
        Err(BinanceError::Rejection {
            code: -4120,
            kind: None,
            ..
        })
    ));
}

#[tokio::test]
async fn user_trades_windows() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client.new_order(&buy("mp-long")).await.unwrap();
    let now = fake.state().now();
    // More than 7 days apart is refused; so is fromId with a window.
    assert!(matches!(
        client
            .user_trades(
                "BTCUSDT",
                TradeRange::Window {
                    start: now - 8 * DAY_MS,
                    end: now,
                },
                100,
            )
            .await,
        Err(BinanceError::Rejection { code: -1127, .. })
    ));
    let (canned, transport) = canned_client(vec![json_reply(200, "[]")]);
    canned
        .user_trades("BTCUSDT", TradeRange::FromId(5), 5000)
        .await
        .unwrap();
    let url = transport.seen.lock().unwrap()[0].1.clone();
    assert!(url.contains("symbol=BTCUSDT&fromId=5&limit=1000&"), "{url}");
    // A window older than the trade misses it; after 90 days nothing is kept.
    let early = client
        .user_trades(
            "BTCUSDT",
            TradeRange::Window {
                start: now - 3 * DAY_MS,
                end: now - DAY_MS,
            },
            100,
        )
        .await
        .unwrap();
    assert!(early.is_empty());
    fake.advance_time(91 * DAY_MS);
    client.sync_time().await.unwrap();
    assert!(client
        .user_trades("BTCUSDT", TradeRange::FromId(0), 100)
        .await
        .unwrap()
        .is_empty());
    // A list that is not a list is unreadable, never empty.
    let (canned, _) = canned_client(vec![json_reply(200, "{}")]);
    assert!(matches!(
        canned
            .user_trades("BTCUSDT", TradeRange::FromId(0), 10)
            .await,
        Err(BinanceError::Unknown(_))
    ));
}

#[tokio::test]
async fn a_limit_order_rests_fills_in_parts_and_shows_as_open() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let order = client
        .new_order(&NewOrder::limit(
            "BTCUSDT",
            Side::Buy,
            "0.003",
            "74000",
            "mp-limit",
        ))
        .await
        .unwrap();
    assert_eq!(order.status, "NEW");
    assert_eq!(order.time_in_force, "GTC");
    assert_eq!(client.open_orders(None).await.unwrap().len(), 1);
    // positionRisk lists a pair with an open order even when flat.
    assert_eq!(
        client.position_risk(None).await.unwrap()[0].position_amt,
        "0"
    );
    fake.fill_resting("mp-limit", "0.001");
    let part = client
        .query_order("BTCUSDT", OrderRef::Id(order.order_id))
        .await
        .unwrap();
    assert_eq!(
        (part.status.as_str(), part.executed_qty.as_str()),
        ("PARTIALLY_FILLED", "0.001")
    );
    fake.set_price("BTCUSDT", "73900");
    let filled = client
        .query_order("BTCUSDT", OrderRef::Client("mp-limit"))
        .await
        .unwrap();
    assert_eq!(
        (filled.status.as_str(), filled.avg_price.as_str()),
        ("FILLED", "74000")
    );
    assert!(client
        .open_orders(Some("BTCUSDT"))
        .await
        .unwrap()
        .is_empty());
    assert_eq!(fake.position("BTCUSDT").as_deref(), Some("0.003"));
    // A price off the tick is refused.
    assert!(matches!(
        client
            .new_order(&NewOrder::limit(
                "BTCUSDT",
                Side::Buy,
                "0.001",
                "74000.05",
                "mp-tick"
            ))
            .await,
        Err(BinanceError::Rejection { code: -4014, .. })
    ));
    // A duplicate client id is refused.
    assert!(matches!(
        client
            .new_order(&NewOrder::limit(
                "BTCUSDT",
                Side::Buy,
                "0.001",
                "70000",
                "mp-limit"
            ))
            .await,
        Err(BinanceError::Rejection { code: -4116, .. })
    ));
}

#[tokio::test]
async fn algos_trigger_reduce_only_on_the_last_price() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client
        .new_order(&NewOrder::market("BTCUSDT", Side::Buy, "0.002", "mp-long"))
        .await
        .unwrap();
    let sl = client
        .new_algo(&stop("mp-sl", Side::Sell, "0.002", "70000"))
        .await
        .unwrap();
    assert_eq!(
        (
            sl.algo_status.as_str(),
            sl.order_type.as_str(),
            sl.working_type.as_str()
        ),
        ("NEW", "STOP_MARKET", "CONTRACT_PRICE")
    );
    assert!(sl.reduce_only && !sl.close_position && !sl.price_protect);
    let mut tp = stop("mp-tp", Side::Sell, "0.002", "80000");
    tp.order_type = AlgoOrderType::TakeProfitMarket;
    client.new_algo(&tp).await.unwrap();
    assert_eq!(client.open_algos(Some("BTCUSDT")).await.unwrap().len(), 2);

    // The take profit fires, closing the position with an order of its own.
    fake.set_price("BTCUSDT", "80000");
    let fired = client.query_algo(OrderRef::Client("mp-tp")).await.unwrap();
    assert_eq!(
        (fired.algo_status.as_str(), fired.actual_qty.as_str()),
        ("FINISHED", "0.002")
    );
    let actual: i64 = fired.actual_order_id.parse().unwrap();
    let order = client
        .query_order("BTCUSDT", OrderRef::Id(actual))
        .await
        .unwrap();
    assert!(order.reduce_only);
    assert_eq!(
        (order.status.as_str(), order.side.as_str()),
        ("FILLED", "SELL")
    );
    assert_eq!(fake.position("BTCUSDT"), None);

    // The stop is still waiting; when it fires there is nothing to reduce.
    assert_eq!(fake.algo_status("mp-sl").as_deref(), Some("NEW"));
    fake.set_price("BTCUSDT", "69000");
    let fired = client.query_algo(OrderRef::Id(sl.algo_id)).await.unwrap();
    assert_eq!(
        (fired.algo_status.as_str(), fired.actual_qty.as_str()),
        ("FINISHED", "0")
    );
    assert_eq!(fake.position("BTCUSDT"), None);
    let cancel = client
        .cancel_algo(OrderRef::Id(sl.algo_id))
        .await
        .unwrap_err();
    assert!(cancel.is_not_found());
}

#[tokio::test]
async fn a_trailing_stop_activates_then_follows_the_best_price() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client.new_order(&buy("mp-long")).await.unwrap();
    let trailing = NewAlgo {
        symbol: "BTCUSDT".into(),
        side: Side::Sell,
        order_type: AlgoOrderType::TrailingStopMarket,
        quantity: "0.001".into(),
        trigger_price: None,
        activate_price: Some("76000".into()),
        callback_rate: Some("1".into()),
        client_algo_id: "mp-tr".into(),
    };
    let placed = client.new_algo(&trailing).await.unwrap();
    assert_eq!(
        (
            placed.activate_price.as_str(),
            placed.callback_rate.as_str()
        ),
        ("76000", "1")
    );
    fake.set_price("BTCUSDT", "77000"); // activates
    fake.set_price("BTCUSDT", "78000"); // new best
    fake.set_price("BTCUSDT", "77300"); // 0.9% back: waits
    assert_eq!(fake.algo_status("mp-tr").as_deref(), Some("NEW"));
    fake.set_price("BTCUSDT", "77200"); // 1.03% back: fires
    assert_eq!(fake.algo_status("mp-tr").as_deref(), Some("FINISHED"));
    assert_eq!(fake.position("BTCUSDT"), None);
    // A callback rate outside [0.1, 20] is refused.
    for (n, rate) in ["20.1", "0.05"].iter().enumerate() {
        let mut wide = trailing.clone();
        wide.client_algo_id = format!("mp-wide-{n}");
        wide.activate_price = None;
        wide.callback_rate = Some(rate.to_string());
        assert!(matches!(
            client.new_algo(&wide).await,
            Err(BinanceError::Rejection { code: -4044, .. })
        ));
    }
}

#[tokio::test]
async fn algo_limit_is_200_across_symbols() {
    let fake = FakeBinance::new();
    let client = fake.client();
    for index in 0..fake::ALGO_LIMIT {
        let symbol = if index % 2 == 0 { "BTCUSDT" } else { "ETHUSDT" };
        let mut algo = stop(&format!("mp-sl-{index}"), Side::Sell, "0.001", "100");
        algo.symbol = symbol.into();
        client.new_algo(&algo).await.unwrap();
    }
    assert_eq!(
        client.open_algos(None).await.unwrap().len(),
        fake::ALGO_LIMIT
    );
    assert!(matches!(
        client
            .new_algo(&stop("mp-one-more", Side::Sell, "0.001", "100"))
            .await,
        Err(BinanceError::Rejection { code: -4045, .. })
    ));
}

#[tokio::test]
async fn liquidation_and_adl_orders_are_named_autoclose() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client.new_order(&buy("mp-long")).await.unwrap();
    fake.set_price("BTCUSDT", "70000");
    fake.liquidate("BTCUSDT");
    assert_eq!(fake.position("BTCUSDT"), None);
    let trades = client
        .user_trades("BTCUSDT", TradeRange::FromId(0), 100)
        .await
        .unwrap();
    let liquidation = trades.last().unwrap();
    assert_eq!(liquidation.realized_pnl, "-5");
    let order = client
        .query_order("BTCUSDT", OrderRef::Id(liquidation.order_id))
        .await
        .unwrap();
    assert!(
        order.client_order_id.starts_with("autoclose-"),
        "{}",
        order.client_order_id
    );
    assert_eq!(order.time_in_force, "IOC");

    client
        .new_order(&NewOrder::market("ETHUSDT", Side::Sell, "0.1", "mp-short"))
        .await
        .unwrap();
    fake.auto_deleverage("ETHUSDT");
    assert_eq!(fake.position("ETHUSDT"), None);
    let trades = client
        .user_trades("ETHUSDT", TradeRange::FromId(0), 100)
        .await
        .unwrap();
    let order = client
        .query_order("ETHUSDT", OrderRef::Id(trades.last().unwrap().order_id))
        .await
        .unwrap();
    assert!(order.client_order_id.starts_with("adl_autoclose"));
}

#[tokio::test]
async fn hedge_mode_refuses_one_way_orders() {
    let fake = FakeBinance::new();
    fake.state().hedge_mode = true;
    let client = fake.client();
    assert!(matches!(
        client.new_order(&buy("mp-abc")).await,
        Err(BinanceError::Rejection { code: -4061, .. })
    ));
}

#[tokio::test]
async fn down_and_wrong_host() {
    let fake = FakeBinance::new();
    fake.state().down = true;
    let client = fake.client();
    assert!(matches!(
        client.position_mode().await,
        Err(BinanceError::Unknown(_))
    ));
    fake.state().down = false;
    // A futures path sent to the spot host finds nothing.
    let swapped = fake.client().with_base_urls(SPOT_DEMO, FAPI_DEMO);
    assert!(swapped
        .position_mode()
        .await
        .unwrap_err()
        .is_missing_endpoint());
}

/// A leverage answer that does not name this pair at this leverage confirms nothing: the change
/// may or may not have been applied, so it is `Unknown`, never success.
#[tokio::test]
async fn an_unconfirmed_leverage_answer_is_unknown() {
    let (client, _) = canned_client(vec![
        json_reply(200, "{}"),
        json_reply(
            200,
            r#"{"symbol":"ETHUSDT","leverage":10,"maxNotionalValue":"1000000"}"#,
        ),
        json_reply(
            200,
            r#"{"symbol":"BTCUSDT","leverage":5,"maxNotionalValue":"1000000"}"#,
        ),
        json_reply(
            200,
            r#"{"symbol":"BTCUSDT","leverage":10,"maxNotionalValue":"1000000"}"#,
        ),
    ]);
    for _ in 0..3 {
        assert!(matches!(
            client.set_leverage("BTCUSDT", 10).await,
            Err(BinanceError::Unknown(_))
        ));
    }
    let ack = client.set_leverage("BTCUSDT", 10).await.unwrap();
    assert_eq!((ack.symbol.as_str(), ack.leverage), ("BTCUSDT", 10));
}

/// An algo cancel is confirmed only by an answer naming the algo asked for, with code 200 when
/// it carries one. Anything else is `Unknown`; Binance's "unknown order" stays a not-found.
#[tokio::test]
async fn an_unconfirmed_algo_cancel_is_unknown() {
    let (client, _) = canned_client(vec![
        json_reply(200, "{}"),
        json_reply(
            200,
            r#"{"algoId":8,"clientAlgoId":"other","code":"200","msg":"success"}"#,
        ),
        json_reply(
            200,
            r#"{"algoId":7,"clientAlgoId":"mine","code":"201","msg":"?"}"#,
        ),
        json_reply(
            200,
            r#"{"algoId":7,"clientAlgoId":"mine","code":"200","msg":"success"}"#,
        ),
        json_reply(
            200,
            r#"{"algoId":7,"clientAlgoId":"mine","code":200,"msg":"success"}"#,
        ),
        code_reply(400, -2011, "Unknown order sent."),
    ]);
    for _ in 0..3 {
        assert!(matches!(
            client.cancel_algo(OrderRef::Client("mine")).await,
            Err(BinanceError::Unknown(_))
        ));
    }
    client.cancel_algo(OrderRef::Client("mine")).await.unwrap();
    client.cancel_algo(OrderRef::Id(7)).await.unwrap();
    assert!(client
        .cancel_algo(OrderRef::Client("mine"))
        .await
        .unwrap_err()
        .is_not_found());
}

/// A server time that cannot be used is refused without replacing the offset in use, and a
/// request whose timestamp would not fit is refused before it is signed or sent.
#[tokio::test]
async fn an_unusable_clock_is_refused() {
    let (client, seen) = canned_client(vec![
        json_reply(200, r#"{"serverTime":1700000000500}"#),
        json_reply(200, &format!(r#"{{"serverTime":{}}}"#, i64::MAX)),
    ]);
    assert_eq!(client.sync_time().await.unwrap(), 500);
    assert!(client.sync_time().await.is_err());
    assert_eq!(client.time_offset_ms(), 500);

    client.set_time_offset_ms(i64::MAX);
    assert!(matches!(
        client.position_risk(None).await,
        Err(BinanceError::Invalid(_))
    ));
    assert_eq!(seen.seen.lock().unwrap().len(), 2);
}

/// A market order is held to `MARKET_LOT_SIZE` (at most 120 here), a limit order to `LOT_SIZE`.
#[tokio::test]
async fn the_fake_holds_market_orders_to_the_market_lot() {
    let fake = FakeBinance::new();
    let client = fake.client();
    let refused = client
        .new_order(&NewOrder::market("SOLUSDT", Side::Buy, "121", "mp-121"))
        .await;
    assert!(matches!(
        refused,
        Err(BinanceError::Rejection { code: -4005, .. })
    ));
    client
        .new_order(&NewOrder::market("SOLUSDT", Side::Buy, "120", "mp-120"))
        .await
        .unwrap();
    assert_eq!(fake.position("SOLUSDT").as_deref(), Some("120"));
}

/// A resting reduce-only order that fills the whole position expires at once: its remainder
/// never fills against a position opened later.
#[tokio::test]
async fn the_fake_expires_a_reduce_only_remainder() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client
        .new_order(&NewOrder::market("BTCUSDT", Side::Buy, "0.01", "mp-long"))
        .await
        .unwrap();
    let mut exit = NewOrder::limit("BTCUSDT", Side::Sell, "0.02", "76000", "mp-exit");
    exit.reduce_only = true;
    client.new_order(&exit).await.unwrap();
    fake.set_price("BTCUSDT", "76000");
    assert_eq!(fake.order_status("mp-exit").as_deref(), Some("EXPIRED"));
    assert_eq!(fake.position("BTCUSDT"), None);

    client
        .new_order(&NewOrder::market("BTCUSDT", Side::Buy, "0.01", "mp-again"))
        .await
        .unwrap();
    fake.set_price("BTCUSDT", "76100");
    assert_eq!(fake.position("BTCUSDT").as_deref(), Some("0.01"));

    // With a position left to reduce, a partly filled reduce-only order stays open.
    let mut part = NewOrder::limit("BTCUSDT", Side::Sell, "0.01", "77000", "mp-part");
    part.reduce_only = true;
    client.new_order(&part).await.unwrap();
    fake.fill_resting("mp-part", "0.004");
    assert_eq!(
        fake.order_status("mp-part").as_deref(),
        Some("PARTIALLY_FILLED")
    );
}

/// Binance holds a clientAlgoId unique among open algos only: once its algo has ended, the id
/// may be used again, and a lookup by it finds the new one. The old one is still found by its
/// own algo id.
#[tokio::test]
async fn the_fake_lets_a_client_algo_id_return_after_its_algo_ended() {
    let fake = FakeBinance::new();
    let client = fake.client();
    client.new_order(&buy("mp-long")).await.unwrap();
    let first = client
        .new_algo(&stop("mp-sl", Side::Sell, "0.001", "70000"))
        .await
        .unwrap();
    // While it is open, the id is a duplicate.
    assert!(matches!(
        client
            .new_algo(&stop("mp-sl", Side::Sell, "0.001", "69000"))
            .await,
        Err(BinanceError::Rejection { code: -4116, .. })
    ));
    client.cancel_algo(OrderRef::Client("mp-sl")).await.unwrap();
    let second = client
        .new_algo(&stop("mp-sl", Side::Sell, "0.001", "69000"))
        .await
        .unwrap();
    assert_ne!(first.algo_id, second.algo_id);
    let by_client = client.query_algo(OrderRef::Client("mp-sl")).await.unwrap();
    assert_eq!(
        (by_client.algo_id, by_client.algo_status.as_str()),
        (second.algo_id, "NEW")
    );
    let old = client
        .query_algo(OrderRef::Id(first.algo_id))
        .await
        .unwrap();
    assert_eq!(old.algo_status, "CANCELED");
}

/// Binance's refusal for an unsigned TradFi agreement says where to sign it: MochiPrep never does.
#[tokio::test]
async fn an_unsigned_tradfi_agreement_says_to_sign_it_on_binance() {
    let (client, _) = canned_client(vec![code_reply(400, -4411, "Agreement not signed.")]);
    let error = client.new_order(&buy("mp-abc")).await.unwrap_err();
    match VenueError::from(error) {
        VenueError::Rejection {
            code,
            message,
            display,
            ..
        } => {
            assert_eq!(code, "-4411");
            assert_eq!(message, "Agreement not signed.");
            assert!(
                display.starts_with("Binance -4411: Agreement not signed. Binance trades stock"),
                "{display}"
            );
            assert!(display.contains("sign it on Binance yourself"));
        }
        other => panic!("{other:?}"),
    }
}
