//! The plugin over its JSON Lines, with a fake Discord behind it.
#![allow(dead_code)] // Not every test file needs all of it.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use mochi_integration_discord::fake::{FakeDiscord, TOKEN};
use mochi_integration_discord::plugin::{Discord, Options};
use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, CardField, ConnectionState, Destination, IntegrationError,
    IntegrationEvent, IntegrationRequest,
};
use mochi_plugin_protocol::messages::{Line, Outcome};
use mochi_plugin_sdk::integration::serve_integration;
use mochi_plugin_sdk::test_support::IntegrationPipe;
use serde_json::{json, Value};

pub const SECRET: &str = "interaction-secret";

pub struct Plugin {
    pipe: IntegrationPipe,
    events: VecDeque<IntegrationEvent>,
    calls: u64,
    pub config: BTreeMap<String, String>,
}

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
        Plugin {
            pipe,
            events: VecDeque::new(),
            calls: 0,
            config: BTreeMap::from([("token".into(), TOKEN.into())]),
        }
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

    pub async fn call(&mut self, request: IntegrationRequest) -> Result<Value, IntegrationError> {
        self.calls += 1;
        let id = self.calls;
        self.pipe.send(id, request).await;
        loop {
            match self.pipe.next_line().await.expect("a reply") {
                Line::Reply(reply) => {
                    assert_eq!(reply.id, id);
                    return match reply.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Err(error) => Err(error),
                    };
                }
                Line::Event(event) => self.events.push_back(event),
            }
        }
    }

    pub async fn configure(&mut self, users: &[&str], chats: &[&str]) {
        self.configure_open(users, chats, &[]).await;
    }

    /// As [`Plugin::configure`], with `open` opened to everyone in `chats`.
    pub async fn configure_open(&mut self, users: &[&str], chats: &[&str], open: &[&str]) {
        let all = |ids: &[&str]| ids.iter().map(ToString::to_string).collect();
        let request = IntegrationRequest::Configure {
            config: self.config.clone(),
            users: all(users),
            chats: all(chats),
            open: all(open),
        };
        self.call(request).await.unwrap();
    }

    pub async fn event(&mut self) -> IntegrationEvent {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        match self.pipe.next_line().await.expect("an event") {
            Line::Event(event) => event,
            Line::Reply(reply) => panic!("an answer nobody asked for: {}", reply.id),
        }
    }

    /// The next event, which is a status.
    pub async fn status(&mut self) -> (ConnectionState, Option<String>) {
        match self.event().await {
            IntegrationEvent::Status { state, reason } => (state, reason),
            other => panic!("{other:?}"),
        }
    }

    /// The reason of the next status that is `state`, after any others.
    pub async fn until(&mut self, state: ConnectionState) -> Option<String> {
        loop {
            let (said, reason) = self.status().await;
            if said == state {
                return reason;
            }
        }
    }

    pub async fn places(&mut self) -> Vec<Destination> {
        let places = self.call(IntegrationRequest::Destinations).await.unwrap();
        serde_json::from_value(places).unwrap()
    }

    pub async fn deliver(
        &mut self,
        destination: &str,
        delivery: CardDelivery,
        users: &[&str],
    ) -> Result<Value, IntegrationError> {
        self.call(IntegrationRequest::Deliver {
            destination: destination.into(),
            delivery,
            users: users.iter().map(ToString::to_string).collect(),
            card: card(),
        })
        .await
    }

    pub async fn respond(&mut self, id: &str, answer: Answer) -> Result<Value, IntegrationError> {
        let interaction = id.into();
        self.call(IntegrationRequest::Respond {
            interaction,
            answer,
        })
        .await
    }

    /// Ends the plugin. Every line it wrote.
    pub async fn finish(self) -> Vec<String> {
        self.pipe.finish().await
    }
}

pub fn card() -> Card {
    Card {
        color: 1,
        mark: "!".into(),
        title: "Agent paused".into(),
        fields: vec![CardField {
            name: "Agent".into(),
            value: "grid_1".into(),
        }],
        note: None,
        at_ms: 0,
        buttons: Vec::new(),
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
