//! The smallest integration plugin: it "posts" a notification by writing the card's title to its
//! log, which MochiPrep keeps with its own. It talks to no platform and answers no command.
//!
//! `log-integration --manifest` prints the static manifest `scripts/plugin-package.mjs` packs.

use std::collections::BTreeSet;
use std::sync::Mutex;

use mochi_plugin_protocol::integration::{
    Card, CardDelivery, ConfigField, ConnectionState, Destination, IntegrationError,
    IntegrationKind, IntegrationManifest, Scope, INTEGRATION_PROTOCOL_VERSION,
};
use mochi_plugin_sdk::integration::{serve_integration, Integration, Settings, StatusSender};
use tokio::io::{stdin, stdout, BufReader};

#[derive(Default)]
struct LogIntegration {
    chats: Mutex<Vec<String>>,
}

impl Integration for LogIntegration {
    const PROGRAM: &'static str = "log-integration";

    fn manifest() -> IntegrationManifest {
        IntegrationManifest {
            kind: IntegrationKind::Integration,
            id: "log-example".into(),
            name: "Log example".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: INTEGRATION_PROTOCOL_VERSION,
            config_fields: vec![ConfigField {
                name: "token".into(),
                label: "Token".into(),
                secret: true,
            }],
            domains: Vec::new(),
            scopes: BTreeSet::from([Scope::Notify]),
            executable_sha256: None,
            target: None,
        }
    }

    async fn configure(
        &self,
        settings: Settings,
        status: StatusSender,
    ) -> Result<(), IntegrationError> {
        // A real plugin connects to its platform with the token here, in a task of its own.
        *self.chats.lock().unwrap() = settings.chats;
        status.send(ConnectionState::Connected, None);
        Ok(())
    }

    /// One destination per allowed chat. A real plugin asks its platform for the chat's name.
    async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
        let chats = self.chats.lock().unwrap();
        Ok(chats
            .iter()
            .map(|id| Destination {
                id: id.clone(),
                name: format!("Log {id}"),
                private: false,
                deliveries: BTreeSet::from([CardDelivery::On, CardDelivery::Ping]),
            })
            .collect())
    }

    async fn deliver(
        &self,
        destination: String,
        _delivery: CardDelivery,
        users: Vec<String>,
        card: Card,
    ) -> Result<(), IntegrationError> {
        if !self.chats.lock().unwrap().contains(&destination) {
            return Err(IntegrationError::Invalid {
                text: "That chat is not allowed".into(),
            });
        }
        eprintln!("{destination}: {} (pings {})", card.title, users.len());
        Ok(())
    }

    async fn shutdown(&self) {}
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--manifest") {
        let manifest = serde_json::to_string_pretty(&LogIntegration::manifest());
        println!("{}", manifest.expect("a manifest is plain JSON"));
        return;
    }
    serve_integration(BufReader::new(stdin()), stdout(), LogIntegration::default()).await;
}
