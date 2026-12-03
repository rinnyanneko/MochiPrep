//! `mochi-exchange-binance`: the Binance plugin program. MochiPrep starts it and speaks JSON Lines
//! over its stdin and stdout; log lines go to stderr.

use mochi_exchange_binance::{serve, BinancePluginOptions};
use tokio::io::BufReader;

// One thread: the plugin only waits on Binance and its pipes, and the core's memory gate counts it.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    #[allow(unused_mut)]
    let mut options = BinancePluginOptions::default();
    // Only a test build can be pointed away from Binance.
    #[cfg(feature = "fake")]
    {
        // Trading too, so a fake build never sends demo orders to the real Binance.
        if let Ok(rest_base) = std::env::var("MOCHI_BINANCE_REST_BASE") {
            options.trade_base = Some(rest_base.clone());
            options.rest_base = rest_base;
        }
        if let Ok(ws_url) = std::env::var("MOCHI_BINANCE_WS_URL") {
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
