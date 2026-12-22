//! The official catalog of integration plugins, against a local HTTP server standing in for the
//! release downloads, with a test key as the official one.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use futures_util::FutureExt;
use http_body_util::BodyExt;
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_server::config::config_from;
use mochi_server::runtime::catalog::{Catalog, CATALOG_OFFLINE_TEXT};
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

#[path = "support/release_files.rs"]
mod release_files;
use release_files::{sha256, start_server, Files};

const CATALOG: &str = "/integrations.json";
const PACKAGE: &str = "/discord.mochiplugin";
const VERSION: &str = "9.9.9";
const SCOPES: [&str; 6] = [
    "notify",
    "read",
    "act",
    "act_confirmed",
    "instruct",
    "settings",
];

struct World {
    state: AppState,
    files: Files,
    official: TestKey,
    addr: SocketAddr,
    dir: TempDir,
}

async fn world(online: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let files = Files::default();
    let addr = start_server(files.clone()).await;
    World {
        state: state(&dir, addr, &official, online),
        files,
        official,
        addr,
        dir,
    }
}

/// A server over the data in `dir`, as a build that takes `official` as the official key.
fn state(dir: &TempDir, addr: SocketAddr, official: &TestKey, online: bool) -> AppState {
    let db = mochi_store::open_database(&dir.path().join("state.sqlite")).unwrap();
    let mut options = RuntimeOptions::new(db);
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.path().join("plugins"));
    options.official_key = Some(official.public_key_text());
    if online {
        let catalog = Catalog::for_test(format!("http://{addr}{CATALOG}"));
        options.integration_catalog = Some(catalog);
    }
    let mut config = config_from(|_| None);
    config.data_dir = ".".into();
    let runtime = RuntimeHandle::start(options).unwrap();
    AppState::new(Arc::new(config), runtime)
}

/// The real plugin's manifest. The executable is not a program: these tests only install it.
fn manifest(version: &str) -> Value {
    let text = include_str!("../../mochi-integration-discord/manifest.json");
    let mut manifest: Value = serde_json::from_str(text).unwrap();
    manifest["version"] = json!(version);
    manifest
}

fn package(key: &TestKey, manifest: &Value) -> Vec<u8> {
    package_bytes(key, &manifest.to_string(), b"not a program", TARGET)
}

impl World {
    /// Publishes a release whose catalog lists `package` as Discord `version`.
    fn publish(&self, version: &str, package: Vec<u8>) {
        let url = format!("http://{}{PACKAGE}", self.addr);
        let target = json!({ "url": url, "sha256": sha256(&package) });
        let plugin = |id: &str, name: &str, protocol: u32, triple: &str| {
            json!({
                "id": id, "name": name, "version": version, "protocol_version": protocol,
                "targets": { triple: target }
            })
        };
        let catalog = json!({
            "format": 1,
            "plugins": [
                plugin("discord", "Discord", 1, TARGET),
                // For a newer MochiPrep, and for other computers.
                plugin("newer", "Newer", 2, TARGET),
                plugin("elsewhere", "Elsewhere", 1, "some-other-target"),
            ]
        });
        let catalog = catalog.to_string().into_bytes();
        let signature = self.official.sign(&catalog).into_bytes();
        self.files.put(&format!("{CATALOG}.minisig"), signature);
        self.files.put(CATALOG, catalog);
        self.files.put(PACKAGE, package);
    }

    fn publish_official(&self, version: &str) {
        self.publish(version, package(&self.official, &manifest(version)));
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let body = body.map_or(Vec::new(), |body| body.to_string().into_bytes());
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost:8787")
            .header("authorization", format!("Bearer {}", self.state.token))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let response = app(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.send("GET", path, None).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn catalog(&self) -> Value {
        self.get("/api/integrations/catalog").await
    }

    async fn installed(&self) -> Value {
        self.get("/api/integrations").await["installed"].clone()
    }

    async fn install(&self, id: &str) -> (u16, Value) {
        let body = json!({ "id": id });
        self.send("POST", "/api/integrations/install", Some(body))
            .await
    }

    async fn approve(&self, pending: &Value) -> (u16, Value) {
        let body = json!({ "token": pending["token"], "confirmation": "" });
        self.send("POST", "/api/integrations/approve", Some(body))
            .await
    }

    /// The install is refused with `error`, and leaves nothing behind.
    async fn refuses(&self, id: &str, error: &str) {
        let answer = self.install(id).await;
        assert_eq!(answer, (400, json!({ "error": error })));
        assert_eq!(self.installed().await, json!([]));
        assert!(!self.dir.path().join("plugins/discord").exists());
    }
}

#[tokio::test]
async fn the_catalog_offers_official_integrations() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let offered = json!([{ "id": "discord", "name": "Discord", "version": VERSION }]);
    for _ in 0..2 {
        assert_eq!(w.catalog().await, json!({ "available": offered }));
    }
    assert_eq!(w.files.asked_for(CATALOG), 1);
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn an_install_waits_for_approval_then_runs() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let (status, body) = w.install("discord").await;
    assert_eq!(status, 200, "{body}");
    let pending = &body["pending"];
    assert_eq!(pending["id"], "discord");
    assert_eq!(pending["version"], VERSION);
    assert_eq!(pending["official"], true);
    for scope in SCOPES {
        let scopes = pending["newScopes"].as_array().unwrap();
        assert!(scopes.contains(&json!(scope)), "{scopes:?}");
    }
    assert!(!w.dir.path().join("plugins/discord").exists());
    assert_eq!(w.installed().await, json!([]));

    let (status, body) = w.approve(pending).await;
    assert_eq!(status, 200, "{body}");
    let installed = w.installed().await;
    assert_eq!(installed[0]["id"], "discord");
    assert_eq!(installed[0]["official"], true);
    assert_eq!(installed[0]["enabled"], true);
    assert!(w.dir.path().join("plugins/discord").join(VERSION).is_dir());
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn an_update_with_the_same_scopes_needs_no_approval() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let (_, body) = w.install("discord").await;
    assert_eq!(w.approve(&body["pending"]).await.0, 200);
    w.publish_official("9.9.10");
    let (status, body) = w.install("discord").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["version"], "9.9.10");
    // The install read the catalog again, so the list offers no older one.
    assert_eq!(w.catalog().await["available"][0]["version"], "9.9.10");
    w.state.runtime.shutdown().await;
}

/// As after a switch from Dev to Stable: the plugin signed for the other channel does not run,
/// and the catalog's takes its place with everything the owner set.
#[tokio::test]
async fn the_other_channels_plugin_is_replaced_and_keeps_its_settings() {
    let w = world(true).await;
    w.publish_official("9.9.10-dev.1");
    let (_, body) = w.install("discord").await;
    assert_eq!(w.approve(&body["pending"]).await.0, 200);
    let key = w.installed().await[0]["publisherKey"].clone();
    let access = json!({ "users": [{ "id": "42", "label": "Me", "ping": true }], "chats": [] });
    let mut listed = access.clone();
    listed["publisherKey"] = key.clone();
    for (path, body) in [
        (
            "config",
            json!({ "publisherKey": key, "values": { "token": "not a real token" } }),
        ),
        ("access", listed),
    ] {
        let path = format!("/api/integrations/discord/{path}");
        let (status, answer) = w.send("PUT", &path, Some(body)).await;
        assert_eq!(status, 200, "{path}: {answer}");
    }
    w.state.runtime.shutdown().await;
    // The run that installed it ended before it deleted the files it had replaced.
    let plugins = w.dir.path().join("plugins");
    std::fs::create_dir_all(plugins.join(".replaced-discord/1.0.0")).unwrap();

    let stable = TestKey::generate();
    let w = World {
        state: state(&w.dir, w.addr, &stable, true),
        official: stable,
        ..w
    };
    w.publish_official(VERSION);
    let plugin = w.installed().await[0].clone();
    assert_eq!(plugin["state"], "invalid");
    let problem = plugin["problem"].as_str().unwrap();
    assert!(problem.contains("does not accept"), "{problem}");
    assert!(plugins.join("discord/9.9.10-dev.1").is_dir());
    assert!(!plugins.join(".replaced-discord").exists());

    // Another key than the one approved, so it asks again.
    let (status, body) = w.install("discord").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.approve(&body["pending"]).await.0, 200);
    let plugin = w.installed().await[0].clone();
    assert_eq!(plugin["version"], VERSION);
    assert_ne!(plugin["state"], "invalid");
    assert_eq!(plugin["configured"], json!(["token"]));
    // Saved without `open`, the market chart is open, as for a list from before there was one.
    let mut kept = access;
    kept["open"] = json!(["chart"]);
    assert_eq!(plugin["access"], kept);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_package_not_signed_by_mochiprep_is_refused() {
    let w = world(true).await;
    let other = TestKey::generate();
    w.publish(VERSION, package(&other, &manifest(VERSION)));
    let error = "The plugin is signed by a different key than the one trusted";
    w.refuses("discord", error).await;
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_package_holding_another_plugin_is_refused() {
    let w = world(true).await;
    let mut other = manifest(VERSION);
    other["id"] = json!("other");
    w.publish(VERSION, package(&w.official, &other));
    let error = "The plugin catalog's Discord package holds another plugin";
    w.refuses("discord", error).await;

    let mut exchange = serde_json::to_value(mochi_exchange_okx::manifest()).unwrap();
    exchange["id"] = json!("discord");
    w.publish(VERSION, package(&w.official, &exchange));
    let error = "This is an exchange plugin. Install it in Settings > Exchanges.";
    w.refuses("discord", error).await;
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_plugin_that_is_not_offered_is_refused() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let error = "The plugin catalog has no telegram plugin";
    w.refuses("telegram", error).await;
    w.refuses("../discord", "That is not a plugin id").await;
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_second_install_waits_for_the_first() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let (reached, release) = w.files.hold(PACKAGE);
    let second = async {
        reached.await.unwrap();
        let (status, body) = w.install("discord").await;
        release.send(()).unwrap();
        assert_eq!(status, 409, "{body}");
    };
    let ((status, body), ()) = tokio::join!(w.install("discord"), second);
    assert_eq!(status, 200, "{body}");
    // Once it is done, another may begin.
    assert_eq!(w.install("discord").await.0, 200);
    w.state.runtime.shutdown().await;
}

/// The browser goes away right after asking.
#[tokio::test]
async fn an_abandoned_install_does_not_block_the_next() {
    let w = world(true).await;
    w.publish_official(VERSION);
    let abandoned = w.state.runtime.download_integration("discord".into());
    assert!(abandoned.now_or_never().is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (status, body) = w.install("discord").await;
        if status == 200 {
            break;
        }
        assert_eq!(status, 409, "{body}");
        assert!(std::time::Instant::now() < deadline, "still blocked");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn offline_there_is_no_catalog() {
    let w = world(false).await;
    let offline = json!({ "available": [], "error": CATALOG_OFFLINE_TEXT });
    assert_eq!(w.catalog().await, offline);
    w.refuses("discord", CATALOG_OFFLINE_TEXT).await;
    assert_eq!(w.files.asked_any(), 0);
    w.state.runtime.shutdown().await;
}

/// A catalog that is slow, or fails, holds up nothing else on the page.
#[tokio::test]
async fn the_installed_list_never_waits_for_the_catalog() {
    let w = world(true).await;
    let (reached, release) = w.files.hold(CATALOG);
    let list = async {
        reached.await.unwrap();
        assert_eq!(w.installed().await, json!([]));
        release.send(()).unwrap();
    };
    let (catalog, ()) = tokio::join!(w.catalog(), list);
    let error = "Could not download the plugin catalog: the server answered 404 Not Found";
    assert_eq!(catalog, json!({ "available": [], "error": error }));
    w.state.runtime.shutdown().await;
}
