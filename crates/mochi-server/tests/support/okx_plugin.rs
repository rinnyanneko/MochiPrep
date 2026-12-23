//! The OKX plugin for the server's tests: `mochi_exchange_okx::serve`, run in this process over
//! pipes (the `test-seams` source), so the core speaks the real protocol to the real plugin code
//! while OKX itself is a fake.

#![allow(dead_code)]

use std::sync::Arc;

use mochi_exchange_okx::mochi_okx::fake::FakeOkx;
use mochi_exchange_okx::{manifest, serve, OkxPluginOptions};
use mochi_plugin_host::PluginSource;
use mochi_server::RuntimeOptions;
use tokio::io::BufReader;

/// Where the fake OKX trades: no real host is ever reached.
pub const TRADE_BASE: &str = "https://okx.invalid";

/// A plugin source that runs `serve` with fresh options from `options` on every start.
pub fn source(options: impl Fn() -> OkxPluginOptions + Send + Sync + 'static) -> PluginSource {
    PluginSource::InProcess(Arc::new(move |input, output| {
        Box::pin(serve(BufReader::new(input), output, options()))
    }))
}

/// The plugin's options for trading on `okx`.
pub fn trading_options(okx: &Arc<FakeOkx>) -> OkxPluginOptions {
    OkxPluginOptions {
        trade_base: Some(TRADE_BASE.into()),
        trade_transport: Some(okx.transport()),
        ..OkxPluginOptions::default()
    }
}

/// Runs the OKX plugin from `source` for this runtime, with the plugin's own manifest.
pub fn install(options: &mut RuntimeOptions, source: PluginSource) {
    options
        .plugin_sources
        .insert("okx".into(), (source, manifest()));
}

/// The OKX plugin trading on `okx`.
pub fn install_trading(options: &mut RuntimeOptions, okx: &Arc<FakeOkx>) {
    let okx = okx.clone();
    install(options, source(move || trading_options(&okx)));
}

/// Makes the installed OKX plugin one from before trailing stages: its manifest does not declare
/// them.
pub fn without_stages(options: &mut RuntimeOptions) {
    let (_, manifest) = options.plugin_sources.get_mut("okx").expect("installed");
    manifest.capabilities.native_protection.trailing_stages = false;
}
