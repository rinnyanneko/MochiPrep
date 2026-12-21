//! Reading updates from a fake Telegram.

use std::sync::Arc;
use std::time::Duration;

use mochi_integration_telegram::api::{Api, Base};
use mochi_integration_telegram::fake::{FakeTelegram, Reply, TOKEN};
use mochi_integration_telegram::poll::{run, Signal};
use serde_json::json;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

struct Reading {
    signals: mpsc::Receiver<Signal>,
    api: Arc<Api>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn read(fake: &FakeTelegram) -> Reading {
    let base = Base::fake(&fake.address()).unwrap();
    let api = Arc::new(Api::new(base, Zeroizing::new(TOKEN.into())).unwrap());
    let (out, signals) = mpsc::channel(16);
    let task = tokio::spawn(run(api.clone(), out));
    Reading { signals, api, task }
}

impl Reading {
    async fn next(&mut self) -> Signal {
        let next = tokio::time::timeout(Duration::from_secs(10), self.signals.recv());
        next.await
            .expect("a signal in time")
            .expect("still reading")
    }

    async fn update(&mut self) -> serde_json::Value {
        loop {
            match self.next().await {
                Signal::Update(update) => return update,
                Signal::Ready => {}
                other => panic!("{other:?}"),
            }
        }
    }
}

fn message(text: &str) -> serde_json::Value {
    json!({ "message_id": 1, "date": 0, "chat": { "id": 42, "type": "private" }, "from": { "id": 42 }, "text": text })
}

#[tokio::test]
async fn updates_are_read_in_order_and_confirmed() {
    let fake = FakeTelegram::start().await;
    let first = fake.update("message", message("a"));
    fake.update("message", message("b"));
    let mut reading = read(&fake);
    assert!(matches!(reading.next().await, Signal::Ready));
    assert_eq!(reading.update().await["message"]["text"], "a");
    assert_eq!(reading.update().await["message"]["text"], "b");
    let second = fake.request("getUpdates", 2).await.json();
    assert_eq!(second["offset"], first + 2);
    assert_eq!(fake.requests("getUpdates")[0].json()["offset"], 0);
}

#[tokio::test]
async fn a_lost_connection_is_retried() {
    let fake = FakeTelegram::start().await;
    fake.answer("getUpdates", Reply::Dropped);
    fake.update("message", message("a"));
    let mut reading = read(&fake);
    assert!(matches!(reading.next().await, Signal::Lost));
    assert!(matches!(reading.next().await, Signal::Ready));
    assert_eq!(reading.update().await["message"]["text"], "a");
}

#[tokio::test]
async fn a_refused_token_stops_and_says_so() {
    let fake = FakeTelegram::start().await;
    fake.state().token = "9:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into();
    let mut reading = read(&fake);
    match reading.next().await {
        Signal::Refused(text) => assert_eq!(text, "Telegram does not accept this bot token"),
        other => panic!("{other:?}"),
    }
    let ended = tokio::time::timeout(Duration::from_secs(10), reading.signals.recv());
    assert!(ended.await.unwrap().is_none());
    assert_eq!(fake.requests("getUpdates").len(), 1);
}

#[tokio::test]
async fn another_reader_is_reported_and_posting_goes_on() {
    let fake = FakeTelegram::start().await;
    fake.state().conflict = true;
    let mut reading = read(&fake);
    assert!(matches!(reading.next().await, Signal::Conflict));
    reading
        .api
        .send(&json!({ "chat_id": 42, "text": "still here" }))
        .await
        .unwrap();
    assert_eq!(fake.requests("sendMessage").len(), 1);
}

#[tokio::test]
async fn a_migrated_group_is_named() {
    let fake = FakeTelegram::start().await;
    let moved = json!({ "message_id": 1, "date": 0, "chat": { "id": -500, "type": "group" }, "migrate_to_chat_id": -1_000_000_500i64 });
    fake.update("message", moved);
    fake.update("message", message("after"));
    let mut reading = read(&fake);
    assert!(matches!(reading.next().await, Signal::Ready));
    match reading.next().await {
        Signal::Migrated { from, to } => {
            assert_eq!((from.as_str(), to.as_str()), ("-500", "-1000000500"))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(reading.update().await["message"]["text"], "after");
}

#[tokio::test]
async fn an_unreadable_update_is_skipped() {
    let fake = FakeTelegram::start().await;
    fake.update("message", json!("not a message"));
    let odd = fake.update("edited_message", message("edited"));
    fake.update("message", message("b"));
    let mut reading = read(&fake);
    assert_eq!(reading.update().await["message"]["text"], "b");
    let second = fake.request("getUpdates", 2).await.json();
    assert_eq!(second["offset"], odd + 2);
}

#[tokio::test]
async fn another_reader_after_a_lost_read_is_still_reported() {
    let fake = FakeTelegram::start().await;
    fake.answer("getUpdates", Reply::Dropped);
    fake.state().conflict = true;
    let mut reading = read(&fake);
    assert!(matches!(reading.next().await, Signal::Lost));
    assert!(matches!(reading.next().await, Signal::Conflict));
}
