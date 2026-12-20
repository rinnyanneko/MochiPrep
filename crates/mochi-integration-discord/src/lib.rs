//! The Discord plugin: MochiPrep's notifications in Discord, and its commands from there.
//!
//! It decides nothing about a command. It says who typed what and where, and shows the answer;
//! MochiPrep holds the list of commands and checks the sender.

pub mod commands;
#[cfg(feature = "fake")]
pub mod fake;
pub mod gateway;
pub mod interactions;
pub mod message;
pub mod plugin;
pub mod rest;

use mochi_plugin_protocol::integration::IntegrationManifest;

/// What the plugin declares. The package is signed over the same file.
pub fn manifest() -> IntegrationManifest {
    serde_json::from_str(include_str!("../manifest.json"))
        .expect("the manifest is checked by a test")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_is_valid() {
        let manifest = manifest();
        assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
        let fields: Vec<_> = manifest
            .config_fields
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(fields, ["token", "private_answers", "timeframe"]);
        // Every text of a field is in every language.
        let mut texts = Vec::new();
        for field in &manifest.config_fields {
            texts.push(&field.label);
            texts.extend(&field.help);
            texts.extend(field.options.iter().map(|option| &option.label));
        }
        assert_eq!(manifest.translations.len(), 3);
        for (language, translations) in &manifest.translations {
            for text in &texts {
                assert!(translations.contains_key(*text), "{language}: {text}");
            }
            assert_eq!(translations.len(), texts.len(), "{language}");
        }
    }
}
