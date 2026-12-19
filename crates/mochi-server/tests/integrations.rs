//! `/api/integrations`: the owner installs, approves, sets up and removes integration plugins.
//! Packages are signed with throwaway keys (`test_signer`); the official one is a test key the
//! runtime is told to treat as official.

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_server::config::{config_from, Config};
use mochi_server::routes::plugins::UPLOAD_LIMIT;
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::IntegrationRecord;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "localhost:8787";
const UPLOAD: &str = "/api/integrations/upload";
const EXCHANGE_UPLOAD: &str = "/api/exchange-plugins/upload";

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = std::path::PathBuf::from(".");
    config
}

struct World {
    state: AppState,
    official: TestKey,
    dir: TempDir,
}

fn options(dir: &TempDir, official: &TestKey) -> RuntimeOptions {
    let db = mochi_store::open_in_memory().unwrap();
    let mut options = RuntimeOptions::new(db);
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.path().to_path_buf());
    options.official_key = Some(official.public_key_text());
    options
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let runtime = RuntimeHandle::start(options(&dir, &official)).unwrap();
    World {
        state: AppState::new(Arc::new(config()), runtime),
        official,
        dir,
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
        self.state
            .runtime
            .call(|r| mochi_store::integrations(r.connection()).unwrap())
            .await
            .unwrap()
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
    assert!(w.dir.path().join("acme/1.0.0/manifest.json").is_file());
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
    let runtime = w.state.runtime.clone();
    runtime
        .call(|r| mochi_store::save_integration_config(r.connection(), "acme", "{}", 1).unwrap())
        .await
        .unwrap();
    let body = w.ok("DELETE", "/api/integrations/acme", None).await;
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(w.list().await["installed"], json!([]));
    assert!(w.records().await.is_empty());
    assert!(!w.dir.path().join("acme").exists());
    let saved = runtime
        .call(|r| mochi_store::saved_integration_config_ids(r.connection()).unwrap())
        .await
        .unwrap();
    assert!(saved.is_empty());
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
    assert!(w.dir.path().join("acme/1.0.0").exists());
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
