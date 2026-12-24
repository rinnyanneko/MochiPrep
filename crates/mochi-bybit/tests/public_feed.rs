//! The Bybit public feed against an in-memory Bybit: REST answers come from a table of path
//! prefixes, and every WebSocket dial hands its server end to the test. Nothing touches a real
//! socket, so tokio's paused clock only moves when every task waits on a timer.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_bybit::public::{BoxFuture, BybitPublicFeed, Connection, HttpReply, Transport, PROVIDER};
use mochi_domain::{FeedState, Timeframe};
use serde_json::{json, Value};
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, Notify};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const REST: &str = "https://bybit.test";
const WS: &str = "ws://bybit.test/v5/public/linear";

struct FakeBybit {
    /// (path prefix, body): the first entry whose prefix the request path starts with.
    routes: Mutex<Vec<(String, Value)>>,
    gets: Mutex<Vec<String>>,
    sockets: mpsc::UnboundedSender<DuplexStream>,
    /// Holds every ticker request until notified.
    hold_tickers: Mutex<Option<Arc<Notify>>>,
}

impl FakeBybit {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<DuplexStream>) {
        let (sockets, incoming) = mpsc::unbounded_channel();
        let fake = Arc::new(FakeBybit {
            routes: Mutex::default(),
            gets: Mutex::default(),
            sockets,
            hold_tickers: Mutex::default(),
        });
        (fake, incoming)
    }

    fn route(&self, prefix: &str, result: Value) {
        self.routes.lock().unwrap().push((
            prefix.to_string(),
            json!({ "retCode": 0, "retMsg": "OK", "result": result, "time": 1_767_225_600_000i64 }),
        ));
    }

    fn gets_matching(&self, part: &str) -> Vec<String> {
        self.gets
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains(part))
            .cloned()
            .collect()
    }
}

impl Transport for FakeBybit {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        self.gets.lock().unwrap().push(url.clone());
        let path = url.strip_prefix(REST).unwrap_or(&url).to_string();
        let body = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .find(|(prefix, _)| path.starts_with(prefix.as_str()))
            .map(|(_, body)| body.clone());
        let hold = path
            .starts_with("/v5/market/tickers")
            .then(|| self.hold_tickers.lock().unwrap().clone())
            .flatten();
        Box::pin(async move {
            if let Some(hold) = hold {
                hold.notified().await;
            }
            Ok(match body {
                Some(body) => HttpReply {
                    status: 200,
                    body: body.to_string().into_bytes(),
                },
                None => HttpReply {
                    status: 404,
                    body: Vec::new(),
                },
            })
        })
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        let (client, server) = tokio::io::duplex(1 << 16);
        let _ = self.sockets.send(server);
        Box::pin(async move { Ok(Box::new(client) as Box<dyn Connection>) })
    }
}

async fn accept(
    incoming: &mut mpsc::UnboundedReceiver<DuplexStream>,
) -> WebSocketStream<DuplexStream> {
    let stream = incoming.recv().await.expect("the feed dials");
    tokio_tungstenite::accept_async(stream)
        .await
        .expect("handshake")
}

async fn next_text(server: &mut WebSocketStream<DuplexStream>) -> String {
    loop {
        match server.next().await.expect("socket open").expect("frame") {
            Message::Text(text) => return text.to_string(),
            _ => continue,
        }
    }
}

fn ticker(symbol: &str, ts: i64, kind: &str, data: Value) -> String {
    json!({ "topic": format!("tickers.{symbol}"), "type": kind, "ts": ts, "data": data })
        .to_string()
}

#[tokio::test(start_paused = true)]
async fn ticker_delta_merges() {
    let (fake, mut sockets) = FakeBybit::new();
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    let mut quotes = feed.quotes();
    feed.start();
    let mut server = accept(&mut sockets).await;

    // The first frame subscribes every default pair by its `tickers.` topic.
    let subscribe: Value = serde_json::from_str(&next_text(&mut server).await).unwrap();
    assert_eq!(subscribe["op"], "subscribe");
    assert!(subscribe["args"]
        .as_array()
        .unwrap()
        .iter()
        .any(|arg| arg == "tickers.BTCUSDT"));

    // A snapshot has no quote until it carries bid, ask and last; this one does, with a mark
    // price and the funding fields.
    let snapshot = json!({
        "symbol": "BTCUSDT", "bid1Price": "99.9", "ask1Price": "100.1", "lastPrice": "100",
        "markPrice": "100.02", "fundingRate": "0.0001", "nextFundingTime": "1767254400000"
    });
    server
        .send(Message::text(ticker(
            "BTCUSDT",
            1_767_225_600_100,
            "snapshot",
            snapshot,
        )))
        .await
        .unwrap();
    let first = timeout(Duration::from_secs(1), quotes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (first.bid.as_str(), first.ask.as_str(), first.last.as_str()),
        ("99.9", "100.1", "100")
    );
    assert_eq!(first.mark, "100.02");
    assert!(!first.mark_estimated);
    assert_eq!(first.funding_rate.as_deref(), Some("0.0001"));
    assert_eq!(first.next_funding_time, Some(1_767_254_400_000));
    assert_eq!(first.ts, 1_767_225_600_100);

    // A delta holds only what changed: the ask and last move, everything else is kept, and the
    // quote takes the delta's event time.
    let delta = json!({ "symbol": "BTCUSDT", "ask1Price": "100.3", "lastPrice": "100.2" });
    server
        .send(Message::text(ticker(
            "BTCUSDT",
            1_767_225_600_200,
            "delta",
            delta,
        )))
        .await
        .unwrap();
    let second = timeout(Duration::from_secs(1), quotes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            second.bid.as_str(),
            second.ask.as_str(),
            second.last.as_str()
        ),
        ("99.9", "100.3", "100.2")
    );
    assert_eq!(second.mark, "100.02");
    assert_eq!(second.funding_rate.as_deref(), Some("0.0001"));
    assert_eq!(second.ts, 1_767_225_600_200);
    assert_eq!(feed.get_quote("BTCUSDT").unwrap().ask, "100.3");

    // A delta before any snapshot, or for an untracked symbol, makes no quote.
    let lone = json!({ "symbol": "ETHUSDT", "lastPrice": "5" });
    assert!(feed
        .handle_message(&ticker("ETHUSDT", 1_767_225_600_300, "delta", lone))
        .is_none());
    assert!(feed
        .handle_message(&ticker(
            "NOPEUSDT",
            1,
            "snapshot",
            json!({ "lastPrice": "5" })
        ))
        .is_none());
    // A pong carries no topic.
    assert!(feed
        .handle_message(r#"{"success":true,"ret_msg":"pong","op":"ping"}"#)
        .is_none());
    assert_eq!(feed.status().provider, PROVIDER);
    assert_eq!(feed.status().state, FeedState::Connected);
}

#[tokio::test(start_paused = true)]
async fn ping_every_20s() {
    let (fake, mut sockets) = FakeBybit::new();
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    feed.start();
    let mut server = accept(&mut sockets).await;
    let _subscribe = next_text(&mut server).await;

    let started = tokio::time::Instant::now();
    // Keep the socket alive past the 30 s silence limit with the pongs Bybit sends, and watch
    // for the pings.
    let mut pings = Vec::new();
    while pings.len() < 3 {
        let text = next_text(&mut server).await;
        assert_eq!(text, r#"{"op":"ping"}"#);
        pings.push(started.elapsed().as_secs_f64());
        server
            .send(Message::text(
                r#"{"success":true,"ret_msg":"pong","conn_id":"x","op":"ping"}"#,
            ))
            .await
            .unwrap();
    }
    assert_eq!(pings, [20.0, 40.0, 60.0]);
    assert_eq!(feed.status().state, FeedState::Connected);
}

#[tokio::test(start_paused = true)]
async fn kline_oldest_first() {
    let (fake, _sockets) = FakeBybit::new();
    // Bybit answers newest first: [start, open, high, low, close, volume, turnover].
    fake.route(
        "/v5/market/kline",
        json!({ "category": "linear", "symbol": "BTCUSDT", "list": [
            ["1767225780000", "3", "4", "2.5", "3.5", "30", "300"],
            ["1767225720000", "2", "3", "1.5", "2.5", "20", "200"],
            ["1767225660000", "1", "2", "0.5", "1.5", "10", "100"],
        ]}),
    );
    let feed = BybitPublicFeed::with_transport(REST, WS, fake.clone());
    let candles = feed.get_candles("BTCUSDT", Timeframe::M1, 3).await.unwrap();
    let times: Vec<i64> = candles.iter().map(|c| c.time).collect();
    assert_eq!(
        times,
        [1_767_225_660_000, 1_767_225_720_000, 1_767_225_780_000]
    );
    assert_eq!(candles[0].open, 1.0);
    assert_eq!(candles[0].close, 1.5);
    // Volume is the base-coin column, not the turnover.
    assert_eq!(candles[0].volume, 10.0);
    assert!(candles.iter().all(|c| c.closed));
    let url = &fake.gets_matching("/v5/market/kline")[0];
    assert!(url.contains("category=linear&symbol=BTCUSDT&interval=1&limit=3"));

    // Cached for 3 s, then fetched again.
    feed.get_candles("BTCUSDT", Timeframe::M1, 3).await.unwrap();
    assert_eq!(fake.gets_matching("/v5/market/kline").len(), 1);
    sleep(Duration::from_secs(4)).await;
    feed.get_candles("BTCUSDT", Timeframe::M1, 3).await.unwrap();
    assert_eq!(fake.gets_matching("/v5/market/kline").len(), 2);
}

fn instrument(symbol: &str, status: &str, contract_type: &str, settle: &str) -> Value {
    json!({
        "symbol": symbol, "contractType": contract_type, "status": status,
        "baseCoin": symbol.trim_end_matches("USDT").trim_end_matches("PERP"),
        "quoteCoin": "USDT", "settleCoin": settle, "fundingInterval": 480,
        "lotSizeFilter": { "qtyStep": "0.001", "minOrderQty": "0.002", "maxOrderQty": "100" },
        "priceFilter": { "minPrice": "0.1", "maxPrice": "999999", "tickSize": "0.10" },
        "leverageFilter": { "minLeverage": "1", "maxLeverage": "100.00", "leverageStep": "0.01" }
    })
}

#[tokio::test(start_paused = true)]
async fn list_instruments_keeps_trading_usdt_perpetuals_only() {
    let (fake, _sockets) = FakeBybit::new();
    fake.route(
        "/v5/market/instruments-info",
        json!({ "category": "linear", "nextPageCursor": "", "list": [
            instrument("ETHUSDT", "Trading", "LinearPerpetual", "USDT"),
            instrument("BTCUSDT", "Trading", "LinearPerpetual", "USDT"),
            instrument("SOLUSDT", "Settling", "LinearPerpetual", "USDT"),
            instrument("BTCUSDT-27MAR26", "Trading", "LinearFutures", "USDT"),
            instrument("BTCPERP", "Trading", "LinearPerpetual", "USDC"),
        ]}),
    );
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    let specs = feed.list_instruments(true).await.unwrap();
    let symbols: Vec<&str> = specs.iter().map(|s| s.symbol.as_str()).collect();
    assert_eq!(symbols, ["BTCUSDT", "ETHUSDT"]);
    let btc = &specs[0];
    assert_eq!(btc.venue_contract_value, "1");
    assert_eq!(btc.venue_lot_size, "0.001");
    assert_eq!(btc.quantity_step, "0.001");
    assert_eq!(btc.min_quantity, "0.002");
    assert_eq!(btc.price_tick, "0.10");
    assert_eq!(btc.max_leverage, 100);
    assert_eq!(btc.funding_interval_hours, 8);
    assert_eq!(btc.settlement_currency, "USDT");
}

#[tokio::test(start_paused = true)]
async fn list_instruments_follows_the_cursor() {
    let (fake, _sockets) = FakeBybit::new();
    // The more specific route first: the first matching prefix answers.
    fake.route(
        "/v5/market/instruments-info?category=linear&limit=1000&cursor=next%3D1",
        json!({ "nextPageCursor": "", "list": [instrument("ETHUSDT", "Trading", "LinearPerpetual", "USDT")] }),
    );
    fake.route(
        "/v5/market/instruments-info",
        json!({ "nextPageCursor": "next=1", "list": [instrument("BTCUSDT", "Trading", "LinearPerpetual", "USDT")] }),
    );
    let feed = BybitPublicFeed::with_transport(REST, WS, fake.clone());
    let specs = feed.list_instruments(true).await.unwrap();
    assert_eq!(specs.len(), 2);
    assert_eq!(fake.gets_matching("/v5/market/instruments-info").len(), 2);
}

/// The contract list is paged: a pair on its second page has its listing time like any other.
#[tokio::test(start_paused = true)]
async fn market_summary_reads_every_page_of_contracts() {
    fn listed(symbol: &str, launch: &str, symbol_type: &str) -> Value {
        let mut row = instrument(symbol, "Trading", "LinearPerpetual", "USDT");
        row["launchTime"] = json!(launch);
        row["symbolType"] = json!(symbol_type);
        row
    }
    fn ticker(symbol: &str, bid: &str) -> Value {
        json!({
            "symbol": symbol, "lastPrice": "100", "bid1Price": bid, "ask1Price": "100.1",
            "prevPrice24h": "90", "highPrice24h": "110", "lowPrice24h": "80",
            "turnover24h": "2500000.5", "volume24h": "25000"
        })
    }
    let (fake, _sockets) = FakeBybit::new();
    fake.route(
        "/v5/market/instruments-info?category=linear&limit=1000&cursor=next%3D1",
        json!({ "nextPageCursor": "", "list": [
            listed("SOLUSDT", "1634000000000", ""),
            listed("EURUSDT", "1634000000000", "forex"),
        ]}),
    );
    fake.route(
        "/v5/market/instruments-info",
        json!({ "nextPageCursor": "next=1", "list": [
            listed("BTCUSDT", "1584230400000", ""),
            listed("ADAUSDT", "0", ""),
        ]}),
    );
    fake.route(
        "/v5/market/tickers?category=linear",
        json!({ "category": "linear", "list": [
            // Nobody bids for it now.
            ticker("BTCUSDT", ""),
            ticker("SOLUSDT", "99.9"),
            ticker("EURUSDT", "99.9"),
            ticker("ADAUSDT", "99.9"),
            ticker("BTCUSDT-27MAR26", "99.9"),
        ]}),
    );
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    let rows = feed.market_summary().await.unwrap();
    let listed: Vec<_> = rows
        .iter()
        .map(|r| (r.symbol.as_str(), r.listed_at))
        .collect();
    // Bybit writes 0 where it has no launch time.
    assert_eq!(
        listed,
        [("ADAUSDT", None), ("SOLUSDT", Some(1_634_000_000_000))]
    );
    assert_eq!(
        serde_json::to_value(&rows[1]).unwrap(),
        json!({
            "symbol": "SOLUSDT", "last": "100", "bid": "99.9", "ask": "100.1", "open24h": "90",
            "high24h": "110", "low24h": "80", "turnover24h": "2500000.5",
            "listedAt": 1_634_000_000_000i64
        })
    );
}

/// Half a market would look like a whole one with fewer pairs.
#[tokio::test(start_paused = true)]
async fn a_failed_request_fails_the_market_summary() {
    for (answered, result) in [
        ("/v5/market/instruments-info", json!({ "list": [] })),
        ("/v5/market/tickers", json!({ "list": [] })),
    ] {
        let (fake, _sockets) = FakeBybit::new();
        // The other request has no route: the fake answers 404.
        fake.route(answered, result);
        let feed = BybitPublicFeed::with_transport(REST, WS, fake);
        let error = feed.market_summary().await.unwrap_err();
        assert_eq!(error, "Bybit HTTP 404", "only {answered} answered");
    }
}

/// A cursor that cannot be followed hides the pages after it, so the pairs read so far are not
/// the exchange's list.
#[tokio::test(start_paused = true)]
async fn a_cursor_that_cannot_be_followed_fails_the_contract_list() {
    let (fake, _sockets) = FakeBybit::new();
    fake.route(
        "/v5/market/instruments-info",
        json!({ "nextPageCursor": 7, "list": [
            instrument("BTCUSDT", "Trading", "LinearPerpetual", "USDT"),
        ]}),
    );
    fake.route("/v5/market/tickers", json!({ "list": [] }));
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    let expected = "Bybit sent an unreadable page cursor";
    assert_eq!(feed.market_summary().await.unwrap_err(), expected);
    assert_eq!(feed.list_instruments(true).await.unwrap_err(), expected);
}

#[tokio::test(start_paused = true)]
async fn rest_error_codes_are_reported() {
    let (fake, _sockets) = FakeBybit::new();
    let feed = BybitPublicFeed::with_transport(REST, WS, fake);
    // No route: the fake answers 404.
    let error = feed
        .get_candles("BTCUSDT", Timeframe::M1, 3)
        .await
        .unwrap_err();
    assert_eq!(error, "Bybit HTTP 404");
}

/// A REST poll still in flight when the feed stops lands nowhere: no quote is sent and none is
/// kept.
#[tokio::test(start_paused = true)]
async fn a_poll_in_flight_at_stop_sends_no_quote() {
    let (fake, _sockets) = FakeBybit::new();
    let release = Arc::new(Notify::new());
    *fake.hold_tickers.lock().unwrap() = Some(release.clone());
    fake.route(
        "/v5/market/tickers",
        json!({ "list": [{
            "symbol": "BTCUSDT", "bid1Price": "99.9", "ask1Price": "100.1", "lastPrice": "100",
            "markPrice": "100"
        }] }),
    );
    let feed = BybitPublicFeed::with_transport(REST, WS, fake.clone());
    let mut quotes = feed.quotes();
    feed.start();
    while fake.gets_matching("/v5/market/tickers").is_empty() {
        sleep(Duration::from_millis(1)).await;
    }
    feed.stop();
    release.notify_waiters();
    sleep(Duration::from_millis(50)).await;
    assert!(quotes.try_recv().is_err());
    assert!(feed.get_quote("BTCUSDT").is_none());
}
