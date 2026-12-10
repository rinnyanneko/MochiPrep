//! The Bybit plugin: answers the core's JSON Lines requests (`mochi-plugin-protocol`) with
//! `BybitAdapter` for trading and `BybitPublicFeed` for market data. The serve loop is the shared
//! one in `mochi_plugin_sdk::serve`; this crate is what is Bybit's own: its manifest, texts,
//! credential fields and clock correction. It only translates: every safety rule (refusals,
//! arming, resending, the ledger, withdraw keys) stays in the core.

use std::collections::BTreeMap;
use std::sync::Arc;

use mochi_bybit::public::{BybitFeed, BybitPublicFeed, REST_BASE, WS_URL};
use mochi_bybit::{BybitAdapter, BybitClient, BybitEnv, Credentials, Transport};
use mochi_domain::Environment;
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::WireError;
use mochi_plugin_sdk::private::{AccountChanged, BoxFuture};
use mochi_plugin_sdk::serve::{take_credential, Exchange};
use tokio::io::{AsyncBufRead, AsyncWrite};

/// The Bybit crate, for tests that drive the fake Bybit this plugin talks to.
#[cfg(feature = "fake")]
pub use mochi_bybit;

/// Where the plugin reaches Bybit. Tests swap in fakes.
pub struct BybitPluginOptions {
    /// Bybit's REST host for the public feed.
    pub rest_base: String,
    pub ws_url: String,
    /// The REST host for trading. `None` is each environment's own host (`api.bybit.com`, or
    /// `api-demo.bybit.com` for demo); tests point it at a fake.
    pub trade_base: Option<String>,
    pub trade_transport: Option<Arc<dyn Transport>>,
    pub feed_transport: Option<Arc<dyn mochi_bybit::public::Transport>>,
    /// Watches each session's private stream on the exchange's real hosts and tells the core
    /// when the account changes. Off by default, so a test pointed at a fake never dials the real
    /// exchange; the plugin program turns it on.
    pub private_streams: bool,
}

impl Default for BybitPluginOptions {
    fn default() -> Self {
        BybitPluginOptions {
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
pub async fn serve<R, W>(input: R, output: W, options: BybitPluginOptions)
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let feed = match options.feed_transport {
        Some(transport) => {
            BybitPublicFeed::with_transport(&options.rest_base, &options.ws_url, transport)
        }
        None => BybitPublicFeed::new(&options.rest_base, &options.ws_url),
    };
    let bybit = Bybit {
        trade_base: options.trade_base,
        trade_transport: options.trade_transport,
        private_streams: options.private_streams,
    };
    mochi_plugin_sdk::serve::serve(input, output, bybit, feed).await;
}

struct Bybit {
    trade_base: Option<String>,
    private_streams: bool,
    /// `None` is the real network, which each session's client then builds for itself.
    trade_transport: Option<Arc<dyn Transport>>,
}

impl Exchange for Bybit {
    type Feed = BybitFeed;
    type Session = BybitAdapter;

    const PROGRAM: &'static str = "mochi-exchange-bybit";
    const SESSION_STOPPED: &'static str = "The Bybit session stopped";
    const SESSION_FAILED: &'static str = "a Bybit session failed and was closed";
    /// Replay stays on OKX's recorded bars.
    const NO_HISTORY: Option<&'static str> = Some("Bybit does not serve replay history");

    fn manifest() -> Manifest {
        manifest()
    }

    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<BybitAdapter, WireError> {
        let api_key = take_credential(credentials, "api_key")?;
        let secret_key = take_credential(credentials, "secret_key")?;
        let credentials = Credentials::new(api_key.as_str(), secret_key.as_str());
        let env = match environment {
            Environment::Demo => BybitEnv::Demo,
            Environment::Live => BybitEnv::Live,
        };
        let mut client = BybitClient::new(env, credentials, self.trade_transport.clone());
        if let Some(base) = &self.trade_base {
            client = client.with_base_url(base.clone());
        }
        Ok(BybitAdapter::new(client))
    }

    /// Bybit refuses a timestamp outside its receive window, so every later one is corrected by
    /// Bybit's own clock. A failed read leaves the local clock, and the first signed call then
    /// says what is wrong.
    async fn prepare(session: &BybitAdapter) {
        let _ = session.client().sync_time().await;
    }

    fn account_stream(
        &mut self,
        session: &BybitAdapter,
        changed: AccountChanged,
    ) -> Option<BoxFuture<'static, ()>> {
        if !self.private_streams {
            return None;
        }
        let client = session.client();
        // Its own client: the session's stays the worker's alone, and the stream measures
        // Bybit's clock itself, since the session's `prepare` has not run yet.
        let own = BybitClient::new(client.env(), client.credentials().clone(), None);
        let stream = mochi_bybit::private::BybitPrivate::new(Arc::new(own));
        Some(Box::pin(mochi_plugin_sdk::private::run(
            stream,
            changed,
            "mochi-exchange-bybit",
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
