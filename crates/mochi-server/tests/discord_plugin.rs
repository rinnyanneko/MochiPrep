//! The whole way from Discord to an account and back: the core, the Discord plugin run in this
//! process, and a fake Discord behind it. The accounts are paper ones on live prices.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mochi_core::paper::CreateAccountArgs;
use mochi_domain::{DataSource, OrderRequest};
use mochi_integration_discord::commands::definitions;
use mochi_integration_discord::fake::{FakeDiscord, TOKEN};
use mochi_integration_discord::plugin::{Discord, Options};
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

/// The first moment of Discord's ids, in Unix milliseconds.
const DISCORD_EPOCH: i64 = 1_420_070_400_000;
const SECRET: &str = "interaction-secret";

struct World {
    state: AppState,
    fake: Arc<FakeDiscord>,
    /// The paper account `Main`.
    main: String,
    model: Arc<Model>,
    asked: AtomicU64,
    _dir: TempDir,
}

/// The Discord plugin installed, approved and connected, for user 42 and channel 500.
async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let fake = Arc::new(FakeDiscord::start().await);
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
    let address = fake.rest();
    let address = address
        .trim_start_matches("http://")
        .trim_end_matches("/api/v10")
        .to_string();
    let source = IntegrationSource::InProcess(Arc::new(move |input, output| {
        let plugin = Discord::new(Options::fake(&address).unwrap());
        let input = tokio::io::BufReader::new(input);
        Box::pin(serve_integration(input, output, plugin))
    }));
    options.integration_sources.insert("discord".into(), source);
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
        asked: AtomicU64::new(0),
        _dir: dir,
    };
    world.set_up(&official).await;
    world
}

/// Waits until `done`, or fails with `what`.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done().await {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl World {
    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = send(&self.state, method, path, body).await;
        assert_eq!(status, 200, "{method} {path}: {answer}");
        answer
    }

    async fn set_up(&self, official: &TestKey) {
        let manifest = serde_json::to_string(&mochi_integration_discord::manifest()).unwrap();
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
            "users": [{ "id": "42", "label": "Me", "ping": true }],
            "chats": [{ "id": "500", "label": "Alerts" }]
        });
        self.ok("PUT", "/api/integrations/discord/access", Some(access))
            .await;
        let config = json!({
            "publisherKey": approved["installed"]["publisherKey"],
            "values": { "token": TOKEN }
        });
        self.ok("PUT", "/api/integrations/discord/config", Some(config))
            .await;
        until("connected, with its places known", async || {
            let list = self.ok("GET", "/api/integrations", None).await;
            let plugin = &list["installed"][0];
            plugin["connection"]["state"] == "connected"
                && plugin["destinations"].as_array().unwrap().len() == 2
        })
        .await;
    }

    /// Someone does something in channel 500, as `over` says. What the answer shows, which is the
    /// JSON part when it has a picture.
    async fn interact(&self, over: Value) -> Value {
        let n = self.asked.fetch_add(1, Ordering::SeqCst);
        let id = ((wall_clock() - DISCORD_EPOCH) as u64) << 22 | n;
        let token = format!("{SECRET}-{n}");
        let mut raw = json!({
            "id": id.to_string(), "token": token, "channel_id": "500", "guild_id": "1",
            "context": 0, "locale": "en-US", "member": { "user": { "id": "42" } },
        });
        let over = over.as_object().unwrap().clone();
        raw.as_object_mut().unwrap().extend(over);
        self.fake.dispatch("INTERACTION_CREATE", raw);
        let route = format!("PATCH /webhooks/900/{token}/messages/@original");
        let answer = self.fake.request(&route, 1).await;
        let body = String::from_utf8_lossy(&answer.body).into_owned();
        let start = body.find('{').unwrap();
        let mut parts = serde_json::Deserializer::from_str(&body[start..]).into_iter();
        parts.next().unwrap().unwrap()
    }

    async fn command(&self, name: &str, options: &[(&str, &str)]) -> Value {
        let options: Vec<Value> = options
            .iter()
            .map(|(name, value)| json!({ "name": name, "type": 3, "value": value }))
            .collect();
        let data = json!({ "type": 1, "name": name, "options": options });
        self.interact(json!({ "type": 2, "data": data })).await
    }

    async fn press(&self, value: &str) -> Value {
        let data = json!({ "component_type": 2, "custom_id": value });
        self.interact(json!({ "type": 3, "data": data })).await
    }

    async fn positions(&self) -> usize {
        let path = format!("/api/accounts/{}/positions", self.main);
        self.ok("GET", &path, None).await.as_array().unwrap().len()
    }
}

fn title(message: &Value) -> &str {
    message["embeds"][0]["title"].as_str().unwrap()
}

/// What the buttons of a message send, in order.
fn buttons(message: &Value) -> Vec<String> {
    let buttons = message["components"][0]["components"].as_array();
    buttons
        .into_iter()
        .flatten()
        .map(|button| button["custom_id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn a_position_is_closed_from_discord() {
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

    let close = [("account", "Main"), ("symbol", "btc")];
    let question = w.command("close", &close).await;
    assert!(title(&question).contains("Close this position?"));
    let values = buttons(&question);
    assert_eq!(values.len(), 2);
    assert!(values[0].starts_with("confirm:") && values[1].starts_with("cancel:"));
    assert_eq!(w.positions().await, 1);

    let done = w.press(&values[0]).await;
    assert!(title(&done).contains("Position closed"), "{done}");
    assert_eq!(w.positions().await, 0);
    // The same button again closes nothing and says why.
    let again = w.press(&values[0]).await;
    assert!(title(&again).contains("This button was used"), "{again}");
    assert_eq!(w.fake.requests("PATCH").len(), 3);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn every_discord_command_is_one_the_core_knows() {
    let w = world().await;
    add_agent(&w.state.runtime, &w.main, &["BTCUSDT"], "SIGNAL").await;
    let help = w.command("help", &[]).await;
    // Discord would take the underline for markup.
    let help = help["embeds"][0]["description"].as_str().unwrap();
    let help = help.replace('\\', "");
    let commands = definitions(&[], true);
    for command in commands.as_array().unwrap() {
        let name = command["name"].as_str().unwrap();
        assert!(name == "help" || help.contains(name), "{name}: {help}");
        let options = command["options"].as_array().unwrap();
        let options: Vec<(&str, &str)> = options
            .iter()
            .filter(|option| option["required"] == true)
            .map(|option| {
                let name = option["name"].as_str().unwrap();
                let value = match name {
                    "account" => "Main",
                    "agent" => "agent",
                    "symbol" => "BTC",
                    "mode" => "signal",
                    "signal" => "aaaaaa",
                    "text" => "hello",
                    other => panic!("{name}: no value for {other}"),
                };
                (name, value)
            })
            .collect();
        let answer = w.command(name, &options).await;
        let said = answer.to_string();
        for wrong in ["There is no such command", "Type it like this", "Too many"] {
            assert!(!said.contains(wrong), "{name}: {said}");
        }
    }
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_new_suggestion_can_be_executed_from_discord() {
    let w = world().await;
    let rt = &w.state.runtime;
    add_agent(rt, &w.main, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    w.model.answer(long);
    let mut routing = w.ok("GET", "/api/settings/notifications", None).await["routing"].clone();
    routing["signalNew"] = json!({
        "desktop": "off", "discord": "off",
        "plugins": { "discord/500": "ping" }
    });
    w.ok("PUT", "/api/settings/notifications/routing", Some(routing))
        .await;
    cycle(rt).await;
    let card = w.fake.request("POST /channels/500/messages", 1).await;
    let card = card.json();
    assert_eq!(card["allowed_mentions"]["users"], json!(["42"]));
    let execute = buttons(&card).remove(0);
    assert!(execute.starts_with("execute:"), "{card}");

    let question = w.press(&execute).await;
    assert_eq!(w.positions().await, 0);
    w.press(&buttons(&question)[0]).await;
    assert_eq!(w.positions().await, 1);
    w.state.runtime.shutdown().await;
}
