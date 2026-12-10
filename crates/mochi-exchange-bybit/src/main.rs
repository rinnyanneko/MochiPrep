//! `mochi-exchange-bybit`: the Bybit plugin program. MochiPrep starts it and speaks JSON Lines over
//! its stdin and stdout; log lines go to stderr.

use mochi_exchange_bybit::{serve, BybitPluginOptions};
use tokio::io::BufReader;

// One thread: the plugin only waits on Bybit and its pipes, and the core's memory gate counts it.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    #[allow(unused_mut)]
    // The real program watches each session's private stream; only a test points elsewhere.
    let mut options = BybitPluginOptions {
        private_streams: true,
        ..Default::default()
    };
    // Only a test build can be pointed away from Bybit.
    #[cfg(feature = "fake")]
    {
        // Trading too, so a fake build never sends demo orders to the real Bybit.
        if let Ok(rest_base) = std::env::var("MOCHI_BYBIT_REST_BASE") {
            options.trade_base = Some(rest_base.clone());
            // A fake has no private stream, and the real one must not see a fake build's key.
            options.private_streams = false;
            options.rest_base = rest_base;
        }
        if let Ok(ws_url) = std::env::var("MOCHI_BYBIT_WS_URL") {
            options.ws_url = ws_url;
        }
    }
    serve(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        options,
    )
    .await;
}
