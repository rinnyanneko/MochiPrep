//! The plugin over its JSON Lines, with a fake Telegram behind it.
#![allow(dead_code)] // Not every test file needs all of it.

use std::ops::{Deref, DerefMut};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_integration_telegram::fake::{FakeTelegram, TOKEN};
use mochi_integration_telegram::plugin::{Options, Telegram};
use mochi_plugin_protocol::integration::ConnectionState;
use mochi_plugin_sdk::integration::serve_integration;
#[allow(unused_imports)] // As above.
pub use mochi_plugin_sdk::test_support::notice as card;
use mochi_plugin_sdk::test_support::{IntegrationDriver, IntegrationPipe};
use serde_json::{json, Value};

pub const GROUP: &str = "-100500";

/// The plugin, driven as MochiPrep would.
pub struct Plugin(IntegrationDriver);

pub fn options(fake: &FakeTelegram) -> Options {
    let address = fake.address();
    Options {
        check: Duration::from_millis(50),
        ..Options::fake(address.trim_start_matches("http://")).unwrap()
    }
}

impl Plugin {
    pub fn start(options: Options) -> Self {
        let pipe = IntegrationPipe::start(|input, output| {
            serve_integration(input, output, Telegram::new(options))
        });
        Plugin(IntegrationDriver::new(pipe, TOKEN))
    }

    /// Started, configured for user 42 and the group, and connected.
    pub async fn connected(fake: &FakeTelegram) -> Self {
        let mut plugin = Plugin::start(options(fake));
        plugin.configure(&["42"], &[GROUP]).await;
        assert_eq!(plugin.until(ConnectionState::Connected).await, None);
        plugin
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

pub fn now_s() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(now.as_secs()).unwrap()
}

/// A message `text` from `user` in `chat`: private when they are the same.
pub fn message(user: i64, chat: i64, text: &str) -> Value {
    let kind = if user == chat {
        "private"
    } else {
        "supergroup"
    };
    json!({
        "message_id": 7,
        "date": now_s(),
        "chat": { "id": chat, "type": kind, "title": "Traders" },
        "from": { "id": user, "is_bot": false, "first_name": format!("User{user}") },
        "text": text,
    })
}

/// A press of `data` by `user` on a card in `chat`.
pub fn press(id: &str, user: i64, chat: i64, data: &str) -> Value {
    let kind = if user == chat {
        "private"
    } else {
        "supergroup"
    };
    json!({
        "id": id,
        "from": { "id": user, "is_bot": false, "first_name": format!("User{user}") },
        "message": { "message_id": 9, "date": now_s(), "chat": { "id": chat, "type": kind } },
        "chat_instance": "1",
        "data": data,
    })
}
