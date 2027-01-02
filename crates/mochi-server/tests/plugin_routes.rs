//! `/api/exchange-plugins`: the owner installs, approves, removes and retries exchange plugins.
//! Packages are signed with throwaway keys (`test_signer`); the official one is a test key the
//! runtime is told to treat as official (`RuntimeOptions::official_key`, test-seams only).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_core::paper::PaperStore;
use mochi_domain::{
    default_account_config, default_live_limits, AccountVenue, DataSource, PaperAccount,
};
use mochi_exchange_okx::mochi_okx::fake::{self, FakeOkx};
use mochi_plugin_host::package::TARGET;
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_host::PluginSource;
use mochi_server::config::{config_from, Config};
use mochi_server::runtime::catalog::CATALOG_OFFLINE_TEXT;
use mochi_server::runtime::live_feed::INSTALL_OKX_TEXT;
use mochi_server::runtime::{NewsService, OfflineNews};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_store::PluginRecord;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

#[path = "support/okx_plugin.rs"]
mod okx_plugin;

const HOST: &str = "localhost:8787";
const UPLOAD: &str = "/api/exchange-plugins/upload";
const ACCOUNT: &str = "acct_okx";

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = std::path::PathBuf::from(".");
    config
}

struct World {
    state: AppState,
    official: TestKey,
    _dir: TempDir,
}

/// A runtime with a plugins folder and a test key as the official one. `live`: the live feed
/// comes from the OKX plugin, as online.
fn options(dir: &TempDir, official: &TestKey, live: bool) -> RuntimeOptions {
    let db = mochi_store::open_in_memory().unwrap();
    let mut options = if live {
        RuntimeOptions::with_live_feed(db)
    } else {
        RuntimeOptions::new(db)
    };
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
    options.news = NewsService::with_transport(Arc::new(OfflineNews), Arc::new(|| 0));
    options.plugins_dir = Some(dir.path().to_path_buf());
    options.official_key = Some(official.public_key_text());
    options
}

fn world_with(options: impl FnOnce(&TempDir, &TestKey) -> RuntimeOptions) -> World {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let runtime = RuntimeHandle::start(options(&dir, &official)).unwrap();
    World {
        state: AppState::new(Arc::new(config()), runtime),
        official,
        _dir: dir,
    }
}

fn world(live: bool) -> World {
    world_with(|dir, key| options(dir, key, live))
}

/// The OKX plugin's package at `version`, signed by `key`. The executable is not a program, so
/// a start of it fails; these tests only install it.
fn package(key: &TestKey, version: &str) -> Vec<u8> {
    let mut manifest = serde_json::to_value(mochi_exchange_okx::manifest()).unwrap();
    manifest["version"] = json!(version);
    package_bytes(
        key,
        &manifest.to_string(),
        format!("standing in for the OKX plugin {version}").as_bytes(),
        TARGET,
    )
}

/// The key line of a minisign public key text, as the API shows it.
fn key_line(key: &TestKey) -> String {
    key.public_key_text().lines().nth(1).unwrap().to_string()
}

/// `POST /api/exchange-plugins/approve`, on its own so a test can spawn it.
async fn approve(state: AppState, token: &Value, confirmation: &str) -> (u16, Value) {
    let body = json!({ "token": token, "confirmation": confirmation }).to_string();
    let request = Request::builder()
        .method("POST")
        .uri("/api/exchange-plugins/approve")
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let response = app(state).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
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
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        match body {
            Some(body) => {
                self.send_bytes(
                    method,
                    path,
                    Some("application/json"),
                    body.to_string().into_bytes(),
                )
                .await
            }
            None => self.send_bytes(method, path, None, Vec::new()).await,
        }
    }

    async fn upload(&self, bytes: Vec<u8>) -> (u16, Value) {
        self.send_bytes("POST", UPLOAD, Some("application/octet-stream"), bytes)
            .await
    }

    async fn approve(&self, token: &Value, confirmation: &str) -> (u16, Value) {
        approve(self.state.clone(), token, confirmation).await
    }

    async fn list(&self) -> Value {
        let (status, body) = self.send("GET", "/api/exchange-plugins", None).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn records(&self) -> Vec<PluginRecord> {
        self.state
            .runtime
            .call(|r| mochi_store::plugins(r.connection()).unwrap())
            .await
            .unwrap()
    }

    async fn live_detail(&self) -> Option<String> {
        let feeds = self.state.runtime.call(|r| r.feeds()).await.unwrap();
        feeds[1].detail.clone()
    }

    /// Installs `package` signed by a third-party `key`, approving it.
    async fn install_third_party(&self, key: &TestKey, version: &str) -> Value {
        let (status, body) = self.upload(package(key, version)).await;
        assert_eq!(status, 200, "{body}");
        let token = body["pending"]["token"].clone();
        let (status, body) = self
            .approve(&token, &format!("TRUST {}", key.key_id()))
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn shutdown(self) {
        self.state.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn official_upload_installs() {
    let w = world(true);
    let (status, list) = w.send("GET", "/api/exchange-plugins", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        list,
        json!({
            "installed": [],
            "needed": [],
            // These runtimes have no catalog, as offline.
            "catalog": { "available": [], "error": CATALOG_OFFLINE_TEXT },
        })
    );
    // No plugin yet: the live feed says to install it.
    assert_eq!(w.live_detail().await.as_deref(), Some(INSTALL_OKX_TEXT));

    let (status, body) = w.upload(package(&w.official, "9.9.9")).await;
    assert_eq!(status, 200, "{body}");
    let installed = &body["installed"];
    assert_eq!(installed["id"], "okx");
    assert_eq!(installed["name"], "OKX");
    assert_eq!(installed["version"], "9.9.9");
    assert_eq!(installed["official"], true);
    assert_eq!(installed["keyId"], w.official.key_id());
    assert_eq!(installed["publisherKey"], key_line(&w.official));
    assert!(body.get("pending").is_none());

    let list = w.list().await;
    assert_eq!(list["installed"].as_array().unwrap().len(), 1);
    assert_eq!(list["installed"][0]["version"], "9.9.9");
    let records = w.records().await;
    assert_eq!(records.len(), 1);
    assert!(records[0].official);
    assert!(records[0].enabled);
    // Without a restart, the live feed is now the plugin's.
    assert_eq!(w.live_detail().await, None);

    // Removed: the row, the files, and the feed goes back to asking for the plugin.
    let (status, body) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!((status, body), (200, json!({ "ok": true })));
    assert_eq!(w.list().await["installed"], json!([]));
    assert!(w.records().await.is_empty());
    assert!(!w._dir.path().join("okx").exists());
    assert_eq!(w.live_detail().await.as_deref(), Some(INSTALL_OKX_TEXT));

    let (status, body) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 404, "{body}");
    w.shutdown().await;
}

#[tokio::test]
async fn third_party_needs_typed_trust() {
    let w = world(false);
    let publisher = TestKey::generate();
    let (status, body) = w.upload(package(&publisher, "9.9.9")).await;
    assert_eq!(status, 200, "{body}");
    let pending = &body["pending"];
    assert_eq!(pending["id"], "okx");
    assert_eq!(pending["name"], "OKX");
    assert_eq!(pending["version"], "9.9.9");
    assert_eq!(pending["keyId"], publisher.key_id());
    assert_eq!(pending["publisherKey"], key_line(&publisher));
    assert_eq!(
        pending["domains"],
        json!(mochi_exchange_okx::manifest().domains)
    );
    let token = pending["token"].clone();
    assert!(token.as_str().is_some_and(|token| token.len() >= 32));
    // Held, not installed.
    assert_eq!(w.list().await["installed"], json!([]));
    assert!(w.records().await.is_empty());

    let phrase = format!("Type exactly: TRUST {}", publisher.key_id());
    for wrong in [
        "TRUST".to_string(),
        format!("trust {}", publisher.key_id()),
        format!("TRUST {}", w.official.key_id()),
        format!(" TRUST {}", publisher.key_id()),
    ] {
        let (status, body) = w.approve(&token, &wrong).await;
        assert_eq!((status, body), (400, json!({ "error": phrase })), "{wrong}");
    }
    assert!(w.records().await.is_empty());

    let (status, body) = w
        .approve(&token, &format!("TRUST {}", publisher.key_id()))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["official"], false);
    assert_eq!(body["installed"]["keyId"], publisher.key_id());
    let records = w.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].publisher_key, publisher.public_key_text());
    assert!(!records[0].official);
    assert!(records[0].approved_at.is_some());
    assert_eq!(w.list().await["installed"][0]["keyId"], publisher.key_id());

    // A token works once.
    let (status, body) = w
        .approve(&token, &format!("TRUST {}", publisher.key_id()))
        .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = w
        .approve(
            &json!("no-such-token"),
            &format!("TRUST {}", publisher.key_id()),
        )
        .await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn an_upload_waits_ten_minutes_for_its_approval() {
    let w = world(false);
    let publisher = TestKey::generate();
    let (_, body) = w.upload(package(&publisher, "9.9.9")).await;
    let token = body["pending"]["token"].clone();
    tokio::time::advance(Duration::from_secs(10 * 60 + 1)).await;
    let (status, body) = w
        .approve(&token, &format!("TRUST {}", publisher.key_id()))
        .await;
    assert_eq!(status, 404);
    assert_eq!(
        body["error"],
        "That upload is no longer waiting for approval. Upload the plugin again."
    );
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn changed_key_needs_new_approval() {
    let w = world(false);
    let first = TestKey::generate();
    w.install_third_party(&first, "9.9.9").await;

    // An update signed by the approved key installs at once.
    let (status, body) = w.upload(package(&first, "9.9.10")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["version"], "9.9.10");
    let records = w.records().await;
    assert_eq!(records[0].version, "9.9.10");
    assert!(records[0].approved_at.is_some());

    // One signed by another key waits for its own approval; the approved one stays.
    let second = TestKey::generate();
    let (status, body) = w.upload(package(&second, "9.9.11")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["pending"]["keyId"], second.key_id());
    let token = body["pending"]["token"].clone();
    let records = w.records().await;
    assert_eq!(records[0].publisher_key, first.public_key_text());
    assert_eq!(records[0].version, "9.9.10");
    let listed = w.list().await;
    assert_eq!(listed["installed"][0]["keyId"], first.key_id());
    assert_eq!(listed["installed"][0]["version"], "9.9.10");

    // The phrase names the new key, not the approved one.
    let (status, _) = w
        .approve(&token, &format!("TRUST {}", first.key_id()))
        .await;
    assert_eq!(status, 400);
    let (status, body) = w
        .approve(&token, &format!("TRUST {}", second.key_id()))
        .await;
    assert_eq!(status, 200, "{body}");
    let records = w.records().await;
    assert_eq!(records[0].publisher_key, second.public_key_text());
    assert_eq!(records[0].version, "9.9.11");
    assert!(records[0].approved_at.is_some());
    w.shutdown().await;
}

#[tokio::test]
async fn official_and_third_party_never_replace_each_other() {
    let w = world(false);
    let (status, _) = w.upload(package(&w.official, "9.9.9")).await;
    assert_eq!(status, 200);
    let publisher = TestKey::generate();
    let (status, body) = w.upload(package(&publisher, "9.9.10")).await;
    assert_eq!(
        (status, body),
        (
            409,
            json!({ "error": "MochiPrep's own OKX plugin is installed. Remove it first to install another publisher's." })
        )
    );
    assert!(w.records().await[0].official);

    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    w.install_third_party(&publisher, "9.9.10").await;
    let (status, body) = w.upload(package(&w.official, "9.9.11")).await;
    assert_eq!(
        (status, body),
        (
            409,
            json!({ "error": "A third-party OKX plugin is installed. Remove it first to install MochiPrep's own." })
        )
    );
    assert!(!w.records().await[0].official);
    w.shutdown().await;
}

#[tokio::test]
async fn a_package_that_does_not_verify_is_refused() {
    let w = world(false);
    let mut bytes = package(&w.official, "9.9.9");
    // The executable no longer matches the signed hash.
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["executable"] = json!("c29tZXRoaW5nIGVsc2U=");
    bytes = serde_json::to_vec(&value).unwrap();
    let (status, body) = w.upload(bytes).await;
    assert_eq!(
        (status, body),
        (
            400,
            json!({ "error": "The plugin file does not match its signature" })
        )
    );
    let (status, _) = w.upload(b"not a package".to_vec()).await;
    assert_eq!(status, 400);
    assert!(w.records().await.is_empty());
    w.shutdown().await;
}

#[tokio::test]
async fn upload_over_limit_413() {
    let w = world(false);
    let limit = 64 * 1024 * 1024;
    let (status, body) = w.upload(vec![b' '; limit + 1]).await;
    assert_eq!(
        (status, body),
        (413, json!({ "error": "Request body is too large" }))
    );
    // A package is bytes, not JSON.
    let (status, _) = w
        .send_bytes(
            "POST",
            UPLOAD,
            Some("application/json"),
            package(&w.official, "9.9.9"),
        )
        .await;
    assert_eq!(status, 415);
    // Every other route keeps its own limit.
    let (status, _) = w
        .send_bytes(
            "POST",
            "/api/exchange-plugins/approve",
            Some("application/json"),
            vec![b' '; 256 * 1024 + 1],
        )
        .await;
    assert_eq!(status, 413);
    w.shutdown().await;
}

fn okx_account() -> PaperAccount {
    PaperAccount {
        id: ACCOUNT.into(),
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

#[tokio::test]
async fn remove_disarms_and_disconnects_first() {
    let okx = FakeOkx::new();
    let w = world_with(|dir, key| {
        let mut options = options(dir, key, false);
        okx_plugin::install_trading(&mut options, &okx);
        options
    });
    let rt = &w.state.runtime;
    rt.call(|r| r.engine().store().insert_account(&okx_account()).unwrap())
        .await
        .unwrap();
    rt.attach_okx_for_test(ACCOUNT, fake::credentials(), true)
        .await
        .unwrap();
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    assert_eq!(status[0]["connected"], true);
    assert_eq!(status[0]["armed"], true);
    assert_eq!(status[0]["plugin"]["state"], "running");

    let (status, body) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!((status, body), (200, json!({ "ok": true })));
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    assert_eq!(status[0]["accountId"], ACCOUNT, "the account row stays");
    assert_eq!(status[0]["connected"], false);
    assert_eq!(status[0]["armed"], false);
    assert_eq!(
        status[0]["plugin"],
        json!({
            "state": "missing",
            "problem": "Needs the OKX plugin. Install it in Settings > Exchanges.",
        })
    );
    // The account now needs its plugin.
    let list = w.list().await;
    assert_eq!(list["needed"], json!([{ "id": "okx", "name": "OKX" }]));
    // A reconnect is refused until the plugin is back.
    let error = rt
        .attach_okx_for_test(ACCOUNT, fake::credentials(), true)
        .await
        .unwrap_err();
    assert_eq!(
        error.message(),
        "Needs the OKX plugin. Install it in Settings > Exchanges."
    );
    w.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn crashed_then_retry() {
    let broken = Arc::new(AtomicBool::new(true));
    let w = world_with(|dir, key| {
        let mut options = options(dir, key, false);
        // Recorded as installed, run in this process: dies at once while `broken` is set.
        mochi_store::upsert_plugin(
            &options.db,
            &PluginRecord {
                id: "okx".into(),
                version: mochi_exchange_okx::manifest().version,
                publisher_key: key.public_key_text(),
                official: true,
                enabled: true,
                approved_at: None,
            },
        )
        .unwrap();
        let PluginSource::InProcess(run) = okx_plugin::source(Default::default) else {
            unreachable!()
        };
        let broken = broken.clone();
        okx_plugin::install(
            &mut options,
            PluginSource::InProcess(Arc::new(move |input, output| {
                if broken.load(Ordering::SeqCst) {
                    Box::pin(async {})
                } else {
                    run(input, output)
                }
            })),
        );
        options
    });
    let supervisor = w
        .state
        .runtime
        .call(|r| {
            r.plugins()
                .venue(&mochi_domain::ExchangeId::okx())
                .unwrap()
                .0
        })
        .await
        .unwrap();
    assert!(supervisor.link().await.is_err());
    let list = w.list().await;
    assert_eq!(list["installed"][0]["state"], "crashed");
    assert!(list["installed"][0]["problem"]
        .as_str()
        .unwrap()
        .starts_with("The plugin kept stopping and was not restarted"));

    broken.store(false, Ordering::SeqCst);
    // Ids are lowercased, as for a removal: `OKX` retries the `okx` plugin.
    let (status, body) = w
        .send("POST", "/api/exchange-plugins/OKX/retry", None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["state"], "running");
    assert!(body["installed"].get("problem").is_none());
    assert_eq!(w.list().await["installed"][0]["state"], "running");

    let (status, _) = w
        .send("POST", "/api/exchange-plugins/bybit/retry", None)
        .await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

/// A plugin whose files failed their check when the server started is checked again on retry,
/// and once it passes, the live feed is its own without a restart.
#[tokio::test(start_paused = true)]
async fn retry_reloads_a_plugin_that_failed_its_check() {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    // Installed and recorded by a first run.
    let first = RuntimeHandle::start(options(&dir, &official, false)).unwrap();
    let w = World {
        state: AppState::new(Arc::new(config()), first),
        official,
        _dir: dir,
    };
    let (status, _) = w.upload(package(&w.official, "9.9.9")).await;
    assert_eq!(status, 200);
    let db = w
        .state
        .runtime
        .call(|r| mochi_store::plugins(r.connection()).unwrap())
        .await
        .unwrap();
    w.state.runtime.shutdown().await;

    // Its signature is damaged before the next start.
    let signature = w
        ._dir
        .path()
        .join("okx")
        .join("9.9.9")
        .join("manifest.json.minisig");
    let good = std::fs::read(&signature).unwrap();
    std::fs::write(&signature, b"damaged").unwrap();
    let second = options(&w._dir, &w.official, true);
    mochi_store::upsert_plugin(&second.db, &db[0]).unwrap();
    let w = World {
        state: AppState::new(Arc::new(config()), RuntimeHandle::start(second).unwrap()),
        ..w
    };
    let listed = w.list().await;
    assert_eq!(listed["installed"][0]["state"], "invalid");
    assert_eq!(
        listed["installed"][0]["problem"],
        "The plugin's signature does not verify"
    );
    assert!(w
        .live_detail()
        .await
        .is_some_and(|detail| detail.starts_with("The OKX plugin cannot start")));

    // Repaired, then retried.
    std::fs::write(&signature, good).unwrap();
    let (status, body) = w
        .send("POST", "/api/exchange-plugins/okx/retry", None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_ne!(body["installed"]["state"], "invalid");
    // The feed is the plugin's own now. Its executable is not a program, so with time paused
    // the plugin may already have crashed: the feed says so, not that it cannot start.
    let detail = w.live_detail().await;
    assert!(
        detail
            .as_deref()
            .is_none_or(|detail| detail.starts_with("The plugin kept stopping")),
        "{detail:?}"
    );
    w.shutdown().await;
}

#[tokio::test]
async fn a_declared_length_over_the_limit_is_refused_unread() {
    let w = world(false);
    let request = Request::builder()
        .method("POST")
        .uri(UPLOAD)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", w.state.token))
        .header("content-type", "application/octet-stream")
        .header("content-length", (64 * 1024 * 1024 + 1).to_string())
        .body(Body::from("small"))
        .unwrap();
    let response = app(w.state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 413);
    w.shutdown().await;
}

/// The OKX plugin from the fake, connected for an armed account through the seam.
async fn trading_world(okx: &Arc<FakeOkx>) -> World {
    let w = world_with(|dir, key| {
        let mut options = options(dir, key, false);
        okx_plugin::install_trading(&mut options, okx);
        options
    });
    let rt = &w.state.runtime;
    rt.call(|r| r.engine().store().insert_account(&okx_account()).unwrap())
        .await
        .unwrap();
    rt.attach_okx_for_test(ACCOUNT, fake::credentials(), true)
        .await
        .unwrap();
    w
}

#[tokio::test]
async fn installing_over_a_running_plugin_disconnects_its_accounts_first() {
    let okx = FakeOkx::new();
    let w = trading_world(&okx).await;
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    assert_eq!(status[0]["plugin"]["state"], "running");

    let (status, body) = w.upload(package(&w.official, "9.9.9")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["version"], "9.9.9");
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    assert_eq!(status[0]["accountId"], ACCOUNT);
    assert_eq!(status[0]["connected"], false);
    assert_eq!(status[0]["armed"], false);
    w.shutdown().await;
}

/// A request that goes away part way through an install does not leave the exchange "being
/// changed": the install finishes on its own, and the next change goes through.
#[tokio::test]
async fn an_install_whose_request_goes_away_still_finishes() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let (entered, entered_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let w = world_with(|dir, key| {
        let mut options = options(dir, key, false);
        let PluginSource::InProcess(run) = okx_plugin::source(Default::default) else {
            unreachable!()
        };
        let gate = gate.clone();
        // The running plugin's first start says it began, then waits at the gate, so stopping
        // it waits for the gate too.
        okx_plugin::install(
            &mut options,
            PluginSource::InProcess(Arc::new(move |input, output| {
                let gate = gate.clone();
                let _ = entered.send(());
                let serve = run(input, output);
                Box::pin(async move {
                    gate.notified().await;
                    serve.await
                })
            })),
        );
        options
    });
    let mut entered = entered_rx;
    let mut steps = w.state.runtime.plugin_changes_for_test().await.unwrap();
    let supervisor = w
        .state
        .runtime
        .call(|r| {
            r.plugins()
                .venue(&mochi_domain::ExchangeId::okx())
                .unwrap()
                .0
        })
        .await
        .unwrap();
    let starting = tokio::spawn(async move { supervisor.link().await.map(|_| ()) });
    entered.recv().await.unwrap();

    // The install begins, then waits for that start to finish; its request goes away meanwhile.
    let upload = tokio::spawn({
        let state = w.state.clone();
        let bytes = package(&w.official, "9.9.9");
        async move {
            let request = Request::builder()
                .method("POST")
                .uri(UPLOAD)
                .header("host", HOST)
                .header("authorization", format!("Bearer {}", state.token))
                .header("content-type", "application/octet-stream")
                .body(Body::from(bytes))
                .unwrap();
            app(state).oneshot(request).await.unwrap().status()
        }
    });
    let okx = mochi_domain::ExchangeId::okx();
    assert_eq!(
        steps.recv().await,
        Some(mochi_server::runtime::plugins::PluginChangeStep::Begun(
            okx.clone()
        ))
    );
    assert!(
        !upload.is_finished(),
        "the install was still stopping the plugin"
    );
    upload.abort();
    let _ = upload.await;
    gate.notify_one();
    starting.await.unwrap().unwrap();

    assert_eq!(
        steps.recv().await,
        Some(mochi_server::runtime::plugins::PluginChangeStep::Finished(
            okx
        )),
        "the install finished without its request"
    );
    assert_eq!(w.list().await["installed"][0]["version"], "9.9.9");
    let (status, body) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!((status, body), (200, json!({ "ok": true })));
    w.shutdown().await;
}

/// An approval refused because the official plugin came in meanwhile keeps the upload held, so
/// it can be approved once that one is removed, without uploading it again.
#[tokio::test]
async fn a_refused_approval_keeps_the_upload() {
    let w = world(false);
    let publisher = TestKey::generate();
    let (_, body) = w.upload(package(&publisher, "9.9.9")).await;
    let token = body["pending"]["token"].clone();
    let (status, _) = w.upload(package(&w.official, "9.9.8")).await;
    assert_eq!(status, 200);
    let phrase = format!("TRUST {}", publisher.key_id());
    let (status, _) = w.approve(&token, &phrase).await;
    assert_eq!(status, 409);

    let (status, _) = w.send("DELETE", "/api/exchange-plugins/okx", None).await;
    assert_eq!(status, 200);
    let (status, body) = w.approve(&token, &phrase).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed"]["official"], false);
    // Installed, it is no longer held.
    let (status, _) = w.approve(&token, &phrase).await;
    assert_eq!(status, 404);
    w.shutdown().await;
}

/// Two approvals of one upload install it once: one that begins after the other installed it
/// finds the upload no longer held, and changes nothing.
#[tokio::test]
async fn an_upload_approved_twice_installs_once() {
    let w = world(false);
    let publisher = TestKey::generate();
    let (_, body) = w.upload(package(&publisher, "9.9.9")).await;
    let token = body["pending"]["token"].clone();
    let phrase = format!("TRUST {}", publisher.key_id());
    let mut steps = w.state.runtime.plugin_changes_for_test().await.unwrap();

    // The first approval passes its check, then waits before its install begins.
    let (reached, release) = w.state.runtime.hold_next_install_for_test().await.unwrap();
    let first = tokio::spawn({
        let (state, token, phrase) = (w.state.clone(), token.clone(), phrase.clone());
        async move { approve(state, &token, &phrase).await }
    });
    reached.await.unwrap();
    let (status, body) = w.approve(&token, &phrase).await;
    assert_eq!(status, 200, "{body}");
    release.send(()).unwrap();

    assert_eq!(
        first.await.unwrap(),
        (
            404,
            json!({ "error": "That upload is no longer waiting for approval. Upload the plugin again." })
        )
    );
    let okx = mochi_domain::ExchangeId::okx();
    use mochi_server::runtime::plugins::PluginChangeStep::{Begun, Finished};
    assert_eq!(steps.recv().await, Some(Begun(okx.clone())));
    assert_eq!(steps.recv().await, Some(Finished(okx)));
    assert!(steps.try_recv().is_err(), "the install ran once");
    assert_eq!(w.records().await.len(), 1);
    w.shutdown().await;
}

/// The id in a removal is checked, and lowercased, before anything changes: an id that names no
/// plugin leaves the exchange's accounts connected and armed, and `OKX` removes the `okx` plugin.
#[tokio::test]
async fn a_removal_checks_its_id_before_it_disconnects_anything() {
    let okx = FakeOkx::new();
    let w = trading_world(&okx).await;
    let (_, body) = w.upload(package(&w.official, "9.9.9")).await;
    assert_eq!(body["installed"]["version"], "9.9.9", "{body}");
    // The upload disconnected the account; connect it again on the test's plugin.
    w.state
        .runtime
        .set_plugin_for_test(
            "okx",
            okx_plugin::source({
                let okx = okx.clone();
                move || okx_plugin::trading_options(&okx)
            }),
            mochi_exchange_okx::manifest(),
        )
        .await
        .unwrap();
    w.state
        .runtime
        .attach_okx_for_test(ACCOUNT, fake::credentials(), true)
        .await
        .unwrap();

    for bad in ["con", "o.k", "okx-"] {
        let (status, body) = w
            .send("DELETE", &format!("/api/exchange-plugins/{bad}"), None)
            .await;
        assert_eq!(status, 404, "{bad}: {body}");
        let (_, status) = w.send("GET", "/api/exchange/status", None).await;
        assert_eq!(status[0]["connected"], true, "{bad}");
        assert_eq!(status[0]["armed"], true, "{bad}");
    }

    let (status, body) = w.send("DELETE", "/api/exchange-plugins/OKX", None).await;
    assert_eq!((status, body), (200, json!({ "ok": true })));
    assert!(w.records().await.is_empty());
    assert!(!w._dir.path().join("okx").exists());
    let (_, status) = w.send("GET", "/api/exchange/status", None).await;
    assert_eq!(status[0]["connected"], false);
    w.shutdown().await;
}
