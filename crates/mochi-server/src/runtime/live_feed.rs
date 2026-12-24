//! The live market feed as the runtime sees it. Node's runtime holds an `OkxMarketData`; here
//! that is the OKX plugin's feed ([`super::plugin_feed::PluginFeed`]). [`OfflineFeed`] never
//! connects: tests use it, and so does the server with `MOCHIPREP_OFFLINE=1`. [`NeedsPluginFeed`]
//! stands in while the OKX plugin is not installed. [`LiveFeeds`] holds each exchange's feed.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use futures_util::future::BoxFuture;
use mochi_domain::{
    Candle, DataSource, ExchangeId, FeedState, FeedStatus, InstrumentSpecification, MarketSummary,
    Quote, Timeframe,
};
use mochi_plugin_host::Supervisor;

use super::plugins::needs_plugin;

/// The OKX public feed's provider name, as its status reports it.
pub const OKX_PUBLIC: &str = "OKX public";
/// The feed status detail while the OKX plugin is missing.
pub const INSTALL_OKX_TEXT: &str = "Install the OKX plugin for live market data";

/// Node's text for a feed that has no instrument list.
const CANNOT_LIST: &str = "This feed cannot list instruments";
/// The same for candles, which every Node feed has; only a test's own feed lacks them.
const NO_CANDLES: &str = "This feed has no candles";
const NO_MARKET_SUMMARY: &str = "This feed has no market summary";
/// What the offline feed answers instead of OKX data.
pub const OFFLINE_TEXT: &str = "Live OKX market data is turned off (MOCHIPREP_OFFLINE=1)";

/// A failed feed request: the text a route answers with (a 400, as in Node).
pub type FeedResult<'a, T> = BoxFuture<'a, Result<T, String>>;

/// Why an offline feed has no replay history.
const NO_HISTORY: &str = "Replay history needs the OKX connection";

/// The calls the runtime makes on a live feed. Quotes and status changes the feed receives
/// reach the runtime through the `live_quotes` and `live_statuses` channels in `RuntimeOptions`,
/// not through this trait.
pub trait LiveFeed: Send + Sync {
    /// Node's `live.start()`, called once the runtime is built.
    fn start(&self) {}
    fn stop(&self) {}
    /// Subscribes to a pair the owner added. The built-in pairs are the feed's own business.
    fn track(&self, symbol: &str);
    fn untrack(&self, symbol: &str);
    /// The latest quote, or `None` until one has arrived.
    fn get_quote(&self, symbol: &str) -> Option<Quote>;
    fn status(&self) -> FeedStatus;
    /// Oldest first.
    fn candles<'a>(
        &'a self,
        _symbol: &'a str,
        _timeframe: Timeframe,
        _limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async { Err(NO_CANDLES.to_string()) })
    }
    /// Every pair this feed could trade. `fresh` skips any cache, for a spec that will be saved.
    fn list_instruments(&self, _fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(async { Err(CANNOT_LIST.to_string()) })
    }
    /// Recorded one-minute bars of `symbol` from `start` for `minutes` minutes, oldest first,
    /// for the replay; a minute without a trade has none. `progress` hears how many minutes
    /// are done.
    fn history_bars<'a>(
        &'a self,
        _symbol: &'a str,
        _start: i64,
        _minutes: usize,
        _progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async { Err(NO_HISTORY.to_string()) })
    }
    /// Minutes of history one `history_bars` request fetches, for the replay's estimate. `None`:
    /// this feed has no history.
    fn history_page(&self) -> Option<usize> {
        None
    }
    /// Whether [`LiveFeed::market_summary`] can answer. When false (a plugin from before the
    /// request existed, no plugin, or offline), that call gives the reason and sends nothing.
    fn has_market_summary(&self) -> bool {
        false
    }
    /// One row per pair this feed could trade: prices, 24-hour turnover and listing time. Up to
    /// a minute old.
    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        Box::pin(async { Err(NO_MARKET_SUMMARY.to_string()) })
    }
}

/// A feed with no connection: no quotes, no candles, no instrument list.
pub struct OfflineFeed;

impl LiveFeed for OfflineFeed {
    fn track(&self, _symbol: &str) {}

    fn untrack(&self, _symbol: &str) {}

    fn get_quote(&self, _symbol: &str) -> Option<Quote> {
        None
    }

    /// `OkxMarketData.status()` before `start()`: disconnected, no message yet, no detail.
    fn status(&self) -> FeedStatus {
        FeedStatus {
            source: DataSource::Live,
            provider: OKX_PUBLIC.to_string(),
            state: FeedState::Disconnected,
            last_message_at: None,
            detail: None,
        }
    }

    fn candles<'a>(
        &'a self,
        _symbol: &'a str,
        _timeframe: Timeframe,
        _limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async { Err(OFFLINE_TEXT.to_string()) })
    }

    fn list_instruments(&self, _fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(async { Err(OFFLINE_TEXT.to_string()) })
    }

    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        Box::pin(async { Err(OFFLINE_TEXT.to_string()) })
    }
}

/// The live feed while the OKX plugin cannot run: no quotes, and every request says why.
pub struct NeedsPluginFeed {
    detail: String,
    refusal: String,
}

impl NeedsPluginFeed {
    /// Not installed: install it.
    pub fn missing() -> Self {
        NeedsPluginFeed {
            detail: INSTALL_OKX_TEXT.to_string(),
            refusal: needs_plugin(&ExchangeId::okx()),
        }
    }

    /// Installed, but it cannot start, for this reason.
    pub fn cannot_start(text: String) -> Self {
        NeedsPluginFeed {
            detail: text.clone(),
            refusal: text,
        }
    }
}

impl LiveFeed for NeedsPluginFeed {
    fn track(&self, _symbol: &str) {}

    fn untrack(&self, _symbol: &str) {}

    fn get_quote(&self, _symbol: &str) -> Option<Quote> {
        None
    }

    fn status(&self) -> FeedStatus {
        FeedStatus {
            source: DataSource::Live,
            provider: OKX_PUBLIC.to_string(),
            state: FeedState::Disconnected,
            last_message_at: None,
            detail: Some(self.detail.clone()),
        }
    }

    fn candles<'a>(
        &'a self,
        _symbol: &'a str,
        _timeframe: Timeframe,
        _limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async { Err(self.refusal.clone()) })
    }

    fn list_instruments(&self, _fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(async { Err(self.refusal.clone()) })
    }

    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        Box::pin(async { Err(self.refusal.clone()) })
    }

    fn history_bars<'a>(
        &'a self,
        _symbol: &'a str,
        _start: i64,
        _minutes: usize,
        _progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        Box::pin(async { Err(self.refusal.clone()) })
    }
}

/// Another exchange's live feed, with the plugin it runs on: a replaced or removed plugin's feed
/// is stopped, and the next connect starts one on the new.
pub(super) struct ExchangeFeed {
    pub feed: Arc<dyn LiveFeed>,
    pub serving: Arc<Supervisor>,
}

/// Each exchange's live feed, by exchange. OKX's is the one the paper engine and the replay
/// downloads use, exactly as before there was another exchange; it is always there, though it
/// may only say why it has no data. Every other exchange's exists while its plugin runs for its
/// accounts, paper ones included.
pub(super) struct LiveFeeds {
    pub okx: Arc<dyn LiveFeed>,
    others: HashMap<ExchangeId, ExchangeFeed>,
    by_market: MarketFeeds,
}

/// The other exchanges' running feeds, shared with the paper engine, whose quote lookup cannot
/// borrow the runtime that owns it.
pub(super) type MarketFeeds = Arc<RwLock<HashMap<ExchangeId, Arc<dyn LiveFeed>>>>;

/// `market`'s running feed, if any.
pub(super) fn market_feed(feeds: &MarketFeeds, market: &ExchangeId) -> Option<Arc<dyn LiveFeed>> {
    feeds
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(market)
        .cloned()
}

impl LiveFeeds {
    pub fn new(okx: Arc<dyn LiveFeed>, by_market: MarketFeeds) -> Self {
        LiveFeeds {
            okx,
            others: HashMap::new(),
            by_market,
        }
    }

    /// `exchange`'s feed: OKX's always, another's while it runs.
    pub fn get(&self, exchange: &ExchangeId) -> Option<Arc<dyn LiveFeed>> {
        if *exchange == ExchangeId::okx() {
            return Some(self.okx.clone());
        }
        self.others.get(exchange).map(|feed| feed.feed.clone())
    }

    /// Another exchange's running feed, with its plugin.
    pub fn other(&self, exchange: &ExchangeId) -> Option<&ExchangeFeed> {
        self.others.get(exchange)
    }

    pub fn insert(&mut self, exchange: ExchangeId, feed: ExchangeFeed) {
        self.by_market
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(exchange.clone(), feed.feed.clone());
        self.others.insert(exchange, feed);
    }

    pub fn remove(&mut self, exchange: &ExchangeId) -> Option<ExchangeFeed> {
        self.by_market
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(exchange);
        self.others.remove(exchange)
    }

    /// Takes every other exchange's feed out.
    pub fn drain_others(&mut self) -> Vec<ExchangeFeed> {
        self.by_market
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.others.drain().map(|(_, feed)| feed).collect()
    }
}

/// The live feed the runtime holds while it takes market data from the OKX plugin: whichever
/// feed is current, replaced when the owner installs, retries or removes the plugin. The engine
/// and every exchange session keep this one, so they follow the replacement without a restart.
pub struct SwitchFeed {
    current: RwLock<Arc<dyn LiveFeed>>,
}

impl SwitchFeed {
    pub fn new(feed: Arc<dyn LiveFeed>) -> Self {
        SwitchFeed {
            current: RwLock::new(feed),
        }
    }

    fn current(&self) -> Arc<dyn LiveFeed> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes `feed` current and returns the one it replaced. Neither is started or stopped.
    pub fn replace(&self, feed: Arc<dyn LiveFeed>) -> Arc<dyn LiveFeed> {
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *current, feed)
    }
}

impl LiveFeed for SwitchFeed {
    fn start(&self) {
        self.current().start();
    }

    fn stop(&self) {
        self.current().stop();
    }

    fn track(&self, symbol: &str) {
        self.current().track(symbol);
    }

    fn untrack(&self, symbol: &str) {
        self.current().untrack(symbol);
    }

    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        self.current().get_quote(symbol)
    }

    fn status(&self) -> FeedStatus {
        self.current().status()
    }

    fn candles<'a>(
        &'a self,
        symbol: &'a str,
        timeframe: Timeframe,
        limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        let feed = self.current();
        Box::pin(async move { feed.candles(symbol, timeframe, limit).await })
    }

    fn list_instruments(&self, fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        let feed = self.current();
        Box::pin(async move { feed.list_instruments(fresh).await })
    }

    fn history_bars<'a>(
        &'a self,
        symbol: &'a str,
        start: i64,
        minutes: usize,
        progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        let feed = self.current();
        Box::pin(async move { feed.history_bars(symbol, start, minutes, progress).await })
    }

    fn history_page(&self) -> Option<usize> {
        self.current().history_page()
    }

    fn has_market_summary(&self) -> bool {
        self.current().has_market_summary()
    }

    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        let feed = self.current();
        Box::pin(async move { feed.market_summary().await })
    }
}
