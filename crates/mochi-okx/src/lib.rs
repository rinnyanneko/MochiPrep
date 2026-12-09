//! OKX for MochiPrep: the signed REST client for private trading, byte-compatible with
//! `packages/exchanges/src/okx-client.ts`; the public market data feed ([`public`]); and (behind
//! the `fake` feature) an in-memory OKX for tests. Real money: see docs/EXCHANGES.md.

pub mod adapter;
pub mod client;
#[cfg(feature = "fake")]
pub mod fake;
pub mod ids;
pub mod instrument_parse;
pub mod private;
pub mod public;

pub use adapter::OkxAdapter;
pub use client::*;
pub use ids::{from_inst_id, iso_string, sign, to_algo_cl_ord_id, to_cl_ord_id, to_inst_id};
