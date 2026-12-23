//! The Rust HTTP backend: the same API as `apps/server` (Fastify), so the web app cannot tell
//! which one it talks to. Node remains the default backend while this port is in progress.

pub mod agent_parse;
pub mod auth;
pub mod config;
pub mod error;
pub mod operation_log;
pub mod routes;
pub mod rss;
pub mod runtime;
pub mod validate;

/// The version the interface shows. A Dev build's version exists only in CI, which names it in
/// `MOCHIPREP_BUILD_VERSION` when it compiles the server; any other build has the workspace's.
pub const VERSION: &str = build_version(option_env!("MOCHIPREP_BUILD_VERSION"));

/// The key that signs the Dev channel's plugins, which only a Dev build takes as official beside
/// the release key. It also signs the Dev app itself.
pub(crate) fn dev_plugin_key() -> Option<String> {
    dev_key(VERSION, option_env!("MOCHIPREP_DEV_UPDATER_PUBKEY"))
}

/// The Dev channel's plugin catalog `file`, beside its update manifest. `None` in any build that
/// does not also take the key that signs it.
pub(crate) fn dev_catalog_url(file: &str) -> Option<String> {
    dev_plugin_key()?;
    catalog_under(option_env!("MOCHIPREP_UPDATE_FEED_BASE"), file)
}

fn catalog_under(base: Option<&str>, file: &str) -> Option<String> {
    let base = base?.trim().trim_end_matches('/');
    base.starts_with("https://")
        .then(|| format!("{base}/dev/{file}"))
}

/// `key` is a Tauri public key: base64 of the minisign key text. One that does not decode is
/// left out, so a bad setting trusts less, never more.
fn dev_key(version: &str, key: Option<&str>) -> Option<String> {
    use base64::Engine;
    version.split_once("-dev.")?;
    let text = base64::engine::general_purpose::STANDARD
        .decode(key?.trim())
        .ok()?;
    let text = String::from_utf8(text).ok()?;
    mochi_plugin_host::package::key_id(&text).ok()?;
    Some(text)
}

/// CI sets the variable for every build and leaves it empty when it is not a Dev one.
const fn build_version(named: Option<&'static str>) -> &'static str {
    match named {
        Some(version) if !version.is_empty() => version,
        _ => env!("CARGO_PKG_VERSION"),
    }
}

/// Start of the line the server prints once it listens; the bound port follows. A launcher reads
/// it from stdout to learn the port.
pub const READY_PREFIX: &str = "MochiPrep backend on http://127.0.0.1:";

/// Exit code when the port is already taken, so a launcher can tell it from other failures
/// without parsing stderr.
pub const EXIT_PORT_IN_USE: u8 = 3;

/// Exit code when the system refuses the port outright. On Windows that is a port inside a range
/// Hyper-V, WSL or Docker reserved (`netsh interface ipv4 show excludedportrange`), which can
/// change at every boot: the same port that worked yesterday is refused today.
pub const EXIT_PORT_FORBIDDEN: u8 = 4;

/// The exit code for a failed bind of the listening port, when the launcher has its own message
/// for it.
pub fn bind_exit_code(kind: std::io::ErrorKind) -> Option<u8> {
    match kind {
        std::io::ErrorKind::AddrInUse => Some(EXIT_PORT_IN_USE),
        // WSAEACCES (10013) on Windows, EACCES elsewhere.
        std::io::ErrorKind::PermissionDenied => Some(EXIT_PORT_FORBIDDEN),
        _ => None,
    }
}

use std::fmt;
use std::sync::Arc;

use axum::Router;
use rand::rngs::OsRng;
use rand::RngCore;

pub use config::{load_config, Config};
pub use error::ApiError;
pub use runtime::{RuntimeHandle, RuntimeOptions};

/// Shared by every request.
#[derive(Clone)]
pub struct AppState {
    /// The session token: 32 random bytes as hex, new on every start and never stored, so a
    /// page can only use it after fetching it from an allowed origin in this process's lifetime.
    pub token: String,
    pub config: Arc<Config>,
    pub runtime: RuntimeHandle,
    pub operation_logs: Option<Arc<operation_log::OperationLog>>,
    /// An authenticated browser request can trigger the same shutdown as a process signal.
    pub shutdown: Arc<tokio::sync::Notify>,
    /// The open `/api/events` streams, ended together on shutdown.
    pub streams: routes::events::SseStreams,
    /// The web app's files: the embedded build, or a test's own.
    pub web: routes::static_files::WebFiles,
}

impl AppState {
    pub fn new(config: Arc<Config>, runtime: RuntimeHandle) -> Self {
        Self {
            token: new_token(),
            config,
            runtime,
            operation_logs: None,
            shutdown: Arc::new(tokio::sync::Notify::new()),
            streams: routes::events::SseStreams::default(),
            web: routes::static_files::web_dist,
        }
    }
}

// Hand-written so the token can never reach a log line through `{:?}`.
impl fmt::Debug for AppState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppState")
            .field("token", &"<redacted>")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Node's `randomBytes(32).toString('hex')`.
fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The whole app: every route behind the guard.
pub fn app(state: AppState) -> Router {
    auth::protect(routes::router(), state)
}

#[cfg(test)]
mod bind_exit_code_tests {
    use std::io::ErrorKind;

    use super::{bind_exit_code, EXIT_PORT_FORBIDDEN, EXIT_PORT_IN_USE};

    /// A taken port and a port the system refuses each have their own exit code; any other bind
    /// failure has none, and exits as a plain failure.
    #[test]
    fn bind_failures_map_to_their_exit_codes() {
        assert_eq!(bind_exit_code(ErrorKind::AddrInUse), Some(EXIT_PORT_IN_USE));
        assert_eq!(
            bind_exit_code(ErrorKind::PermissionDenied),
            Some(EXIT_PORT_FORBIDDEN)
        );
        assert_eq!(bind_exit_code(ErrorKind::AddrNotAvailable), None);
    }
}

#[cfg(test)]
mod build_version_tests {
    use super::build_version;

    #[test]
    fn a_dev_build_shows_its_own_version_and_any_other_the_workspaces() {
        assert_eq!(build_version(Some("0.2.2-dev.14")), "0.2.2-dev.14");
        assert_eq!(build_version(Some("")), env!("CARGO_PKG_VERSION"));
        assert_eq!(build_version(None), env!("CARGO_PKG_VERSION"));
    }
}

#[cfg(test)]
mod dev_key_tests {
    use super::{catalog_under, dev_key};

    /// The repository variable holds base64 of the minisign text, as `tauri signer` prints it.
    #[test]
    fn only_a_dev_build_takes_the_dev_key() {
        use base64::Engine;
        let text = mochi_plugin_host::package::OFFICIAL_KEY;
        let key = base64::engine::general_purpose::STANDARD.encode(text);
        assert_eq!(dev_key("0.2.2-dev.31", Some(&key)).as_deref(), Some(text));
        assert_eq!(dev_key("0.2.2", Some(&key)), None);
        assert_eq!(dev_key("0.2.2-dev.31", None), None);
        for bad in ["", "not base64!", "bm90IGEga2V5"] {
            assert_eq!(dev_key("0.2.2-dev.31", Some(bad)), None, "{bad}");
        }
    }

    #[test]
    fn the_dev_catalog_is_beside_the_dev_update_manifest() {
        for file in ["plugins.json", "integrations.json"] {
            let url = Some(format!("https://feed.example/raw/dev/{file}"));
            for base in ["https://feed.example/raw", "https://feed.example/raw/"] {
                assert_eq!(catalog_under(Some(base), file), url);
            }
        }
        for bad in [None, Some(""), Some("http://feed.example/raw")] {
            assert_eq!(catalog_under(bad, "plugins.json"), None, "{bad:?}");
        }
    }
}
