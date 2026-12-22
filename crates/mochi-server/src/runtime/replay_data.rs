//! The replay's bars. A runtime built with [`super::RuntimeOptions::with_live_feed`] replays
//! recorded history over dates the owner picks: nothing is downloaded or held in memory until
//! then. Each pair is a symbol on an exchange, and its bars are that exchange's: one replay may mix
//! exchanges on one clock. Only minutes not already saved are fetched, from the pair's own
//! exchange, and what arrives is merged with what is there, so a range that overlaps an earlier one
//! reuses it. Saved ranges can be deleted. Every other runtime replays the bundled synthetic tape
//! from the start.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mochi_core::paper::PaperStore;
use mochi_domain::{
    Candle, DataSource, ExchangeId, InstrumentSpecification, ReplayPair, ServerEvent, Topic,
};
use mochi_market::replay::{PairTape, ReplayMarketData};
use mochi_market::tape::{Tape, WARMUP_MINUTES};
use mochi_store::{
    count_replay_bars, count_replay_bars_of, delete_replay_span, get_setting, load_replay_bars,
    replay_bar_before, replay_coverage, replay_coverage_of, save_replay_bars, set_setting, Span,
};
use serde::{Deserialize, Serialize};

use super::live_feed::LiveFeed;
use super::plugins::{display_name, needs_plugin};
use super::{lock, unix_ms, Command, Runtime};
use crate::error::ApiError;

const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;
const WINDOW_KEY: &str = "replay.window";
/// The pairs the owner chose to replay: `[{exchange, symbol}]`, or OKX symbols as saved before
/// a replay could mix exchanges.
const PAIRS_KEY: &str = "replay.pairs";
const CURSOR_KEY: &str = "replay.cursor";
/// The window the saved cursor counts minutes into. A cursor saved on other dates is not used.
const CURSOR_WINDOW_KEY: &str = "replay.cursor.window";
/// Minutes fetched before a window's first minute, for the close a quiet first minute repeats.
const LEAD_MINUTES: i64 = 60;
/// The longest range the owner can pick. Every pair's bars are held in memory while it plays
/// (about 40 bytes a minute a pair), and a fresh download of it takes close to an hour.
pub const MAX_RANGE_DAYS: i64 = 90;
/// The most pairs one replay holds, for the same memory: the longest range of them takes about
/// 100 MB.
pub const MAX_REPLAY_PAIRS: usize = 20;
/// The days before the picked range that are downloaded too, so indicators start warm.
pub const WARMUP_DAYS: i64 = WARMUP_MINUTES as i64 / 1440;
/// Seconds one history request takes on `exchange`, pauses for its rate limit included. OKX's was
/// measured on 2026-11-22 (2,592 requests took 595 s), Bybit's and Binance's on 2026-12-17 (30
/// requests each). An exchange not measured is given OKX's, the slowest per bar.
fn seconds_per_request(exchange: &ExchangeId) -> f64 {
    match exchange.as_str() {
        "bybit" => 0.20,
        "binance" => 0.34,
        _ => 0.23,
    }
}
/// Measured on 2026-11-22: 259,200 saved bars took 14.6 MB of database file.
pub const BYTES_PER_BAR: u64 = 57;
/// Said by everything that needs the replay's bars before they are loaded.
pub const NOT_LOADED: &str =
    "The replay data is not loaded yet. Open the replay to choose its dates.";
const OFFLINE: &str =
    "Offline, the replay plays the bundled synthetic tape: there is no recorded history to load.";

/// The dates the owner picks: whole UTC days, `from` included, `to` excluded.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ReplayRange {
    pub from: i64,
    pub to: i64,
}

/// What the owner picks in the replay data dialog. No `pairs` means the ones chosen before.
#[derive(Debug, Clone, Deserialize)]
pub struct ReplayChoice {
    #[serde(flatten)]
    pub range: ReplayRange,
    pub pairs: Option<Vec<ReplayPair>>,
}

/// A saved choice of pair: an OKX symbol from before a replay could mix exchanges, or a pair.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedPair {
    Okx(String),
    Pair(ReplayPair),
}

impl From<SavedPair> for ReplayPair {
    fn from(saved: SavedPair) -> Self {
        match saved {
            SavedPair::Okx(symbol) => ReplayPair::new(ExchangeId::okx(), symbol),
            SavedPair::Pair(pair) => pair,
        }
    }
}

/// What a replay covers: the picked range with its warm-up days in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Window {
    start: i64,
    minutes: usize,
}

impl Window {
    fn of(range: ReplayRange) -> Self {
        let start = range.from - WARMUP_DAYS * DAY_MS;
        Window {
            start,
            minutes: ((range.to - start) / MINUTE_MS) as usize,
        }
    }
    fn span(self) -> Span {
        (self.start, self.start + self.minutes as i64 * MINUTE_MS)
    }
    fn range(self) -> DateRange {
        DateRange {
            from: self.start + WARMUP_DAYS * DAY_MS,
            to: self.span().1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DateRange {
    pub from: i64,
    pub to: i64,
}

/// What loading a range would take, before anything is fetched.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPlan {
    /// The picked dates.
    pub range: DateRange,
    /// What is downloaded and held: the picked dates and the warm-up days before them.
    pub span: DateRange,
    /// How many of the pairs have anything to fetch.
    pub pairs: usize,
    /// The exchanges those pairs are downloaded from, in the order of the pairs.
    pub exchanges: Vec<ExchangeId>,
    /// Minutes still to fetch, summed over the pairs.
    pub missing_minutes: u64,
    pub requests: u64,
    /// A guess from each exchange's measured pace; the network and the exchanges decide the real
    /// one.
    pub seconds: u64,
    /// Database space the missing minutes will take.
    pub download_bytes: u64,
    /// Database space of what is already saved in the span and gets reused.
    pub saved_bytes: u64,
}

/// One stretch of saved bars.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedRange {
    pub start: i64,
    pub end: i64,
    /// The pairs with any bars in the stretch.
    pub pairs: Vec<ReplayPair>,
    /// Each of `pairs` is saved over the whole stretch; else some miss a part of it.
    pub complete: bool,
    pub bytes: u64,
    /// The loaded replay plays part of it, so it cannot be deleted now.
    pub in_use: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayDataView {
    /// False when the replay plays the synthetic tape and has no history to manage.
    pub history: bool,
    /// The dates of the loaded replay.
    pub loaded: Option<DateRange>,
    /// The dates last picked, which a restart loads again.
    pub chosen: Option<DateRange>,
    /// The pairs `chosen` replays: the owner's choice, or the default until there is one.
    pub pairs: Vec<ReplayPair>,
    /// Those of `pairs` that replay accounts use, which cannot be left out.
    pub required_pairs: Vec<ReplayPair>,
    pub max_pairs: usize,
    /// Whether every minute of `chosen` is saved, so it loads with no download.
    pub chosen_ready: bool,
    pub saved: Vec<SavedRange>,
    /// The latest `to` the owner can pick: the last UTC midnight, where recorded history ends.
    pub latest: i64,
    pub max_days: i64,
    pub warmup_days: i64,
    pub bytes_per_bar: u64,
}

/// A download in progress: how many of `total` minutes, over every pair, are done.
pub(super) struct Download {
    done: Arc<AtomicUsize>,
    total: usize,
}

impl Download {
    pub(super) fn fraction(&self) -> f64 {
        (self.done.load(Ordering::Relaxed) as f64 / self.total.max(1) as f64).clamp(0.0, 1.0)
    }
}

fn last_midnight() -> i64 {
    unix_ms().div_euclid(DAY_MS) * DAY_MS
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::bad_request(message)
}

/// The parts of `span` that `covered` (sorted, not overlapping) leaves out.
fn gaps(span: Span, covered: &[Span]) -> Vec<Span> {
    let mut out = Vec::new();
    let mut at = span.0;
    for &(s, e) in covered {
        if e <= at || s >= span.1 {
            continue;
        }
        if s > at {
            out.push((at, s));
        }
        at = at.max(e);
    }
    if at < span.1 {
        out.push((at, span.1));
    }
    out
}

impl Runtime {
    pub(super) fn replay_loaded(&self) -> bool {
        lock(&self.replay).is_loaded()
    }

    /// Refuses work that needs the replay's bars before they are loaded.
    pub fn assert_replay_loaded(&self) -> Result<(), ApiError> {
        if self.replay_loaded() {
            Ok(())
        } else {
            Err(bad(NOT_LOADED))
        }
    }

    fn check_range(&self, range: ReplayRange) -> Result<Window, ApiError> {
        if range.from % DAY_MS != 0 || range.to % DAY_MS != 0 {
            return Err(bad("The replay's dates must be whole UTC days"));
        }
        if range.from >= range.to {
            return Err(bad("The replay must end after it starts"));
        }
        // The warm-up and the hour before it are fetched too; a start too early for them is no
        // date an exchange has. The route already keeps dates at or after 1970.
        if range
            .from
            .checked_sub(WARMUP_DAYS * DAY_MS + LEAD_MINUTES * MINUTE_MS)
            .is_none()
        {
            return Err(bad("The replay starts too early"));
        }
        if range.to > last_midnight() {
            return Err(bad(
                "The replay must end by the last UTC midnight: later minutes are not history yet",
            ));
        }
        // Checked: the route bounds the dates, but this is public and must not wrap.
        let days = range.to.checked_sub(range.from).map(|span| span / DAY_MS);
        if days.is_none_or(|days| days > MAX_RANGE_DAYS) {
            return Err(bad(format!(
                "The replay covers at most {MAX_RANGE_DAYS} days"
            )));
        }
        Ok(Window::of(range))
    }

    fn chosen_window(&self) -> Result<Option<Window>, ApiError> {
        get_setting::<Window>(self.connection(), WINDOW_KEY).map_err(|e| self.api_error(e))
    }

    /// The pairs that replay accounts hold, have open orders on or have agents for. Without bars
    /// they could be neither closed nor decided on, so every replay includes them.
    /// Each on the exchange of the account that uses it.
    fn required_pairs(&self) -> Result<Vec<ReplayPair>, ApiError> {
        let store = self.engine.store();
        let mut used = HashSet::new();
        let mut accounts = HashMap::new();
        for account in store.list_accounts().map_err(|e| self.api_error(e))? {
            if account.source != DataSource::Replay {
                continue;
            }
            let market = account.market();
            let pair = |symbol: String| ReplayPair::new(market.clone(), symbol);
            let positions = store.list_open_positions(&account.id);
            let positions = positions.map_err(|e| self.api_error(e))?;
            used.extend(positions.into_iter().map(|p| pair(p.symbol)));
            let orders = store.list_open_orders(&account.id);
            let orders = orders.map_err(|e| self.api_error(e))?;
            used.extend(orders.into_iter().map(|o| pair(o.symbol)));
            accounts.insert(account.id, market);
        }
        let agents = mochi_store::rows::list_agents(self.connection());
        for agent in agents.map_err(|e| self.api_error(e))? {
            if let Some(market) = accounts.get(&agent.account_id) {
                let pairs = agent.symbols.into_iter();
                used.extend(pairs.map(|symbol| ReplayPair::new(market.clone(), symbol)));
            }
        }
        Ok(self.in_list_order(&used))
    }

    /// `pairs` by exchange, OKX's first, each exchange's in its pair list's order. OKX's are only
    /// its registered pairs, as before there was another exchange; another exchange's pair that
    /// its list no longer has (one in use) follows its listed ones.
    fn in_list_order(&self, pairs: &HashSet<ReplayPair>) -> Vec<ReplayPair> {
        let mut exchanges: Vec<ExchangeId> = pairs.iter().map(|p| p.exchange.clone()).collect();
        let okx_first = |e: &ExchangeId| (*e != ExchangeId::okx(), e.as_str().to_string());
        exchanges.sort_by_key(okx_first);
        exchanges.dedup();
        let mut out = Vec::new();
        for exchange in exchanges {
            if exchange == ExchangeId::okx() {
                let listed = self.instruments.iter().map(|spec| &spec.symbol);
                let ours = listed.map(|symbol| ReplayPair::new(ExchangeId::okx(), symbol.clone()));
                out.extend(ours.filter(|pair| pairs.contains(pair)));
                continue;
            }
            let order = self.pair_list(&exchange);
            let mut ours: Vec<&ReplayPair> =
                pairs.iter().filter(|p| p.exchange == exchange).collect();
            ours.sort_by_key(|p| {
                let at = order.iter().position(|symbol| *symbol == p.symbol);
                (at.unwrap_or(usize::MAX), p.symbol.clone())
            });
            out.extend(ours.into_iter().cloned());
        }
        out
    }

    /// The pairs to replay: `picked`, or the ones chosen before that are still listed, or the
    /// listed built-in ones; and always the ones in use.
    fn replay_pairs(&self, picked: Option<&[ReplayPair]>) -> Result<Vec<ReplayPair>, ApiError> {
        let required = self.required_pairs()?;
        let mut pairs: HashSet<ReplayPair> = HashSet::new();
        match picked {
            Some(picked) => {
                for pair in picked {
                    if !self.offers_on(&pair.exchange, &pair.symbol) && !required.contains(pair) {
                        return Err(bad(if pair.exchange == ExchangeId::okx() {
                            format!(
                                "{} is not an added pair. Add it in Settings first.",
                                pair.symbol
                            )
                        } else {
                            super::exchange_pairs::not_in_list(&pair.exchange, &pair.symbol)
                        }));
                    }
                }
                pairs.extend(picked.iter().cloned());
            }
            None => {
                let saved = get_setting::<Vec<SavedPair>>(self.connection(), PAIRS_KEY)
                    .map_err(|e| self.api_error(e))?
                    .unwrap_or_default();
                let okx = || {
                    let symbols = self.instruments.iter().map(|spec| &spec.symbol);
                    let listed = symbols.filter(|symbol| self.offers(symbol));
                    listed.map(|symbol| ReplayPair::new(ExchangeId::okx(), symbol.clone()))
                };
                // The first of these that leaves anything to replay.
                let chosen: HashSet<ReplayPair> = saved
                    .into_iter()
                    .map(ReplayPair::from)
                    .filter(|pair| self.offers_on(&pair.exchange, &pair.symbol))
                    .collect();
                let mut default = self.in_list_order(&chosen);
                if default.is_empty() {
                    let builtin = |pair: &ReplayPair| self.builtin.contains(&pair.symbol.as_str());
                    default = okx().filter(builtin).collect();
                }
                if default.is_empty() {
                    default = okx().collect();
                }
                default.retain(|pair| !required.contains(pair));
                // Pairs that came into use since take the place of chosen ones, never fail.
                default.truncate(MAX_REPLAY_PAIRS.saturating_sub(required.len()));
                pairs.extend(default);
            }
        }
        let in_use = required.len();
        pairs.extend(required);
        if pairs.len() > MAX_REPLAY_PAIRS.max(in_use) {
            return Err(bad(format!(
                "The replay holds at most {MAX_REPLAY_PAIRS} pairs, the ones in use included"
            )));
        }
        Ok(self.in_list_order(&pairs))
    }

    /// Each pair's spans of `window` that are not saved yet. A gap at the window's first
    /// minute starts an hour earlier: if that minute had no trade, the bar before it gives the
    /// price it repeats.
    fn missing(
        &self,
        window: Window,
        pairs: &[ReplayPair],
    ) -> Result<Vec<(ReplayPair, Span)>, ApiError> {
        let mut out = Vec::new();
        for pair in pairs {
            let covered =
                replay_coverage_of(self.connection(), pair.exchange.as_str(), &pair.symbol)
                    .map_err(|e| self.api_error(e))?;
            let gaps = gaps(window.span(), &covered);
            let lead = (window.start - LEAD_MINUTES * MINUTE_MS, window.start);
            // The hour before the window can be deleted on its own, since it is outside the
            // window's dates. Without it a quiet first minute has no close to repeat.
            if gaps.first().is_none_or(|gap| gap.0 != window.start)
                && self.lacks_opening_close(pair, window)?
            {
                out.push((pair.clone(), lead));
            }
            for gap in gaps {
                let start = if gap.0 == window.start { lead.0 } else { gap.0 };
                out.push((pair.clone(), (start, gap.1)));
            }
        }
        Ok(out)
    }

    /// Whether the saved bars give no price for the window's first minute: no bar in it and
    /// none in the hour before it.
    fn lacks_opening_close(&self, pair: &ReplayPair, window: Window) -> Result<bool, ApiError> {
        let at_start = load_replay_bars(
            self.connection(),
            pair.exchange.as_str(),
            &pair.symbol,
            (window.start, window.start + MINUTE_MS),
        )
        .map_err(|e| self.api_error(e))?;
        Ok(at_start.is_empty() && self.opening_close(pair, window)?.is_none())
    }

    /// The close a quiet first minute repeats: the last bar in the hour before the window. An
    /// older saved bar is not used, since the bars between it and the window may be missing
    /// and the price may have moved since.
    fn opening_close(&self, pair: &ReplayPair, window: Window) -> Result<Option<f64>, ApiError> {
        let exchange = pair.exchange.as_str();
        let bar = replay_bar_before(self.connection(), exchange, &pair.symbol, window.start)
            .map_err(|e| self.api_error(e))?;
        Ok(bar
            .filter(|bar| bar.time >= window.start - LEAD_MINUTES * MINUTE_MS)
            .map(|bar| bar.close))
    }

    /// The most bars one history request of `exchange` returns: its plugin's
    /// `feed.history_page`. Only a download needs it, so dates saved whole load without it.
    fn history_page(&self, exchange: &ExchangeId) -> Result<u64, ApiError> {
        let page = if *exchange == ExchangeId::okx() {
            self.feeds.okx.history_page()
        } else {
            let manifest = self.plugins.manifest(exchange);
            manifest
                .and_then(|m| m.feed.as_ref())
                .map(|feed| feed.history_page)
        };
        let page = page.filter(|&page| page > 0);
        page.map(|page| page as u64)
            .ok_or_else(|| bad(needs_plugin(exchange)))
    }

    /// What loading `pairs` over `range` would download and take on disk.
    pub fn plan_replay(
        &self,
        range: ReplayRange,
        pairs: Option<&[ReplayPair]>,
    ) -> Result<ReplayPlan, ApiError> {
        if !self.replay_history {
            return Err(bad(OFFLINE));
        }
        let window = self.check_range(range)?;
        let pairs = self.replay_pairs(pairs)?;
        let missing = self.missing(window, &pairs)?;
        let missing_minutes: u64 = missing
            .iter()
            .map(|(_, (s, e))| ((e - s) / MINUTE_MS) as u64)
            .sum();
        // Each pair is fetched from its own exchange, at that exchange's page size and pace.
        let (mut requests, mut seconds) = (0, 0.0);
        for (pair, (s, e)) in &missing {
            let page = self.history_page(&pair.exchange)?;
            let these = (((e - s) / MINUTE_MS) as u64).div_ceil(page);
            requests += these;
            seconds += these as f64 * seconds_per_request(&pair.exchange);
        }
        let mut saved_bars = 0;
        for pair in &pairs {
            let exchange = pair.exchange.as_str();
            let span = window.span();
            saved_bars += count_replay_bars_of(self.connection(), exchange, &pair.symbol, span)
                .map_err(|e| self.api_error(e))?;
        }
        let mut to_fetch: Vec<&ReplayPair> = Vec::new();
        let mut exchanges: Vec<ExchangeId> = Vec::new();
        for (pair, _) in &missing {
            if !to_fetch.contains(&pair) {
                to_fetch.push(pair);
            }
            if !exchanges.contains(&pair.exchange) {
                exchanges.push(pair.exchange.clone());
            }
        }
        Ok(ReplayPlan {
            range: window.range(),
            span: DateRange {
                from: window.span().0,
                to: window.span().1,
            },
            pairs: to_fetch.len(),
            exchanges,
            missing_minutes,
            requests,
            seconds: seconds.ceil() as u64,
            download_bytes: missing_minutes * BYTES_PER_BAR,
            saved_bytes: saved_bars * BYTES_PER_BAR,
        })
    }

    /// Loads `pairs` over `range`, each as last picked when `None`:
    /// from the database when every minute is saved, else by downloading the missing minutes
    /// from each pair's exchange in the background and merging them in.
    pub fn load_replay(
        &mut self,
        range: Option<ReplayRange>,
        pairs: Option<&[ReplayPair]>,
    ) -> Result<(), ApiError> {
        if !self.replay_history {
            return match range {
                None => Ok(()),
                Some(_) => Err(bad(OFFLINE)),
            };
        }
        if self.replay_download.is_some() {
            return Err(ApiError::conflict("A replay download is already running"));
        }
        let window = match range {
            Some(range) => self.check_range(range)?,
            None => self
                .chosen_window()?
                .ok_or_else(|| bad("Choose the replay's dates first"))?,
        };
        let pairs = self.replay_pairs(pairs)?;
        let same_pairs = {
            let loaded = lock(&self.replay).markets();
            loaded.len() == pairs.len()
                && loaded
                    .into_iter()
                    .all(|(exchange, symbol)| pairs.contains(&ReplayPair::new(exchange, symbol)))
        };
        if self.replay_window == Some(window) && same_pairs {
            // Picked again after other dates failed to download: these are the dates to keep,
            // at the bar they are on. Picking the other dates set the cursor to their start.
            set_setting(self.connection(), WINDOW_KEY, &window).map_err(|e| self.api_error(e))?;
            set_setting(self.connection(), PAIRS_KEY, &pairs).map_err(|e| self.api_error(e))?;
            let position = lock(&self.replay).position() as i64;
            self.save_cursor(Some(window), position)?;
            return Ok(());
        }
        if self.replay_loaded() {
            self.assert_replay_replaceable()?;
        }
        set_setting(self.connection(), PAIRS_KEY, &pairs).map_err(|e| self.api_error(e))?;
        if self.chosen_window()? != Some(window) {
            set_setting(self.connection(), WINDOW_KEY, &window).map_err(|e| self.api_error(e))?;
            // A cursor counts minutes into the old dates; new ones start after the warm-up. The
            // loaded dates picked again with other pairs keep the bar they are on.
            let cursor = if self.replay_window == Some(window) {
                lock(&self.replay).position() as i64
            } else {
                WARMUP_MINUTES as i64
            };
            self.save_cursor(Some(window), cursor)?;
        }
        self.replay_error = None;
        let missing = self.missing(window, &pairs)?;
        if missing.is_empty() {
            // Saved bars need no plugin, but another exchange's pair needs its spec: a failure
            // for want of it says to try again, by when this listing has arrived.
            self.list_replay_exchanges(&pairs);
            let tapes = self.assemble(window, &pairs)?;
            return self.install_replay(window, tapes);
        }
        let feeds = self.download_feeds(&missing)?;
        let unlisted = self.awaited_listings(&pairs);
        let covered: Vec<ReplayPair> = pairs
            .iter()
            .filter(|p| !unlisted.contains(&p.exchange))
            .cloned()
            .collect();
        self.list_replay_exchanges(&covered);
        let mut using: Vec<ExchangeId> = feeds.keys().cloned().collect();
        using.extend(unlisted.iter().filter(|e| !feeds.contains_key(*e)).cloned());
        for exchange in &using {
            self.note_connecting(exchange, true);
        }
        let handle = self.handle.clone();
        let total: usize = missing
            .iter()
            .map(|(_, (s, e))| ((e - s) / MINUTE_MS) as usize)
            .sum();
        let done = Arc::new(AtomicUsize::new(0));
        self.replay_download = Some(Download {
            done: done.clone(),
            total,
        });
        self.emit(ServerEvent::Replay {
            state: self.replay_state(),
        });
        self.tasks.push(Box::pin(async move {
            let mut fetched = Vec::new();
            let mut error = None;
            let runtime = handle.and_then(|handle| handle.upgrade());
            for exchange in unlisted.iter().filter(|_| runtime.is_some()) {
                let listed = runtime
                    .as_ref()
                    .unwrap()
                    .list_exchange(exchange, false)
                    .await;
                if let Err(e) = listed {
                    let name = display_name(exchange);
                    error = Some(format!(
                        "Could not read {name}'s contracts: {}",
                        e.message()
                    ));
                }
            }
            for (pair, span) in missing.into_iter().filter(|_| error.is_none()) {
                let minutes = ((span.1 - span.0) / MINUTE_MS) as usize;
                let before = done.load(Ordering::Relaxed);
                let progress = |n: usize| done.store(before + n, Ordering::Relaxed);
                let feed = &feeds[&pair.exchange];
                match feed
                    .history_bars(&pair.symbol, span.0, minutes, &progress)
                    .await
                {
                    Ok(bars) => fetched.push((pair, span, bars)),
                    Err(e) => {
                        let (name, symbol) = (display_name(&pair.exchange), &pair.symbol);
                        error = Some(format!(
                            "Could not download {name}'s {symbol} replay data: {e}"
                        ));
                        break;
                    }
                }
            }
            Box::new(move |r: &mut Runtime| {
                for exchange in &using {
                    r.note_connecting(exchange, false);
                }
                r.finish_download(window, pairs, fetched, error)
            }) as Command
        }));
        Ok(())
    }

    /// Each exchange's feed that `missing` downloads from. The plugin is started here; the
    /// caller keeps it from an idle stop until the download ends.
    fn download_feeds(
        &mut self,
        missing: &[(ReplayPair, Span)],
    ) -> Result<HashMap<ExchangeId, Arc<dyn LiveFeed>>, ApiError> {
        let mut feeds: HashMap<ExchangeId, Arc<dyn LiveFeed>> = HashMap::new();
        for (pair, _) in missing {
            if feeds.contains_key(&pair.exchange) {
                continue;
            }
            self.history_page(&pair.exchange)?;
            if self.plugins_stopping.contains_key(&pair.exchange) {
                return Err(ApiError::conflict(format!(
                    "The {} plugin is stopping. Try again in a moment.",
                    display_name(&pair.exchange)
                )));
            }
            feeds.insert(pair.exchange.clone(), self.exchange_feed(&pair.exchange));
        }
        Ok(feeds)
    }

    /// Every other exchange of the replay, its bars saved or not, with a pair that has no spec
    /// yet, neither listed nor kept: the download waits for its listing, so the bars are
    /// assembled with their specs. One whose kept specs cover its pairs is listed alongside,
    /// and the load never fails for that listing.
    fn awaited_listings(&self, pairs: &[ReplayPair]) -> Vec<ExchangeId> {
        let mut unlisted: Vec<ExchangeId> = Vec::new();
        for pair in pairs {
            let exchange = &pair.exchange;
            if *exchange != ExchangeId::okx()
                && !self.exchange_listings.contains_key(exchange)
                && self.plugins.manifest(exchange).is_some()
                && !unlisted.contains(exchange)
                && self.replay_spec(pair).is_none()
            {
                unlisted.push(exchange.clone());
            }
        }
        unlisted
    }

    /// Saves the tape cursor with the window it counts into (`None` for the bundled tape).
    pub(super) fn save_cursor(&self, window: Option<Window>, cursor: i64) -> Result<(), ApiError> {
        set_setting(self.connection(), CURSOR_KEY, &cursor).map_err(|e| self.api_error(e))?;
        if let Some(window) = window {
            set_setting(self.connection(), CURSOR_WINDOW_KEY, &window)
                .map_err(|e| self.api_error(e))?;
        }
        Ok(())
    }

    /// The saved cursor if it was saved on `window`. Stepping the loaded dates after other
    /// dates failed to download saves their cursor, which those other dates must not inherit.
    /// A cursor from before the window was saved with it counts as this window's.
    fn saved_cursor(&self, window: Window) -> Result<Option<i64>, ApiError> {
        let saved_on = get_setting::<Window>(self.connection(), CURSOR_WINDOW_KEY)
            .map_err(|e| self.api_error(e))?;
        if saved_on.is_some_and(|saved_on| saved_on != window) {
            return Ok(None);
        }
        get_setting::<i64>(self.connection(), CURSOR_KEY).map_err(|e| self.api_error(e))
    }

    /// Replacing the loaded bars moves replay time, so nothing may be trading on them.
    fn assert_replay_replaceable(&mut self) -> Result<(), ApiError> {
        if self.replay_batch.is_some() || !self.replay_queue.is_empty() {
            return Err(ApiError::conflict(
                "The replay is still stepping; try again in a moment",
            ));
        }
        // A cycle run once by hand reads the loaded bars and would trade on the new ones.
        for id in self.agents.active.keys() {
            let agent = mochi_store::rows::get_agent(self.connection(), id)
                .map_err(|e| self.api_error(e))?;
            if let Some(agent) = agent {
                if self.require_account(&agent.account_id)?.source == DataSource::Replay {
                    return Err(ApiError::conflict(format!(
                        "{} is still deciding on the replay; try again in a moment",
                        agent.name
                    )));
                }
            }
        }
        for agent in
            mochi_store::rows::list_agents(self.connection()).map_err(|e| self.api_error(e))?
        {
            if agent.running
                && self.require_account(&agent.account_id)?.source == DataSource::Replay
            {
                return Err(bad(format!(
                    "Stop {} first: it runs on the replay",
                    agent.name
                )));
            }
        }
        self.set_playing(false);
        Ok(())
    }

    /// Saves what arrived, so a failed download resumes where it stopped, then loads.
    fn finish_download(
        &mut self,
        window: Window,
        pairs: Vec<ReplayPair>,
        fetched: Vec<(ReplayPair, Span, Vec<Candle>)>,
        error: Option<String>,
    ) {
        self.replay_download = None;
        for (pair, span, bars) in fetched {
            let exchange = pair.exchange.as_str();
            let saved = save_replay_bars(self.connection(), exchange, &pair.symbol, span, &bars);
            if let Err(e) = saved {
                let e = self.api_error(e);
                return self.replay_failed(e.message().to_string());
            }
        }
        if let Some(error) = error {
            return self.replay_failed(self.redact(&error));
        }
        // The owner may have picked other dates while this one downloaded.
        match self.chosen_window() {
            Ok(chosen) if chosen == Some(window) => {}
            Ok(_) => {
                return self.emit(ServerEvent::Replay {
                    state: self.replay_state(),
                })
            }
            Err(e) => return self.replay_failed(e.message().to_string()),
        }
        let result = (|| {
            if self.replay_loaded() {
                self.assert_replay_replaceable()?;
            }
            // The old bars could still be traded by hand while these downloaded.
            if let Some(pair) = self.required_pairs()?.iter().find(|p| !pairs.contains(p)) {
                return Err(bad(format!(
                    "{} came into use while the replay downloaded. Load the dates again.",
                    pair.symbol
                )));
            }
            let tapes = self.assemble(window, &pairs)?;
            self.install_replay(window, tapes)
        })();
        if let Err(e) = result {
            self.replay_failed(e.message().to_string());
        }
    }

    /// Starts listing the contracts of the other exchanges among `pairs` that have not listed
    /// them yet: a pair's spec comes from its own exchange, and a download takes long enough for
    /// the listing to arrive.
    fn list_replay_exchanges(&mut self, pairs: &[ReplayPair]) {
        let Some(runtime) = self.handle.clone() else {
            return;
        };
        let mut started = HashSet::new();
        for pair in pairs {
            let exchange = &pair.exchange;
            if *exchange == ExchangeId::okx()
                || self.exchange_listings.contains_key(exchange)
                || self.plugins.manifest(exchange).is_none()
                || !started.insert(exchange.clone())
            {
                continue;
            }
            let (runtime, exchange) = (runtime.clone(), exchange.clone());
            tokio::spawn(async move {
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                if let Err(error) = runtime.list_exchange(&exchange, false).await {
                    tracing::warn!(
                        exchange = exchange.as_str(),
                        "could not list the contracts of a replay pair: {}",
                        error.message()
                    );
                }
            });
        }
    }

    /// The spec a replay pair is quoted and traded by: OKX's registered one, or its exchange's
    /// own, as listed now or as the paper engine keeps it.
    fn replay_spec(&self, pair: &ReplayPair) -> Option<InstrumentSpecification> {
        if pair.exchange == ExchangeId::okx() {
            let mut registered = self.instruments.iter();
            return registered.find(|spec| spec.symbol == pair.symbol).cloned();
        }
        let listed = self.contract_registry(&pair.exchange);
        let listed = listed.and_then(|registry| registry.get(&pair.symbol));
        let listed = listed.filter(|_| !self.awaits_brackets(&pair.exchange, &pair.symbol));
        let kept = || {
            let paper = self.engine.market_instruments(&pair.exchange);
            paper.and_then(|registry| registry.get(&pair.symbol))
        };
        listed.or_else(kept).cloned()
    }

    /// Every pair's tape over `window`, from the database. A minute without a trade repeats
    /// the last close with no volume: the price did not move.
    fn assemble(&self, window: Window, pairs: &[ReplayPair]) -> Result<Vec<PairTape>, ApiError> {
        let mut tapes = Vec::new();
        for pair in pairs {
            let symbol = &pair.symbol;
            let name = display_name(&pair.exchange);
            let Some(spec) = self.replay_spec(pair) else {
                // An OKX pair removed while its bars downloaded: there is no spec left to quote
                // it by.
                if pair.exchange == ExchangeId::okx() {
                    continue;
                }
                return Err(bad(if self.awaits_brackets(&pair.exchange, symbol) {
                    format!(
                        "{name} has not reported {symbol}'s leverage brackets yet. Connect a {name} account once, then load the replay again."
                    )
                } else {
                    format!("{name}'s contracts are not loaded yet. Try again in a moment.")
                }));
            };
            let exchange = pair.exchange.as_str();
            let bars = load_replay_bars(self.connection(), exchange, symbol, window.span())
                .map_err(|e| self.api_error(e))?;
            let mut last = match bars.first() {
                Some(first) if first.time == window.start => Some(first.close),
                _ => self.opening_close(pair, window)?,
            };
            let mut next = bars.into_iter().peekable();
            let mut candles = Vec::with_capacity(window.minutes);
            for i in 0..window.minutes {
                let time = window.start + i as i64 * MINUTE_MS;
                let candle = match next.next_if(|bar| bar.time == time) {
                    Some(bar) => bar,
                    None => {
                        let Some(close) = last else {
                            return Err(bad(format!(
                                "{name} has no {symbol} history that far back; pick a later start"
                            )));
                        };
                        Candle {
                            time,
                            open: close,
                            high: close,
                            low: close,
                            close,
                            volume: 0.0,
                            closed: true,
                        }
                    }
                };
                last = Some(candle.close);
                candles.push(candle);
            }
            tapes.push(PairTape {
                market: pair.exchange.clone(),
                symbol: symbol.clone(),
                price_tick: spec.price_tick.clone(),
                tape: Tape::from_candles(window.start, &candles).map_err(bad)?,
            });
        }
        Ok(tapes)
    }

    fn replay_failed(&mut self, error: String) {
        self.replay_error = Some(error);
        self.emit(ServerEvent::Replay {
            state: self.replay_state(),
        });
    }

    /// Puts the bars in place, in the pair list's order, and restores the saved cursor.
    fn install_replay(&mut self, window: Window, tapes: Vec<PairTape>) -> Result<(), ApiError> {
        let specs: Vec<(ExchangeId, InstrumentSpecification)> = tapes
            .iter()
            .filter(|tape| tape.market != ExchangeId::okx())
            .filter_map(|tape| {
                let pair = ReplayPair::new(tape.market.clone(), tape.symbol.clone());
                Some((tape.market.clone(), self.replay_spec(&pair)?))
            })
            .collect();
        let mut replay = ReplayMarketData::from_tapes(tapes).map_err(bad)?;
        // Other dates than the loaded ones start after their warm-up; the saved cursor only
        // belongs to the dates it was saved on, as at a restart.
        let switching = self.replay_window.is_some_and(|loaded| loaded != window);
        let cursor = if switching {
            Some(WARMUP_MINUTES as i64)
        } else {
            self.saved_cursor(window)?
        };
        if let Some(cursor) = cursor {
            replay.seek(cursor);
            self.save_cursor(Some(window), cursor)?;
        }
        self.last_replay_equity_at = replay.now();
        *lock(&self.replay) = replay;
        // The paper engine fills another exchange's replay accounts by its own registry of that
        // market, which keeps these specs and saves them for the next start.
        self.keep_paper_specs(specs);
        self.replay_window = Some(window);
        self.replay_error = None;
        self.emit(ServerEvent::Replay {
            state: self.replay_state(),
        });
        self.invalidate(&[Topic::Accounts, Topic::Positions]);
        Ok(())
    }

    /// The saved bars as stretches of time, with what each takes on disk.
    pub fn replay_data(&self) -> Result<ReplayDataView, ApiError> {
        let pairs = self.replay_pairs(None)?;
        let coverage = replay_coverage(self.connection()).map_err(|e| self.api_error(e))?;
        // Stretches where any pair is saved, merged.
        let mut stretches: Vec<Span> = Vec::new();
        for (_, _, (s, e)) in &coverage {
            match stretches.last_mut() {
                Some(last) if *s <= last.1 => last.1 = last.1.max(*e),
                _ => stretches.push((*s, *e)),
            }
        }
        let loaded = self.replay_window.filter(|_| self.replay_loaded());
        let mut saved = Vec::new();
        for (start, end) in stretches {
            let covers = |(_, exchange, symbol): &(bool, &String, &String)| {
                let whole = |(x, s, (cs, ce)): &(String, String, Span)| {
                    x == *exchange && s == *symbol && *cs <= start && *ce >= end
                };
                coverage.iter().any(whole)
            };
            // OKX's pairs first, as everywhere the replay's pairs are listed.
            let saved_pairs: BTreeSet<(bool, &String, &String)> = coverage
                .iter()
                .filter(|(_, _, (cs, ce))| *cs < end && *ce > start)
                .map(|(exchange, symbol, _)| (exchange != "okx", exchange, symbol))
                .collect();
            let bars = count_replay_bars(self.connection(), (start, end))
                .map_err(|e| self.api_error(e))?;
            saved.push(SavedRange {
                start,
                end,
                complete: saved_pairs.iter().all(covers),
                pairs: saved_pairs
                    .into_iter()
                    .filter_map(|(_, exchange, symbol)| {
                        Some(ReplayPair::new(ExchangeId::new(exchange)?, symbol.clone()))
                    })
                    .collect(),
                bytes: bars * BYTES_PER_BAR,
                in_use: loaded.is_some_and(|w| w.span().0 < end && w.span().1 > start),
            });
        }
        let chosen = self.chosen_window()?;
        Ok(ReplayDataView {
            history: self.replay_history,
            loaded: loaded.map(Window::range),
            chosen: chosen.map(Window::range),
            chosen_ready: match chosen {
                Some(window) => self.missing(window, &pairs)?.is_empty(),
                None => false,
            },
            pairs,
            required_pairs: self.required_pairs()?,
            max_pairs: MAX_REPLAY_PAIRS,
            saved,
            latest: last_midnight(),
            max_days: MAX_RANGE_DAYS,
            warmup_days: WARMUP_DAYS,
            bytes_per_bar: BYTES_PER_BAR,
        })
    }

    /// Deletes every pair's saved bars between `start` and `end`, on every exchange. The loaded
    /// replay's bars and a running download's are kept.
    pub fn delete_replay_data(&mut self, start: i64, end: i64) -> Result<(), ApiError> {
        if !self.replay_history {
            return Err(bad(OFFLINE));
        }
        if start >= end {
            return Err(bad("Nothing to delete: the range ends before it starts"));
        }
        // Bars and coverage are kept per minute; a partial minute would leave them out of step.
        if start % MINUTE_MS != 0 || end % MINUTE_MS != 0 {
            return Err(bad(
                "Delete whole minutes: start and end must fall on a minute",
            ));
        }
        if self.replay_download.is_some() {
            return Err(ApiError::conflict(
                "Wait for the replay download to finish first",
            ));
        }
        if let Some(window) = self.replay_window.filter(|_| self.replay_loaded()) {
            if window.span().0 < end && window.span().1 > start {
                return Err(bad(
                    "The loaded replay uses these bars. Load other dates first.",
                ));
            }
        }
        delete_replay_span(self.connection(), (start, end)).map_err(|e| self.api_error(e))
    }
}

#[cfg(test)]
mod tests {
    use super::gaps;

    #[test]
    fn gaps_are_what_the_coverage_leaves_out() {
        assert_eq!(gaps((0, 10), &[]), [(0, 10)]);
        assert_eq!(gaps((0, 10), &[(2, 4), (6, 8)]), [(0, 2), (4, 6), (8, 10)]);
        assert_eq!(gaps((0, 10), &[(-5, 3), (3, 12)]), []);
        assert_eq!(gaps((5, 10), &[(0, 6), (20, 30)]), [(6, 10)]);
    }
}
