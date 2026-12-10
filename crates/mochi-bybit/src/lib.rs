//! Bybit V5 for MochiPrep: the signed REST client for USDT-margined linear perpetuals on a
//! Unified Trading Account, and (behind the `fake` feature) an in-memory Bybit for tests. Like
//! OKX, it has only been run against its fake: see the Bybit UNCONFIRMED list in
//! docs/EXCHANGES.md.

pub mod adapter;
pub mod client;
#[cfg(feature = "fake")]
pub mod fake;
pub mod private;
pub mod public;

pub use adapter::BybitAdapter;
pub use client::*;
