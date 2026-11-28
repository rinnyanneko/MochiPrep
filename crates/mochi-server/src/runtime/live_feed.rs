//! The live market feed as the runtime sees it. Node's runtime holds an `OkxMarketData`; here
//! that is the OKX plugin's feed ([`super::plugin_feed::PluginFeed`]). [`OfflineFeed`] never
//! connects: tests use it, and so does the server with `MOCHIPREP_OFFLINE=1`. [`NeedsPluginFeed`]
//! stands in while the OKX plugin is not installed.

use futures_util::future::BoxFuture;
use mochi_domain::{
    Candle, DataSource, ExchangeId, FeedState, FeedStatus, InstrumentSpecification, Quote,
    Timeframe,
};

use super::plugins::needs_plugin;

/// The OKX public feed's provider name, as its status reports it.
pub const OKX_PUBLIC: &str = "OKX public";
/// The feed status detail while the OKX plugin is missing.
pub const INSTALL_OKX_TEXT: &str = "Install the OKX plugin for live market data";

/// Node's text for a feed that has no instrument list.
const CANNOT_LIST: &str = "This feed cannot list instruments";
/// The same for candles, which every Node feed has; only a test's own feed lacks them.
const NO_CANDLES: &str = "This feed has no candles";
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
