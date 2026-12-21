//! The plugin over its JSON Lines, with a fake Telegram behind it.
#![allow(dead_code)] // Not every test file needs all of it.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_integration_telegram::fake::{FakeTelegram, TOKEN};
use mochi_integration_telegram::plugin::{Options, Telegram};
use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, CardField, ConnectionState, Destination, IntegrationError,
    IntegrationEvent, IntegrationRequest,
};
use mochi_plugin_protocol::messages::{Line, Outcome};
use mochi_plugin_sdk::integration::serve_integration;
use mochi_plugin_sdk::test_support::IntegrationPipe;
use serde_json::{json, Value};

pub const GROUP: &str = "-100500";

pub struct Plugin {
    pipe: IntegrationPipe,
    events: VecDeque<IntegrationEvent>,
    /// What came while a status was awaited.
    later: VecDeque<IntegrationEvent>,
    calls: u64,
    pub config: BTreeMap<String, String>,
}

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
        Plugin {
            pipe,
            events: VecDeque::new(),
            later: VecDeque::new(),
            calls: 0,
            config: BTreeMap::from([("token".into(), TOKEN.into())]),
        }
    }

    /// Started, configured for user 42 and the group, and connected.
    pub async fn connected(fake: &FakeTelegram) -> Self {
        let mut plugin = Plugin::start(options(fake));
        plugin.configure(&["42"], &[GROUP]).await;
        assert_eq!(plugin.until(ConnectionState::Connected).await, None);
        plugin
    }

    pub async fn call(&mut self, request: IntegrationRequest) -> Result<Value, IntegrationError> {
        let id = self.begin(request).await;
        self.end(id).await
    }

    /// Sends `request` without waiting for its answer; see [`Plugin::end`].
    pub async fn begin(&mut self, request: IntegrationRequest) -> u64 {
        self.calls += 1;
        let id = self.calls;
        self.pipe.send(id, request).await;
        id
    }

    /// The answer to the call `id`, keeping the events that come first.
    pub async fn end(&mut self, id: u64) -> Result<Value, IntegrationError> {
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
        let next = tokio::time::timeout(Duration::from_secs(10), self.pipe.next_line());
        match next.await.expect("an event in time").expect("an event") {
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
            match self.event().await {
                IntegrationEvent::Status {
                    state: said,
                    reason,
                } if said == state => {
                    return reason;
                }
                IntegrationEvent::Status { .. } => {}
                other => self.later.push_back(other),
            }
        }
    }

    /// The next event that is not a status.
    pub async fn relayed(&mut self) -> IntegrationEvent {
        if let Some(event) = self.later.pop_front() {
            return event;
        }
        loop {
            match self.event().await {
                IntegrationEvent::Status { .. } => {}
                other => return other,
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
