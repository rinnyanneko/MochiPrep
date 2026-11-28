//! The exchange plugins the runtime reaches exchanges through: one [`Supervisor`] per installed
//! and approved plugin, started the first time something needs it. Trading sessions and the OKX
//! market feed of one exchange share its plugin process.
//!
//! Which plugins run comes from the owner's records (`exchange_plugins`) and the files under the
//! plugins folder, both read once when the runtime starts. A plugin's key comes from its record,
//! never from the files, and its files are checked again before every start.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use mochi_domain::ExchangeId;
use mochi_plugin_host::{
    InstalledPlugin, InstalledTrust, Installer, PluginSource, PluginState, Redact, RestartPolicy,
    Supervisor,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_store::PluginRecord;

use super::redact::redact_secrets;
use crate::error::ApiError;

/// How texts name an exchange: OKX is spelled as its owner does, any other by its id.
pub fn display_name(exchange: &ExchangeId) -> String {
    if *exchange == ExchangeId::okx() {
        "OKX".to_string()
    } else {
        exchange.as_str().to_ascii_uppercase()
    }
}

/// What an exchange without its plugin says.
pub fn needs_plugin(exchange: &ExchangeId) -> String {
    format!(
        "Needs the {} plugin. Install it in Settings > Exchanges.",
        display_name(exchange)
    )
}

/// One exchange's plugin, as the owner would be shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    /// No installed and approved plugin for this exchange.
    NotInstalled,
    /// Installed, but its files did not pass their check.
    Invalid {
        problem: String,
    },
    Stopped,
    Starting,
    Running,
    /// Stopped too often; not restarted until the owner retries.
    Crashed {
        problem: String,
    },
}

impl From<PluginState> for PluginStatus {
    fn from(state: PluginState) -> Self {
        match state {
            PluginState::Stopped => PluginStatus::Stopped,
            PluginState::Starting => PluginStatus::Starting,
            PluginState::Running => PluginStatus::Running,
            PluginState::Crashed { text } => PluginStatus::Crashed { problem: text },
            PluginState::Invalid { text } => PluginStatus::Invalid { problem: text },
        }
    }
}

/// One recorded plugin, read from its files under the record's trust.
fn load(installer: &Arc<Installer>, record: &PluginRecord, files: &InstalledPlugin) -> Slot {
    if files.version != record.version {
        return Slot::Invalid(format!(
            "Version {} is installed, but {} was approved",
            files.version, record.version
        ));
    }
    let trust = if record.official {
        InstalledTrust::Official
    } else {
        InstalledTrust::Publisher(record.publisher_key.clone())
    };
    match installer.verified_manifest(files, trust.as_trust()) {
        Ok(manifest) => Slot::Ready(Box::new(Plugin {
            source: PluginSource::Installed {
                installer: installer.clone(),
                id: record.id.clone(),
                version: record.version.clone(),
                trust,
                manifest: Box::new(manifest.clone()),
            },
            manifest,
            supervisor: OnceLock::new(),
        })),
        Err(error) => Slot::Invalid(error.to_string()),
    }
}

struct Plugin {
    /// The signed manifest, checked when the runtime started; a start whose files carry another
    /// is refused.
    manifest: Manifest,
    source: PluginSource,
    supervisor: OnceLock<Arc<Supervisor>>,
}

enum Slot {
    Ready(Box<Plugin>),
    /// Its files failed their check when the runtime started, for this reason.
    Invalid(String),
}

pub struct ExchangePlugins {
    plugins: HashMap<ExchangeId, Slot>,
    redact: Redact,
}

impl ExchangePlugins {
    /// The plugins the owner installed and approved under `installer`. Each manifest's
    /// signature is checked under the record's key now; the executable is hashed only before
    /// each start, off the async workers. One that fails is kept as invalid, with the reason,
    /// and never started.
    pub fn new(installer: Option<Arc<Installer>>, records: &[PluginRecord]) -> Self {
        let mut plugins = HashMap::new();
        if let Some(installer) = installer {
            let installed = installer.installed();
            for record in records {
                if !record.enabled || record.needs_approval() {
                    continue;
                }
                let (Some(exchange), Some(files)) = (
                    ExchangeId::new(&record.id),
                    installed.iter().rfind(|plugin| plugin.id == record.id),
                ) else {
                    continue;
                };
                let slot = load(&installer, record, files);
                plugins.insert(exchange, slot);
            }
        }
        ExchangePlugins {
            plugins,
            // The link masks each session's credentials itself; this catches key shapes.
            redact: Arc::new(|text: &str| redact_secrets(text, std::iter::empty::<&str>())),
        }
    }

    /// A test's plugin for `exchange`, run in this process with `manifest` as its signed one.
    #[cfg(feature = "test-seams")]
    pub fn set_override(&mut self, exchange: ExchangeId, source: PluginSource, manifest: Manifest) {
        let plugin = Plugin {
            manifest,
            source,
            supervisor: OnceLock::new(),
        };
        self.plugins.insert(exchange, Slot::Ready(Box::new(plugin)));
    }

    /// The plugin to trade `exchange` through, with its manifest. Nothing is started yet.
    pub fn venue(&self, exchange: &ExchangeId) -> Result<(Arc<Supervisor>, Manifest), ApiError> {
        match self.plugins.get(exchange) {
            None => Err(ApiError::bad_request(needs_plugin(exchange))),
            Some(Slot::Invalid(problem)) => Err(ApiError::bad_request(format!(
                "The {} plugin cannot start: {problem}",
                display_name(exchange)
            ))),
            Some(Slot::Ready(plugin)) => {
                let supervisor = plugin.supervisor.get_or_init(|| {
                    Arc::new(Supervisor::new(
                        plugin.source.clone(),
                        self.redact.clone(),
                        RestartPolicy::default(),
                    ))
                });
                Ok((supervisor.clone(), plugin.manifest.clone()))
            }
        }
    }

    /// The manifest of `exchange`'s plugin, when one can run.
    pub fn manifest(&self, exchange: &ExchangeId) -> Option<&Manifest> {
        match self.plugins.get(exchange)? {
            Slot::Ready(plugin) => Some(&plugin.manifest),
            Slot::Invalid(_) => None,
        }
    }

    pub fn state(&self, exchange: &ExchangeId) -> PluginStatus {
        match self.plugins.get(exchange) {
            None => PluginStatus::NotInstalled,
            Some(Slot::Invalid(problem)) => PluginStatus::Invalid {
                problem: problem.clone(),
            },
            Some(Slot::Ready(plugin)) => plugin
                .supervisor
                .get()
                .map_or(PluginStatus::Stopped, |supervisor| {
                    supervisor.state().into()
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_plugin_names_okx_and_others() {
        assert_eq!(
            needs_plugin(&ExchangeId::okx()),
            "Needs the OKX plugin. Install it in Settings > Exchanges."
        );
        assert_eq!(
            needs_plugin(&ExchangeId::new("bybit").unwrap()),
            "Needs the BYBIT plugin. Install it in Settings > Exchanges."
        );
    }

    #[test]
    fn nothing_installed_is_not_installed() {
        let plugins = ExchangePlugins::new(None, &[]);
        assert_eq!(
            plugins.state(&ExchangeId::okx()),
            PluginStatus::NotInstalled
        );
        let error = plugins.venue(&ExchangeId::okx()).err().unwrap();
        assert_eq!(
            error.message(),
            "Needs the OKX plugin. Install it in Settings > Exchanges."
        );
        assert!(plugins.manifest(&ExchangeId::okx()).is_none());
    }
}
