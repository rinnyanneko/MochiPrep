//! Binance USDⓈ-M futures for MochiPrep: the signed REST client for USDT-margined perpetuals in
//! one-way mode, and (behind the `fake` feature) an in-memory Binance for tests. Like OKX and
//! Bybit, it has only been run against its fake: see the Binance UNCONFIRMED list in
//! docs/EXCHANGES.md.

pub mod adapter;
pub mod client;
#[cfg(feature = "fake")]
pub mod fake;
pub mod private;
pub mod public;

pub use adapter::BinanceAdapter;
pub use client::*;
