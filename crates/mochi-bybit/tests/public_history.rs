//! Downloading replay bars from Bybit's `/v5/market/kline`, against an in-memory Bybit that pages
//! as Bybit does: newest first, at most `limit` bars from `start` to `end` (both inclusive).

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mochi_bybit::public::{BoxFuture, BybitPublicFeed, Connection, HttpReply, Transport};
use serde_json::json;

const REST: &str = "https://bybit.test";
const WS: &str = "ws://bybit.test/v5/public/linear";
const START: i64 = 1_767_225_600_000;
const MINUTE: i64 = 60_000;

struct Klines {
    /// Bars exist from `first` up to (not including) `last`, except the minutes in `gaps`.
    first: i64,
    last: i64,
    gaps: Vec<i64>,
    gets: Mutex<Vec<String>>,
}

fn query(url: &str, key: &str) -> Option<i64> {
    let (_, query) = url.split_once('?')?;
    let pair = query
        .split('&')
        .find_map(|p| p.strip_prefix(&format!("{key}=")))?;
    pair.parse().ok()
}

impl Transport for Klines {
    fn get(&self, url: String) -> BoxFuture<'static, Result<HttpReply, String>> {
        self.gets.lock().unwrap().push(url.clone());
        let (start, end) = (query(&url, "start").unwrap(), query(&url, "end").unwrap());
        let limit = query(&url, "limit").unwrap() as usize;
        let mut rows = Vec::new();
        let mut t = end.min(self.last - MINUTE) / MINUTE * MINUTE;
        while t >= start.max(self.first) && rows.len() < limit {
            if !self.gaps.contains(&t) {
                let price = (100 + (t - START) / MINUTE).to_string();
                rows.push(json!([t.to_string(), price, price, price, price, "1", "2"]));
            }
            t -= MINUTE;
        }
        let body = json!({ "retCode": 0, "retMsg": "OK", "result": { "list": rows }, "time": 1 });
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

fn feed(first: i64, last: i64, gaps: Vec<i64>) -> (BybitPublicFeed, Arc<Klines>) {
    let fake = Arc::new(Klines {
        first,
        last,
        gaps,
        gets: Mutex::default(),
    });
    (
        BybitPublicFeed::with_transport(REST, WS, fake.clone()),
        fake,
    )
}

#[tokio::test(start_paused = true)]
async fn pages_back_over_the_span_and_leaves_a_minute_without_trades_out() {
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
    // Three pages of 1000 cover 2500 minutes, from the span's end back.
    let gets = fake.gets.lock().unwrap().clone();
    assert_eq!(gets.len(), 3, "{gets:?}");
    assert!(gets[0].contains("category=linear&symbol=BTCUSDT&interval=1"));
    assert!(gets[0].contains(&format!("start={START}&end={}", START + 2500 * MINUTE - 1)));
    assert!(gets[0].contains("limit=1000"));
}

#[tokio::test(start_paused = true)]
async fn a_span_before_the_pairs_first_bar_stops_at_its_first_bar() {
    let (feed, fake) = feed(START + 30 * MINUTE, START + 4000 * MINUTE, Vec::new());
    let bars = feed
        .history_bars("BTCUSDT", START, 120, &|_| {})
        .await
        .unwrap();
    assert_eq!(bars[0].time, START + 30 * MINUTE);
    assert_eq!(bars.len(), 90);
    // An empty page ends the paging.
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
