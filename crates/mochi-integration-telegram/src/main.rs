//! `mochi-integration-telegram`: the Telegram plugin program. MochiPrep starts it and speaks JSON
//! Lines over its stdin and stdout; log lines go to stderr.

use mochi_integration_telegram::plugin::{Options, Telegram};
use mochi_plugin_sdk::integration::serve_integration;
use tokio::io::BufReader;

// One thread: the plugin only waits on Telegram and its pipes.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    #[allow(unused_mut)]
    let mut options = Options::default();
    // Only a test build can be pointed away from Telegram, and then only to this computer.
    #[cfg(feature = "fake")]
    if let Ok(address) = std::env::var("MOCHI_TELEGRAM_FAKE") {
        options = Options::fake(&address).expect("MOCHI_TELEGRAM_FAKE is 127.0.0.1:<port>");
    }
    serve_integration(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        Telegram::new(options),
    )
    .await;
}
