//! The live feed from an exchange plugin's market data: the OKX plugin's public feed, and each
//! other exchange's while its plugin runs for its accounts (see `LiveFeeds`).
//!
//! The plugin sends quotes and connection changes as events. They land here, in the latest quote
//! per pair and the latest status, and go on to the runtime through the `live_quotes` and
//! `live_statuses` channels, as the feed's own channels did before it moved into the plugin;
//! another exchange's quotes go to the web app with their exchange, never to the paper engine. A
//! restarted plugin is started on its feed again, with every pair it tracks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mochi_domain::{
    Candle, DataSource, FeedState, FeedStatus, InstrumentSpecification, MarketSummary, Quote,
    Timeframe,
};
use mochi_exchange::venue::VenueError;
use mochi_plugin_host::{CallError, HostError, PluginLink, Supervisor};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::{Event, Request, WireError};
use serde::de::DeserializeOwned;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use super::live_feed::{FeedResult, LiveFeed};
use super::unix_ms;

/// A feed call's limit.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// `history_bars`'s limit with no progress event; each one starts it again.
const HISTORY_TIMEOUT: Duration = Duration::from_secs(60);
/// Quotes waiting for the runtime; a full queue makes the feed wait, as it did in-process.
const QUOTE_QUEUE: usize = 1024;

/// Subscriptions the owner changed while the feed runs, sent to the plugin in order.
enum Op {
    Track(String),
    Untrack(String),
}

struct State {
    /// The pairs the owner added. The built-in pairs are the plugin feed's own business.
    tracked: Vec<String>,
    /// The pairs the owner removed. Kept, because a restarted plugin follows its built-in pairs
    /// again and must be told again.
    untracked: Vec<String>,
    latest: HashMap<String, Quote>,
    status: FeedStatus,
    /// Set while started.
    ops: Option<mpsc::UnboundedSender<Op>>,
    driver: Option<JoinHandle<()>>,
    /// Set by [`LiveFeed::stop`]: a call made through this feed afterwards (one that got hold of
    /// it before an idle stop) is refused rather than starting the plugin again.
    stopped: bool,
}

struct Inner {
    supervisor: Arc<Supervisor>,
    /// The plugin's name, for the texts it is named in.
    name: String,
    history_page: usize,
    /// The plugin's manifest declares `market_summary`.
    market_summary: bool,
    state: Mutex<State>,
    quotes: mpsc::Sender<Quote>,
    statuses: mpsc::UnboundedSender<FeedStatus>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_status(&self, status: FeedStatus) {
        self.state().status = status.clone();
        // Nobody listening any more is fine.
        let _ = self.statuses.send(status);
    }

    /// Disconnected, keeping the provider and the last message time.
    fn disconnected(&self, detail: String) {
        let status = FeedStatus {
            state: FeedState::Disconnected,
            detail: Some(detail),
            ..self.state().status.clone()
        };
        self.set_status(status);
    }

    async fn on_quote(&self, quote: Quote) {
        {
            let mut state = self.state();
            state.status.last_message_at = Some(unix_ms());
            // On its way when the pair was removed: kept, it would never be refreshed.
            if state.untracked.contains(&quote.symbol) {
                return;
            }
            state.latest.insert(quote.symbol.clone(), quote.clone());
        }
        let _ = self.quotes.send(quote).await;
    }

    async fn send(&self, link: &PluginLink, request: Request) {
        if let Err(error) = link.call(request, CALL_TIMEOUT).await {
            tracing::warn!(
                "The {} plugin's feed refused a request: {}",
                self.name,
                link.mask(&call_text(&self.name, error))
            );
        }
    }
}

/// See the module docs. Dropping it does not stop the plugin: [`LiveFeed::stop`] does.
pub struct PluginFeed {
    inner: Arc<Inner>,
}

/// The channels the runtime reads a plugin feed's quotes and status changes from.
pub type FeedChannels = (mpsc::Receiver<Quote>, mpsc::UnboundedReceiver<FeedStatus>);

/// Where every plugin feed of one runtime sends its quotes and status changes. The runtime makes
/// them once and keeps them, so a feed that replaces another (the owner installed or removed the
/// plugin) reaches it through the same channels.
#[derive(Clone)]
pub struct FeedSenders {
    quotes: mpsc::Sender<Quote>,
    statuses: mpsc::UnboundedSender<FeedStatus>,
}

impl FeedSenders {
    pub fn new() -> (Self, FeedChannels) {
        let (quotes, quotes_rx) = mpsc::channel(QUOTE_QUEUE);
        let (statuses, statuses_rx) = mpsc::unbounded_channel();
        (FeedSenders { quotes, statuses }, (quotes_rx, statuses_rx))
    }

    /// A status change for the web app, in order after the ones feeds already sent.
    pub fn send_status(&self, status: FeedStatus) {
        // Nobody listening any more is fine.
        let _ = self.statuses.send(status);
    }
}

impl PluginFeed {
    /// The feed of the plugin `supervisor` runs, sending to `senders`, or `None` when its
    /// manifest declares none.
    pub fn new(
        supervisor: Arc<Supervisor>,
        manifest: &Manifest,
        senders: &FeedSenders,
    ) -> Option<Self> {
        let feed = manifest.feed.as_ref()?;
        let FeedSenders { quotes, statuses } = senders.clone();
        let state = State {
            tracked: Vec::new(),
            untracked: Vec::new(),
            latest: HashMap::new(),
            // What the feed said before it started: disconnected, nothing heard yet.
            status: FeedStatus {
                source: DataSource::Live,
                provider: feed.provider.clone(),
                state: FeedState::Disconnected,
                last_message_at: None,
                detail: None,
            },
            ops: None,
            driver: None,
            stopped: false,
        };
        let inner = Arc::new(Inner {
            supervisor,
            name: manifest.name.clone(),
            history_page: feed.history_page,
            market_summary: feed.market_summary,
            state: Mutex::new(state),
            quotes,
            statuses,
        });
        Some(PluginFeed { inner })
    }

    async fn request<T: DeserializeOwned>(
        &self,
        request: Request,
        progress: Option<&(dyn Fn(usize) + Send + Sync)>,
    ) -> Result<T, String> {
        let name = &self.inner.name;
        let not_running = || format!("The {name} plugin is not running");
        if self.inner.state().stopped {
            return Err(not_running());
        }
        let link = tokio::time::timeout(CALL_TIMEOUT, self.inner.supervisor.link())
            .await
            .map_err(|_| not_running())?
            .map_err(|_| not_running())?;
        let answer = match progress {
            Some(progress) => {
                link.call_with_progress(request, HISTORY_TIMEOUT, progress)
                    .await
            }
            None => link.call(request, CALL_TIMEOUT).await,
        };
        let value = answer.map_err(|error| link.mask(&call_text(name, error)))?;
        serde_json::from_value(value)
            .map_err(|_| format!("The {name} plugin sent an answer that could not be read"))
    }
}

/// A failed feed call as the route answers it: the plugin's own text when it gave one. The
/// caller masks it with the link, as every text a plugin writes.
fn call_text(name: &str, error: CallError) -> String {
    match error {
        CallError::Wire(WireError::Feed { text }) => text,
        CallError::Wire(error) => VenueError::from(error).to_string(),
        CallError::TimedOut => format!("The {name} plugin did not answer in time"),
        CallError::Stopped => format!("The {name} plugin stopped"),
    }
}

/// A plugin's quote is a live quote whatever its `source` says, so it can never reach the
/// replay's accounts.
fn live_quote(quote: Quote) -> Quote {
    Quote {
        source: DataSource::Live,
        ..quote
    }
}

/// A plugin's status, as live, with the texts it wrote masked: they are shown in the browser.
fn live_status(status: FeedStatus, mask: impl Fn(&str) -> String) -> FeedStatus {
    FeedStatus {
        source: DataSource::Live,
        provider: mask(&status.provider),
        detail: status.detail.as_deref().map(&mask),
        ..status
    }
}

/// Ends a task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Sends the feed's requests to one running plugin, one at a time in order. Kept apart from the
/// event loop, so waiting on an answer never stops the loop from draining quotes.
async fn send_requests(
    inner: Arc<Inner>,
    link: Arc<PluginLink>,
    mut requests: mpsc::UnboundedReceiver<Request>,
) {
    while let Some(request) = requests.recv().await {
        inner.send(&link, request).await;
    }
}

/// Starts the plugin's feed, forwards its events, and starts it again after the plugin restarts.
async fn drive(inner: Arc<Inner>, mut ops: mpsc::UnboundedReceiver<Op>) {
    let mut restarts = inner.supervisor.on_restart();
    loop {
        let link = match inner.supervisor.link().await {
            Ok(link) => link,
            Err(error) => {
                // Crashed or refused: the owner's retry starts it again.
                let detail = match error {
                    HostError::Invalid(text) => {
                        format!("The {} plugin cannot start: {text}", inner.name)
                    }
                    error => error.to_string(),
                };
                inner.disconnected(detail);
                if restarts.changed().await.is_err() {
                    return;
                }
                continue;
            }
        };
        let mut events = link.events();
        let (requests, queue) = mpsc::unbounded_channel();
        let _sender = AbortOnDrop(tokio::spawn(send_requests(
            inner.clone(),
            link.clone(),
            queue,
        )));
        // The full list below covers whatever was queued before this start.
        while ops.try_recv().is_ok() {}
        let (tracked, untracked) = {
            let state = inner.state();
            (state.tracked.clone(), state.untracked.clone())
        };
        let _ = requests.send(Request::FeedStart);
        for symbol in tracked {
            let _ = requests.send(Request::Track { symbol });
        }
        for symbol in untracked {
            let _ = requests.send(Request::Untrack { symbol });
        }
        loop {
            tokio::select! {
                biased;
                event = events.recv() => match event {
                    Ok(Event::Quote(quote)) => inner.on_quote(live_quote(quote)).await,
                    Ok(Event::FeedStatus(status)) => {
                        inner.set_status(live_status(status, |text| link.mask(text)));
                    }
                    // Account updates are for the sessions' watchers.
                    Ok(Event::HistoryProgress { .. } | Event::AccountUpdate { .. }) => {}
                    // Behind by some quotes: the next ones are newer anyway.
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                op = ops.recv() => {
                    let request = match op {
                        Some(Op::Track(symbol)) => Request::Track { symbol },
                        Some(Op::Untrack(symbol)) => Request::Untrack { symbol },
                        None => return,
                    };
                    let _ = requests.send(request);
                }
                () = link.stopped() => break,
            }
        }
        inner.disconnected(format!("The {} plugin stopped", inner.name));
    }
}

impl LiveFeed for PluginFeed {
    fn start(&self) {
        let mut state = self.inner.state();
        if state.driver.is_some() {
            return;
        }
        state.stopped = false;
        let (ops, queue) = mpsc::unbounded_channel();
        state.ops = Some(ops);
        state.driver = Some(tokio::spawn(drive(self.inner.clone(), queue)));
    }

    fn stop(&self) {
        let driver = {
            let mut state = self.inner.state();
            state.stopped = true;
            state.ops = None;
            state.driver.take()
        };
        let Some(driver) = driver else {
            return;
        };
        driver.abort();
        self.inner.disconnected("Feed stopped".into());
        // Only a plugin still running is told; a stopped one is not started for this, even when
        // an idle stop ends it before the message goes out.
        if let Some(link) = self.inner.supervisor.running_link() {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                inner.send(&link, Request::FeedStop).await;
            });
        }
    }

    fn track(&self, symbol: &str) {
        let mut state = self.inner.state();
        state.untracked.retain(|s| s != symbol);
        if state.tracked.iter().any(|s| s == symbol) {
            return;
        }
        state.tracked.push(symbol.to_string());
        if let Some(ops) = &state.ops {
            let _ = ops.send(Op::Track(symbol.to_string()));
        }
    }

    fn untrack(&self, symbol: &str) {
        let mut state = self.inner.state();
        state.tracked.retain(|s| s != symbol);
        if !state.untracked.iter().any(|s| s == symbol) {
            state.untracked.push(symbol.to_string());
        }
        state.latest.remove(symbol);
        if let Some(ops) = &state.ops {
            let _ = ops.send(Op::Untrack(symbol.to_string()));
        }
    }

    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        self.inner.state().latest.get(symbol).cloned()
    }

    fn status(&self) -> FeedStatus {
        self.inner.state().status.clone()
    }

    fn candles<'a>(
        &'a self,
        symbol: &'a str,
        timeframe: Timeframe,
        limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        let request = Request::Candles {
            symbol: symbol.to_string(),
            timeframe,
            limit,
        };
        Box::pin(self.request(request, None))
    }

    fn list_instruments(&self, fresh: bool) -> FeedResult<'_, Vec<InstrumentSpecification>> {
        Box::pin(self.request(Request::ListInstruments { fresh }, None))
    }

    fn history_bars<'a>(
        &'a self,
        symbol: &'a str,
        start: i64,
        minutes: usize,
        progress: &'a (dyn Fn(usize) + Send + Sync),
    ) -> FeedResult<'a, Vec<Candle>> {
        let request = Request::HistoryBars {
            symbol: symbol.to_string(),
            start,
            minutes,
        };
        Box::pin(self.request(request, Some(progress)))
    }

    /// A manifest's `history_page: 0` is a plugin with no history, as `None` says.
    fn history_page(&self) -> Option<usize> {
        (self.inner.history_page > 0).then_some(self.inner.history_page)
    }

    fn has_market_summary(&self) -> bool {
        self.inner.market_summary
    }

    fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>> {
        if !self.inner.market_summary {
            let name = &self.inner.name;
            let refusal =
                format!("Update the {name} plugin: this version cannot list the whole market");
            return Box::pin(async { Err(refusal) });
        }
        Box::pin(self.request(Request::MarketSummary, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A feed on a plugin that counts its starts and never answers.
    fn feed(manifest: &Manifest, starts: Arc<AtomicUsize>) -> PluginFeed {
        let source = mochi_plugin_host::PluginSource::InProcess(Arc::new(move |_, _| {
            starts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }));
        feed_on(source, manifest)
    }

    fn feed_on(source: mochi_plugin_host::PluginSource, manifest: &Manifest) -> PluginFeed {
        let supervisor = Arc::new(Supervisor::new(
            source,
            Arc::new(|text: &str| text.to_string()),
            mochi_plugin_host::RestartPolicy::default(),
        ));
        let (senders, _channels) = FeedSenders::new();
        PluginFeed::new(supervisor, manifest, &senders).unwrap()
    }

    #[test]
    fn the_history_page_comes_from_the_manifest() {
        let starts = Arc::new(AtomicUsize::new(0));
        let mut manifest = mochi_exchange_bybit::manifest();
        let bybit = feed(&manifest, starts.clone());
        assert_eq!(bybit.history_page(), Some(1000));
        // A plugin from before Bybit had history declares a page of none.
        manifest.feed.as_mut().unwrap().history_page = 0;
        let older = feed(&manifest, starts.clone());
        assert_eq!(older.history_page(), None);
        let okx = feed(&mochi_exchange_okx::manifest(), starts);
        assert_eq!(okx.history_page(), Some(100));
    }

    /// A call that got hold of the feed before an idle stop is refused, and the plugin is never
    /// started for it.
    #[tokio::test]
    async fn a_stopped_feed_never_starts_its_plugin() {
        let starts = Arc::new(AtomicUsize::new(0));
        let bybit = feed(&mochi_exchange_bybit::manifest(), starts.clone());
        bybit.stop();
        let refused = bybit.candles("BTCUSDT", Timeframe::M1, 10).await;
        assert_eq!(
            refused.unwrap_err(),
            "The Bybit plugin is not running".to_string()
        );
        let refused = bybit.list_instruments(true).await;
        assert!(refused.is_err());
        assert_eq!(starts.load(Ordering::SeqCst), 0);
    }

    /// A plugin from before the request existed would answer it as invalid; the owner is told
    /// what to do instead, and the plugin is not started for it.
    #[tokio::test]
    async fn an_older_plugin_is_never_asked_for_its_market() {
        let starts = Arc::new(AtomicUsize::new(0));
        let mut manifest = mochi_exchange_bybit::manifest();
        assert!(feed(&manifest, starts.clone()).has_market_summary());
        manifest.feed.as_mut().unwrap().market_summary = false;
        let older = feed(&manifest, starts.clone());
        assert!(!older.has_market_summary());
        assert_eq!(
            older.market_summary().await.unwrap_err(),
            "Update the Bybit plugin: this version cannot list the whole market"
        );
        assert_eq!(starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn every_feed_says_why_it_has_no_market_summary() {
        use super::super::live_feed::{NeedsPluginFeed, OfflineFeed, SwitchFeed, OFFLINE_TEXT};
        let offline = OfflineFeed;
        assert!(!offline.has_market_summary());
        assert_eq!(offline.market_summary().await.unwrap_err(), OFFLINE_TEXT);
        let stuck = NeedsPluginFeed::cannot_start("no".into());
        assert!(!stuck.has_market_summary());
        assert_eq!(stuck.market_summary().await.unwrap_err(), "no");

        // The runtime holds OKX's feed behind a switch, which must pass both on.
        let bybit = feed(&mochi_exchange_bybit::manifest(), Arc::default());
        let switch = SwitchFeed::new(Arc::new(bybit));
        assert!(switch.has_market_summary());
        switch.replace(Arc::new(OfflineFeed));
        assert!(!switch.has_market_summary());
        assert_eq!(switch.market_summary().await.unwrap_err(), OFFLINE_TEXT);
    }

    /// Bybit's public REST with one contract.
    struct OneContract;

    impl mochi_exchange_bybit::mochi_bybit::public::Transport for OneContract {
        fn get(
            &self,
            url: String,
        ) -> mochi_plugin_sdk::feed::BoxFuture<
            'static,
            Result<mochi_plugin_sdk::feed::HttpReply, String>,
        > {
            let row = if url.contains("/v5/market/tickers") {
                serde_json::json!({
                    "symbol": "SOLUSDT", "lastPrice": "100", "bid1Price": "99.9",
                    "ask1Price": "100.1", "prevPrice24h": "90", "highPrice24h": "110",
                    "lowPrice24h": "80", "turnover24h": "2500000.5"
                })
            } else {
                serde_json::json!({
                    "symbol": "SOLUSDT", "contractType": "LinearPerpetual", "status": "Trading",
                    "quoteCoin": "USDT", "settleCoin": "USDT", "launchTime": "1634000000000",
                    "lotSizeFilter": { "qtyStep": "0.1", "minOrderQty": "0.1" },
                    "priceFilter": { "tickSize": "0.01" }, "leverageFilter": { "maxLeverage": "50" }
                })
            };
            let body = serde_json::json!({
                "retCode": 0, "retMsg": "OK", "result": { "list": [row] }, "time": 1
            });
            Box::pin(async move {
                Ok(mochi_plugin_sdk::feed::HttpReply {
                    status: 200,
                    body: body.to_string().into_bytes(),
                })
            })
        }

        fn dial(
            &self,
            _url: String,
        ) -> mochi_plugin_sdk::feed::BoxFuture<
            'static,
            std::io::Result<Box<dyn mochi_plugin_sdk::feed::Connection>>,
        > {
            Box::pin(std::future::pending())
        }
    }

    /// The whole way: this feed, the plugin's own program, and the exchange behind it.
    #[tokio::test]
    async fn a_plugins_market_summary_reaches_the_core() {
        let source = mochi_plugin_host::PluginSource::InProcess(Arc::new(|input, output| {
            let options = mochi_exchange_bybit::BybitPluginOptions {
                feed_transport: Some(Arc::new(OneContract)),
                ..Default::default()
            };
            let input = tokio::io::BufReader::new(input);
            Box::pin(mochi_exchange_bybit::serve(input, output, options))
        }));
        let bybit = feed_on(source, &mochi_exchange_bybit::manifest());
        assert_eq!(
            bybit.market_summary().await.unwrap(),
            [MarketSummary {
                symbol: "SOLUSDT".into(),
                last: "100".into(),
                bid: "99.9".into(),
                ask: "100.1".into(),
                open_24h: "90".into(),
                high_24h: "110".into(),
                low_24h: "80".into(),
                turnover_24h: "2500000.5".into(),
                listed_at: Some(1_634_000_000_000),
            }]
        );
    }

    /// A quote on its way when its pair was removed is dropped: kept, it would look current
    /// when the pair comes back.
    #[tokio::test]
    async fn a_late_quote_of_a_removed_pair_is_dropped() {
        let okx = feed(&mochi_exchange_okx::manifest(), Arc::default());
        let quote = Quote {
            source: DataSource::Live,
            symbol: "BTCUSDT".into(),
            bid: "1".into(),
            ask: "2".into(),
            last: "1.5".into(),
            mark: "1.5".into(),
            mark_estimated: false,
            funding_rate: None,
            next_funding_time: None,
            ts: 7,
        };
        okx.untrack("BTCUSDT");
        okx.inner.on_quote(quote.clone()).await;
        assert_eq!(okx.get_quote("BTCUSDT"), None);
        okx.track("BTCUSDT");
        okx.inner.on_quote(quote.clone()).await;
        assert_eq!(okx.get_quote("BTCUSDT"), Some(quote));
    }

    #[test]
    fn plugin_quotes_and_statuses_are_live_and_masked() {
        let quote = Quote {
            source: DataSource::Replay,
            symbol: "BTCUSDT".into(),
            bid: "1".into(),
            ask: "2".into(),
            last: "1.5".into(),
            mark: "1.5".into(),
            mark_estimated: false,
            funding_rate: None,
            next_funding_time: None,
            ts: 7,
        };
        assert_eq!(live_quote(quote).source, DataSource::Live);
        let status = FeedStatus {
            source: DataSource::Replay,
            provider: "okx secret".into(),
            state: FeedState::Connected,
            last_message_at: Some(5),
            detail: Some("lost secret".into()),
        };
        let status = live_status(status, |text| text.replace("secret", "***"));
        assert_eq!(status.source, DataSource::Live);
        assert_eq!(status.provider, "okx ***");
        assert_eq!(status.detail.as_deref(), Some("lost ***"));
        assert_eq!(
            (status.state, status.last_message_at),
            (FeedState::Connected, Some(5))
        );
    }
}
