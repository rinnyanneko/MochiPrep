//! The plugin over its JSON Lines, with a fake Discord behind it.
#![allow(dead_code)] // Not every test file needs all of it.

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use mochi_integration_discord::fake::{FakeDiscord, TOKEN};
use mochi_integration_discord::plugin::{Discord, Options};
use mochi_plugin_protocol::integration::{ConnectionState, IntegrationRequest};
use mochi_plugin_sdk::integration::serve_integration;
#[allow(unused_imports)] // As above.
pub use mochi_plugin_sdk::test_support::notice as card;
use mochi_plugin_sdk::test_support::{IntegrationDriver, IntegrationPipe};
use serde_json::{json, Value};

pub const SECRET: &str = "interaction-secret";

/// The plugin, driven as MochiPrep would.
pub struct Plugin(IntegrationDriver);

pub fn options(fake: &FakeDiscord) -> Options {
    let address = fake.rest();
    let address = address
        .trim_start_matches("http://")
        .trim_end_matches("/api/v10");
    Options {
        check: Duration::from_millis(50),
        suggest_wait: Duration::from_millis(300),
        ..Options::fake(address).unwrap()
    }
}

impl Plugin {
    pub fn start(options: Options) -> Self {
        let pipe = IntegrationPipe::start(|input, output| {
            serve_integration(input, output, Discord::new(options))
        });
        Plugin(IntegrationDriver::new(pipe, TOKEN))
    }

    /// Started by a core that can suggest, configured as [`Plugin::connected`] is.
    pub async fn suggesting(fake: &FakeDiscord) -> Self {
        let mut plugin = Plugin::start(options(fake));
        let hello = IntegrationRequest::Hello {
            protocol_version: 1,
            features: vec!["suggest".into()],
        };
        plugin.call(hello).await.unwrap();
        plugin.configure(&["42"], &["500"]).await;
        assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
        plugin
    }

    /// Started, configured for user 42 and channel 500, and connected.
    pub async fn connected(fake: &FakeDiscord) -> Self {
        let mut plugin = Plugin::start(options(fake));
        plugin.configure(&["42"], &["500"]).await;
        assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
        plugin
    }

    /// As the driver's, but nothing except statuses may come first.
    pub async fn until(&mut self, state: ConnectionState) -> Option<String> {
        loop {
            let (said, reason) = self.status().await;
            if said == state {
                return reason;
            }
        }
    }

    /// Ends the plugin. Every line it wrote.
    pub async fn finish(self) -> Vec<String> {
        self.0.finish().await
    }
}

impl Deref for Plugin {
    type Target = IntegrationDriver;

    fn deref(&self) -> &IntegrationDriver {
        &self.0
    }
}

impl DerefMut for Plugin {
    fn deref_mut(&mut self) -> &mut IntegrationDriver {
        &mut self.0
    }
}

/// `/agent momo` from user 42 in channel 500, with `over` on top.
pub fn command(id: &str, over: Value) -> Value {
    let option = json!({ "name": "agent", "type": 3, "value": "momo" });
    let mut raw = json!({
        "id": id,
        "type": 2,
        "token": SECRET,
        "channel_id": "500",
        "guild_id": "1",
        "context": 0,
        "locale": "en-US",
        "member": { "user": { "id": "42" } },
        "data": { "type": 1, "name": "agent", "options": [option] }
    });
    let over = over.as_object().unwrap().clone();
    raw.as_object_mut().unwrap().extend(over);
    raw
}
