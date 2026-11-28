//! The core's side of an exchange plugin: [`link::PluginLink`] speaks the JSON Lines protocol
//! (`mochi-plugin-protocol`) with one plugin process, [`supervisor::Supervisor`] starts it and
//! restarts it after a crash, and [`venue::PluginVenue`] is a `VenueAdapter` over it, so the
//! trading engine keeps every safety rule and the plugin only translates calls.
//!
//! The plugin's output is untrusted: replies are decoded strictly, a line is never logged, and
//! every text the host logs passes the redactor first.

use std::sync::Arc;

pub mod link;
pub mod supervisor;
pub mod venue;

pub use link::{CallError, HostError, PluginLink, PluginSource};
pub use supervisor::{PluginState, RestartPolicy, Supervisor};
pub use venue::PluginVenue;

/// Masks secrets in a text before it is logged (the server passes its `redact`).
pub type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;
