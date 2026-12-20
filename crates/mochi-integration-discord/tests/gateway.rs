//! The gateway connection against a fake Discord on loopback.
#![cfg(feature = "fake")]

use std::time::Duration;

use mochi_integration_discord::fake::{FakeDiscord, TOKEN};
use mochi_integration_discord::gateway::{run, GatewayAddress, Signal, BAD_TOKEN};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

struct Gateway {
    signals: mpsc::Receiver<Signal>,
    task: JoinHandle<()>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Gateway {
    fn connect(fake: &FakeDiscord, token: &str) -> Self {
        let (out, signals) = mpsc::channel(16);
        let address = GatewayAddress::fake(&fake.gateway()).unwrap();
        let task = tokio::spawn(run(address, Zeroizing::new(token.into()), out));
        Gateway { signals, task }
    }

    async fn next(&mut self) -> Option<Signal> {
        let next = self.signals.recv();
        let waited = tokio::time::timeout(Duration::from_secs(10), next).await;
        waited.expect("a signal within the wait")
    }

    async fn ready(&mut self) {
        assert!(matches!(self.next().await, Some(Signal::Ready)));
    }

    async fn lost(&mut self) {
        assert!(matches!(self.next().await, Some(Signal::Lost)));
    }

    async fn interaction(&mut self) -> Value {
        match self.next().await {
            Some(Signal::Interaction(data)) => data,
            _ => panic!("not an interaction"),
        }
    }
}

#[tokio::test]
async fn it_identifies_and_reports_ready() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    let (_, identify) = fake.op(2, 1).await;
    assert_eq!(identify["d"]["intents"], 0);
    assert_eq!(identify["d"]["token"], TOKEN);
    assert_eq!(identify["d"]["properties"]["browser"], "mochiprep");
    assert_eq!(fake.state().connections, ["/gateway?v=10&encoding=json"]);
    fake.dispatch("INTERACTION_CREATE", json!({ "id": "1" }));
    assert_eq!(gateway.interaction().await, json!({ "id": "1" }));
}

#[tokio::test]
async fn it_beats_and_answers_a_request_to_beat() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    // Its own first beat is up to 40 seconds away, so this one is the answer.
    fake.say(json!({ "op": 1 }));
    let (_, beat) = fake.op(1, 1).await;
    assert_eq!(beat["d"], 1);

    let fake = FakeDiscord::start().await;
    fake.state().heartbeat_ms = 20;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    fake.op(1, 4).await;
    assert_eq!(fake.state().connections.len(), 1);
}

#[tokio::test]
async fn a_silent_connection_is_replaced() {
    let fake = FakeDiscord::start().await;
    {
        let mut state = fake.state();
        state.heartbeat_ms = 50;
        state.deaf = true;
    }
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    gateway.lost().await;
    fake.state().deaf = false;
    let (connection, resume) = fake.op(6, 1).await;
    assert_eq!(connection, 1);
    assert_eq!(resume["d"]["seq"], 1);
}

#[tokio::test]
async fn a_lost_connection_resumes() {
    for lose in [
        (|fake| fake.drop_socket()) as fn(&FakeDiscord),
        |fake| fake.close(4000),
        |fake| fake.say(json!({ "op": 7 })),
        |fake| fake.say(json!({ "op": 9, "d": true })),
    ] {
        let fake = FakeDiscord::start().await;
        let mut gateway = Gateway::connect(&fake, TOKEN);
        gateway.ready().await;
        fake.dispatch("INTERACTION_CREATE", json!({}));
        gateway.interaction().await;
        lose(&fake);
        gateway.lost().await;
        gateway.ready().await;
        let (_, resume) = fake.op(6, 1).await;
        let expected = json!({ "token": TOKEN, "session_id": "session-1", "seq": 2 });
        assert_eq!(resume["d"], expected);
        assert_eq!(fake.state().connections[1], "/resume?v=10&encoding=json");
    }
}

#[tokio::test]
async fn an_invalid_session_identifies_again() {
    for forget in [
        (|fake| fake.say(json!({ "op": 9, "d": false }))) as fn(&FakeDiscord),
        |fake| fake.close(4009),
    ] {
        let fake = FakeDiscord::start().await;
        let mut gateway = Gateway::connect(&fake, TOKEN);
        gateway.ready().await;
        forget(&fake);
        gateway.lost().await;
        gateway.ready().await;
        let state = fake.state();
        let ops: Vec<_> = state
            .received
            .iter()
            .map(|(_, m)| m["op"].clone())
            .collect();
        assert_eq!(ops, [2, 2]);
        assert_eq!(state.connections[1], "/gateway?v=10&encoding=json");
    }
}

#[tokio::test]
async fn a_session_that_cannot_be_resumed_is_given_up() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    fake.state().close_next = [4000, 4000, 4000].into();
    fake.drop_socket();
    for _ in 0..4 {
        gateway.lost().await;
    }
    gateway.ready().await;
    let state = fake.state();
    let ops: Vec<_> = state
        .received
        .iter()
        .map(|(_, m)| m["op"].clone())
        .collect();
    assert_eq!(ops, [2, 6, 6, 6, 2]);
}

#[tokio::test]
async fn a_refused_token_stops_and_says_so() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, "another-token");
    assert!(matches!(
        gateway.next().await,
        Some(Signal::Refused(BAD_TOKEN))
    ));
    // The channel closes because `run` ended, so there is no other connection to come.
    assert!(gateway.next().await.is_none());
    assert_eq!(fake.state().connections.len(), 1);
}

#[tokio::test]
async fn an_unreadable_message_is_skipped() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    for odd in [
        "{",
        "[]",
        "7",
        r#"{"op":"0"}"#,
        r#"{"op":0}"#,
        r#"{"op":0,"t":"NEW","s":9}"#,
    ] {
        fake.say(odd);
    }
    fake.dispatch("INTERACTION_CREATE", json!({ "id": "1" }));
    assert_eq!(gateway.interaction().await["id"], "1");
}

#[tokio::test]
async fn it_hangs_up_when_dropped() {
    let fake = FakeDiscord::start().await;
    let mut gateway = Gateway::connect(&fake, TOKEN);
    gateway.ready().await;
    drop(gateway);
    fake.until("the end", |state| (state.ended == 1).then_some(()))
        .await;
}
