//! The exchange-neutral side of live trading: the rows and requests every exchange adapter speaks,
//! the [`venue::VenueAdapter`] trait, and the trading engine ([`engine::ExchangeEngine`]) that
//! calls it. The core's adapter is `mochi_plugin_host::PluginVenue`, which carries each call to an
//! exchange plugin; the OKX plugin answers with `mochi_okx::OkxAdapter`.

pub mod engine;
pub mod http;
pub mod ids;
pub mod venue;
