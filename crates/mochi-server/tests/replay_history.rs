//! A replay of recorded OKX history over dates the owner picks: nothing is loaded until then,
//! only missing minutes are downloaded, overlapping ranges reuse saved bars, saved ranges can be
//! deleted, and a restart loads the picked dates from the database.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_domain::{Candle, FeedStatus, Quote, ReplayPair};
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::{LiveFeed, NeedsPluginFeed, OfflineFeed, ReplayRange, NOT_LOADED};
use mochi_server::{RuntimeHandle, RuntimeOptions};

const PAIRS: [&str; 2] = ["BTCUSDT", "ETHUSDT"];
const DAY: i64 = 86_400_000;
const MINUTE: i64 = 60_000;
/// The hour fetched before a window's first minute.
const LEAD: u64 = 60;

/// Serves a bar for every minute but the ones in `quiet`, priced by its time, and records
/// what was asked for.
#[derive(Default)]
struct History {
    asked: Mutex<Vec<(String, i64, usize)>>,
    fail: bool,
    /// Requests starting at or after this time fail, as a download cut off part-way.
    fail_from: Option<i64>,
    quiet: Vec<i64>,
    /// When set, each request waits for a permit, so a test can act during a download.
    hold: Option<Arc<tokio::sync::Semaphore>>,
}

impl LiveFeed for History {
    fn track(&self, _symbol: &str) {}
    fn untrack(&self, _symbol: &str) {}
    fn get_quote(&self, _symbol: &str) -> Option<Quote> {
        None
    }
    fn status(&self) -> FeedStatus {
        OfflineFeed.status()
    }
    fn history_bars<'a>(
        &'a self,
        symbol: &'a str,
        start: i64,
        minutes: usize,
        progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        self.asked
            .lock()
            .unwrap()
            .push((symbol.to_string(), start, minutes));
        Box::pin(async move {
            if let Some(hold) = &self.hold {
                hold.acquire().await.unwrap().forget();
            }
            if self.fail || self.fail_from.is_some_and(|from| start >= from) {
                return Err("offline".to_string());
            }
            let bars = (0..minutes as i64)
                .map(|i| start + i * MINUTE)
                .filter(|t| !self.quiet.contains(t))
                .map(|time| {
                    let price = 100.0 + (time / MINUTE % 1000) as f64;
                    Candle {
                        time,
                        open: price,
                        high: price + 1.0,
                        low: price - 1.0,
                        close: price,
                        volume: 2.0,
                        closed: true,
                    }
                })
                .collect();
            progress(minutes);
            Ok(bars)
        })
    }
    /// OKX's history page.
    fn history_page(&self) -> Option<usize> {
        Some(100)
    }
}

fn start(path: &std::path::Path, feed: Arc<History>) -> RuntimeHandle {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.builtin_symbols = PAIRS.to_vec();
    options.replay_history = true;
    options.live = feed;
    RuntimeHandle::start(options).unwrap()
}

/// A range of `days` days ending `back` days before the last UTC midnight.
fn range(back: i64, days: i64) -> ReplayRange {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let to = now.div_euclid(DAY) * DAY - back * DAY;
    ReplayRange {
        from: to - days * DAY,
        to,
    }
}

async fn settle(rt: &RuntimeHandle) -> mochi_domain::ReplayState {
    for _ in 0..500 {
        let state = rt.replay_state().await.unwrap();
        if state.downloading.is_none() {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the download never finished");
}

#[tokio::test]
async fn picked_dates_download_once_overlaps_are_reused_and_saved_ranges_can_be_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let feed = Arc::new(History::default());
    let rt = start(&path, feed.clone());

    // Nothing is fetched or held until dates are picked, and there is no time to show.
    let unloaded = rt.replay_state().await.unwrap();
    assert!(!unloaded.loaded);
    assert_eq!(
        (unloaded.now, unloaded.start_time, unloaded.end_time),
        (None, None, None)
    );
    assert_eq!(unloaded.progress, 0.0);
    let refused = rt
        .call(|r| r.load_replay(None, None))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.message(), "Choose the replay's dates first");
    let refused = rt
        .call(|r| r.assert_replay_loaded())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.message(), NOT_LOADED);

    // Two days, with four days of warm-up in front, and an hour before that for the close a
    // quiet first minute would repeat: six days and an hour a pair to fetch.
    let first = range(3, 2);
    let plan = rt
        .call(move |r| r.plan_replay(first, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.pairs, 2);
    assert_eq!(plan.missing_minutes, 2 * (6 * 1440 + LEAD));
    assert_eq!(plan.requests, 2 * 87); // 8700 minutes a pair, 100 a request
    assert!(plan.seconds > 0);
    assert_eq!(plan.download_bytes, plan.missing_minutes * 57);
    assert_eq!(plan.saved_bytes, 0);
    assert_eq!(plan.span.from, first.from - 4 * DAY);

    rt.call(move |r| r.load_replay(Some(first), None))
        .await
        .unwrap()
        .unwrap();
    let state = settle(&rt).await;
    assert!(state.loaded, "{:?}", state.load_error);
    assert_eq!(state.end_time, Some(first.to));
    assert_eq!(feed.asked.lock().unwrap().len(), 2);
    let quotes = rt
        .call(|r| r.quotes(mochi_domain::DataSource::Replay))
        .await
        .unwrap();
    assert_eq!(quotes.len(), 2);

    let data = rt.call(|r| r.replay_data()).await.unwrap().unwrap();
    assert_eq!(data.saved.len(), 1);
    assert!(data.saved[0].complete && data.saved[0].in_use);
    assert_eq!(
        data.saved[0].start,
        first.from - 4 * DAY - LEAD as i64 * MINUTE
    );
    assert_eq!(data.saved[0].end, first.to);
    assert_eq!(data.saved[0].bytes, 2 * (6 * 1440 + LEAD) * 57);

    // One day later: five of its six days are saved, so only the last day is fetched.
    // From `first`, not the clock, so a UTC midnight during the test keeps the one-day overlap.
    let later = ReplayRange {
        from: first.from + DAY,
        to: first.to + DAY,
    };
    let plan = rt
        .call(move |r| r.plan_replay(later, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.missing_minutes, 2 * 1440);
    assert_eq!(plan.saved_bytes, 2 * 5 * 1440 * 57);
    rt.call(move |r| r.load_replay(Some(later), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    let asked = feed.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 4);
    assert_eq!(asked[2], ("BTCUSDT".to_string(), first.to, 1440));
    // The two downloads merged into one stretch.
    let data = rt.call(|r| r.replay_data()).await.unwrap().unwrap();
    assert_eq!(data.saved.len(), 1);
    assert_eq!(data.saved[0].end, later.to);

    // The loaded replay's bars stay; the first day, outside it, can go.
    let span = (data.saved[0].start, later.to);
    let refused = rt
        .call(move |r| r.delete_replay_data(span.0, span.1))
        .await
        .unwrap()
        .unwrap_err();
    assert!(refused.message().contains("loaded replay uses"));
    let first_day = data.saved[0].start;
    rt.call(move |r| r.delete_replay_data(first_day, first_day + DAY))
        .await
        .unwrap()
        .unwrap();
    let data = rt.call(|r| r.replay_data()).await.unwrap().unwrap();
    assert_eq!(data.saved[0].start, first_day + DAY);
    assert!(data.chosen_ready);
    rt.shutdown().await;

    // A restart with no connection loads the picked dates from the database.
    let offline = Arc::new(History {
        fail: true,
        ..Default::default()
    });
    let rt = start(&path, offline.clone());
    assert!(!rt.replay_state().await.unwrap().loaded);
    rt.call(|r| r.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    let again = rt.replay_state().await.unwrap();
    assert!(again.loaded);
    assert_eq!(again.end_time, Some(later.to));
    assert!(offline.asked.lock().unwrap().is_empty());
    rt.shutdown().await;
}

#[tokio::test]
async fn a_minute_without_a_trade_repeats_the_last_close() {
    let dir = tempfile::tempdir().unwrap();
    let r = range(3, 1);
    let quiet_minute = r.from - 4 * DAY + 10 * MINUTE;
    // The window's very first minute is quiet too, on a database with nothing before it: the
    // hour fetched ahead of the window gives the close it repeats.
    let first_minute = r.from - 4 * DAY;
    let feed = Arc::new(History {
        quiet: vec![quiet_minute, first_minute],
        ..Default::default()
    });
    let rt = start(&dir.path().join("mochiprep.db"), feed);
    rt.call(move |x| x.load_replay(Some(r), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    let candles = rt
        .call(|x| x.replay_candles("BTCUSDT", mochi_domain::Timeframe::M1, 100_000))
        .await
        .unwrap();
    let quiet = candles.iter().find(|c| c.time == quiet_minute).unwrap();
    let before = candles
        .iter()
        .find(|c| c.time == quiet_minute - MINUTE)
        .unwrap();
    assert_eq!(quiet.close, before.close);
    assert_eq!(quiet.volume, 0.0);
    let first = candles.iter().find(|c| c.time == first_minute).unwrap();
    assert_eq!(first.volume, 0.0);
    assert_eq!(
        first.close,
        100.0 + ((first_minute - MINUTE) / MINUTE % 1000) as f64
    );
    rt.shutdown().await;
}

/// The hour before a window is not part of its dates, so it can be deleted while the window
/// stays saved. A window whose first minute had no trade then has no close to repeat, so the
/// hour is fetched again rather than the saved window becoming impossible to load.
#[tokio::test]
async fn a_deleted_lead_in_is_fetched_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let r = range(3, 1);
    let first_minute = r.from - 4 * DAY;
    let quiet = || {
        Arc::new(History {
            quiet: vec![first_minute],
            ..Default::default()
        })
    };
    let rt = start(&path, quiet());
    // Older bars are saved too, days before: their last close is no price for this window.
    let older = range(12, 1);
    rt.call(move |x| x.load_replay(Some(older), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    rt.call(move |x| x.load_replay(Some(r), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    let lead = first_minute - LEAD as i64 * MINUTE;
    rt.call(move |x| x.delete_replay_data(lead, first_minute))
        .await
        .unwrap()
        .unwrap();
    rt.shutdown().await;

    let feed = quiet();
    let rt = start(&path, feed.clone());
    let plan = rt
        .call(move |x| x.plan_replay(r, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.missing_minutes, PAIRS.len() as u64 * LEAD);
    rt.call(|x| x.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    let state = settle(&rt).await;
    assert!(state.loaded, "{:?}", state.load_error);
    let asked = feed.asked.lock().unwrap().clone();
    assert_eq!(asked[0], ("BTCUSDT".to_string(), lead, LEAD as usize));
    rt.shutdown().await;
}

/// Loading other dates pauses the replay while their bars download. Playing or stepping the old
/// bars meanwhile would save a cursor the new dates then start from, so neither is admitted,
/// even when it reaches the runtime after the route's own check.
#[tokio::test]
async fn nothing_plays_or_steps_during_a_download() {
    let dir = tempfile::tempdir().unwrap();
    let hold = Arc::new(tokio::sync::Semaphore::new(PAIRS.len()));
    let feed = Arc::new(History {
        hold: Some(hold.clone()),
        ..Default::default()
    });
    let rt = start(&dir.path().join("mochiprep.db"), feed);
    let first = range(3, 1);
    rt.call(move |x| x.load_replay(Some(first), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);

    let later = range(1, 1);
    let playing = rt
        .call(move |x| {
            x.load_replay(Some(later), None).unwrap();
            x.set_playing(true);
            x.replay_state().playing
        })
        .await
        .unwrap();
    assert!(!playing);
    let before = rt.replay_state().await.unwrap();
    assert!(before.downloading.is_some());
    let refused = rt.step_replay(1).await.unwrap_err();
    assert_eq!(refused.status(), axum::http::StatusCode::CONFLICT);
    assert_eq!(rt.replay_state().await.unwrap().now, before.now);

    hold.add_permits(PAIRS.len());
    let state = settle(&rt).await;
    assert!(state.loaded);
    assert_eq!(state.end_time, Some(later.to));
    rt.step_replay(1).await.unwrap();
    rt.shutdown().await;
}

/// Other dates fail to download, so the loaded ones are picked again: they keep the bar they
/// are on, at a restart too, rather than the start the failed dates were given.
#[tokio::test]
async fn dates_picked_again_after_a_failed_download_keep_their_bar() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let first = range(5, 1);
    let later = range(1, 1);
    let feed = Arc::new(History {
        fail_from: Some(first.to),
        ..Default::default()
    });
    let rt = start(&path, feed);
    rt.call(move |x| x.load_replay(Some(first), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    rt.step_replay(10).await.unwrap();
    let at = rt.replay_state().await.unwrap().now;

    rt.call(move |x| x.load_replay(Some(later), None))
        .await
        .unwrap()
        .unwrap();
    let failed = settle(&rt).await;
    assert!(failed.load_error.is_some());
    assert_eq!(failed.now, at, "the loaded dates stay where they were");
    rt.call(move |x| x.load_replay(Some(first), None))
        .await
        .unwrap()
        .unwrap();
    rt.shutdown().await;

    let rt = start(&path, Arc::new(History::default()));
    rt.call(|x| x.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    let again = rt.replay_state().await.unwrap();
    assert!(again.loaded);
    assert_eq!(again.end_time, Some(first.to));
    assert_eq!(again.now, at);
    rt.shutdown().await;
}

/// Stepping the loaded dates after other dates failed to download saves a cursor on the loaded
/// dates. The other dates, loaded later, start at their own first bar, not at that offset.
#[tokio::test]
async fn a_cursor_saved_on_other_dates_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let first = range(5, 1);
    let later = range(1, 1);
    let feed = Arc::new(History {
        fail_from: Some(first.to),
        ..Default::default()
    });
    let rt = start(&path, feed);
    rt.call(move |x| x.load_replay(Some(first), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    rt.call(move |x| x.load_replay(Some(later), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.load_error.is_some());
    rt.step_replay(30).await.unwrap();
    rt.shutdown().await;

    let rt = start(&path, Arc::new(History::default()));
    rt.call(|x| x.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    let state = settle(&rt).await;
    assert!(state.loaded, "{:?}", state.load_error);
    assert_eq!(state.end_time, Some(later.to));
    assert_eq!(
        state.now, state.start_time,
        "the later dates start at their first bar"
    );
    rt.shutdown().await;
}

#[tokio::test]
async fn bad_dates_are_refused_and_a_failed_download_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let rt = start(
        &path,
        Arc::new(History {
            fail: true,
            ..Default::default()
        }),
    );
    let ahead = range(-1, 1);
    let long = range(1, 91);
    let odd = ReplayRange {
        from: range(3, 1).from + 1,
        to: range(3, 1).to,
    };
    for (bad, message) in [
        (ahead, "must end by the last UTC midnight"),
        (long, "at most 90 days"),
        (odd, "whole UTC days"),
    ] {
        let error = rt
            .call(move |r| r.plan_replay(bad, None))
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.message().contains(message), "{}", error.message());
    }
    let r = range(3, 1);
    rt.call(move |x| x.load_replay(Some(r), None))
        .await
        .unwrap()
        .unwrap();
    let state = settle(&rt).await;
    assert!(!state.loaded);
    assert_eq!(
        state.load_error.as_deref(),
        Some("Could not download OKX's BTCUSDT replay data: offline")
    );
    rt.shutdown().await;

    let rt = start(&path, Arc::new(History::default()));
    rt.call(|x| x.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    rt.shutdown().await;
}

async fn post(
    state: &mochi_server::AppState,
    path: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "localhost:8787")
        .header("authorization", format!("Bearer {}", state.token))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = mochi_server::app(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_routes_estimate_load_list_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let rt = start(
        &dir.path().join("mochiprep.db"),
        Arc::new(History::default()),
    );
    let state = mochi_server::AppState::new(
        Arc::new(mochi_server::config::config_from(|_| None)),
        rt.clone(),
    );
    let r = range(3, 1);
    let body = serde_json::json!({ "from": r.from, "to": r.to });
    let (status, plan) = post(&state, "/api/replay/estimate", body.clone()).await;
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["missingMinutes"], 2 * (5 * 1440 + LEAD));
    assert_eq!(plan["range"]["from"], r.from);
    let (status, _) = post(
        &state,
        "/api/replay/estimate",
        serde_json::json!({ "from": r.from }),
    )
    .await;
    assert_eq!(status, 400);
    let (status, replay) = post(&state, "/api/replay/load", body).await;
    assert_eq!(status, 200, "{replay}");
    assert!(settle(&rt).await.loaded);
    let span = serde_json::json!({ "from": r.from - 4 * DAY, "to": r.to });
    let (status, refused) = post(&state, "/api/replay/data/delete", span).await;
    assert_eq!(status, 400, "{refused}");
    let part = serde_json::json!({ "from": r.from - 10 * DAY, "to": r.from - 10 * DAY + 1 });
    let (status, refused) = post(&state, "/api/replay/data/delete", part).await;
    assert_eq!(status, 400);
    assert!(refused["error"].as_str().unwrap().contains("whole minutes"));
    rt.shutdown().await;
}

/// Dates saved whole need no plugin: their estimate and their load read the database. Only dates
/// that still need a download ask for the OKX plugin.
#[tokio::test]
async fn saved_dates_estimate_and_load_without_the_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let saved = range(3, 1);
    let rt = start(&path, Arc::new(History::default()));
    rt.call(move |r| r.load_replay(Some(saved), None))
        .await
        .unwrap()
        .unwrap();
    assert!(settle(&rt).await.loaded);
    rt.shutdown().await;

    let mut options = RuntimeOptions::new(mochi_store::open_database(&path).unwrap());
    options.builtin_symbols = PAIRS.to_vec();
    options.replay_history = true;
    options.live = Arc::new(NeedsPluginFeed::missing());
    let rt = RuntimeHandle::start(options).unwrap();
    let plan = rt
        .call(move |r| r.plan_replay(saved, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (plan.missing_minutes, plan.requests, plan.seconds),
        (0, 0, 0)
    );
    assert!(plan.saved_bytes > 0);
    rt.call(move |r| r.load_replay(Some(saved), None))
        .await
        .unwrap()
        .unwrap();
    let state = rt.replay_state().await.unwrap();
    assert!(state.loaded, "{:?}", state.load_error);
    assert_eq!(state.end_time, Some(saved.to));

    let unsaved = range(10, 1);
    let refused = rt
        .call(move |r| r.plan_replay(unsaved, None))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        refused.message(),
        "Needs the OKX plugin. Install it in Settings > Exchanges."
    );
    rt.shutdown().await;
}

fn ada() -> mochi_domain::InstrumentSpecification {
    let mut ada = mochi_domain::default_instrument("SOLUSDT").unwrap();
    ada.symbol = "ADAUSDT".into();
    ada.base_currency = "ADA".into();
    ada.price_tick = "0.0001".into();
    ada
}

/// OKX's `pairs`.
fn named(pairs: &[&str]) -> Vec<ReplayPair> {
    let okx = mochi_domain::ExchangeId::okx;
    pairs.iter().map(|s| ReplayPair::new(okx(), *s)).collect()
}

/// Only the chosen pairs are downloaded, an added one included. Choosing others over the same
/// dates fetches just what is new and keeps the replay at its bar, also after a restart.
#[tokio::test]
async fn the_owner_chooses_which_pairs_to_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let feed = Arc::new(History::default());
    let rt = start(&path, feed.clone());
    let r = range(3, 1);
    let minutes = 5 * 1440 + LEAD;
    let fetched = |feed: &History| -> Vec<String> {
        let asked = feed.asked.lock().unwrap();
        asked.iter().map(|(symbol, ..)| symbol.clone()).collect()
    };

    let view = rt
        .call(|x| {
            x.add_instrument(ada()).unwrap();
            x.replay_data().unwrap()
        })
        .await
        .unwrap();
    assert_eq!(view.pairs, named(&PAIRS), "the built-in pairs until chosen");
    assert!(view.required_pairs.is_empty());

    let ada_only = named(&["ADAUSDT"]);
    let plan = rt
        .call(move |x| {
            let plan = x.plan_replay(r, Some(&ada_only)).unwrap();
            x.load_replay(Some(r), Some(&ada_only)).unwrap();
            plan
        })
        .await
        .unwrap();
    assert_eq!((plan.pairs, plan.missing_minutes), (1, minutes));
    let state = settle(&rt).await;
    assert_eq!(state.pairs, Some(named(&["ADAUSDT"])));
    assert_eq!(fetched(&feed), ["ADAUSDT"]);
    let (quotes, entry, refused) = rt
        .call(|x| {
            let replay = mochi_domain::DataSource::Replay;
            (
                x.quotes(replay),
                x.assert_tradable("ADAUSDT", replay),
                x.assert_tradable("BTCUSDT", replay).unwrap_err(),
            )
        })
        .await
        .unwrap();
    entry.unwrap();
    assert!(refused.message().contains("loaded replay has no BTCUSDT"));
    // Priced with its own tick, not a built-in pair's.
    assert_eq!(quotes.len(), 1);
    assert_eq!(quotes[0].last.split('.').nth(1).unwrap().len(), 4);

    rt.step_replay(10).await.unwrap();
    let at = rt.replay_state().await.unwrap().now;
    let both = named(&["BTCUSDT", "ADAUSDT"]);
    let plan = rt
        .call(move |x| {
            let plan = x.plan_replay(r, Some(&both)).unwrap();
            x.load_replay(Some(r), Some(&both)).unwrap();
            plan
        })
        .await
        .unwrap();
    assert_eq!((plan.pairs, plan.missing_minutes), (1, minutes));
    assert_eq!(plan.saved_bytes, 5 * 1440 * 57);
    let state = settle(&rt).await;
    assert_eq!(state.pairs, Some(named(&["BTCUSDT", "ADAUSDT"])));
    assert_eq!(state.now, at, "the same dates stay at their bar");
    assert_eq!(fetched(&feed), ["ADAUSDT", "BTCUSDT"]);
    rt.shutdown().await;

    let rt = start(&path, Arc::new(History::default()));
    rt.call(|x| x.load_replay(None, None))
        .await
        .unwrap()
        .unwrap();
    let state = rt.replay_state().await.unwrap();
    assert_eq!(state.pairs, Some(named(&["BTCUSDT", "ADAUSDT"])));
    assert_eq!(state.now, at);

    // Removing a loaded pair nothing uses must not stop the replay on its next quote.
    rt.call(|x| x.remove_instrument("ADAUSDT"))
        .await
        .unwrap()
        .unwrap();
    rt.step_replay(5).await.unwrap();
    assert_ne!(rt.replay_state().await.unwrap().now, at);
    let view = rt.call(|x| x.replay_data()).await.unwrap().unwrap();
    assert_eq!(view.pairs, named(&["BTCUSDT"]));
    rt.shutdown().await;
}

/// A pair a replay account holds is loaded whether ticked or not, so it can still be closed.
#[tokio::test]
async fn a_held_pair_is_always_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let rt = start(
        &dir.path().join("mochiprep.db"),
        Arc::new(History::default()),
    );
    let state = mochi_server::AppState::new(
        Arc::new(mochi_server::config::config_from(|_| None)),
        rt.clone(),
    );
    let r = range(3, 1);
    let body = |pairs: &[&str]| serde_json::json!({ "from": r.from, "to": r.to, "pairs": pairs });
    let (status, answer) = post(&state, "/api/replay/load", body(&["ETHUSDT"])).await;
    assert_eq!(status, 200, "{answer}");
    settle(&rt).await;
    let account = serde_json::json!({ "name": "R", "source": "REPLAY", "initialBalance": "10000" });
    let (_, account) = post(&state, "/api/accounts", account).await;
    let order = serde_json::json!({
        "accountId": account["id"], "clientOrderId": "a", "symbol": "ETHUSDT", "side": "BUY",
        "type": "MARKET", "quantity": "1", "leverage": 2,
    });
    let (status, placed) = post(&state, "/api/orders", order).await;
    assert_eq!(status, 200, "{placed}");

    let (status, answer) = post(&state, "/api/replay/load", body(&["BTCUSDT"])).await;
    assert_eq!(status, 200, "{answer}");
    let loaded = settle(&rt).await;
    assert_eq!(loaded.pairs, Some(named(&["BTCUSDT", "ETHUSDT"])));
    let view = rt.call(|x| x.replay_data()).await.unwrap().unwrap();
    assert_eq!(view.required_pairs, named(&["ETHUSDT"]));

    for (pairs, text) in [
        (vec![], "choose at least one pair"),
        (vec!["AVAXUSDT"], "AVAXUSDT is not an added pair"),
    ] {
        let (status, refused) = post(&state, "/api/replay/estimate", body(&pairs)).await;
        assert_eq!(status, 400);
        assert!(
            refused["error"].as_str().unwrap().contains(text),
            "{refused}"
        );
    }
    rt.shutdown().await;
}
