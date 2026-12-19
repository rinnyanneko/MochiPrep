//! The core's side of a plugin. For an exchange, [`link::PluginLink`] speaks the JSON Lines protocol
//! (`mochi-plugin-protocol`) with one plugin process, [`supervisor::Supervisor`] starts it and
//! restarts it after a crash, and [`venue::PluginVenue`] is a `VenueAdapter` over it, so the
//! trading engine keeps every safety rule and the plugin only translates calls.
//!
//! The link, the supervisor, packages and installs are generic over the protocol, so an
//! integration plugin ([`link::IntegrationLink`]) gets the same checks and the same lifecycle.
//!
//! [`package`] checks a signed `.mochiplugin` package and [`install::InstallerOf`] keeps its files,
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
    SetAside,
};
pub use link::{
    CallError, HostError, IntegrationCallError, IntegrationLink, IntegrationSource, PluginLink,
    PluginSource,
};
pub use supervisor::{IntegrationSupervisor, PluginState, RestartPolicy, Supervisor};
pub use venue::PluginVenue;

/// Masks secrets in a text before it is logged (the server passes its `redact`).
pub type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;
