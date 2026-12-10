//! The OKX plugin: answers the core's JSON Lines requests (`mochi-plugin-protocol`) with
//! `OkxAdapter` for trading and `OkxPublicFeed` for market data. The serve loop is the shared one
//! in `mochi_plugin_sdk::serve`; this crate is what is OKX's own: its manifest, texts and
//! credential fields. It only translates: every safety rule (refusals, arming, resending, the
//! ledger, withdraw keys) stays in the core.

use std::collections::BTreeMap;
use std::sync::Arc;

use mochi_domain::Environment;
use mochi_okx::public::{OkxFeed, OkxPublicFeed, REST_BASE, WS_URL};
use mochi_okx::{Credentials, NetTransport, OkxAdapter, OkxClient, Transport, Venue};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::WireError;
use mochi_plugin_sdk::private::{AccountChanged, BoxFuture};
use mochi_plugin_sdk::serve::{take_credential, Exchange};
use tokio::io::{AsyncBufRead, AsyncWrite};

/// The OKX crate, for tests that drive the fake OKX this plugin talks to.
#[cfg(feature = "fake")]
pub use mochi_okx;

/// Where the plugin reaches OKX. Tests swap in fakes.
pub struct OkxPluginOptions {
    /// OKX's REST host for the public feed.
    pub rest_base: String,
    pub ws_url: String,
    /// The REST host for trading. `None` is each environment's own host (`OKX_LIVE`, or
    /// `OKX_DEMO` for demo); tests point it at a fake.
    pub trade_base: Option<String>,
    pub trade_transport: Option<Arc<dyn Transport>>,
    pub feed_transport: Option<Arc<dyn mochi_okx::public::Transport>>,
    /// Watches each session's private stream on the exchange's real hosts and tells the core
    /// when the account changes. Off by default, so a test pointed at a fake never dials the real
    /// exchange; the plugin program turns it on.
    pub private_streams: bool,
}

impl Default for OkxPluginOptions {
    fn default() -> Self {
        OkxPluginOptions {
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
pub async fn serve<R, W>(input: R, output: W, options: OkxPluginOptions)
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let feed = match options.feed_transport {
        Some(transport) => {
            OkxPublicFeed::with_transport(&options.rest_base, &options.ws_url, transport)
        }
        None => OkxPublicFeed::new(&options.rest_base, &options.ws_url),
    };
    let okx = Okx {
        trade_base: options.trade_base,
        trade_transport: options.trade_transport,
        private_streams: options.private_streams,
    };
    mochi_plugin_sdk::serve::serve(input, output, okx, feed).await;
}

struct Okx {
    trade_base: Option<String>,
    private_streams: bool,
    /// Built on the first session, so a plugin that only serves the feed never makes it.
    trade_transport: Option<Arc<dyn Transport>>,
}

impl Exchange for Okx {
    type Feed = OkxFeed;
    type Session = OkxAdapter;

    const PROGRAM: &'static str = "mochi-exchange-okx";
    const SESSION_STOPPED: &'static str = "The OKX session stopped";
    const SESSION_FAILED: &'static str = "an OKX session failed and was closed";

    fn manifest() -> Manifest {
        manifest()
    }

    fn open_session(
        &mut self,
        environment: Environment,
        credentials: &mut BTreeMap<String, String>,
    ) -> Result<OkxAdapter, WireError> {
        let api_key = take_credential(credentials, "api_key")?;
        let secret_key = take_credential(credentials, "secret_key")?;
        let passphrase = take_credential(credentials, "passphrase")?;
        let credentials =
            Credentials::new(api_key.as_str(), secret_key.as_str(), passphrase.as_str());
        let venue = match environment {
            Environment::Demo => Venue::OkxDemo,
            Environment::Live => Venue::OkxLive,
        };
        let transport = self
            .trade_transport
            .get_or_insert_with(|| Arc::new(NetTransport::new()))
            .clone();
        let mut client = OkxClient::new(credentials, venue, transport);
        if let Some(base) = &self.trade_base {
            client = client.with_base_url(base.clone());
        }
        Ok(OkxAdapter::new(client))
    }

    fn account_stream(
        &mut self,
        session: &OkxAdapter,
        changed: AccountChanged,
    ) -> Option<BoxFuture<'static, ()>> {
        if !self.private_streams {
            return None;
        }
        let stream = mochi_okx::private::OkxPrivate::new(
            session.client().credentials().clone(),
            session.client().venue(),
        );
        Some(Box::pin(mochi_plugin_sdk::private::run(
            stream,
            changed,
            "mochi-exchange-okx",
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
