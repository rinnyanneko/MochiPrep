//! The core's side of an exchange plugin: [`link::PluginLink`] speaks the JSON Lines protocol
//! (`mochi-plugin-protocol`) with one plugin process, [`supervisor::Supervisor`] starts it and
//! restarts it after a crash, and [`venue::PluginVenue`] is a `VenueAdapter` over it, so the
//! trading engine keeps every safety rule and the plugin only translates calls.
//!
//! [`package`] checks a signed `.mochiplugin` package and [`install::Installer`] keeps its files,
//! checking them again before every start.
//!
//! The plugin's output is untrusted: replies are decoded strictly, a line is never logged, and
//! every text the host logs passes the redactor first.

use std::sync::Arc;

pub mod install;
pub mod link;
pub mod package;
pub mod supervisor;
#[cfg(feature = "test-seams")]
pub mod test_signer;
pub mod venue;

pub use install::{
    InstalledIntegration, InstalledPlugin, InstalledTrust, Installer, IntegrationInstaller,
};
pub use link::{CallError, HostError, PluginLink, PluginSource};
pub use supervisor::{PluginState, RestartPolicy, Supervisor};
pub use venue::PluginVenue;

/// Masks secrets in a text before it is logged (the server passes its `redact`).
pub type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;
