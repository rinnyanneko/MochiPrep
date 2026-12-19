//! `/api/integrations`: the owner installs, approves, sets up and removes integration plugins.
//! Packages are signed with throwaway keys (`test_signer`); the official one is a test key the
//! runtime is told to treat as official.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_host::{IntegrationSource, RestartPolicy};
use mochi_plugin_protocol::integration::{
    Card, CardDelivery, ConnectionState, Destination, IntegrationError, IntegrationManifest,
};
use mochi_plugin_sdk::integration::{serve_integration, Integration, Settings, StatusSender};
use mochi_server::config::{config_from, Config};
use mochi_server::routes::plugins::UPLOAD_LIMIT;
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::IntegrationRecord;
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;

const HOST: &str = "localhost:8787";
const UPLOAD: &str = "/api/integrations/upload";
const CONFIG: &str = "/api/integrations/acme/config";
const PASSWORD: &str = "mochi-master-password";
const SECRET: &str = "bot-token-distinctive-0123456789";
const FAST: KdfParams = KdfParams {
    n: 1024,
    r: 8,
    p: 1,
};
const EXCHANGE_UPLOAD: &str = "/api/exchange-plugins/upload";

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = std::path::PathBuf::from(".");
    config
}

/// A card as it arrived: where, how, whom it pings, and the card.
type Posted = (String, CardDelivery, Vec<String>, Card);

/// What the in-process plugin was told, and how it should behave.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    cards: Mutex<Vec<Posted>>,
    status: Mutex<Option<StatusSender>>,
    destinations: Mutex<Vec<Destination>>,
    /// Why it refuses its settings.
    refuse: Mutex<Option<String>>,
    /// It never answers a shutdown, or a delivery.
    hung: AtomicBool,
    /// It ends as soon as it starts.
    broken: AtomicBool,
    crash: Notify,
}

impl Fake {
    fn say(&self, state: ConnectionState, reason: Option<&str>) {
        let status = self.status.lock().unwrap().clone().unwrap();
        status.send(state, reason.map(str::to_string));
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self, call: &str) -> usize {
        self.calls().iter().filter(|c| c.starts_with(call)).count()
    }
}

struct Plugin(Arc<Fake>);

impl Integration for Plugin {
    const PROGRAM: &'static str = "acme";

    fn manifest() -> IntegrationManifest {
        serde_json::from_value(manifest("1.0.0", &["notify"])).unwrap()
    }

    async fn configure(
        &self,
        settings: Settings,
        status: StatusSender,
    ) -> Result<(), IntegrationError> {
        let call = format!(
            "configure {} {:?} {:?}",
            settings.config["room"].as_str(),
            settings.users,
            settings.chats
        );
        self.0.calls.lock().unwrap().push(call);
        *self.0.status.lock().unwrap() = Some(status);
        match self.0.refuse.lock().unwrap().clone() {
            Some(text) => Err(IntegrationError::Refused { text }),
            None => Ok(()),
        }
    }

    async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
        self.0.calls.lock().unwrap().push("destinations".into());
        Ok(self.0.destinations.lock().unwrap().clone())
    }

    async fn deliver(
        &self,
        destination: String,
        delivery: CardDelivery,
        users: Vec<String>,
        card: Card,
    ) -> Result<(), IntegrationError> {
        let sent = (destination, delivery, users, card);
        self.0.cards.lock().unwrap().push(sent);
        if self.0.hung.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn shutdown(&self) {
        self.0.calls.lock().unwrap().push("shutdown".into());
        if self.0.hung.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
}

fn source(fake: Arc<Fake>) -> IntegrationSource {
    IntegrationSource::InProcess(Arc::new(move |input, output| {
        let fake = fake.clone();
        Box::pin(async move {
            fake.calls.lock().unwrap().push("start".into());
            if fake.broken.load(Ordering::SeqCst) {
                return;
            }
            let input = tokio::io::BufReader::new(input);
            tokio::select! {
                () = serve_integration(input, output, Plugin(fake.clone())) => {}
                () = fake.crash.notified() => {}
            }
        })
    }))
}

fn place(id: &str, name: &str, private: bool) -> Destination {
    Destination {
        id: id.into(),
        name: name.into(),
        private,
        deliveries: BTreeSet::from([CardDelivery::On, CardDelivery::Ping]),
    }
}

/// Waits until `done`, or fails with `what`.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done().await {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct World {
    state: AppState,
    official: TestKey,
    dir: TempDir,
    plugin: Arc<Fake>,
}

fn options(dir: &TempDir, official: &TestKey, plugin: &Arc<Fake>) -> RuntimeOptions {
    let db = mochi_store::open_database(&dir.path().join("state.sqlite")).unwrap();
    let mut options = RuntimeOptions::new(db);
    options.kdf = FAST;
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.path().join("plugins"));
    options.official_key = Some(official.public_key_text());
    options
        .integration_sources
        .insert("acme".into(), source(plugin.clone()));
    options.integration_restarts = Some(RestartPolicy {
        max_restarts: 1,
        window: Duration::from_secs(600),
        backoff: vec![Duration::ZERO],
    });
    options
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let plugin = Arc::new(Fake::default());
    let runtime = RuntimeHandle::start(options(&dir, &official, &plugin)).unwrap();
    World {
        state: AppState::new(Arc::new(config()), runtime),
        official,
        dir,
        plugin,
    }
}

fn manifest(version: &str, scopes: &[&str]) -> Value {
    json!({
        "kind": "integration",
        "id": "acme",
        "name": "Acme",
        "version": version,
        "protocol_version": 1,
        "config_fields": [
            { "name": "token", "label": "Bot token", "secret": true },
            { "name": "room", "label": "Room", "secret": false }
        ],
        "domains": ["api.acme.test"],
        "scopes": scopes
    })
}

/// The executable is not a program, so a start of it fails.
fn sign(key: &TestKey, manifest: &Value) -> Vec<u8> {
    package_bytes(
        key,
        &manifest.to_string(),
        b"standing in for a plugin",
        TARGET,
    )
}

fn package(key: &TestKey, version: &str) -> Vec<u8> {
    sign(key, &manifest(version, &["notify"]))
}

fn exchange_package(key: &TestKey, id: &str) -> Vec<u8> {
    let mut manifest = serde_json::to_value(mochi_exchange_okx::manifest()).unwrap();
    manifest["id"] = json!(id);
    sign(key, &manifest)
}

impl World {
    fn plugins(&self) -> std::path::PathBuf {
        self.dir.path().join("plugins")
    }

    /// The same data folder in a new process.
    async fn restart(self) -> World {
        self.state.runtime.shutdown().await;
        let runtime =
            RuntimeHandle::start(options(&self.dir, &self.official, &self.plugin)).unwrap();
        World {
            state: AppState::new(Arc::new(config()), runtime),
            ..self
        }
    }

    /// Runs `work` on the database.
    async fn db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Connection) -> T + Send + 'static,
    ) -> T {
        let runtime = &self.state.runtime;
        runtime.call(|r| work(r.connection())).await.unwrap()
    }

    async fn send_bytes(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> (u16, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", HOST)
            .header("authorization", format!("Bearer {}", self.state.token));
        if let Some(content_type) = content_type {
            builder = builder.header("content-type", content_type);
        }
        let response = app(self.state.clone())
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let (content_type, body) = match body {
            Some(body) => (Some("application/json"), body.to_string().into_bytes()),
            None => (None, Vec::new()),
        };
        self.send_bytes(method, path, content_type, body).await
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = self.send(method, path, body).await;
        assert_eq!(status, 200, "{method} {path}: {answer}");
        answer
    }

    async fn upload_to(&self, path: &str, bytes: Vec<u8>) -> (u16, Value) {
        self.send_bytes("POST", path, Some("application/octet-stream"), bytes)
            .await
    }

    async fn upload(&self, bytes: Vec<u8>) -> (u16, Value) {
        self.upload_to(UPLOAD, bytes).await
    }

    async fn approve(&self, token: &Value, confirmation: &str) -> (u16, Value) {
        let body = json!({ "token": token, "confirmation": confirmation });
        self.send("POST", "/api/integrations/approve", Some(body))
            .await
    }

    /// Uploads `bytes` signed by a third-party `key` and approves it.
    async fn install(&self, key: &TestKey, bytes: Vec<u8>) -> Value {
        let (status, body) = self.upload(bytes).await;
        assert_eq!(status, 200, "{body}");
        let phrase = format!("TRUST {}", key.key_id());
        let (status, body) = self.approve(&body["pending"]["token"], &phrase).await;
        assert_eq!(status, 200, "{body}");
        body["installed"].clone()
    }

    async fn list(&self) -> Value {
        self.ok("GET", "/api/integrations", None).await
    }

    /// The one installed integration.
    async fn view(&self) -> Value {
        let list = self.list().await;
        assert_eq!(list["installed"].as_array().unwrap().len(), 1, "{list}");
        list["installed"][0].clone()
    }

    async fn records(&self) -> Vec<IntegrationRecord> {
        self.db(|conn| mochi_store::integrations(conn).unwrap())
            .await
    }

    /// Installs the plugin, fills in its settings and waits until it runs.
    async fn running(&self) {
        let key = TestKey::generate();
        self.install(&key, package(&key, "1.0.0")).await;
        self.ok("PUT", CONFIG, Some(values())).await;
        self.state_is("running").await;
        let plugin = &self.plugin;
        until("asked for destinations", async || {
            plugin.count("destinations") > 0
        })
        .await;
    }

    async fn state_is(&self, state: &str) {
        until(state, async || self.view().await["state"] == state).await;
    }

    async fn connection_is(&self, connection: Value) {
        until(&connection.to_string(), async || {
            self.view().await["connection"] == connection
        })
        .await;
    }

    async fn enable(&self, on: bool) {
        let body = json!({ "enabled": on });
        self.ok("PUT", "/api/integrations/acme/enabled", Some(body))
            .await;
    }

    async fn shutdown(self) {
        self.state.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn a_third_party_integration_needs_typed_trust() {
    let w = world();
    assert_eq!(w.list().await, json!({ "installed": [], "locked": false }));
    let key = TestKey::generate();
    let (status, body) = w.upload(package(&key, "1.0.0")).await;
    assert_eq!(status, 200, "{body}");
    let pending = &body["pending"];
    assert_eq!(pending["id"], "acme");
    assert_eq!(pending["name"], "Acme");
    assert_eq!(pending["official"], false);
    assert_eq!(pending["keyId"], key.key_id());
    assert_eq!(pending["domains"], json!(["api.acme.test"]));
    assert_eq!(pending["scopes"], json!(["notify"]));
    assert_eq!(pending["newScopes"], json!(["notify"]));
    assert_eq!(w.list().await["installed"], json!([]));

    let phrase = format!("TRUST {}", key.key_id());
    let (status, refused) = w.approve(&pending["token"], "TRUST").await;
    assert_eq!(status, 400);
    assert_eq!(refused["error"], format!("Type exactly: {phrase}"));
    // Still held.
    let (status, body) = w.approve(&pending["token"], &phrase).await;
    assert_eq!(status, 200, "{body}");
    let installed = &body["installed"];
    assert_eq!(installed["version"], "1.0.0");
    assert_eq!(installed["scopes"], json!(["notify"]));
    assert_eq!(installed["enabled"], true);
    assert_eq!(installed["configured"], json!([]));
    assert_eq!(installed["access"], json!({ "users": [], "chats": [] }));
    assert_eq!(installed["destinations"], json!([]));
    assert_eq!(
        installed["configFields"][0],
        json!({ "name": "token", "label": "Bot token", "secret": true })
    );
    assert_eq!(w.view().await, *installed);
    let record = w.records().await.remove(0);
    assert_eq!(record.scopes, ["notify"]);
    assert!(record.approved_at.is_some());
    assert!(w.plugins().join("acme/1.0.0/manifest.json").is_file());
    // The token is spent.
    let (status, _) = w.approve(&pending["token"], &phrase).await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

#[tokio::test]
async fn an_official_integration_is_approved_without_a_phrase() {
    let w = world();
    let (_, body) = w.upload(package(&w.official, "1.0.0")).await;
    let pending = &body["pending"];
    assert_eq!(pending["official"], true, "{body}");
    let (status, _) = w.approve(&pending["token"], "yes").await;
    assert_eq!(status, 400);
    let (status, body) = w.approve(&pending["token"], "").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["official"], true);
    // Another publisher never replaces it silently.
    let (status, body) = w.upload(package(&TestKey::generate(), "1.1.0")).await;
    assert_eq!(status, 409, "{body}");
    w.shutdown().await;
}

#[tokio::test]
async fn an_update_under_the_same_key_installs_at_once() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let off = json!({ "enabled": false });
    w.ok("PUT", "/api/integrations/acme/enabled", Some(off))
        .await;
    let (status, body) = w.upload(package(&key, "1.1.0")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["version"], "1.1.0");
    // An update does not turn it back on.
    assert_eq!(body["installed"]["enabled"], false);
    // Another third-party key needs its own approval.
    let (_, body) = w.upload(package(&TestKey::generate(), "1.2.0")).await;
    assert_eq!(body["pending"]["version"], "1.2.0", "{body}");
    w.shutdown().await;
}

#[tokio::test]
async fn an_update_asking_for_more_is_approved_again() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, sign(&key, &manifest("1.0.0", &[]))).await;
    let (_, body) = w.upload(package(&key, "1.1.0")).await;
    assert_eq!(body["pending"]["newScopes"], json!(["notify"]), "{body}");
    assert_eq!(w.view().await["version"], "1.0.0");
    let installed = w.install(&key, package(&key, "1.1.0")).await;
    assert_eq!(installed["scopes"], json!(["notify"]));
    w.shutdown().await;
}

#[tokio::test]
async fn each_upload_route_refuses_the_other_kind() {
    let w = world();
    let key = TestKey::generate();
    let (status, body) = w.upload(exchange_package(&key, "acme")).await;
    assert_eq!(status, 400);
    assert_eq!(
        body["error"],
        "This is an exchange plugin. Install it in Settings > Exchanges."
    );
    let (status, body) = w.upload_to(EXCHANGE_UPLOAD, package(&key, "1.0.0")).await;
    assert_eq!(status, 400);
    assert_eq!(
        body["error"],
        "This is an integration plugin. Install it in Settings > Integrations."
    );
    w.shutdown().await;
}

#[tokio::test]
async fn an_id_belongs_to_one_kind() {
    let key = TestKey::generate();
    let phrase = format!("TRUST {}", key.key_id());
    let w = world();
    w.install(&key, package(&key, "1.0.0")).await;
    let (status, body) = w
        .upload_to(EXCHANGE_UPLOAD, exchange_package(&key, "acme"))
        .await;
    assert_eq!(status, 409, "{body}");
    w.shutdown().await;

    let w = world();
    // Held before the id was taken: the approval is refused too.
    let (_, held) = w.upload(package(&key, "1.0.0")).await;
    let (_, body) = w
        .upload_to(EXCHANGE_UPLOAD, exchange_package(&key, "acme"))
        .await;
    let approval = json!({ "token": body["pending"]["token"], "confirmation": phrase });
    w.ok("POST", "/api/exchange-plugins/approve", Some(approval))
        .await;
    let (status, body) = w.approve(&held["pending"]["token"], &phrase).await;
    assert_eq!(status, 409, "{body}");
    let (status, _) = w.upload(package(&key, "1.0.0")).await;
    assert_eq!(status, 409);
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn access_is_checked() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let path = "/api/integrations/acme/access";
    let user = |id: &str| json!({ "id": id, "label": "Me", "ping": true });
    let chat = |id: &str| json!({ "id": id, "label": "Alerts" });
    let many: Vec<Value> = (0..51).map(|n| user(&n.to_string())).collect();
    let long = "x".repeat(65);
    for bad in [
        json!({ "users": [user("12a")], "chats": [] }),
        json!({ "users": [user(&"1".repeat(21))], "chats": [] }),
        json!({ "users": many, "chats": [] }),
        json!({ "users": [user("1"), user("1")], "chats": [] }),
        json!({ "users": [{ "id": "1", "label": long, "ping": true }], "chats": [] }),
        json!({ "users": [], "chats": [chat("a b")] }),
        json!({ "users": [], "chats": [chat("")] }),
        json!({ "users": [], "chats": [chat("a"), chat("a")] }),
        json!({ "users": 7 }),
    ] {
        let (status, body) = w.send("PUT", path, Some(bad.clone())).await;
        assert_eq!(status, 400, "{bad}: {body}");
    }
    let good = json!({ "users": [user("42")], "chats": [chat("-100")] });
    let view = w.ok("PUT", path, Some(good.clone())).await;
    assert_eq!(view["access"], good);
    assert_eq!(w.view().await["access"], good);
    let (status, _) = w
        .send("PUT", "/api/integrations/other/access", Some(good))
        .await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

#[tokio::test]
async fn removing_deletes_files_record_and_config() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    let body = w.ok("DELETE", "/api/integrations/acme", None).await;
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(w.list().await["installed"], json!([]));
    assert!(w.records().await.is_empty());
    assert!(!w.plugins().join("acme").exists());
    let saved = w
        .db(|conn| mochi_store::saved_integration_config_ids(conn).unwrap())
        .await;
    assert!(saved.is_empty());
    // Nor is it still in memory, for whoever publishes the next plugin of that id.
    w.install(&key, package(&key, "1.0.0")).await;
    assert_eq!(w.view().await["configured"], json!([]));
    w.ok("DELETE", "/api/integrations/acme", None).await;
    for id in ["acme", "con", "okx"] {
        let path = format!("/api/integrations/{id}");
        let (status, _) = w.send("DELETE", &path, None).await;
        assert_eq!(status, 404, "{id}");
    }
    w.shutdown().await;
}

#[tokio::test]
async fn an_integration_never_appears_as_an_exchange_plugin() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let list = w.ok("GET", "/api/exchange-plugins", None).await;
    assert_eq!(list["installed"], json!([]));
    let (status, _) = w.send("DELETE", "/api/exchange-plugins/acme", None).await;
    assert_eq!(status, 404);
    assert!(w.plugins().join("acme/1.0.0").exists());
    w.shutdown().await;
}

#[tokio::test]
async fn a_package_over_the_limit_is_refused() {
    let w = world();
    let (status, _) = w.upload(vec![0; UPLOAD_LIMIT + 1]).await;
    assert_eq!(status, 413);
    // Larger than any JSON body may be, but allowed here: refused for what it is.
    let (status, body) = w.upload(vec![b'x'; 3 * 1024 * 1024]).await;
    assert_eq!(status, 400, "{body}");
    w.shutdown().await;
}

#[tokio::test]
async fn a_manifest_the_settings_cannot_show_is_refused() {
    let w = world();
    let key = TestKey::generate();
    let field = |name: &str| json!({ "name": name, "label": "L", "secret": true });
    let many: Vec<Value> = (0..17).map(|n| field(&format!("f{n}"))).collect();
    for (what, value) in [
        ("config_fields", json!([field("a"), field("a")])),
        ("config_fields", json!([field("")])),
        ("config_fields", json!(many)),
        ("name", json!("")),
        ("name", json!("x".repeat(65))),
    ] {
        let mut manifest = manifest("1.0.0", &["notify"]);
        manifest[what] = value.clone();
        let (status, body) = w.upload(sign(&key, &manifest)).await;
        assert_eq!(status, 400, "{what} {value}: {body}");
    }
    w.shutdown().await;
}

fn values() -> Value {
    json!({ "values": { "token": SECRET, "room": "general" } })
}

#[tokio::test]
async fn a_saved_secret_is_never_returned() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    assert_eq!(w.view().await["state"], "needs_config");
    let view = w.ok("PUT", CONFIG, Some(values())).await;
    assert_eq!(view["configured"], json!(["room", "token"]));
    let list = w.list().await;
    assert_eq!(list["installed"][0]["configured"], json!(["room", "token"]));
    assert!(!format!("{view}{list}").contains(SECRET));
    w.shutdown().await;
}

#[tokio::test]
async fn a_field_left_out_keeps_its_value() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let token_only = json!({ "values": { "token": SECRET } });
    // Nothing is saved yet to keep.
    let (status, body) = w.send("PUT", CONFIG, Some(token_only)).await;
    assert_eq!((status, &body["error"]), (400, &json!("Room is missing")));
    w.ok("PUT", CONFIG, Some(values())).await;
    let room_only = json!({ "values": { "room": " lobby " } });
    w.ok("PUT", CONFIG, Some(room_only)).await;
    let saved = w
        .db(|conn| mochi_store::integration_configs(conn).unwrap())
        .await;
    let saved: Value = serde_json::from_str(&saved[0].1).unwrap();
    assert_eq!(saved, json!({ "token": SECRET, "room": "lobby" }));
    w.shutdown().await;
}

#[tokio::test]
async fn a_config_is_checked() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    for bad in [
        json!({ "token": SECRET, "room": "a", "other": SECRET }),
        json!({ "token": SECRET, "room": " " }),
        json!({ "token": SECRET.repeat(200), "room": "a" }),
        json!({ "token": format!("{SECRET}\nx"), "room": "a" }),
        json!({ "token": 7, "room": SECRET }),
        json!([SECRET]),
    ] {
        let (status, body) = w.send("PUT", CONFIG, Some(json!({ "values": bad }))).await;
        assert_eq!(status, 400, "{body}");
        assert!(!body.to_string().contains(SECRET), "{body}");
    }
    assert_eq!(w.view().await["configured"], json!([]));
    let path = "/api/integrations/other/config";
    assert_eq!(w.send("PUT", path, Some(values())).await.0, 404);
    w.shutdown().await;
}

#[tokio::test]
async fn config_survives_every_vault_change() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    let runtime = w.state.runtime.clone();
    runtime.enable_vault(PASSWORD.into()).await.unwrap();
    let (plain, sealed) = w
        .db(|conn| {
            (
                mochi_store::integration_configs(conn).unwrap(),
                mochi_store::sealed_integration_configs(conn).unwrap(),
            )
        })
        .await;
    assert!(plain.is_empty());
    assert!(!sealed[0].1.contains(SECRET));

    let w = w.restart().await;
    let view = w.view().await;
    assert_eq!(w.list().await["locked"], true);
    assert_eq!(view["state"], "locked");
    assert_eq!(view["configured"], json!([]));
    let runtime = w.state.runtime.clone();
    runtime.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(w.view().await["configured"], json!(["room", "token"]));
    runtime.disable_vault(PASSWORD.into()).await.unwrap();

    let w = w.restart().await;
    assert_eq!(w.view().await["configured"], json!(["room", "token"]));
    let saved = w
        .db(|conn| mochi_store::integration_configs(conn).unwrap())
        .await;
    assert!(saved[0].1.contains(SECRET));
    w.shutdown().await;
}

#[tokio::test]
async fn a_locked_vault_refuses_a_config() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let runtime = w.state.runtime.clone();
    runtime.enable_vault(PASSWORD.into()).await.unwrap();
    // Saved under the password, it is sealed at once.
    w.ok("PUT", CONFIG, Some(values())).await;
    let plain = w
        .db(|conn| mochi_store::integration_configs(conn).unwrap())
        .await;
    assert!(plain.is_empty());
    let w = w.restart().await;
    let (status, body) = w.send("PUT", CONFIG, Some(values())).await;
    assert_eq!(status, 400);
    assert_eq!(
        body["error"],
        "Unlock the master password before saving a plugin's settings"
    );
    // A reset deletes what can no longer be opened.
    let runtime = w.state.runtime.clone();
    let phrase = mochi_server::runtime::VAULT_RESET_PHRASE;
    runtime.reset_vault(phrase.into()).await.unwrap();
    assert_eq!(w.view().await["state"], "needs_config");
    w.shutdown().await;
}

#[tokio::test]
async fn a_config_that_cannot_be_opened_blocks_turning_the_password_off() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let runtime = w.state.runtime.clone();
    runtime.enable_vault(PASSWORD.into()).await.unwrap();
    w.db(|conn| {
        mochi_store::save_sealed_integration_config(conn, "acme", "damaged", 1).unwrap();
    })
    .await;
    let w = w.restart().await;
    let runtime = w.state.runtime.clone();
    runtime.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(w.view().await["state"], "needs_config");
    let refused = runtime.disable_vault(PASSWORD.into()).await.unwrap_err();
    assert!(refused.message().contains("acme"), "{}", refused.message());
    // Saving it again repairs it.
    w.ok("PUT", CONFIG, Some(values())).await;
    runtime.disable_vault(PASSWORD.into()).await.unwrap();
    w.shutdown().await;
}

#[tokio::test]
async fn a_config_secret_is_redacted_from_errors() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    let redacted = w
        .state
        .runtime
        .call(|r| r.redact(&format!("{SECRET} in general")))
        .await
        .unwrap();
    // A setting that is not a secret stays readable.
    assert_eq!(redacted, "[REDACTED] in general");
    w.shutdown().await;
}

#[tokio::test]
async fn it_is_configured_then_asked_for_destinations() {
    let w = world();
    *w.plugin.destinations.lock().unwrap() = vec![place("c1", "Alerts", false)];
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    let access = json!({
        "users": [{ "id": "42", "label": "Me", "ping": true }],
        "chats": [{ "id": "c1", "label": "Alerts" }]
    });
    w.ok("PUT", "/api/integrations/acme/access", Some(access))
        .await;
    assert!(w.plugin.calls().is_empty());
    w.ok("PUT", CONFIG, Some(values())).await;
    let shown = json!([{
        "id": "c1", "name": "Alerts", "private": false, "deliveries": ["on", "ping"]
    }]);
    until("its destinations", async || {
        w.view().await["destinations"] == shown
    })
    .await;
    let expected = [
        "start",
        r#"configure general ["42"] ["c1"]"#,
        "destinations",
    ];
    assert_eq!(w.plugin.calls(), expected);
    assert_eq!(w.view().await["state"], "running");
    w.shutdown().await;
}

#[tokio::test]
async fn configured_again_after_a_crash() {
    let w = world();
    w.running().await;
    w.plugin.say(ConnectionState::Connected, None);
    w.connection_is(json!({ "state": "connected" })).await;
    w.plugin.crash.notify_one();
    until("configured again", async || {
        w.plugin.count("configure") == 2 && w.plugin.calls().last().unwrap() == "destinations"
    })
    .await;
    assert_eq!(w.plugin.count("start"), 2);
    // It has not said how the new connection is.
    assert_eq!(w.view().await.get("connection"), None);
    w.shutdown().await;
}

#[tokio::test]
async fn a_whitelist_change_reconfigures_without_a_restart() {
    let w = world();
    w.running().await;
    let access = json!({ "users": [{ "id": "42", "label": "Me", "ping": false }], "chats": [] });
    let path = "/api/integrations/acme/access";
    w.ok("PUT", path, Some(access)).await;
    until("the new list", async || {
        w.plugin.count(r#"configure general ["42"] []"#) == 1
    })
    .await;
    // Only whom a ping names changed, which the plugin is not told: nothing is sent again.
    let pinged = json!({ "users": [{ "id": "42", "label": "Me", "ping": true }], "chats": [] });
    w.ok("PUT", path, Some(pinged)).await;
    until("asked again", async || w.plugin.count("destinations") == 2).await;
    assert_eq!(w.plugin.count("configure"), 2);
    assert_eq!(w.plugin.count("start"), 1);
    w.shutdown().await;
}

#[tokio::test]
async fn a_secret_in_a_status_is_masked() {
    let w = world();
    w.running().await;
    let reason = format!("bad\ntoken {SECRET}");
    w.plugin.say(ConnectionState::Refused, Some(&reason));
    w.connection_is(json!({ "state": "refused", "reason": "bad token ***" }))
        .await;
    w.shutdown().await;
}

#[tokio::test]
async fn refused_settings_are_shown_and_do_not_restart_it() {
    let w = world();
    *w.plugin.refuse.lock().unwrap() = Some(format!("no such bot: {SECRET}"));
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    w.connection_is(json!({ "state": "refused", "reason": "no such bot: ***" }))
        .await;
    assert_eq!(w.view().await["state"], "running");
    *w.plugin.refuse.lock().unwrap() = None;
    let other = json!({ "values": { "room": "lobby" } });
    w.ok("PUT", CONFIG, Some(other)).await;
    until("asked for destinations", async || {
        w.plugin.count("destinations") == 1
    })
    .await;
    assert_eq!(w.plugin.count("start"), 1);
    w.shutdown().await;
}

#[tokio::test]
async fn a_late_status_from_a_replaced_plugin_is_ignored() {
    let w = world();
    w.running().await;
    let old = w.plugin.status.lock().unwrap().clone().unwrap();
    w.ok("POST", "/api/integrations/acme/retry", None).await;
    until("the new one", async || w.plugin.count("configure") == 2).await;
    w.plugin.say(ConnectionState::Connected, None);
    w.connection_is(json!({ "state": "connected" })).await;
    old.send(ConnectionState::Refused, Some("late".into()));
    // The new one's next status is taken in, and the old one's was not.
    w.plugin.say(ConnectionState::Reconnecting, None);
    w.connection_is(json!({ "state": "reconnecting" })).await;
    w.shutdown().await;
}

#[tokio::test]
async fn starts_after_unlock() {
    let w = world();
    w.running().await;
    let runtime = w.state.runtime.clone();
    runtime.enable_vault(PASSWORD.into()).await.unwrap();
    let w = w.restart().await;
    let before = w.plugin.count("start");
    assert_eq!(w.view().await["state"], "locked");
    let runtime = w.state.runtime.clone();
    runtime.unlock(PASSWORD.into()).await.unwrap();
    w.state_is("running").await;
    assert_eq!(w.plugin.count("start"), before + 1);
    w.shutdown().await;
}

#[tokio::test]
async fn a_disabled_plugin_does_not_start() {
    let w = world();
    w.running().await;
    w.enable(false).await;
    assert_eq!(w.view().await["state"], "disabled");
    until("told to stop", async || w.plugin.count("shutdown") == 1).await;
    let w = w.restart().await;
    assert_eq!(w.view().await["state"], "disabled");
    assert_eq!(w.plugin.count("start"), 1);
    w.enable(true).await;
    w.state_is("running").await;
    w.shutdown().await;
}

#[tokio::test]
async fn a_crashed_plugin_waits_for_a_retry() {
    let w = world();
    w.plugin.broken.store(true, Ordering::SeqCst);
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    w.state_is("crashed").await;
    assert!(w.view().await["problem"].is_string());
    assert_eq!(w.plugin.count("start"), 2);
    // New settings are no retry.
    let other = json!({ "values": { "room": "lobby" } });
    w.ok("PUT", CONFIG, Some(other)).await;
    assert_eq!(w.view().await["state"], "crashed");
    w.plugin.broken.store(false, Ordering::SeqCst);
    w.ok("POST", "/api/integrations/acme/retry", None).await;
    w.state_is("running").await;
    until("the new settings", async || {
        w.plugin.count("configure lobby") == 1
    })
    .await;
    let (status, _) = w.send("POST", "/api/integrations/other/retry", None).await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

#[tokio::test]
async fn bad_destinations_are_left_out() {
    let w = world();
    let mut places = vec![
        place("a b", "Space", false),
        Destination {
            deliveries: BTreeSet::new(),
            ..place("none", "None", false)
        },
        place(SECRET, "Secret", false),
        place(
            "first",
            &format!("The\n{SECRET} room{}", "x".repeat(99)),
            false,
        ),
        place("first", "Again", false),
    ];
    places.extend((0..60).map(|n| place(&format!("c{n}"), "", true)));
    *w.plugin.destinations.lock().unwrap() = places;
    w.running().await;
    until("50 places", async || {
        w.view().await["destinations"].as_array().unwrap().len() == 50
    })
    .await;
    let shown = w.view().await["destinations"].clone();
    let name = shown[0]["name"].as_str().unwrap();
    assert!(name.starts_with("The *** roomx"), "{name}");
    assert_eq!(name.chars().count(), 64);
    // One without a name goes by its id.
    assert_eq!(shown[1]["name"], "c0");
    assert!(!shown.to_string().contains(SECRET));
    w.shutdown().await;
}

#[tokio::test]
async fn an_update_stops_the_old_plugin_first() {
    let w = world();
    let key = TestKey::generate();
    w.install(&key, package(&key, "1.0.0")).await;
    w.ok("PUT", CONFIG, Some(values())).await;
    w.state_is("running").await;
    let (status, body) = w.upload(package(&key, "1.1.0")).await;
    assert_eq!(status, 200, "{body}");
    w.state_is("running").await;
    let calls = w.plugin.calls();
    let order: Vec<&String> = calls
        .iter()
        .filter(|call| *call == "start" || *call == "shutdown")
        .collect();
    assert_eq!(order, ["start", "shutdown", "start"]);
    w.shutdown().await;
}

#[tokio::test]
async fn a_hung_plugin_does_not_hold_up_shutdown() {
    let w = world();
    w.running().await;
    w.plugin.hung.store(true, Ordering::SeqCst);
    let started = Instant::now();
    w.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(8));
}

const ROUTING: &str = "/api/settings/notifications/routing";

impl World {
    async fn notifications(&self) -> Value {
        self.ok("GET", "/api/settings/notifications", None).await
    }

    /// Sends the agent-paused event to each `(key, delivery)`, and to nothing else.
    async fn route(&self, plugins: Value) -> (u16, Value) {
        let mut routing = self.notifications().await["routing"].clone();
        routing["agentPaused"] =
            json!({ "desktop": "on", "discord": "on", "telegram": "off", "plugins": plugins });
        self.send("PUT", ROUTING, Some(routing)).await
    }

    async fn agent_paused(&self) {
        let runtime = &self.state.runtime;
        runtime
            .call(|r| r.notify_agent_paused("grid_1", "out of funds"))
            .await
            .unwrap();
    }

    async fn cards(&self, count: usize) -> Vec<Posted> {
        until("the cards", async || {
            self.plugin.cards.lock().unwrap().len() >= count
        })
        .await;
        self.plugin.cards.lock().unwrap().clone()
    }

    /// Runs the plugin with a room and a private chat, and the owner and one other allowed.
    async fn reachable(&self) {
        *self.plugin.destinations.lock().unwrap() = vec![
            place("room", "Alerts", false),
            Destination {
                deliveries: BTreeSet::from([CardDelivery::Ping]),
                ..place("dm", "Me", true)
            },
        ];
        self.running().await;
        let access = json!({
            "users": [
                { "id": "42", "label": "Me", "ping": true },
                { "id": "43", "label": "Friend", "ping": false }
            ],
            "chats": []
        });
        self.ok("PUT", "/api/integrations/acme/access", Some(access))
            .await;
        until("its places", async || {
            self.notifications().await["plugins"]
                .as_array()
                .unwrap()
                .len()
                == 2
        })
        .await;
    }
}

#[tokio::test]
async fn an_event_reaches_the_chosen_destination() {
    let w = world();
    w.reachable().await;
    assert_eq!(
        w.notifications().await["plugins"][0],
        json!({
            "key": "acme/room", "plugin": "Acme", "name": "Alerts", "private": false,
            "deliveries": ["on", "ping"]
        })
    );
    let (status, body) = w
        .route(json!({ "acme/room": "on", "acme/dm": "off" }))
        .await;
    assert_eq!(status, 200, "{body}");
    // Switched off is the same as not listed.
    assert_eq!(
        body["routing"]["agentPaused"]["plugins"],
        json!({ "acme/room": "on" })
    );
    w.agent_paused().await;
    let cards = w.cards(1).await;
    assert_eq!(cards.len(), 1);
    let (destination, delivery, users, card) = &cards[0];
    assert_eq!(
        (destination.as_str(), *delivery),
        ("room", CardDelivery::On)
    );
    assert!(users.is_empty());
    assert_eq!(card.title, "Agent paused");
    // As typed: escaping is the plugin's own.
    assert_eq!(
        (card.fields[0].name.as_str(), card.fields[0].value.as_str()),
        ("Agent", "grid_1")
    );
    assert_eq!(card.note.as_deref(), Some("out of funds"));
    w.shutdown().await;
}

#[tokio::test]
async fn a_ping_names_only_marked_users() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "ping" })).await.0, 200);
    w.agent_paused().await;
    let (_, delivery, users, _) = w.cards(1).await.remove(0);
    assert_eq!(delivery, CardDelivery::Ping);
    assert_eq!(users, ["42"]);
    w.shutdown().await;
}

#[tokio::test]
async fn nothing_is_sent_without_the_notify_scope() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "on" })).await.0, 200);
    w.db(|conn| {
        let record = mochi_store::integrations(conn).unwrap().remove(0);
        let record = IntegrationRecord {
            scopes: Vec::new(),
            ..record
        };
        mochi_store::upsert_integration(conn, &record).unwrap();
    })
    .await;
    assert_eq!(w.notifications().await["plugins"], json!([]));
    w.agent_paused().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(w.plugin.cards.lock().unwrap().is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn a_delivery_the_destination_lacks_is_refused() {
    let w = world();
    w.reachable().await;
    for bad in ["acme/dm", "other/room", "acme"] {
        let (status, body) = w.route(json!({ bad: "on" })).await;
        assert_eq!(status, 400, "{bad}: {body}");
    }
    // One it does not name right now is kept, and sends nothing.
    let (status, _) = w
        .route(json!({ "acme/gone": "on", "acme/dm": "ping" }))
        .await;
    assert_eq!(status, 200);
    w.agent_paused().await;
    assert_eq!(w.cards(1).await[0].0, "dm");
    let routing = w.notifications().await["routing"].clone();
    assert_eq!(routing["agentPaused"]["plugins"]["acme/gone"], "on");
    w.shutdown().await;
}

#[tokio::test]
async fn removing_a_plugin_clears_its_routes() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "on" })).await.0, 200);
    w.ok("DELETE", "/api/integrations/acme", None).await;
    let notifications = w.notifications().await;
    assert_eq!(
        notifications["routing"]["agentPaused"],
        json!({ "desktop": "on", "discord": "on", "telegram": "off" })
    );
    assert_eq!(notifications["plugins"], json!([]));
    w.shutdown().await;
}

#[tokio::test]
async fn a_hung_plugin_delays_nothing_else() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "on" })).await.0, 200);
    let discord = json!({ "url": "https://discord.com/api/webhooks/1/abc" });
    w.ok("PUT", "/api/settings/notifications/discord", Some(discord))
        .await;
    let runtime = w.state.runtime.clone();
    let sent = runtime.call(|r| r.capture_notifications()).await.unwrap();
    w.plugin.hung.store(true, Ordering::SeqCst);
    // More than its queue holds: the rest are dropped.
    for _ in 0..70 {
        w.agent_paused().await;
    }
    assert_eq!(sent.lock().unwrap().len(), 70);
    let notes = runtime.call(|r| r.desktop_notes(0)).await.unwrap();
    assert_eq!(notes.last().unwrap().seq, 70);
    // Its status still gets through.
    w.plugin.say(ConnectionState::Reconnecting, None);
    w.connection_is(json!({ "state": "reconnecting" })).await;
    w.shutdown().await;
}

#[tokio::test]
async fn a_test_notification_reports_each_destination() {
    let w = world();
    let test = "/api/settings/notifications/test";
    let (status, _) = w.send("POST", test, None).await;
    assert_eq!(status, 400);
    w.reachable().await;
    let mut results = w.ok("POST", test, None).await;
    results
        .as_array_mut()
        .unwrap()
        .sort_by_key(|r| r["channel"].to_string());
    assert_eq!(
        results,
        json!([
            { "channel": "acme/dm", "ok": true, "error": null },
            { "channel": "acme/room", "ok": true, "error": null }
        ])
    );
    let cards = w.cards(2).await;
    assert_eq!(cards[0].3.title, "Test notification");
    // Each the quietest way it has.
    assert_eq!(
        (cards[1].0.as_str(), cards[1].1),
        ("dm", CardDelivery::Ping)
    );
    assert_eq!(
        (cards[0].0.as_str(), cards[0].1),
        ("room", CardDelivery::On)
    );
    w.shutdown().await;
}

/// What a plugin stopped offering must not keep the owner from changing anything else.
#[tokio::test]
async fn an_outdated_plugin_route_does_not_block_other_changes() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "ping" })).await.0, 200);
    w.plugin.destinations.lock().unwrap()[0].deliveries = BTreeSet::from([CardDelivery::On]);
    w.plugin.say(ConnectionState::Connected, None);
    until("its new places", async || {
        w.notifications().await["plugins"][0]["deliveries"] == json!(["on"])
    })
    .await;
    let mut routing = w.notifications().await["routing"].clone();
    routing["syncLost"]["desktop"] = "off".into();
    let (status, body) = w.send("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["routing"]["agentPaused"]["plugins"]["acme/room"],
        "ping"
    );
    // Choosing it anew is still refused.
    routing["syncLost"]["plugins"] = json!({ "acme/room": "ping" });
    assert_eq!(w.send("PUT", ROUTING, Some(routing)).await.0, 400);
    // The alert still goes out, the way that is left.
    w.agent_paused().await;
    assert_eq!(w.cards(1).await[0].1, CardDelivery::On);
    w.shutdown().await;
}

/// Only the card being sent is lost with the plugin: it may have arrived. Which branch notices
/// the stop first is a matter of chance, so this runs a few times.
#[tokio::test]
async fn cards_not_yet_sent_wait_for_the_restart() {
    for _ in 0..6 {
        let w = world();
        w.reachable().await;
        assert_eq!(w.route(json!({ "acme/room": "on" })).await.0, 200);
        w.plugin.hung.store(true, Ordering::SeqCst);
        for _ in 0..4 {
            w.agent_paused().await;
        }
        w.cards(1).await;
        w.plugin.hung.store(false, Ordering::SeqCst);
        w.plugin.crash.notify_one();
        assert_eq!(w.cards(4).await.len(), 4);
        assert_eq!(w.plugin.count("start"), 2);
        w.shutdown().await;
    }
}

/// Someone the owner removed is not pinged by a card that was already waiting.
#[tokio::test]
async fn a_waiting_card_does_not_ping_someone_removed_since() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "ping" })).await.0, 200);
    w.plugin.hung.store(true, Ordering::SeqCst);
    w.agent_paused().await;
    w.agent_paused().await;
    assert_eq!(w.cards(1).await[0].2, ["42"]);
    let access = json!({ "users": [{ "id": "43", "label": "Friend", "ping": true }], "chats": [] });
    w.ok("PUT", "/api/integrations/acme/access", Some(access))
        .await;
    w.plugin.hung.store(false, Ordering::SeqCst);
    w.plugin.crash.notify_one();
    assert_eq!(w.cards(2).await[1].2, Vec::<String>::new());
    w.shutdown().await;
}

/// A status from the connection its earlier settings made does not hide that the new ones were
/// refused.
#[tokio::test]
async fn refused_settings_outlast_an_earlier_connections_status() {
    let w = world();
    w.running().await;
    *w.plugin.refuse.lock().unwrap() = Some("No such bot".into());
    let values = json!({ "values": { "room": "lobby" } });
    w.ok("PUT", "/api/integrations/acme/config", Some(values))
        .await;
    let refused = json!({ "state": "refused", "reason": "No such bot" });
    w.connection_is(refused.clone()).await;
    w.plugin.say(ConnectionState::Connected, None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(w.view().await["connection"], refused);
    w.shutdown().await;
}

#[tokio::test]
async fn a_crash_after_a_delivery_is_restarted() {
    let w = world();
    w.reachable().await;
    assert_eq!(w.route(json!({ "acme/room": "on" })).await.0, 200);
    let test = "/api/settings/notifications/test";
    // Answered, so nothing is being sent when it crashes.
    assert_eq!(w.ok("POST", test, None).await[0]["ok"], true);
    w.plugin.crash.notify_one();
    until("started again", async || w.plugin.count("start") == 2).await;
    let sent = w.plugin.cards.lock().unwrap().len();
    w.agent_paused().await;
    assert_eq!(w.cards(sent + 1).await[sent].0, "room");
    w.shutdown().await;
}
