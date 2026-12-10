//! The Binance plugin: answers the core's JSON Lines requests (`mochi-plugin-protocol`) with
//! `BinanceAdapter` for trading and `BinancePublicFeed` for market data. The serve loop is the
//! shared one in `mochi_plugin_sdk::serve`; this crate is what is Binance's own: its manifest,
//! texts, credential fields and clock correction. It only translates: every safety rule
//! (refusals, arming, resending, the ledger, withdraw keys) stays in the core.

use std::collections::BTreeMap;
use std::sync::Arc;

use mochi_binance::public::{BinanceFeed, BinancePublicFeed, REST_BASE, WS_URL};
use mochi_binance::{BinanceAdapter, BinanceClient, BinanceEnv, Credentials, Transport};
use mochi_domain::Environment;
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::WireError;
use mochi_plugin_sdk::private::{AccountChanged, BoxFuture};
use mochi_plugin_sdk::serve::{take_credential, Exchange};
use tokio::io::{AsyncBufRead, AsyncWrite};

/// The Binance crate, for tests that drive the fake Binance this plugin talks to.
#[cfg(feature = "fake")]
pub use mochi_binance;

/// Where the plugin reaches Binance. Tests swap in fakes.
pub struct BinancePluginOptions {
    /// Binance's REST host for the public feed.
    pub rest_base: String,
    /// The public WebSocket host; the feed adds `/public/stream` and `/market/stream`.
    pub ws_url: String,
    /// The REST host for trading, spot host included. `None` is each environment's own hosts;
    /// tests point both at a fake.
    pub trade_base: Option<String>,
    pub trade_transport: Option<Arc<dyn Transport>>,
    pub feed_transport: Option<Arc<dyn mochi_binance::public::Transport>>,
    /// Watches each session's private stream on the exchange's real hosts and tells the core
    /// when the account changes. Off by default, so a test pointed at a fake never dials the real
    /// exchange; the plugin program turns it on.
    pub private_streams: bool,
}

impl Default for BinancePluginOptions {
    fn default() -> Self {
        BinancePluginOptions {
            rest_base: REST_BASE.to_string(),
            ws_url: WS_URL.to_string(),
            trade_base: None,
            trade_transport: None,
            feed_transport: None,
            private_streams: false,
        }
    }
}

/// What this plugin declares in its `hello` answer.
pub fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../manifest.json"))
        .expect("manifest.json is a valid manifest")
}

/// Serves `input` until it ends, then closes every session (dropping calls not yet sent) and
/// stops the feed before returning.
pub async fn serve<R, W>(input: R, output: W, options: BinancePluginOptions)
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let feed = match options.feed_transport {
        Some(transport) => {
            BinancePublicFeed::with_transport(&options.rest_base, &options.ws_url, transport)
        }
        None => BinancePublicFeed::new(&options.rest_base, &options.ws_url),
    };
    let binance = Binance {
        trade_base: options.trade_base,
        trade_transport: options.trade_transport,
        private_streams: options.private_streams,
    };
    mochi_plugin_sdk::serve::serve(input, output, binance, feed).await;
}

struct Binance {
    trade_base: Option<String>,
    private_streams: bool,
    /// `None` is the real network, which each session's client then builds for itself.
    trade_transport: Option<Arc<dyn Transport>>,
}

impl Exchange for Binance {
    type Feed = BinanceFeed;
    type Session = BinanceAdapter;

    const PROGRAM: &'static str = "mochi-exchange-binance";
    const SESSION_STOPPED: &'static str = "The Binance session stopped";
    const SESSION_FAILED: &'static str = "a Binance session failed and was closed";
    /// Replay stays on OKX's recorded bars.
    const NO_HISTORY: Option<&'static str> = Some("Binance does not serve replay history");

    fn manifest() -> Manifest {
        manifest()
    }

    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<BinanceAdapter, WireError> {
        let api_key = take_credential(credentials, "api_key")?;
        let secret_key = take_credential(credentials, "secret_key")?;
        let credentials = Credentials::new(api_key.as_str(), secret_key.as_str());
        let env = match environment {
            Environment::Demo => BinanceEnv::Demo,
            Environment::Live => BinanceEnv::Live,
        };
        let mut client = BinanceClient::new(env, credentials, self.trade_transport.clone());
        if let Some(base) = &self.trade_base {
            client = client.with_base_urls(base.clone(), base.clone());
        }
        Ok(BinanceAdapter::new(client))
    }

    /// Binance refuses a timestamp ahead of its own clock or outside its receive window, so every
    /// later one is corrected by Binance's own clock. A failed read leaves the local clock, and
    /// the first signed call then says what is wrong.
    async fn prepare(session: &BinanceAdapter) {
        let _ = session.client().sync_time().await;
    }

    fn account_stream(
        &mut self,
        session: &BinanceAdapter,
        changed: AccountChanged,
    ) -> Option<BoxFuture<'static, ()>> {
        if !self.private_streams {
            return None;
        }
        let client = session.client();
        // Its own client, only for the listen key: the session's stays the worker's alone.
        let listen =
            mochi_binance::BinanceClient::new(client.env(), client.credentials().clone(), None);
        let stream = mochi_binance::private::BinancePrivate::new(Arc::new(listen));
        Some(Box::pin(mochi_plugin_sdk::private::run(
            stream,
            changed,
            "mochi-exchange-binance",
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plugin says the version it is built as; `scripts/plugin-package.mjs` refuses to pack
    /// a manifest that says another.
    #[test]
    fn the_manifest_carries_the_crate_version() {
        assert_eq!(manifest().version, env!("CARGO_PKG_VERSION"));
    }
}
