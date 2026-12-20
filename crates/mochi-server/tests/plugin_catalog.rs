//! The official plugin catalog and the install of the OKX plugin on upgrade, against a local HTTP
//! server standing in for the release downloads. The official key is a test key
//! (`RuntimeOptions::official_key`) and the catalog's address the local server's
//! (`Catalog::for_test`, which also lets it be plain HTTP on loopback); both are test-seams only.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use http_body_util::BodyExt;
use mochi_core::paper::PaperStore;
use mochi_domain::{
    default_account_config, default_live_limits, AccountVenue, DataSource, PaperAccount,
};
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_protocol::PROTOCOL_VERSION;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::catalog::{Catalog, CATALOG_OFFLINE_TEXT};
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::SqlitePaperStore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tower::ServiceExt;

const HOST: &str = "localhost:8787";
const VERSION: &str = "9.9.9";
const CATALOG: &str = "/plugins.json";
const SIGNATURE: &str = "/plugins.json.minisig";
const PACKAGE: &str = "/okx.mochiplugin";
/// Always redirects to the package on a plain-HTTP host that is not loopback.
const MOVED: &str = "/moved";

// ---- the release downloads --------------------------------------------------------------------

type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// What the local server answers, by path, and every path asked for.
#[derive(Clone, Default)]
struct Files {
    bodies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
    /// A path whose next request waits: the first sender is told it arrived, and the
    /// answer goes out once the second receiver hears or its sender is dropped.
    holds: Arc<Mutex<HashMap<String, Hold>>>,
}

impl Files {
    fn put(&self, path: &str, body: Vec<u8>) {
        self.bodies.lock().unwrap().insert(path.to_string(), body);
    }

    fn remove(&self, path: &str) {
        self.bodies.lock().unwrap().remove(path);
    }

    fn asked_for(&self, path: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == path)
            .count()
    }

    /// Holds the next request for `path`: returns when it arrived, and what lets it go.
    fn hold(&self, path: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, reached_rx) = oneshot::channel();
        let (release_tx, release) = oneshot::channel();
        self.holds
            .lock()
            .unwrap()
            .insert(path.to_string(), (reached, release));
        (reached_rx, release_tx)
    }

    fn asked_any(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

async fn serve_file(State(files): State<Files>, uri: Uri) -> Response {
    let path = uri.path().to_string();
    files.asked.lock().unwrap().push(path.clone());
    let hold = files.holds.lock().unwrap().remove(&path);
    if let Some((reached, release)) = hold {
        let _ = reached.send(());
        let _ = release.await;
    }
    if path == MOVED {
        let location = format!("http://example.invalid{PACKAGE}");
        return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
    }
    match files.bodies.lock().unwrap().get(&path) {
        Some(body) => (StatusCode::OK, body.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn start_server(files: Files) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().fallback(serve_file).with_state(files);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The OKX plugin's package, signed by `key`. The executable is not a program: these tests only
/// install it.
fn package(key: &TestKey) -> Vec<u8> {
    package_at(key, VERSION)
}

fn package_at(key: &TestKey, version: &str) -> Vec<u8> {
    let mut manifest = serde_json::to_value(mochi_exchange_okx::manifest()).unwrap();
    manifest["version"] = json!(version);
    package_bytes(
        key,
        &manifest.to_string(),
        b"standing in for the OKX plugin",
        TARGET,
    )
}

/// `plugins.json` listing the OKX plugin for this computer at `url` with `sha256`.
fn catalog(url: &str, sha256: &str) -> Vec<u8> {
    json!({
        "format": 1,
        "plugins": [{
            "id": "okx",
            "name": "OKX",
            "version": VERSION,
            "protocol_version": PROTOCOL_VERSION,
            "targets": { TARGET: { "url": url, "sha256": sha256 } },
        }],
    })
    .to_string()
    .into_bytes()
}

/// The release as published: the catalog signed by `key`, and the package it lists.
fn publish(files: &Files, addr: SocketAddr, key: &TestKey) {
    let package = package(key);
    let catalog = catalog(&format!("http://{addr}{PACKAGE}"), &sha256(&package));
    files.put(SIGNATURE, key.sign(&catalog).into_bytes());
    files.put(CATALOG, catalog);
    files.put(PACKAGE, package);
}

/// Replaces the catalog with `catalog`, signed by `key`.
fn publish_catalog(files: &Files, key: &TestKey, catalog: Vec<u8>) {
    files.put(SIGNATURE, key.sign(&catalog).into_bytes());
    files.put(CATALOG, catalog);
}

// ---- the runtime ------------------------------------------------------------------------------

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = std::path::PathBuf::from(".");
    config
}

fn okx_account() -> PaperAccount {
    PaperAccount {
        id: "acct_okx".into(),
        name: "OKX".into(),
        source: DataSource::Live,
        venue: AccountVenue::okx_live(),
        market_exchange: None,
        exchange_uid: Some("42".into()),
        master_uid: None,
        group_label: None,
        live_limits: Some(default_live_limits()),
        is_demo: false,
        initial_balance: "1000".into(),
        wallet_balance: "0".into(),
        used_margin: "0".into(),
        realized_pnl: "0".into(),
        fees_paid: "0".into(),
        funding_paid: "0".into(),
        config: default_account_config(),
        created_at: 1_800_000_000_000,
    }
}

struct World {
    state: AppState,
    files: Files,
    official: TestKey,
    addr: SocketAddr,
    _dir: TempDir,
}

struct Setup {
    /// The owner has an OKX account from before plugins.
    okx_account: bool,
    /// Online, with the catalog at the local server; offline, none.
    online: bool,
    /// What the server holds when the runtime starts.
    release: fn(&Files, SocketAddr, &TestKey),
}

const UPGRADE: Setup = Setup {
    okx_account: true,
    online: true,
    release: publish,
};

/// Starts the runtime over a database that already holds what `setup` says, as after an
/// upgrade, and waits for its startup install to be done or skipped.
async fn world(setup: Setup) -> World {
    let w = start(setup, None).await;
    w.state.runtime.startup_install_for_test().await;
    w
}

/// [`world`] without the wait, its startup install held at `gate` when one is given.
async fn start(setup: Setup, gate: Option<Hold>) -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let files = Files::default();
    let addr = start_server(files.clone()).await;
    (setup.release)(&files, addr, &official);

    let db_path = dir.path().join("mochiprep.sqlite");
    if setup.okx_account {
        let store = SqlitePaperStore::new(mochi_store::open_database(&db_path).unwrap());
        store.insert_account(&okx_account()).unwrap();
    }
    let runtime = runtime(dir.path(), addr, &official, setup.online, gate);
    World {
        state: AppState::new(Arc::new(config()), runtime),
        files,
        official,
        addr,
        _dir: dir,
    }
}

/// A runtime over the database and plugins folder in `dir`.
fn runtime(
    dir: &std::path::Path,
    addr: SocketAddr,
    official: &TestKey,
    online: bool,
    gate: Option<Hold>,
) -> RuntimeHandle {
    let db_path = dir.join("mochiprep.sqlite");
    let mut options = RuntimeOptions::new(mochi_store::open_database(&db_path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.join("plugins"));
    options.official_key = Some(official.public_key_text());
    if online {
        options.plugin_catalog = Some(Catalog::for_test(format!("http://{addr}{CATALOG}")));
    }
    options.startup_install_gate = gate;
    RuntimeHandle::start(options).unwrap()
}

impl World {
    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", HOST)
            .header("authorization", format!("Bearer {}", self.state.token));
        let body = match body {
            Some(body) => {
                builder = builder.header("content-type", "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = app(self.state.clone())
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn upload(&self, bytes: Vec<u8>) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/api/exchange-plugins/upload")
            .header("host", HOST)
            .header("authorization", format!("Bearer {}", self.state.token))
            .header("content-type", "application/octet-stream")
            .body(Body::from(bytes))
            .unwrap();
        let response = app(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// Installs the OKX plugin at `version` signed by a third-party `key`, approving it.
    async fn install_third_party(&self, key: &TestKey, version: &str) {
        let (status, body) = self.upload(package_at(key, version)).await;
        assert_eq!(status, 200, "{body}");
        let (status, body) = self
            .send(
                "POST",
                "/api/exchange-plugins/approve",
                Some(json!({
                    "token": body["pending"]["token"],
                    "confirmation": format!("TRUST {}", key.key_id()),
                })),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }

    async fn list(&self) -> Value {
        let (status, body) = self.send("GET", "/api/exchange-plugins", None).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn install(&self) -> (u16, Value) {
        self.send(
            "POST",
            "/api/exchange-plugins/install",
            Some(json!({ "id": "okx" })),
        )
        .await
    }

    async fn records(&self) -> Vec<mochi_store::PluginRecord> {
        self.state
            .runtime
            .call(|r| mochi_store::plugins(r.connection()).unwrap())
            .await
            .unwrap()
    }

    /// Why the OKX plugin is still needed, as the list shows it.
    async fn okx_problem(&self) -> Value {
        let list = self.list().await;
        assert_eq!(list["installed"], json!([]), "{list}");
        assert_eq!(list["needed"][0]["id"], "okx", "{list}");
        list["needed"][0]["problem"].clone()
    }

    async fn shutdown(self) {
        self.state.runtime.shutdown().await;
    }

    /// Stops the runtime and starts another over the same data, online, waiting for its startup
    /// install to be done or skipped.
    async fn restart(self) -> World {
        self.state.runtime.shutdown().await;
        let runtime = runtime(self._dir.path(), self.addr, &self.official, true, None);
        runtime.startup_install_for_test().await;
        World {
            state: AppState::new(Arc::new(config()), runtime),
            ..self
        }
    }
}

fn available() -> Value {
    json!([{ "id": "okx", "name": "OKX", "version": VERSION }])
}

// ---- the tests --------------------------------------------------------------------------------

#[tokio::test]
async fn auto_install_when_okx_accounts_exist() {
    let w = world(UPGRADE).await;
    assert_eq!(w.files.asked_for(PACKAGE), 1);
    let list = w.list().await;
    let installed = &list["installed"][0];
    assert_eq!(installed["id"], "okx", "{list}");
    assert_eq!(installed["version"], VERSION);
    assert_eq!(installed["official"], true);
    assert_eq!(installed["keyId"], w.official.key_id());
    assert_eq!(installed["connect"]["trailingStop"], true, "{list}");
    assert_eq!(
        installed["connect"]["environments"],
        json!(["demo", "live"])
    );
    assert_eq!(
        installed["connect"]["credentialFields"][2]["name"],
        "passphrase"
    );
    assert_eq!(list["needed"], json!([]));
    assert_eq!(list["catalog"], json!({ "available": available() }));
    let records = w.records().await;
    assert_eq!(records.len(), 1);
    assert!(records[0].official && records[0].enabled);
    assert!(w._dir.path().join("plugins/okx").join(VERSION).is_dir());

    // Installed now, so a restart would not install it again; the catalog stays offered.
    let (status, body) = w.send("GET", "/api/exchange-plugins", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["catalog"]["available"], available());
    w.shutdown().await;
}

#[tokio::test]
async fn no_auto_install_without_okx_accounts() {
    let w = world(Setup {
        okx_account: false,
        ..UPGRADE
    })
    .await;
    // Nothing was fetched at startup.
    assert_eq!(w.files.asked_any(), 0);
    let list = w.list().await;
    assert_eq!(list["installed"], json!([]));
    assert_eq!(list["needed"], json!([]));
    // The list fetches the catalog, never a package.
    assert_eq!(list["catalog"], json!({ "available": available() }));
    assert_eq!(w.files.asked_for(CATALOG), 1);
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    // A second list uses the catalog it fetched.
    w.list().await;
    assert_eq!(w.files.asked_for(CATALOG), 1);
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn no_auto_install_offline() {
    let w = world(Setup {
        online: false,
        ..UPGRADE
    })
    .await;
    let list = w.list().await;
    assert_eq!(list["installed"], json!([]));
    // Still needed, and nothing went wrong: offline, nothing is tried.
    assert_eq!(list["needed"], json!([{ "id": "okx", "name": "OKX" }]));
    assert_eq!(
        list["catalog"],
        json!({ "available": [], "error": CATALOG_OFFLINE_TEXT })
    );
    let (status, body) = w.install().await;
    assert_eq!(
        (status, body),
        (400, json!({ "error": CATALOG_OFFLINE_TEXT }))
    );
    assert_eq!(w.files.asked_any(), 0);
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn unsigned_catalog_refused() {
    // No signature at all.
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            files.remove(SIGNATURE);
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(
        w.okx_problem().await,
        "Could not download the plugin catalog's signature: the server answered 404 Not Found"
    );
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    assert!(w.records().await.is_empty());
    w.shutdown().await;

    // Signed, by a key that is not the official one.
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            let catalog = files.bodies.lock().unwrap()[CATALOG].clone();
            publish_catalog(files, &TestKey::generate(), catalog);
        },
        ..UPGRADE
    })
    .await;
    let problem = "The plugin catalog's signature does not verify";
    assert_eq!(w.okx_problem().await, problem);
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    // The list says so too, and offers nothing from it.
    assert_eq!(
        w.list().await["catalog"],
        json!({ "available": [], "error": problem })
    );
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn catalog_hash_mismatch_refused() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            let other = sha256(b"another package");
            let catalog = catalog(&format!("http://{addr}{PACKAGE}"), &other);
            publish_catalog(files, key, catalog);
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(w.files.asked_for(PACKAGE), 1);
    assert_eq!(
        w.okx_problem().await,
        "The downloaded OKX plugin does not match the plugin catalog"
    );
    assert!(w.records().await.is_empty());
    assert!(!w._dir.path().join("plugins/okx").exists());
    w.shutdown().await;
}

/// The catalog's version is what the owner is asked about, so the package must be that one.
#[tokio::test]
async fn a_package_of_another_version_than_listed_refused() {
    let w = world(Setup {
        release: |files, addr, key| {
            let package = package_at(key, "9.9.8");
            let catalog = catalog(&format!("http://{addr}{PACKAGE}"), &sha256(&package));
            publish_catalog(files, key, catalog);
            files.put(PACKAGE, package);
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(
        w.okx_problem().await,
        "The plugin catalog lists version 9.9.9 of the OKX plugin, but its package is version 9.9.8"
    );
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn plain_http_package_refused() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            let package = files.bodies.lock().unwrap()[PACKAGE].clone();
            let url = format!("http://example.invalid{PACKAGE}");
            publish_catalog(files, key, catalog(&url, &sha256(&package)));
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(
        w.okx_problem().await,
        "Could not download the OKX plugin: only https:// addresses are fetched"
    );
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn redirect_to_plain_http_refused() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            let package = files.bodies.lock().unwrap()[PACKAGE].clone();
            let url = format!("http://{addr}{MOVED}");
            publish_catalog(files, key, catalog(&url, &sha256(&package)));
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(w.files.asked_for(MOVED), 1);
    assert_eq!(
        w.okx_problem().await,
        "Could not download the OKX plugin: only https:// addresses are fetched"
    );
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn no_package_for_this_computer() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            let mut catalog: Value =
                serde_json::from_slice(&files.bodies.lock().unwrap()[CATALOG]).unwrap();
            let targets = &mut catalog["plugins"][0]["targets"];
            let package = targets[TARGET].clone();
            *targets = json!({ "some-other-target": package });
            publish_catalog(files, key, catalog.to_string().into_bytes());
        },
        ..UPGRADE
    })
    .await;
    assert_eq!(
        w.okx_problem().await,
        format!("The plugin catalog has no OKX plugin for this computer ({TARGET})")
    );
    assert_eq!(w.files.asked_for(PACKAGE), 0);
    assert_eq!(w.list().await["catalog"], json!({ "available": [] }));
    w.shutdown().await;
}

#[tokio::test]
async fn auto_install_failure_leaves_retry() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            files.remove(PACKAGE);
        },
        ..UPGRADE
    })
    .await;
    let problem = "Could not download the OKX plugin: the server answered 404 Not Found";
    assert_eq!(w.okx_problem().await, problem);
    // It never tries again on its own.
    w.list().await;
    assert_eq!(w.files.asked_for(PACKAGE), 1);

    // Still missing: the retry fails the same way and says so.
    let (status, body) = w.install().await;
    assert_eq!((status, body), (400, json!({ "error": problem })));
    assert_eq!(w.files.asked_for(PACKAGE), 2);

    // Published now: the retry installs it, and the problem is gone.
    publish(&w.files, w.addr, &w.official);
    let (status, body) = w.install().await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["id"], "okx");
    assert_eq!(body["installed"]["official"], true);
    let list = w.list().await;
    assert_eq!(list["needed"], json!([]));
    assert_eq!(list["installed"][0]["version"], VERSION);
    assert_eq!(w.records().await.len(), 1);

    // An unknown id is not in the catalog.
    let (status, body) = w
        .send(
            "POST",
            "/api/exchange-plugins/install",
            Some(json!({ "id": "bybit" })),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "The plugin catalog has no Bybit plugin" })
        )
    );
    w.shutdown().await;
}

/// A catalog install that began with no OKX plugin never replaces one the owner installed while
/// it downloaded: it is refused before any account is disconnected, and the owner's stays.
#[tokio::test]
async fn a_late_download_never_replaces_a_plugin_installed_meanwhile() {
    let w = world(Setup {
        okx_account: false,
        ..UPGRADE
    })
    .await;
    let (reached, release) = w.files.hold(PACKAGE);
    let installing = tokio::spawn({
        let state = w.state.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/api/exchange-plugins/install")
                .header("host", HOST)
                .header("authorization", format!("Bearer {}", state.token))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "id": "okx" }).to_string()))
                .unwrap();
            let response = app(state).oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    });
    reached.await.unwrap();
    let (status, body) = w.upload(package_at(&w.official, "9.9.8")).await;
    assert_eq!(status, 200, "{body}");
    release.send(()).unwrap();

    assert_eq!(
        installing.await.unwrap(),
        (
            409,
            json!({ "error": "The OKX plugin was installed while the catalog's plugin was downloading. Nothing was changed." })
        )
    );
    let records = w.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].version, "9.9.8");
    assert!(w._dir.path().join("plugins/okx/9.9.8").is_dir());
    assert!(!w._dir.path().join("plugins/okx").join(VERSION).exists());
    w.shutdown().await;
}

/// The startup install decides to run and begins in one step: an official plugin uploaded just
/// before that step is never replaced, and nothing is downloaded.
#[tokio::test]
async fn the_startup_install_never_replaces_a_plugin_uploaded_before_it_begins() {
    let (reached_tx, reached) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let w = start(UPGRADE, Some((reached_tx, release_rx))).await;
    reached.await.unwrap();
    let (status, body) = w.upload(package_at(&w.official, "9.9.8")).await;
    assert_eq!(status, 200, "{body}");
    release.send(()).unwrap();
    w.state.runtime.startup_install_for_test().await;

    assert_eq!(w.files.asked_for(PACKAGE), 0);
    let records = w.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].version, "9.9.8");
    assert!(!w._dir.path().join("plugins/okx").join(VERSION).exists());
    let list = w.list().await;
    assert_eq!(list["needed"], json!([]), "{list}");
    w.shutdown().await;
}

/// Why a catalog install failed is forgotten once the plugin is installed or removed, so the
/// list never shows a reason that no longer holds.
#[tokio::test]
async fn a_removal_clears_why_a_catalog_install_failed() {
    let w = world(Setup {
        release: |files, addr, key| {
            publish(files, addr, key);
            files.remove(PACKAGE);
        },
        ..UPGRADE
    })
    .await;
    assert!(w.okx_problem().await.is_string());
    let publisher = TestKey::generate();
    w.install_third_party(&publisher, "9.9.8").await;

    // The catalog's would replace the third-party plugin: refused, and why is kept.
    publish(&w.files, w.addr, &w.official);
    let (status, body) = w.install().await;
    assert_eq!(
        (status, body),
        (
            409,
            json!({ "error": "A third-party OKX plugin is installed. Remove it first to install the official one." })
        )
    );

    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    // Needed again, with no stale reason.
    assert_eq!(w.okx_problem().await, Value::Null);
    w.shutdown().await;
}

/// The startup install is for owners upgrading from before plugins. Once the owner removes the
/// OKX plugin, a restart must not put it back; installing it by hand still works.
#[tokio::test]
async fn a_removed_okx_plugin_stays_removed_after_a_restart() {
    let w = world(UPGRADE).await;
    assert_eq!(w.files.asked_for(PACKAGE), 1);
    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);

    let w = w.restart().await;
    assert_eq!(w.files.asked_for(PACKAGE), 1);
    assert!(w.records().await.is_empty());
    assert_eq!(w.okx_problem().await, Value::Null);

    let (status, body) = w.install().await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.records().await.len(), 1);
    w.shutdown().await;
}

/// A removal during the startup install's download also counts: the download that ends
/// afterwards installs nothing.
#[tokio::test]
async fn a_removal_during_the_startup_download_is_kept() {
    let (reached_tx, reached) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let w = start(UPGRADE, Some((reached_tx, release_rx))).await;
    reached.await.unwrap();
    let (downloading, finish) = w.files.hold(PACKAGE);
    release.send(()).unwrap();
    downloading.await.unwrap();

    let (status, body) = w.upload(package_at(&w.official, "9.9.8")).await;
    assert_eq!(status, 200, "{body}");
    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    finish.send(()).unwrap();
    w.state.runtime.startup_install_for_test().await;

    assert!(w.records().await.is_empty());
    assert!(!w._dir.path().join("plugins/okx").join(VERSION).exists());
    w.shutdown().await;
}

// ---- updates -----------------------------------------------------------------------------------

impl World {
    /// A world without accounts where the owner uploaded the official OKX plugin at `version`.
    async fn with_official(version: &str) -> World {
        let w = world(Setup {
            okx_account: false,
            ..UPGRADE
        })
        .await;
        let (status, body) = w.upload(package_at(&w.official, version)).await;
        assert_eq!(status, 200, "{body}");
        w
    }

    /// Installs the catalog's plugin as the update dialog does.
    async fn confirmed_update(&self, version: &str, replaces: &str) -> (u16, Value) {
        self.send(
            "POST",
            "/api/exchange-plugins/install",
            Some(json!({ "id": "okx", "version": version, "replaces": replaces })),
        )
        .await
    }

    /// Makes the database refuse every plugin record from now on.
    fn refuse_records(&self) {
        mochi_store::open_database(&self._dir.path().join("mochiprep.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON exchange_plugins
                 BEGIN SELECT RAISE(FAIL, 'refused'); END",
            )
            .unwrap();
    }

    async fn update(&self) -> Value {
        self.list().await["installed"][0]["update"].clone()
    }

    async fn refusal(&self) -> String {
        let okx = mochi_domain::ExchangeId::okx();
        let error = self.state.runtime.unlisted(okx, "NVDAUSDT".into()).await;
        error.message().to_string()
    }
}

#[tokio::test]
async fn a_newer_official_version_is_offered_and_installed() {
    let w = World::with_official("9.9.9-dev.31").await;
    assert_eq!(w.update().await, json!({ "version": VERSION }));
    assert_eq!(
        w.refusal().await,
        "The OKX plugin 9.9.9-dev.31 does not list NVDAUSDT. Version 9.9.9 is available in \
         Settings > Exchanges and may add it."
    );

    let (status, body) = w.install().await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.list().await["installed"][0]["version"], VERSION);
    assert_eq!(w.update().await, Value::Null);
    assert_eq!(
        w.refusal().await,
        "NVDAUSDT is not a USDT perpetual MochiPrep can trade on OKX"
    );
    w.shutdown().await;
}

/// A release older than the installed Dev build, or the same version, is no update.
#[tokio::test]
async fn an_older_version_is_never_offered() {
    for version in ["9.9.10-dev.1", VERSION, "not-semver"] {
        let w = World::with_official(version).await;
        assert_eq!(w.update().await, Value::Null, "{version}");
        w.shutdown().await;
    }
}

/// The catalog has only official plugins, which never replace a third party's.
#[tokio::test]
async fn a_third_party_plugin_is_offered_no_update() {
    let w = world(Setup {
        okx_account: false,
        ..UPGRADE
    })
    .await;
    w.install_third_party(&TestKey::generate(), "1.0.0").await;
    assert_eq!(w.update().await, Value::Null);
    w.shutdown().await;
}

/// As after a switch from Dev to Stable: the plugin an earlier build took as official does not
/// run, and the catalog's is offered even though it is older.
#[tokio::test]
async fn an_official_plugin_under_another_key_is_invalid_until_reinstalled() {
    let w = World::with_official("9.9.10-dev.1").await;
    w.state.runtime.shutdown().await;

    let stable = TestKey::generate();
    publish(&w.files, w.addr, &stable);
    let w = World {
        state: AppState::new(
            Arc::new(config()),
            runtime(w._dir.path(), w.addr, &stable, true, None),
        ),
        official: stable,
        ..w
    };
    let plugin = w.list().await["installed"][0].clone();
    assert_eq!(plugin["state"], "invalid");
    assert!(
        plugin["problem"]
            .as_str()
            .unwrap()
            .contains("does not accept"),
        "{plugin}"
    );
    assert_eq!(
        plugin["update"],
        json!({ "version": VERSION, "reinstall": true })
    );

    let (status, body) = w.install().await;
    assert_eq!(status, 200, "{body}");
    let plugin = w.list().await["installed"][0].clone();
    assert_eq!(
        (&plugin["state"], &plugin["version"]),
        (&json!("stopped"), &json!(VERSION))
    );
    w.shutdown().await;
}

#[tokio::test]
async fn an_update_that_cannot_be_recorded_puts_the_earlier_plugin_back() {
    let w = World::with_official("1.0.0").await;
    w.refuse_records();

    assert_ne!(w.install().await.0, 200);
    let plugin = w.list().await["installed"][0].clone();
    assert_eq!(
        (&plugin["state"], &plugin["version"]),
        (&json!("stopped"), &json!("1.0.0"))
    );
    assert!(!w._dir.path().join("plugins/.replaced-okx").exists());
    w.shutdown().await;
}

/// The run that replaced the files ended before it recorded them.
#[tokio::test]
async fn an_update_cut_short_is_undone_at_the_next_start() {
    let w = World::with_official("1.0.0").await;
    w.state.runtime.shutdown().await;
    let plugins = w._dir.path().join("plugins");
    std::fs::rename(plugins.join("okx"), plugins.join(".replaced-okx")).unwrap();
    std::fs::create_dir_all(plugins.join("okx/.installing-9.9.9")).unwrap();

    let state = AppState::new(
        Arc::new(config()),
        runtime(w._dir.path(), w.addr, &w.official, true, None),
    );
    let w = World { state, ..w };
    let plugin = w.list().await["installed"][0].clone();
    assert_eq!(
        (&plugin["state"], &plugin["version"]),
        (&json!("stopped"), &json!("1.0.0"))
    );
    assert!(!plugins.join(".replaced-okx").exists());
    w.shutdown().await;
}

/// The owner agreed to one version in place of another. Neither may change unseen.
#[tokio::test]
async fn an_update_is_refused_once_the_offer_or_the_installed_plugin_changed() {
    let w = World::with_official("1.0.0").await;
    for (version, replaces) in [("9.9.8", "1.0.0"), (VERSION, "0.9.0")] {
        let (status, body) = w.confirmed_update(version, replaces).await;
        assert_eq!(status, 409, "{version} over {replaces}: {body}");
        assert_eq!(w.list().await["installed"][0]["version"], "1.0.0");
    }
    let (status, body) = w.confirmed_update(VERSION, "1.0.0").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.list().await["installed"][0]["version"], VERSION);

    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    assert_eq!(w.confirmed_update(VERSION, VERSION).await.0, 409);
    assert_eq!(w.list().await["installed"], json!([]));
    w.shutdown().await;
}

/// The files of another build of the same version, by the same key, pass for the recorded ones.
#[tokio::test]
async fn a_same_version_change_cut_short_is_undone_at_the_next_start() {
    let w = World::with_official("1.0.0").await;
    // A change that begins and is never recorded, as when the run ends in the middle of it.
    w.refuse_records();
    assert_ne!(w.install().await.0, 200);
    w.state.runtime.shutdown().await;
    let plugins = w._dir.path().join("plugins");
    copy_dir(&plugins.join("okx"), &plugins.join(".replaced-okx"));
    std::fs::write(plugins.join("okx/1.0.0/marker"), b"new files").unwrap();

    let w = w.restart().await;
    assert_eq!(w.list().await["installed"][0]["state"], "stopped");
    assert!(!plugins.join("okx/1.0.0/marker").exists());
    assert!(!plugins.join(".replaced-okx").exists());
    w.shutdown().await;
}

/// The run ended after it recorded a Dev plugin and before it deleted the earlier files. Stable
/// does not run that plugin, but it is the installed one.
#[tokio::test]
async fn a_recorded_plugin_this_build_refuses_keeps_its_files() {
    let w = World::with_official("9.9.10-dev.1").await;
    w.state.runtime.shutdown().await;
    let plugins = w._dir.path().join("plugins");
    copy_dir(
        &plugins.join("okx/9.9.10-dev.1"),
        &plugins.join(".replaced-okx/1.0.0"),
    );

    let stable = TestKey::generate();
    let state = AppState::new(
        Arc::new(config()),
        runtime(w._dir.path(), w.addr, &stable, true, None),
    );
    let w = World { state, ..w };
    assert_eq!(w.list().await["installed"][0]["state"], "invalid");
    assert!(plugins.join("okx/9.9.10-dev.1").exists());
    assert!(!plugins.join(".replaced-okx").exists());
    w.shutdown().await;
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}
