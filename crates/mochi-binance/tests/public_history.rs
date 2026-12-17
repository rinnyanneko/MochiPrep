//! Downloading replay bars from Binance's `/fapi/v1/klines`, against an in-memory Binance that
//! pages as Binance does: oldest first, at most `limit` bars from `startTime` to `endTime`.

use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mochi_binance::public::{BinancePublicFeed, BoxFuture, Connection, HttpReply, Transport};
use serde_json::json;

const REST: &str = "https://binance.test";
const WS: &str = "ws://binance.test";
const START: i64 = 1_767_225_600_000;
const MINUTE: i64 = 60_000;

/// Bars exist over `bars`, minute by minute, except the minutes in `gaps`.
struct Klines {
    bars: Range<i64>,
    gaps: Vec<i64>,
    gets: Mutex<Vec<String>>,
}

/// The URL's numeric query parameters, by name.
fn params(url: &str) -> HashMap<String, i64> {
    let query = url.split_once('?').map_or("", |(_, q)| q);
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .filter_map(|(k, v)| Some((k.to_string(), v.parse().ok()?)))
        .collect()
}

impl Transport for Klines {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        self.gets.lock().unwrap().push(url.clone());
        let asked = params(&url);
        let (start, end) = (asked["startTime"], asked["endTime"]);
        let limit = asked["limit"] as usize;
        let mut rows = Vec::new();
        let mut t = (start.max(self.bars.start) + MINUTE - 1) / MINUTE * MINUTE;
        while t <= end && t < self.bars.end && rows.len() < limit {
            if !self.gaps.contains(&t) {
                let price = (100 + (t - START) / MINUTE).to_string();
                rows.push(json!([
                    t,
                    price,
                    price,
                    price,
                    price,
                    "1",
                    t + MINUTE - 1,
                    "2",
                    1,
                    "0",
                    "0",
                    "0"
                ]));
            }
            t += MINUTE;
        }
        let body = json!(rows);
        Box::pin(async move {
            Ok(HttpReply {
                status: 200,
                body: body.to_string().into_bytes(),
            })
        })
    }

    fn dial(&self, _url: String) -> BoxFuture<'static, io::Result<Box<dyn Connection>>> {
        Box::pin(async { Err(io::Error::other("no socket in this test")) })
    }
}

fn feed(first: i64, last: i64, gaps: Vec<i64>) -> (BinancePublicFeed, Arc<Klines>) {
    let fake = Arc::new(Klines {
        bars: first..last,
        gaps,
        gets: Mutex::default(),
    });
    (
        BinancePublicFeed::with_transport(REST, WS, fake.clone()),
        fake,
    )
}

#[tokio::test(start_paused = true)]
async fn pages_forward_over_the_span_and_leaves_a_minute_without_trades_out() {
    let minutes = 2500;
    let (feed, fake) = feed(
        START - 10 * MINUTE,
        START + 4000 * MINUTE,
        vec![START + 5 * MINUTE],
    );
    let seen = AtomicUsize::new(0);
    let progress = |n: usize| {
        seen.fetch_max(n, Ordering::SeqCst);
    };
    let bars = feed
        .history_bars("BTCUSDT", START, minutes, &progress)
        .await
        .unwrap();
    assert_eq!(bars.len(), minutes - 1);
    assert_eq!(bars[0].time, START);
    assert_eq!(bars[0].close, 100.0);
    assert_eq!(bars.last().unwrap().time, START + 2499 * MINUTE);
    assert!(!bars.iter().any(|b| b.time == START + 5 * MINUTE));
    assert!(bars.windows(2).all(|w| w[0].time < w[1].time));
    assert!(bars.iter().all(|b| b.closed));
    assert_eq!(seen.load(Ordering::SeqCst), minutes);
    // Two pages of 1500 cover 2500 minutes, from the span's start forward.
    let gets = fake.gets.lock().unwrap().clone();
    assert_eq!(gets.len(), 2, "{gets:?}");
    assert!(gets[0].contains("symbol=BTCUSDT&interval=1m"));
    assert!(gets[0].contains(&format!(
        "startTime={START}&endTime={}",
        START + 2500 * MINUTE - 1
    )));
    assert!(gets[0].contains("limit=1500"));
    // The first page skips the minute without a trade, so it reaches a minute further.
    assert!(gets[1].contains(&format!("startTime={}", START + 1501 * MINUTE)));
}

#[tokio::test(start_paused = true)]
async fn a_span_before_the_pairs_first_bar_starts_at_its_first_bar() {
    let (feed, fake) = feed(START + 30 * MINUTE, START + 4000 * MINUTE, Vec::new());
    let bars = feed
        .history_bars("BTCUSDT", START, 120, &|_| {})
        .await
        .unwrap();
    assert_eq!(bars[0].time, START + 30 * MINUTE);
    assert_eq!(bars.len(), 90);
    assert_eq!(fake.gets.lock().unwrap().len(), 1);
}

/// A span past the pair's last bar (delisted, or not yet listed) ends on an empty page.
#[tokio::test(start_paused = true)]
async fn a_span_past_the_last_bar_ends_on_an_empty_page() {
    let (feed, fake) = feed(START, START + 30 * MINUTE, Vec::new());
    let bars = feed
        .history_bars("BTCUSDT", START, 3000, &|_| {})
        .await
        .unwrap();
    assert_eq!(bars.len(), 30);
    assert_eq!(fake.gets.lock().unwrap().len(), 2);
}

/// A bar whose minute has not ended yet is still moving, and the replay keeps only closed bars.
#[tokio::test(start_paused = true)]
async fn a_bar_still_open_is_left_out() {
    let now = mochi_plugin_sdk::feed::unix_ms() / MINUTE * MINUTE;
    // Bars up to two minutes ahead: the one after `now` cannot have closed, whenever this runs.
    let (feed, _) = feed(now - 10 * MINUTE, now + 3 * MINUTE, Vec::new());
    let bars = feed
        .history_bars("BTCUSDT", now - 5 * MINUTE, 10, &|_| {})
        .await
        .unwrap();
    let last = bars.last().unwrap().time;
    // `now`'s own bar closes as the minute turns, which may happen while this runs.
    assert!(last == now - MINUTE || last == now, "{last} {now}");
    assert!(bars.iter().all(|b| b.closed));
}
