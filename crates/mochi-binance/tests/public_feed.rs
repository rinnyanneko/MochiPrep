//! The Binance public feed against an in-memory Binance: REST answers come from a table of path
//! prefixes, and every WebSocket dial hands its URL and server end to the test. Nothing touches a
//! real socket, so tokio's paused clock only moves when every task waits on a timer.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_binance::public::{
    BinancePublicFeed, BoxFuture, Connection, HttpReply, Transport, PROVIDER,
};
use mochi_domain::{FeedState, Timeframe};
use serde_json::{json, Value};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const REST: &str = "https://binance.test";
const WS: &str = "ws://binance.test";

struct FakeBinance {
    /// (path prefix, body): the first entry whose prefix the request path starts with.
    routes: Mutex<Vec<(String, Value)>>,
    sockets: mpsc::UnboundedSender<(String, DuplexStream)>,
}

type Dialled = mpsc::UnboundedReceiver<(String, DuplexStream)>;

impl FakeBinance {
    fn new() -> (Arc<Self>, Dialled) {
        let (sockets, incoming) = mpsc::unbounded_channel();
        let fake = Arc::new(FakeBinance {
            routes: Mutex::default(),
            sockets,
        });
        (fake, incoming)
    }

    fn route(&self, prefix: &str, body: Value) {
        self.routes.lock().unwrap().push((prefix.to_string(), body));
    }
}

impl Transport for FakeBinance {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        let path = url.strip_prefix(REST).unwrap_or(&url).to_string();
        let body = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .find(|(prefix, _)| path.starts_with(prefix.as_str()))
            .map(|(_, body)| body.clone());
        Box::pin(async move {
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

    fn dial(&self, url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        let (client, server) = tokio::io::duplex(1 << 16);
        let _ = self.sockets.send((url, server));
        Box::pin(async move { Ok(Box::new(client) as Box<dyn Connection>) })
    }
}

struct Server {
    url: String,
    socket: WebSocketStream<DuplexStream>,
}

async fn accept(incoming: &mut Dialled) -> Server {
    let (url, stream) = incoming.recv().await.expect("the feed dials");
    let socket = tokio_tungstenite::accept_async(stream)
        .await
        .expect("handshake");
    Server { url, socket }
}

/// Both sockets, in the order they are dialled: (`/public/stream`, `/market/stream`).
async fn accept_both(incoming: &mut Dialled) -> (Server, Server) {
    let (first, second) = (accept(incoming).await, accept(incoming).await);
    if first.url.ends_with("/public/stream") {
        (first, second)
    } else {
        (second, first)
    }
}

async fn next_text(server: &mut Server) -> String {
    loop {
        match server
            .socket
            .next()
            .await
            .expect("socket open")
            .expect("frame")
        {
            Message::Text(text) => return text.to_string(),
            _ => continue,
        }
    }
}

async fn send(server: &mut Server, stream: &str, data: Value) {
    let message = json!({ "stream": stream, "data": data });
    server
        .socket
        .send(Message::text(message.to_string()))
        .await
        .unwrap();
}

fn book(bid: &str, ask: &str, event: i64) -> Value {
    json!({ "e": "bookTicker", "u": 1, "s": "BTCUSDT", "b": bid, "B": "5", "a": ask, "A": "6",
        "T": event - 1, "E": event })
}

fn mark(price: &str, funding: &str, next: i64, event: i64) -> Value {
    json!({ "e": "markPrice", "E": event, "s": "BTCUSDT", "p": price, "i": "100.00",
        "P": "100.05", "r": funding, "T": next })
}

fn ticker(last: &str, event: i64) -> Value {
    json!({ "e": "24hrTicker", "E": event, "s": "BTCUSDT", "c": last, "o": "1", "h": "2",
        "l": "0.5", "w": "1", "v": "10", "q": "10", "O": 0, "C": 1, "F": 0, "L": 1, "n": 1 })
}

async fn next_quote(quotes: &mut mpsc::Receiver<mochi_domain::Quote>) -> mochi_domain::Quote {
    timeout(Duration::from_secs(1), quotes.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn quote_merges_three_streams() {
    let (fake, mut dialled) = FakeBinance::new();
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let mut quotes = feed.quotes();
    feed.start();
    let (mut public, mut market) = accept_both(&mut dialled).await;
    assert_eq!(public.url, "ws://binance.test/public/stream");
    assert_eq!(market.url, "ws://binance.test/market/stream");

    // Each socket subscribes only to its own streams, in Binance's own frame.
    let frame: Value = serde_json::from_str(&next_text(&mut public).await).unwrap();
    assert_eq!(frame["method"], "SUBSCRIBE");
    let params = frame["params"].as_array().unwrap();
    assert!(params.iter().any(|p| p == "btcusdt@bookTicker"));
    assert!(params
        .iter()
        .all(|p| p.as_str().unwrap().ends_with("@bookTicker")));
    let frame: Value = serde_json::from_str(&next_text(&mut market).await).unwrap();
    let params = frame["params"].as_array().unwrap();
    assert!(params.iter().any(|p| p == "btcusdt@markPrice@1s"));
    assert!(params.iter().any(|p| p == "btcusdt@ticker"));
    assert!(params
        .iter()
        .all(|p| !p.as_str().unwrap().ends_with("@bookTicker")));

    // No quote until bid, ask and last are all known.
    send(
        &mut public,
        "btcusdt@bookTicker",
        book("99.9", "100.1", 1_767_225_600_100),
    )
    .await;
    send(
        &mut market,
        "btcusdt@markPrice@1s",
        mark("100.02", "0.0001", 1_767_254_400_000, 1_767_225_600_200),
    )
    .await;
    sleep(Duration::from_millis(10)).await;
    assert!(quotes.try_recv().is_err());

    // The ticker's event is the latest, and its extra fields are ignored.
    send(
        &mut market,
        "btcusdt@ticker",
        ticker("100", 1_767_225_600_300),
    )
    .await;
    let quote = next_quote(&mut quotes).await;
    assert_eq!(
        (quote.bid.as_str(), quote.ask.as_str(), quote.last.as_str()),
        ("99.9", "100.1", "100")
    );
    assert_eq!(quote.mark, "100.02");
    assert!(!quote.mark_estimated);
    assert_eq!(quote.funding_rate.as_deref(), Some("0.0001"));
    assert_eq!(quote.next_funding_time, Some(1_767_254_400_000));
    assert_eq!(quote.ts, 1_767_225_600_100);
    assert_eq!(feed.status().provider, PROVIDER);
    assert_eq!(feed.status().state, FeedState::Connected);

    // Messages for an untracked symbol, acknowledgements and unknown streams make no quote.
    let mut other = book("1", "2", 5);
    other["s"] = json!("NOPEUSDT");
    assert!(feed
        .handle_message(&json!({ "stream": "nopeusdt@bookTicker", "data": other }).to_string())
        .is_none());
    assert!(feed.handle_message(r#"{"result":null,"id":1}"#).is_none());
    assert!(feed
        .handle_message(r#"{"stream":"btcusdt@depth","data":{"s":"BTCUSDT"}}"#)
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn stale_stream_keeps_last_values() {
    let (fake, mut dialled) = FakeBinance::new();
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let mut quotes = feed.quotes();
    feed.start();
    let (mut public, mut market) = accept_both(&mut dialled).await;
    let _ = (next_text(&mut public).await, next_text(&mut market).await);

    send(
        &mut market,
        "btcusdt@ticker",
        ticker("100", 1_767_225_600_000),
    )
    .await;
    send(
        &mut market,
        "btcusdt@markPrice@1s",
        mark("100.02", "0.0001", 1_767_254_400_000, 1_767_225_600_000),
    )
    .await;
    send(
        &mut public,
        "btcusdt@bookTicker",
        book("99.9", "100.1", 1_767_225_600_100),
    )
    .await;
    let first = next_quote(&mut quotes).await;
    assert_eq!(first.ts, 1_767_225_600_000);

    // Only the book moves: the last, mark and funding stay as the quiet streams left them, and
    // so the quote ages with them: its time is the older group's, not the book's.
    send(
        &mut public,
        "btcusdt@bookTicker",
        book("99.8", "100.2", 1_767_225_700_000),
    )
    .await;
    let second = next_quote(&mut quotes).await;
    assert_eq!(
        (
            second.bid.as_str(),
            second.ask.as_str(),
            second.last.as_str()
        ),
        ("99.8", "100.2", "100")
    );
    assert_eq!(second.mark, "100.02");
    assert_eq!(second.funding_rate.as_deref(), Some("0.0001"));
    assert_eq!(second.ts, 1_767_225_600_000);
    // A late book message (older than the book already taken) is not taken: the bid and ask
    // stay with the time they came with.
    send(
        &mut public,
        "btcusdt@bookTicker",
        book("99.7", "100.3", 1_767_225_650_000),
    )
    .await;
    sleep(Duration::from_millis(10)).await;
    assert!(quotes.try_recv().is_err());
    assert_eq!(feed.get_quote("BTCUSDT").unwrap().bid, "99.8");
}

/// The mark and the ticker share a socket but keep their own clocks: when one stops while the
/// other goes on, the quote ages with the one that stopped. A late message on either is not
/// taken, so a stream's values never carry a newer time than their own.
#[tokio::test(start_paused = true)]
async fn each_stream_keeps_its_own_time() {
    let (fake, _dialled) = FakeBinance::new();
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let message = |stream: &str, data: Value| json!({ "stream": stream, "data": data }).to_string();
    feed.handle_message(&message("btcusdt@bookTicker", book("99.9", "100.1", 1_000)));
    feed.handle_message(&message("btcusdt@ticker", ticker("100", 1_000)));
    feed.handle_message(&message(
        "btcusdt@markPrice@1s",
        mark("100.02", "0.0001", 9_000, 1_000),
    ));
    assert_eq!(feed.get_quote("BTCUSDT").unwrap().ts, 1_000);

    // The ticker stops at 1000; book and mark go on to 2000.
    feed.handle_message(&message("btcusdt@bookTicker", book("99.8", "100.2", 2_000)));
    let quote = feed
        .handle_message(&message(
            "btcusdt@markPrice@1s",
            mark("100.03", "0.0001", 9_000, 2_000),
        ))
        .unwrap();
    assert_eq!((quote.last.as_str(), quote.ts), ("100", 1_000));

    // The mark stops at 2000; book and ticker go on to 3000.
    feed.handle_message(&message("btcusdt@bookTicker", book("99.7", "100.3", 3_000)));
    let quote = feed
        .handle_message(&message("btcusdt@ticker", ticker("101", 3_000)))
        .unwrap();
    assert_eq!((quote.mark.as_str(), quote.ts), ("100.03", 2_000));

    // Mark and ticker catch up to 3000 while the book sits at 3000: a late book event from
    // 1500 does not replace the bid under the newer time.
    feed.handle_message(&message(
        "btcusdt@markPrice@1s",
        mark("100.04", "0.0001", 9_000, 3_000),
    ));
    assert!(feed
        .handle_message(&message("btcusdt@bookTicker", book("1", "2", 1_500)))
        .is_none());
    let quote = feed.get_quote("BTCUSDT").unwrap();
    assert_eq!((quote.bid.as_str(), quote.ts), ("99.7", 3_000));

    // A message without an event time is not taken either.
    let mut timeless = book("5", "6", 4_000);
    timeless.as_object_mut().unwrap().remove("E");
    assert!(feed
        .handle_message(&message("btcusdt@bookTicker", timeless))
        .is_none());
    assert_eq!(feed.get_quote("BTCUSDT").unwrap().bid, "99.7");
}

/// A REST snapshot with no exchange time on any answer is not taken: this machine's clock would
/// make it look fresh.
#[tokio::test(start_paused = true)]
async fn rest_poll_without_an_exchange_time_is_skipped() {
    let (fake, _dialled) = FakeBinance::new();
    fake.route(
        "/fapi/v1/ticker/bookTicker",
        json!({ "bidPrice": "99.9", "askPrice": "100.1" }),
    );
    fake.route("/fapi/v1/ticker/price", json!({ "price": "100" }));
    fake.route(
        "/fapi/v1/premiumIndex",
        json!({ "markPrice": "100.02", "lastFundingRate": "0.0001" }),
    );
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    feed.poll_rest().await;
    assert!(feed.get_quote("BTCUSDT").is_none());
}

#[tokio::test(start_paused = true)]
async fn one_socket_down_degrades_and_reconnects_alone() {
    let (fake, mut dialled) = FakeBinance::new();
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    feed.start();
    let (public, mut market) = accept_both(&mut dialled).await;
    let _ = next_text(&mut market).await;
    assert_eq!(feed.status().state, FeedState::Connected);

    // The market socket stays up; the public one is closed by Binance (its 24 h limit).
    drop(public);
    sleep(Duration::from_millis(10)).await;
    assert_eq!(feed.status().state, FeedState::Degraded);
    // Only the public socket is redialled, after the first backoff.
    let mut public = accept(&mut dialled).await;
    assert!(public.url.ends_with("/public/stream"));
    let _ = next_text(&mut public).await;
    sleep(Duration::from_millis(10)).await;
    assert_eq!(feed.status().state, FeedState::Connected);
    assert!(dialled.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn klines_oldest_first() {
    let (fake, _dialled) = FakeBinance::new();
    // [openTime, open, high, low, close, volume, closeTime, ...], oldest first.
    fake.route(
        "/fapi/v1/klines",
        json!([
            [
                1767225660000i64,
                "1",
                "2",
                "0.5",
                "1.5",
                "10",
                1767225719999i64,
                "0",
                1,
                "0",
                "0",
                "0"
            ],
            [
                1767225720000i64,
                "2",
                "3",
                "1.5",
                "2.5",
                "20",
                1767225779999i64,
                "0",
                1,
                "0",
                "0",
                "0"
            ],
            [
                1767225780000i64,
                "3",
                "4",
                "2.5",
                "3.5",
                "30",
                1767225839999i64,
                "0",
                1,
                "0",
                "0",
                "0"
            ],
        ]),
    );
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let candles = feed.get_candles("BTCUSDT", Timeframe::M1, 3).await.unwrap();
    let times: Vec<i64> = candles.iter().map(|c| c.time).collect();
    assert_eq!(
        times,
        [1_767_225_660_000, 1_767_225_720_000, 1_767_225_780_000]
    );
    assert_eq!(
        (
            candles[0].open,
            candles[0].high,
            candles[0].low,
            candles[0].close,
            candles[0].volume
        ),
        (1.0, 2.0, 0.5, 1.5, 10.0)
    );
    // 2026 is long past the wall clock of these bars, so they are closed.
    assert!(candles.iter().all(|c| c.closed));
}

#[tokio::test(start_paused = true)]
async fn rest_poll_makes_a_quote_while_the_socket_is_down() {
    let (fake, _dialled) = FakeBinance::new();
    fake.route(
        "/fapi/v1/ticker/bookTicker",
        json!({ "symbol": "BTCUSDT", "bidPrice": "99.9", "bidQty": "1", "askPrice": "100.1",
            "askQty": "1", "time": 1_767_225_600_100i64 }),
    );
    fake.route(
        "/fapi/v1/ticker/price",
        json!({ "symbol": "BTCUSDT", "price": "100", "time": 1_767_225_600_200i64 }),
    );
    fake.route(
        "/fapi/v1/premiumIndex",
        json!({ "symbol": "BTCUSDT", "markPrice": "100.02", "lastFundingRate": "0.0001",
            "nextFundingTime": 1_767_254_400_000i64, "time": 1_767_225_600_300i64 }),
    );
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    feed.poll_rest().await;
    let quote = feed.get_quote("BTCUSDT").unwrap();
    assert_eq!(
        (
            quote.bid.as_str(),
            quote.ask.as_str(),
            quote.last.as_str(),
            quote.mark.as_str()
        ),
        ("99.9", "100.1", "100", "100.02")
    );
    assert_eq!(quote.next_funding_time, Some(1_767_254_400_000));
    assert_eq!(quote.ts, 1_767_225_600_100);
}

fn symbol(name: &str, base: &str, kind: &str, status: &str, quote: &str) -> Value {
    json!({ "symbol": name, "pair": name, "contractType": kind, "status": status,
        "baseAsset": base, "quoteAsset": quote, "marginAsset": quote,
        "filters": [
            { "filterType": "PRICE_FILTER", "minPrice": "0.1", "maxPrice": "1000000", "tickSize": "0.10" },
            { "filterType": "LOT_SIZE", "minQty": "0.001", "maxQty": "1000", "stepSize": "0.001" },
            { "filterType": "MIN_NOTIONAL", "notional": "100" }
        ] })
}

/// The three public answers the whole market is read from. ETH and ADA are whole; BTC's next
/// quarter is not a perpetual; ETH's row in the 24-hour answer has no bid or ask of its own.
fn route_market(fake: &FakeBinance, books: &[&str]) {
    let pairs = ["ETHUSDT", "ADAUSDT", "BTCUSDT_260327"];
    let day = |name: &&str| {
        json!({ "symbol": name, "lastPrice": "100", "openPrice": "90", "highPrice": "110",
            "lowPrice": "80", "volume": "25000", "quoteVolume": "2500000.50" })
    };
    let book = |name: &&str| {
        json!({ "symbol": name, "bidPrice": "99.9", "bidQty": "1", "askPrice": "100.1",
            "askQty": "1" })
    };
    let rows: Vec<Value> = pairs.iter().map(day).collect();
    fake.route("/fapi/v1/ticker/24hr", json!(rows));
    let rows: Vec<Value> = books.iter().map(book).collect();
    fake.route("/fapi/v1/ticker/bookTicker", json!(rows));
    fake.route("/fapi/v1/fundingInfo", json!([]));
    let mut eth = symbol("ETHUSDT", "ETH", "PERPETUAL", "TRADING", "USDT");
    eth["onboardDate"] = json!(1_569_398_400_000i64);
    fake.route(
        "/fapi/v1/exchangeInfo",
        json!({ "symbols": [
            eth,
            symbol("ADAUSDT", "ADA", "PERPETUAL", "TRADING", "USDT"),
            symbol("BTCUSDT_260327", "BTC", "CURRENT_QUARTER", "TRADING", "USDT"),
        ] }),
    );
}

#[tokio::test(start_paused = true)]
async fn market_summary_joins_prices_book_and_contracts() {
    let (fake, _dialled) = FakeBinance::new();
    route_market(&fake, &["ETHUSDT", "ADAUSDT", "BTCUSDT_260327"]);
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let rows = feed.market_summary().await.unwrap();
    let listed: Vec<_> = rows
        .iter()
        .map(|r| (r.symbol.as_str(), r.listed_at))
        .collect();
    assert_eq!(
        listed,
        [("ADAUSDT", None), ("ETHUSDT", Some(1_569_398_400_000))]
    );
    assert_eq!(
        serde_json::to_value(&rows[1]).unwrap(),
        json!({
            "symbol": "ETHUSDT", "last": "100", "bid": "99.9", "ask": "100.1", "open24h": "90",
            "high24h": "110", "low24h": "80", "turnover24h": "2500000.50",
            "listedAt": 1_569_398_400_000i64
        })
    );
}

#[tokio::test(start_paused = true)]
async fn a_pair_without_a_book_is_left_out_of_the_market_summary() {
    let (fake, _dialled) = FakeBinance::new();
    route_market(&fake, &["ADAUSDT"]);
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let rows = feed.market_summary().await.unwrap();
    let symbols: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
    assert_eq!(symbols, ["ADAUSDT"]);
}

/// A pair the contract list leaves out cannot be traded, so it must not be offered here either.
#[tokio::test(start_paused = true)]
async fn the_market_summary_has_only_pairs_the_contract_list_has() {
    let (fake, _dialled) = FakeBinance::new();
    // The first matching route answers, so this one stands for `route_market`'s.
    fake.route(
        "/fapi/v1/fundingInfo",
        json!([{ "symbol": "ADAUSDT", "fundingIntervalHours": 0.5 }]),
    );
    route_market(&fake, &["ETHUSDT", "ADAUSDT"]);
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let rows = feed.market_summary().await.unwrap();
    let specs = feed.list_instruments(true).await.unwrap();
    let rows: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
    let specs: Vec<&str> = specs.iter().map(|s| s.symbol.as_str()).collect();
    assert_eq!(specs, ["ETHUSDT"]);
    assert_eq!(rows, specs);
}

/// Half a market would look like a whole one with fewer pairs.
#[tokio::test(start_paused = true)]
async fn a_failed_request_fails_the_market_summary() {
    for failing in [
        "/fapi/v1/ticker/24hr",
        "/fapi/v1/ticker/bookTicker",
        "/fapi/v1/exchangeInfo",
        "/fapi/v1/fundingInfo",
    ] {
        let (fake, _dialled) = FakeBinance::new();
        route_market(&fake, &["ETHUSDT", "ADAUSDT"]);
        // Without its route the fake answers 404.
        fake.routes
            .lock()
            .unwrap()
            .retain(|(path, _)| path != failing);
        let feed = BinancePublicFeed::with_transport(REST, WS, fake);
        assert_eq!(
            feed.market_summary().await.unwrap_err(),
            "Binance HTTP 404",
            "{failing}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn instruments_are_partial_with_funding_intervals() {
    let (fake, _dialled) = FakeBinance::new();
    fake.route(
        "/fapi/v1/exchangeInfo",
        json!({ "symbols": [
            symbol("ETHUSDT", "ETH", "PERPETUAL", "TRADING", "USDT"),
            symbol("BTCUSDT", "BTC", "PERPETUAL", "TRADING", "USDT"),
            symbol("BTCUSDT_260327", "BTC", "CURRENT_QUARTER", "TRADING", "USDT"),
            symbol("BTCUSDC", "BTC", "PERPETUAL", "TRADING", "USDC"),
            symbol("OLDUSDT", "OLD", "PERPETUAL", "SETTLING", "USDT"),
            symbol("SOLUSDT", "SOL", "PERPETUAL", "TRADING", "USDT"),
            symbol("XRPUSDT", "XRP", "PERPETUAL", "TRADING", "USDT"),
        ] }),
    );
    fake.route(
        "/fapi/v1/fundingInfo",
        json!([{ "symbol": "ETHUSDT", "adjustedFundingRateCap": "0.02",
            "adjustedFundingRateFloor": "-0.02", "fundingIntervalHours": 4, "disclaimer": false },
            { "symbol": "SOLUSDT", "fundingIntervalHours": 0.5 },
            { "symbol": "XRPUSDT", "fundingIntervalHours": 48 }]),
    );
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let specs = feed.list_instruments(true).await.unwrap();
    let names: Vec<&str> = specs.iter().map(|s| s.symbol.as_str()).collect();
    // SOL and XRP are adjusted with an interval outside 1-24 whole hours: left out, not 8 h.
    assert_eq!(names, ["BTCUSDT", "ETHUSDT"]);
    let btc = &specs[0];
    assert_eq!(
        (
            btc.price_tick.as_str(),
            btc.quantity_step.as_str(),
            btc.min_quantity.as_str()
        ),
        ("0.10", "0.001", "0.001")
    );
    assert_eq!(
        (
            btc.venue_contract_value.as_str(),
            btc.venue_lot_size.as_str()
        ),
        ("1", "0.001")
    );
    // Brackets are per account: the public list leaves them for the signed read.
    assert_eq!(
        (btc.max_leverage, btc.maintenance_margin_rate.as_str()),
        (0, "")
    );
    assert_eq!(
        (btc.funding_interval_hours, specs[1].funding_interval_hours),
        (8, 4)
    );
}

/// A market socket that answers the keep-alive but delivers no stream data is silent: the quote
/// does not take the book's time, and after the silence limit the feed degrades to REST.
#[tokio::test(start_paused = true)]
async fn a_market_socket_that_only_answers_pings_goes_silent() {
    let (fake, mut dialled) = FakeBinance::new();
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    let mut quotes = feed.quotes();
    feed.start();
    let (mut public, mut market) = accept_both(&mut dialled).await;
    let _ = (next_text(&mut public).await, next_text(&mut market).await);
    send(
        &mut market,
        "btcusdt@ticker",
        ticker("100", 1_767_225_600_000),
    )
    .await;
    send(
        &mut market,
        "btcusdt@markPrice@1s",
        mark("100.02", "0.0001", 1_767_254_400_000, 1_767_225_600_000),
    )
    .await;
    send(
        &mut public,
        "btcusdt@bookTicker",
        book("99.9", "100.1", 1_767_225_600_100),
    )
    .await;
    assert_eq!(next_quote(&mut quotes).await.ts, 1_767_225_600_000);

    // From here the market socket only answers pings; the book keeps moving.
    let mut event = 1_767_225_601_000i64;
    let mut last_ts = 0;
    let mut degraded = false;
    for _ in 0..80 {
        event += 1_000;
        send(
            &mut public,
            "btcusdt@bookTicker",
            book("99.9", "100.1", event),
        )
        .await;
        let _ = next_quote(&mut quotes).await;
        last_ts = feed.get_quote("BTCUSDT").unwrap().ts;
        // The ping answer is not data.
        let _ = market
            .socket
            .send(Message::text(r#"{"result":null,"id":2}"#))
            .await;
        sleep(Duration::from_secs(1)).await;
        if feed.status().state != FeedState::Connected {
            degraded = true;
            break;
        }
    }
    assert_eq!(
        last_ts, 1_767_225_600_000,
        "the quote did not age with the book"
    );
    assert!(
        degraded,
        "the silent market socket never tripped the silence limit"
    );
}

/// The REST snapshot replaces what the sockets left, with the oldest of its own times.
#[tokio::test(start_paused = true)]
async fn rest_poll_time_is_the_oldest_answer_and_replaces_socket_time() {
    let (fake, _dialled) = FakeBinance::new();
    fake.route(
        "/fapi/v1/ticker/bookTicker",
        json!({ "bidPrice": "99.9", "askPrice": "100.1", "time": 1_767_225_600_500i64 }),
    );
    fake.route(
        "/fapi/v1/ticker/price",
        json!({ "price": "100", "time": 1_767_225_600_200i64 }),
    );
    fake.route(
        "/fapi/v1/premiumIndex",
        json!({ "markPrice": "100.02", "lastFundingRate": "0.0001",
            "nextFundingTime": 1_767_254_400_000i64, "time": 1_767_225_600_300i64 }),
    );
    let feed = BinancePublicFeed::with_transport(REST, WS, fake);
    // A socket message far newer than the REST answers came first.
    feed.handle_message(
        &json!({ "stream": "btcusdt@bookTicker", "data": book("1", "2", 1_767_300_000_000) })
            .to_string(),
    );
    feed.poll_rest().await;
    assert_eq!(feed.get_quote("BTCUSDT").unwrap().ts, 1_767_225_600_200);
}
