//! The whole way from Telegram to an account and back: the core, the Telegram plugin run in this
//! process, and a fake Telegram behind it. The accounts are paper ones on live prices.

use std::sync::Arc;
use std::time::Duration;

use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{DataSource, OrderRequest};
use mochi_integration_telegram::commands::definitions;
use mochi_integration_telegram::fake::{FakeTelegram, Request, TOKEN};
use mochi_integration_telegram::plugin::{Options, Telegram};
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_host::IntegrationSource;
use mochi_plugin_sdk::integration::serve_integration;
use mochi_server::config::config_from;
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

#[path = "support/exchange_harness.rs"]
mod exchange_harness;
use exchange_harness::{add_agent, cycle, decision, send, wall_clock, Model, OkxFeed, HOST};

/// The owner, and their private chat with the bot.
const OWNER: i64 = 42;
const GROUP: &str = "-100500";

struct World {
    state: AppState,
    fake: Arc<FakeTelegram>,
    /// The paper account `Main`.
    main: String,
    model: Arc<Model>,
    _dir: TempDir,
}

/// The Telegram plugin installed, approved and connected, for user 42 and the group.
async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let fake = Arc::new(FakeTelegram::start().await);
    let model = Arc::new(Model::answering(
        decision("BTCUSDT", "HOLD", None, None).to_string(),
    ));
    let db = mochi_store::open_database(&dir.path().join("state.sqlite")).unwrap();
    let mut options = RuntimeOptions::new(db);
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.path().join("plugins"));
    options.official_key = Some(official.public_key_text());
    options.live = Arc::new(OkxFeed);
    let asked = model.clone();
    options.provider_factory = Some(Arc::new(move |_, _| Ok(asked.clone())));
    let address = fake.address().trim_start_matches("http://").to_string();
    let source = IntegrationSource::InProcess(Arc::new(move |input, output| {
        let plugin = Telegram::new(Options::fake(&address).unwrap());
        let input = tokio::io::BufReader::new(input);
        Box::pin(serve_integration(input, output, plugin))
    }));
    options
        .integration_sources
        .insert("telegram".into(), source);
    let mut config = config_from(|_| None);
    config.data_dir = ".".into();
    let runtime = RuntimeHandle::start(options).unwrap();
    let main = runtime.call(|r| {
        let args = CreateAccountArgs {
            name: "Main".into(),
            source: DataSource::Live,
            market_exchange: None,
            initial_balance: None,
            is_demo: None,
            config: None,
        };
        r.engine_mut().create_account(args).unwrap().id
    });
    let main = main.await.unwrap();
    let world = World {
        state: AppState::new(Arc::new(config), runtime),
        fake,
        main,
        model,
        _dir: dir,
    };
    world.set_up(&official).await;
    world
}

/// Now, as Telegram dates a message: in seconds, rounded up, so it is never before the core began.
fn seconds() -> i64 {
    (wall_clock() + 999) / 1000
}

/// Waits until `done`, or fails with `what`.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done().await {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// What the bot said: messages and photos, oldest first.
fn answers(fake: &FakeTelegram) -> Vec<Request> {
    let state = fake.state();
    let said = state
        .requests
        .iter()
        .filter(|r| r.method == "sendMessage" || r.method == "sendPhoto");
    said.cloned().collect()
}

/// A message's or photo's text, and what its buttons send.
fn shown(answer: &Request) -> (String, Vec<String>) {
    let (text, keyboard) = if answer.method == "sendPhoto" {
        let parts = answer.parts();
        let part = |name: &str| {
            let part = parts.iter().find(|p| p.name == name);
            part.map(|p| String::from_utf8_lossy(&p.body).into_owned())
        };
        let keyboard = part("reply_markup").map(|k| serde_json::from_str(&k).unwrap());
        (
            part("caption").unwrap_or_default(),
            keyboard.unwrap_or(Value::Null),
        )
    } else {
        let body = answer.json();
        (
            body["text"].as_str().unwrap().to_string(),
            body["reply_markup"].clone(),
        )
    };
    let buttons = keyboard["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().unwrap().clone())
        .map(|button| button["callback_data"].as_str().unwrap().to_string())
        .collect();
    (text, buttons)
}

impl World {
    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = send(&self.state, method, path, body).await;
        assert_eq!(status, 200, "{method} {path}: {answer}");
        answer
    }

    async fn set_up(&self, official: &TestKey) {
        let manifest = serde_json::to_string(&mochi_integration_telegram::manifest()).unwrap();
        let package = package_bytes(official, &manifest, b"not a program", TARGET);
        let request = axum::http::Request::post("/api/integrations/upload")
            .header("host", HOST)
            .header("authorization", format!("Bearer {}", self.state.token))
            .header("content-type", "application/octet-stream")
            .body(axum::body::Body::from(package))
            .unwrap();
        let response = app(self.state.clone()).oneshot(request).await.unwrap();
        let body = http_body_util::BodyExt::collect(response.into_body());
        let body: Value = serde_json::from_slice(&body.await.unwrap().to_bytes()).unwrap();
        let approval = json!({ "token": body["pending"]["token"], "confirmation": "" });
        let approved = self
            .ok("POST", "/api/integrations/approve", Some(approval))
            .await;
        let access = json!({
            "publisherKey": approved["installed"]["publisherKey"],
            "users": [{ "id": OWNER.to_string(), "label": "Me", "ping": true }],
            "chats": [{ "id": GROUP, "label": "Traders" }]
        });
        self.ok("PUT", "/api/integrations/telegram/access", Some(access))
            .await;
        let config = json!({
            "publisherKey": approved["installed"]["publisherKey"],
            "values": { "token": TOKEN }
        });
        self.ok("PUT", "/api/integrations/telegram/config", Some(config))
            .await;
        self.connected().await;
    }

    async fn connected(&self) {
        until("connected, with its places known", async || {
            let list = self.ok("GET", "/api/integrations", None).await;
            let plugin = &list["installed"][0];
            plugin["connection"]["state"] == "connected"
                && plugin["destinations"].as_array().unwrap().len() == 2
        })
        .await;
    }

    /// Waits for the bot's `count`th answer.
    async fn answer(&self, count: usize) -> Request {
        self.fake
            .until(&format!("answer {count}"), |state| {
                let mut said = state
                    .requests
                    .iter()
                    .filter(|r| r.method == "sendMessage" || r.method == "sendPhoto");
                said.nth(count - 1).cloned()
            })
            .await
    }

    /// The owner writes `text` to the bot privately; what it answers.
    async fn command(&self, text: &str) -> (String, Vec<String>) {
        let next = answers(&self.fake).len() + 1;
        let message = json!({
            "message_id": 7, "date": seconds(),
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false, "first_name": "Ann" },
            "text": text,
        });
        self.fake.update("message", message);
        shown(&self.answer(next).await)
    }

    /// The owner presses the button that sends `value`; what the bot answers.
    async fn press(&self, value: &str) -> (String, Vec<String>) {
        let next = answers(&self.fake).len() + 1;
        let press = json!({
            "id": format!("q{next}"),
            "from": { "id": OWNER, "is_bot": false, "first_name": "Ann" },
            "message": { "message_id": 9, "date": seconds(), "chat": { "id": OWNER, "type": "private" } },
            "chat_instance": "1",
            "data": value,
        });
        self.fake.update("callback_query", press);
        shown(&self.answer(next).await)
    }

    async fn positions(&self) -> usize {
        let path = format!("/api/accounts/{}/positions", self.main);
        self.ok("GET", &path, None).await.as_array().unwrap().len()
    }
}

#[tokio::test]
async fn a_position_is_closed_from_telegram() {
    let w = world().await;
    let order: OrderRequest = serde_json::from_value(json!({
        "accountId": w.main, "clientOrderId": uuid::Uuid::new_v4().to_string(),
        "symbol": "BTCUSDT", "side": "BUY", "type": "MARKET", "quantity": "0.01",
        "leverage": 3, "stopLoss": "60000",
    }))
    .unwrap();
    let engine = w.state.runtime.execution(&w.main).await.unwrap();
    engine.place_order(order).await.unwrap();
    assert_eq!(w.positions().await, 1);

    let (question, values) = w.command("/close Main btc").await;
    assert!(question.contains("Close this position?"), "{question}");
    assert_eq!(values.len(), 2);
    assert!(values[0].starts_with("confirm:") && values[1].starts_with("cancel:"));
    assert_eq!(w.positions().await, 1);

    let (done, _) = w.press(&values[0]).await;
    assert!(done.contains("Position closed"), "{done}");
    assert_eq!(w.positions().await, 0);
    let (again, _) = w.press(&values[0]).await;
    assert!(again.contains("This button was used"), "{again}");
    assert_eq!(answers(&w.fake).len(), 3);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn every_telegram_command_is_one_the_core_knows() {
    let w = world().await;
    add_agent(&w.state.runtime, &w.main, &["BTCUSDT"], "SIGNAL").await;
    let (help, _) = w.command("/help").await;
    let (_, commands) = definitions().remove(0);
    for command in commands.as_array().unwrap() {
        let name = command["command"].as_str().unwrap();
        assert!(name == "help" || help.contains(name), "{name}: {help}");
        let args = match name {
            "positions" | "trades" => "Main",
            "agent" | "pause" | "start" | "resume" => "agent",
            "chart" => "BTC",
            "disarm" => "Main",
            "dismiss" | "execute" => "aaaaaa",
            "close" => "Main BTC",
            "tell" => "agent hello",
            "mode" => "agent signal",
            _ => "",
        };
        let (said, _) = w.command(&format!("/{name} {args}")).await;
        for wrong in ["There is no such command", "Type it like this", "Too many"] {
            assert!(!said.contains(wrong), "{name}: {said}");
        }
    }
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_command_telegram_sends_twice_runs_once() {
    let w = world().await;
    let update = json!({ "update_id": 500, "message": {
        "message_id": 7, "date": seconds(),
        "chat": { "id": OWNER, "type": "private" },
        "from": { "id": OWNER, "is_bot": false, "first_name": "Ann" },
        "text": "/stop_all",
    }});
    w.fake.push(update.clone());
    w.answer(1).await;
    // The plugin restarts before Telegram learned the update was read, and gets it again.
    w.ok(
        "PUT",
        "/api/integrations/telegram/enabled",
        Some(json!({ "enabled": false })),
    )
    .await;
    w.ok(
        "PUT",
        "/api/integrations/telegram/enabled",
        Some(json!({ "enabled": true })),
    )
    .await;
    w.fake.push(update);
    w.connected().await;
    let (status, _) = w.command("/status").await;
    assert!(status.contains("Status"), "{status}");
    let said = answers(&w.fake);
    assert_eq!(
        said.len(),
        2,
        "{:?}",
        said.iter().map(|r| shown(r).0).collect::<Vec<_>>()
    );
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_new_suggestion_can_be_executed_from_telegram() {
    let w = world().await;
    let rt = &w.state.runtime;
    add_agent(rt, &w.main, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    w.model.answer(long);
    let mut routing = w.ok("GET", "/api/settings/notifications", None).await["routing"].clone();
    routing["signalNew"] = json!({
        "desktop": "off", "discord": "off",
        "plugins": { "telegram/dm:42": "ping" }
    });
    w.ok("PUT", "/api/settings/notifications/routing", Some(routing))
        .await;
    cycle(rt).await;
    let card = w.answer(1).await;
    assert_eq!(card.json()["chat_id"], OWNER);
    assert_eq!(card.json()["disable_notification"], false);
    let (_, buttons) = shown(&card);
    let execute = buttons[0].clone();
    assert!(execute.starts_with("execute:"), "{buttons:?}");

    let (_, question) = w.press(&execute).await;
    assert_eq!(w.positions().await, 0);
    w.press(&question[0]).await;
    assert_eq!(w.positions().await, 1);
    w.state.runtime.shutdown().await;
}
