//! The exchange-neutral side of an exchange plugin: what every plugin program does the same way,
//! so each exchange crate keeps only what is its own (URLs, message shapes, parsing, credential
//! fields).
//!
//! - [`feed`]: the public market-data driver (connection lifecycle, reconnect with backoff,
//!   status, tracking, REST polling while the socket is down), generic over a
//!   [`feed::FeedProtocol`] that knows one exchange's messages.
//! - [`private`]: a session's private WebSocket, which only says when its account changed.
//! - [`serve`]: the JSON Lines serve loop (`mochi-plugin-protocol`), with one worker per session,
//!   generic over an [`serve::Exchange`] that opens sessions.
//! - [`integration`]: the same for an integration plugin (a chat platform), over its own
//!   protocol.
//! - `test_support` (feature `test-support`): the in-memory harness the plugins' tests share.

use mochi_plugin_protocol::manifest::Manifest;

/// The manifest in `json`, a plugin's `manifest.json`. A Dev build's version is in no file, so CI
/// gives it to the compiler and to `scripts/plugin-package.mjs`, and both say the same one.
///
/// # Panics
/// When `json` is not a manifest, which is a mistake in the plugin's own source.
pub fn built_manifest(json: &str) -> Manifest {
    manifest_at(json, option_env!("MOCHIPREP_BUILD_VERSION"))
}

fn manifest_at(json: &str, version: Option<&str>) -> Manifest {
    let mut manifest: Manifest =
        serde_json::from_str(json).expect("manifest.json is a valid manifest");
    // CI sets the variable for every build and leaves it empty when it is not a Dev one.
    if let Some(version) = version.filter(|version| !version.is_empty()) {
        manifest.version = version.to_string();
    }
    manifest
}

pub mod feed;
pub mod integration;
pub mod private;
pub mod serve;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod tests {
    use super::manifest_at;

    #[test]
    fn a_dev_build_says_its_own_version() {
        let json = include_str!("../../mochi-exchange-okx/manifest.json");
        let own = manifest_at(json, None);
        assert_eq!(manifest_at(json, Some("")).version, own.version);
        let dev = manifest_at(json, Some("0.2.2-dev.31"));
        assert_eq!((dev.version.as_str(), dev.id), ("0.2.2-dev.31", own.id));
    }
}
