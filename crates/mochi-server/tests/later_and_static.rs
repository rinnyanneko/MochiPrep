//! The exchange writes on an empty database, persisted read models and the embedded web build.
//!
//! Their reads against Node are byte-checked in `golden_api.rs`; this file covers what the Node
//! script cannot show: exchange writes refused before OKX, the read models in states the script never
//! reaches (a locked vault, saved OKX keys, a zero balance), the startup seeding over a restart,
//! and the static files.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use mochi_server::config::{config_from, Config};
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "localhost:8787";

/// A stand-in for `apps/web/dist`, which a checkout may not have built.
#[derive(RustEmbed)]
#[folder = "tests/web"]
struct TestWeb;

#[path = "support/okx_plugin.rs"]
mod okx_plugin;

fn config() -> Config {
    let mut config = config_from(|_| None);
    config.data_dir = PathBuf::from(".");
    config
}

fn options(db: rusqlite::Connection) -> RuntimeOptions {
    // A short tape: these tests never step far, and the full one takes a while to generate.
    let mut options = RuntimeOptions::new(db);
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    // OKX accounts' closed positions are matched to pairs by the OKX plugin's instrument ids.
    // Nothing here connects, so the plugin never starts.
    okx_plugin::install(
        &mut options,
        okx_plugin::source(mochi_exchange_okx::OkxPluginOptions::default),
    );
    options
}

fn state_on(db: rusqlite::Connection) -> AppState {
    AppState::new(
        Arc::new(config()),
        RuntimeHandle::start(options(db)).unwrap(),
    )
}

fn state() -> AppState {
    state_on(mochi_store::open_in_memory().unwrap())
}

async fn respond(state: &AppState, request: Request<Body>) -> Response {
    app(state.clone()).oneshot(request).await.unwrap()
}

async fn body_bytes(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

/// One API request with the session token; the status and the parsed body.
async fn send(state: &AppState, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(Body::from(body.unwrap_or("").to_string()))
        .unwrap();
    let response = respond(state, request).await;
    let status = response.status().as_u16();
    (
        status,
        serde_json::from_slice(&body_bytes(response).await).unwrap(),
    )
}

async fn get(state: &AppState, path: &str) -> Value {
    let (status, body) = send(state, "GET", path, None).await;
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

/// Runs SQL on the runtime's database.
/// A provider for agents that never run: inserting an agent needs one.
const PROVIDER: &str = "INSERT OR IGNORE INTO providers (id,name,kind,base_url,default_model,input_price,output_price,extra_headers,created_at) VALUES ('p','Gateway','OPENAI_COMPATIBLE',NULL,'m',NULL,NULL,'{}',1)";
/// The row the removed mock AI provider had in every database.
const LEGACY_MOCK: &str = "INSERT INTO providers (id,name,kind,base_url,default_model,input_price,output_price,extra_headers,created_at) VALUES ('mock','Mock AI (offline demo)','MOCK',NULL,'mock-momentum-v1',NULL,NULL,'{}',0)";

async fn sql(state: &AppState, statements: impl Into<String>) {
    let statements = statements.into();
    state
        .runtime
        .call(move |runtime| runtime.connection().execute_batch(&statements).unwrap())
        .await
        .unwrap();
}

/// The exchange writes, as `apps/server/src/app.ts` registers them. On an empty database none
/// of them can reach OKX: the connect body fails its schema and the others have no account.
const EXCHANGE_WRITES: &[(&str, &str, u16)] = &[
    ("POST", "/api/exchange/okx/connect", 400),
    ("POST", "/api/exchange/okx/acct_1/disconnect", 404),
    ("POST", "/api/exchange/okx/acct_1/arm", 404),
    ("POST", "/api/exchange/okx/acct_1/disarm", 404),
];

#[tokio::test]
async fn exchange_writes_without_an_account_or_a_valid_body_are_refused() {
    let state = state();
    for (method, path, expected) in EXCHANGE_WRITES {
        for body in [
            None,
            Some("{}"),
            Some(r#"{"password":"long enough password"}"#),
        ] {
            let (status, answer) = send(&state, method, path, body).await;
            assert_eq!(status, *expected, "{method} {path} {body:?}: {answer}");
            if *expected == 404 {
                assert_eq!(answer, json!({ "error": "Unknown account" }));
            }
        }
        // Fastify parses the body before any handler runs, so bad JSON is still Node's 400.
        let (status, body) = send(&state, method, path, Some("{")).await;
        assert_eq!(status, 400, "{method} {path}: {body}");
    }
    // Nothing was written.
    assert_eq!(get(&state, "/api/accounts").await, json!([]));
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn later_reads_on_an_empty_database() {
    let state = state();
    for path in [
        "/api/agents",
        "/api/signals",
        "/api/decisions",
        "/api/arena",
        "/api/exchange/status",
    ] {
        assert_eq!(get(&state, path).await, json!([]), "{path}");
    }
    assert_eq!(get(&state, "/api/vault").await, json!({ "status": "OFF" }));
    // The mock AI was removed, so nothing is seeded.
    assert_eq!(get(&state, "/api/providers").await, json!([]));
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_locked_vault_hides_plaintext_keys_and_saved_okx_keys_show() {
    let state = state();
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"OKX","source":"LIVE"}"#),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    sql(
        &state,
        "INSERT INTO vault_keys (id,kind,params,created_at) VALUES ('password','scrypt','{}',1);
         INSERT INTO providers (id,name,kind,base_url,default_model,input_price,output_price,
           extra_headers,created_at) VALUES ('prov_a','A','OPENAI',NULL,'m',NULL,3,'{\"x-k\":\"v\"}',2);
         INSERT INTO provider_keys (provider_id,api_key,updated_at) VALUES ('prov_a','sk-not-shown',1);",
    )
    .await;
    let id_for_sql = id.clone();
    state
        .runtime
        .call(move |runtime| {
            let conn = runtime.connection();
            conn.execute(
                "UPDATE accounts SET venue='OKX_LIVE' WHERE id=?1",
                [&id_for_sql],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sealed_exchange_credentials (account_id,sealed,updated_at)
                 VALUES (?1,'sealed',1)",
                [&id_for_sql],
            )
            .unwrap();
        })
        .await
        .unwrap();

    assert_eq!(
        get(&state, "/api/vault").await,
        json!({ "status": "LOCKED" })
    );
    let providers = get(&state, "/api/providers").await;
    // Node holds no keys in memory while locked.
    let gateway = &providers[0];
    assert_eq!(gateway["id"], "prov_a");
    assert_eq!(gateway["hasKey"], false);
    assert_eq!(gateway["headerNames"], json!(["x-k"]));
    // A REAL column read back as JS writes it: 3, not 3.0.
    let (_, text) = raw_get(&state, "/api/providers").await;
    assert!(
        text.contains(r#""inputPricePerMTok":null,"outputPricePerMTok":3,"#),
        "{text}"
    );
    assert!(
        !text.contains("sk-not-shown") && !text.contains("\"v\""),
        "{text}"
    );

    let statuses = get(&state, "/api/exchange/status").await;
    assert_eq!(
        statuses,
        json!([{
            "accountId": id, "name": "OKX", "venue": "OKX_LIVE", "connected": false,
            "saved": true, "armed": false, "healthy": false, "lastSyncAt": null, "error": null,
            "limits": {
                "maxLeverage": 3, "maxRiskPerTradePct": 0.5, "maxDailyLossPct": 2,
                "maxOpenPositions": 2, "requireStopLoss": true, "maxQuoteAgeSec": 10,
                "maxNotional": 100,
            },
            "plugin": { "state": "stopped" },
        }])
    );
    state.runtime.shutdown().await;
}

async fn raw_get(state: &AppState, path: &str) -> (u16, String) {
    let request = Request::get(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token))
        .body(Body::empty())
        .unwrap();
    let response = respond(state, request).await;
    let status = response.status().as_u16();
    (
        status,
        String::from_utf8(body_bytes(response).await).unwrap(),
    )
}

#[tokio::test]
async fn arena_return_is_null_for_a_zero_balance() {
    let state = state();
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"Empty","source":"REPLAY","initialBalance":"0"}"#),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    state
        .runtime
        .call(move |runtime| {
            runtime.connection().execute(PROVIDER, []).unwrap();
            runtime
                .connection()
                .execute(
                    "INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,
                     account_id,risk,interval_sec,status,running,created_at)
                     VALUES ('agent_z','Z','p','m','BTCUSDT','15m','',?1,'{}',900,'IDLE',0,1)",
                    [&id],
                )
                .unwrap()
        })
        .await
        .unwrap();
    let arena = get(&state, "/api/arena").await;
    // decimal.js: 0 / 0 is NaN, which JSON.stringify writes as null.
    assert_eq!(arena[0]["returnPct"], Value::Null);
    assert_eq!(arena[0]["isMock"], false);
    assert_eq!(arena[0]["providerName"], "Gateway");
    assert_eq!(arena[0]["estimatedAiCost"], Value::Null);
    // Opening the account recorded its first equity point.
    assert_eq!(arena[0]["curve"][0]["equity"], json!(0));
    state.runtime.shutdown().await;
}

/// An OKX account first connected with dust in it, then funded by a transfer, shared by three
/// agents: two on BTC, one on ETH.
async fn exchange_arena_fixture() -> AppState {
    exchange_arena_fixture_on(state()).await
}

async fn exchange_arena_fixture_on(state: AppState) -> AppState {
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"OKX","source":"LIVE"}"#),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    sql(
        &state,
        format!(
            "DELETE FROM equity_history;
             DELETE FROM ledger_events;
             UPDATE accounts SET id='acct_x',venue='OKX_LIVE',exchange_uid='42',
               initial_balance='0.0000000006' WHERE id='{id}';"
        ),
    )
    .await;
    sql(
        &state,
        "INSERT INTO equity_history (account_id,ts,equity,wallet,unrealized) VALUES
           ('acct_x',10,'0.0000000006','0.0000000006','0'),('acct_x',20,'50','50','0');
         INSERT OR IGNORE INTO providers (id,name,kind,base_url,default_model,input_price,output_price,extra_headers,created_at) VALUES ('p','Gateway','OPENAI_COMPATIBLE',NULL,'m',NULL,NULL,'{}',1);
         INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,account_id,risk,
           interval_sec,status,running,created_at) VALUES
           ('agent_a','A','p','m','BTCUSDT','15m','','acct_x','{}',900,'IDLE',0,5),
           ('agent_b','B','p','m','BTCUSDT','15m','','acct_x','{}',900,'IDLE',0,5),
           ('agent_c','C','p','m','ETHUSDT','15m','','acct_x','{}',900,'IDLE',0,5);
         INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,leverage,
           reduce_only,close_position,status,filled_quantity,reserved_margin,agent_id,
           created_at,updated_at) VALUES
           ('o_a','acct_x','c3','BTCUSDT','BUY','MARKET','1',1,0,0,'FILLED','1','0','agent_a',8,8),
           ('o_c1','acct_x','c4','ETHUSDT','BUY','MARKET','1',1,0,0,'FILLED','1','0','agent_c',6,6),
           ('o_c2','acct_x','c5','ETHUSDT','BUY','MARKET','1',1,0,0,'FILLED','1','0','agent_c',8,8),
           ('o_c3','acct_x','c6','ETHUSDT','BUY','LIMIT','1',1,0,0,'CANCELED','0','0','agent_c',
             100000,100000);
         INSERT INTO fills (id,order_id,account_id,symbol,side,quantity,price,fee,realized_pnl,
           liquidity,ts) VALUES
           ('f_a','o_a','acct_x','BTCUSDT','BUY','1','75000','0.01','0','TAKER',8),
           ('f_c1','o_c1','acct_x','ETHUSDT','BUY','1','3000','0.03','0','TAKER',6),
           ('f_c2','o_c2','acct_x','ETHUSDT','BUY','1','3000','0.03','0','TAKER',8);
         INSERT INTO exchange_order_executions (order_id,trade_id,executed_at) VALUES
           ('o_a','1',8),('o_c1','2',6),('o_c2','3',8);
         -- OKX's history: an ETH position from before agent C existed, two it traded (one closed by
         -- a stop OKX triggered, so with no local fill), one the owner traded in the OKX app long
         -- after (C's only order then never filled), and a BTC one.
         INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type) VALUES
           ('acct_x','e1',3,'ETH-USDT-SWAP',4,'9','2'),
           ('acct_x','e1',6,'ETH-USDT-SWAP',7,'1.45','2'),
           ('acct_x','e1',8,'ETH-USDT-SWAP',9,'-0.5','2'),
           ('acct_x','e1',100000,'ETH-USDT-SWAP',100001,'100','2'),
           -- Opened by the owner seconds after C's last fill: that fill was another position's.
           ('acct_x','e1',15000,'ETH-USDT-SWAP',15001,'7','2'),
           ('acct_x','b1',6,'BTC-USDT-SWAP',7,'5','2');
         UPDATE exchange_position_history SET opening_side='BUY';",
    )
    .await;
    state
}

#[tokio::test]
async fn arena_attributes_exchange_pnl_per_agent_and_ignores_deposits() {
    let state = exchange_arena_fixture().await;
    let arena = get(&state, "/api/arena").await;
    let row = |id: &str| {
        arena
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agentId"] == id)
            .unwrap()
            .clone()
    };

    // The only agent on ETH owns the ETH positions it traded since it was created, and neither
    // one from before nor the owner's own. The deposit is in no one's result.
    let c = row("agent_c");
    assert_eq!(c["attribution"], "AGENT");
    assert_eq!(c["equity"], "50");
    assert_eq!(c["pnl"], "0.95");
    assert_eq!(c["realizedPnl"], "0.95");
    assert_eq!(c["returnPct"], Value::Null);
    assert_eq!(c["maxDrawdownPct"], Value::Null);
    assert_eq!(c["tradeCount"], 2);
    assert_eq!(c["winRatePct"], json!(50));
    assert_eq!(c["curve"], json!([]));

    // One-way mode nets two agents' BTC into one OKX position, so neither result is knowable.
    for (id, trades) in [("agent_a", 1), ("agent_b", 0)] {
        let shared = row(id);
        assert_eq!(shared["attribution"], "SHARED", "{id}");
        assert_eq!(shared["pnl"], Value::Null, "{id}");
        assert_eq!(shared["realizedPnl"], Value::Null, "{id}");
        assert_eq!(shared["returnPct"], Value::Null, "{id}");
        assert_eq!(shared["winRatePct"], Value::Null, "{id}");
        assert_eq!(shared["tradeCount"], trades, "{id}");
    }
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn arena_ignores_manual_positions_adjacent_to_an_agent_execution() {
    let state = exchange_arena_fixture().await;
    sql(
        &state,
        "INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type) VALUES
           ('acct_x','e1',5,'ETH-USDT-SWAP',5,'11','2'),
           ('acct_x','e1',10,'ETH-USDT-SWAP',11,'22','2');
         UPDATE exchange_position_history SET opening_side='BUY';",
    )
    .await;
    let arena = get(&state, "/api/arena").await;
    let c = arena
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agentId"] == "agent_c")
        .unwrap();
    assert_eq!(c["pnl"], "0.95");
    assert_eq!(c["tradeCount"], 2);
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn arena_preserves_shared_position_after_one_agent_is_deleted() {
    let state = exchange_arena_fixture().await;
    sql(
        &state,
        "UPDATE exchange_position_history SET closed_at=10 WHERE pos_id='b1';
         INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,leverage,
           reduce_only,close_position,status,filled_quantity,reserved_margin,agent_id,
           created_at,updated_at) VALUES
           ('o_b','acct_x','cb','BTCUSDT','BUY','MARKET','1',1,0,0,'FILLED','1','0','agent_b',9,9);
         INSERT INTO fills (id,order_id,account_id,symbol,side,quantity,price,fee,realized_pnl,
           liquidity,ts) VALUES ('f_b','o_b','acct_x','BTCUSDT','BUY','1','75000','0','0','TAKER',9);
         INSERT INTO exchange_order_executions (order_id,trade_id,executed_at) VALUES ('o_b','4',9);
         DELETE FROM agents WHERE id='agent_b';",
    )
    .await;
    let arena = get(&state, "/api/arena").await;
    let a = arena
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agentId"] == "agent_a")
        .unwrap();
    assert_eq!(a["attribution"], "SHARED");
    assert_eq!(a["pnl"], Value::Null);
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn arena_paper_rows_keep_account_returns() {
    let state = state();
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"Paper","source":"REPLAY","initialBalance":"1000"}"#),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    sql(
        &state,
        format!(
            "{PROVIDER};
             INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,account_id,
               risk,interval_sec,status,running,created_at)
             VALUES ('agent_p','P','p','m','BTCUSDT','15m','','{id}','{{}}',900,'IDLE',0,1)"
        ),
    )
    .await;
    let arena = get(&state, "/api/arena").await;
    assert_eq!(arena[0]["attribution"], "ACCOUNT");
    assert_eq!(arena[0]["pnl"], "0");
    assert_eq!(arena[0]["returnPct"], json!(0));
    assert_eq!(arena[0]["maxDrawdownPct"], json!(0));
    assert_eq!(arena[0]["curve"][0]["equity"], json!(1000));
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_restart_pauses_busy_agents_and_keeps_a_mock_provider_they_use() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let state = state_on(mochi_store::open_database(&path).unwrap());
    let (_, account) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"A","source":"REPLAY"}"#),
    )
    .await;
    let id = account["id"].as_str().unwrap().to_string();
    state
        .runtime
        .call(move |runtime| {
            let insert = "INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,
                account_id,risk,interval_sec,status,running,next_run_at,status_detail,created_at)
                VALUES (?1,?1,'mock','m','BTCUSDT','15m','',?2,'{}',900,?3,?4,5,'before',?5)";
            let conn = runtime.connection();
            // A database from before the mock AI was removed, whose agents still use it.
            conn.execute(LEGACY_MOCK, []).unwrap();
            for (n, (agent, status, running)) in [
                ("running", "WAITING", 1),
                ("analyzing", "ANALYZING", 0),
                ("executing", "EXECUTING", 0),
                ("idle", "IDLE", 0),
                ("failed", "ERROR", 0),
            ]
            .into_iter()
            .enumerate()
            {
                conn.execute(
                    insert,
                    rusqlite::params![agent, id, status, running, n as i64],
                )
                .unwrap();
            }
        })
        .await
        .unwrap();
    state.runtime.shutdown().await;

    let state = state_on(mochi_store::open_database(&path).unwrap());
    let agents = get(&state, "/api/agents").await;
    let summary: Vec<(String, String, bool, Value, Value)> = agents
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["id"].as_str().unwrap().to_string(),
                a["status"].as_str().unwrap().to_string(),
                a["running"].as_bool().unwrap(),
                a["nextRunAt"].clone(),
                a["statusDetail"].clone(),
            )
        })
        .collect();
    let paused = || json!("Paused because the backend restarted");
    assert_eq!(
        summary,
        [
            (
                "running".into(),
                "PAUSED".into(),
                false,
                Value::Null,
                paused()
            ),
            (
                "analyzing".into(),
                "PAUSED".into(),
                false,
                Value::Null,
                paused()
            ),
            (
                "executing".into(),
                "PAUSED".into(),
                false,
                Value::Null,
                paused()
            ),
            (
                "idle".into(),
                "IDLE".into(),
                false,
                json!(5),
                json!("before")
            ),
            (
                "failed".into(),
                "ERROR".into(),
                false,
                json!(5),
                json!("before")
            ),
        ]
    );
    // Agents still point at the mock provider, so it stays, renamed so the user sees why.
    let providers = get(&state, "/api/providers").await;
    assert_eq!(providers.as_array().unwrap().len(), 1, "{providers}");
    assert_eq!(providers[0]["name"], "Mock AI (removed)");
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn the_old_demo_data_and_an_unused_mock_provider_go_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let state = state_on(mochi_store::open_database(&path).unwrap());
    let (_, kept) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"Mine","source":"REPLAY"}"#),
    )
    .await;
    let (_, demo) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"Demo terminal","source":"REPLAY"}"#),
    )
    .await;
    let demo_id = demo["id"].as_str().unwrap().to_string();
    sql(
        &state,
        format!(
            "{LEGACY_MOCK};
             UPDATE accounts SET is_demo=1 WHERE id='{demo_id}';
             INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,account_id,
               risk,interval_sec,status,running,is_demo,created_at)
             VALUES ('agent_demo','Momentum Mochi','mock','mock-momentum-v1','BTCUSDT','15m','',
               '{demo_id}','{{}}',900,'IDLE',0,1,1);
             INSERT INTO settings (key,value) VALUES ('demo.active','true');"
        ),
    )
    .await;
    state.runtime.shutdown().await;

    let state = state_on(mochi_store::open_database(&path).unwrap());
    let accounts = get(&state, "/api/accounts").await;
    let ids: Vec<&str> = accounts
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [kept["id"].as_str().unwrap()]);
    assert_eq!(get(&state, "/api/agents").await, json!([]));
    assert_eq!(get(&state, "/api/providers").await, json!([]));
    let setting = state
        .runtime
        .call(|r| mochi_store::get_setting::<Value>(r.connection(), "demo.active").unwrap())
        .await
        .unwrap();
    assert_eq!(setting, None);
    state.runtime.shutdown().await;
}

/// An agent of the user's own on a demo account keeps that account: deleting it would leave the
/// agent pointing at nothing, which the database refuses, and the app would not start.
#[tokio::test]
async fn a_demo_account_the_user_s_agent_trades_on_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mochiprep.db");
    let state = state_on(mochi_store::open_database(&path).unwrap());
    let (_, demo) = send(
        &state,
        "POST",
        "/api/accounts",
        Some(r#"{"name":"Demo terminal","source":"REPLAY"}"#),
    )
    .await;
    let demo_id = demo["id"].as_str().unwrap().to_string();
    sql(
        &state,
        format!(
            "{LEGACY_MOCK};
             UPDATE accounts SET is_demo=1 WHERE id='{demo_id}';
             INSERT INTO providers (id,name,kind,base_url,default_model,created_at)
             VALUES ('mine','Mine','OPENAI',NULL,'m',1);
             INSERT INTO agents (id,name,provider_id,model,symbol,timeframe,strategy,account_id,
               risk,interval_sec,status,running,is_demo,created_at)
             VALUES ('agent_mine','Mine','mine','m','BTCUSDT','15m','',
               '{demo_id}','{{}}',900,'IDLE',0,0,1);
             INSERT INTO settings (key,value) VALUES ('demo.active','true');"
        ),
    )
    .await;
    state.runtime.shutdown().await;

    let state = state_on(mochi_store::open_database(&path).unwrap());
    let accounts = get(&state, "/api/accounts").await;
    let account = accounts
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == demo_id.as_str())
        .expect("the account the agent trades on is kept");
    assert_eq!(account["isDemo"], false);
    let agents = get(&state, "/api/agents").await;
    assert_eq!(agents[0]["id"], "agent_mine");
    state.runtime.shutdown().await;
}

// ---- static files -----------------------------------------------------------------------------

fn web_state() -> AppState {
    let mut state = state();
    state.web = TestWeb::get;
    state
}

/// A page load: no token, as a browser sends none for `/` or its assets.
fn page(path: &str) -> axum::http::request::Builder {
    Request::get(path).header("host", HOST)
}

fn fixture_file(name: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/web")
            .join(name),
    )
    .unwrap()
}

#[tokio::test]
async fn index_and_assets_are_served_with_cache_headers() {
    let state = web_state();
    for (path, file, content_type) in [
        ("/", "index.html", "text/html; charset=UTF-8"),
        ("/index.html", "index.html", "text/html; charset=UTF-8"),
        (
            "/assets/app-1a2b3c.js",
            "assets/app-1a2b3c.js",
            "text/javascript; charset=UTF-8",
        ),
        ("/mochi.svg", "mochi.svg", "image/svg+xml"),
    ] {
        let response = respond(&state, page(path).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers().clone();
        assert_eq!(headers["cache-control"], "public, max-age=0", "{path}");
        assert_eq!(headers["content-type"], content_type, "{path}");
        // No other page may frame the interface and steer clicks on its order buttons.
        let csp = "frame-ancestors 'none'; frame-src 'none'";
        assert_eq!(headers["content-security-policy"], csp, "{path}");
        let etag = headers["etag"].to_str().unwrap().to_string();
        assert!(
            etag.starts_with('"') && etag.ends_with('"') && etag.len() == 66,
            "{path}: {etag}"
        );
        assert_eq!(body_bytes(response).await, fixture_file(file), "{path}");

        // A revalidation with the same tag is answered without the body.
        let request = page(path)
            .header("if-none-match", &etag)
            .body(Body::empty())
            .unwrap();
        let response = respond(&state, request).await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(response.headers()["etag"], etag.as_str());
        assert_eq!(response.headers()["content-security-policy"], csp);
        assert!(body_bytes(response).await.is_empty());
    }

    // HEAD: the same headers and no body.
    let request = Request::head("/")
        .header("host", HOST)
        .body(Body::empty())
        .unwrap();
    let response = respond(&state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=UTF-8"
    );
    assert!(body_bytes(response).await.is_empty());
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn only_files_of_the_build_are_served() {
    let state = web_state();
    for path in [
        "/missing.js",
        // No SPA fallback: the web app routes by `#`, so a deep path is just missing.
        "/settings",
        "/assets/",
        "/assets/../index.html",
        "/assets/..%2Findex.html",
        // Paths are looked up in the embedded build undecoded and never joined onto a disk
        // directory: encoded dots and drive letters name no file, and a backslash is refused.
        "/%2e%2e/x",
        "/assets/%2e%2e/index.html",
        r"/assets\..\index.html",
        "/assets%5C..%5Cindex.html",
        "/C:/Windows/win.ini",
        "//index.html",
        "/API/health",
        "//api/health",
    ] {
        let response = respond(&state, page(path).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            serde_json::from_slice::<Value>(&body_bytes(response).await).unwrap(),
            json!({ "error": "Not found" })
        );
    }
    // Only GET and HEAD read files.
    let request = Request::post("/index.html")
        .header("host", HOST)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        respond(&state, request).await.status(),
        StatusCode::NOT_FOUND
    );
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn without_a_web_build_there_is_no_ui() {
    let mut state = state();
    state.web = |_| None;
    let response = respond(&state, page("/").body(Body::empty()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // The API is unaffected.
    assert_eq!(get(&state, "/api/vault").await, json!({ "status": "OFF" }));
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn unknown_host_static_403() {
    let state = web_state();
    for path in ["/", "/index.html", "/assets/app-1a2b3c.js", "/missing.js"] {
        for (host, origin, error) in [
            ("evil.invalid", None, "Host not allowed"),
            (HOST, Some("http://evil.invalid"), "Origin not allowed"),
        ] {
            let mut request = Request::get(path).header("host", host);
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            let response = respond(&state, request.body(Body::empty()).unwrap()).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path} {host}");
            assert_eq!(
                serde_json::from_slice::<Value>(&body_bytes(response).await).unwrap(),
                json!({ "error": error })
            );
        }
    }
    state.runtime.shutdown().await;
}

#[tokio::test]
async fn arena_ignores_cross_margin_boundaries_and_only_counts_full_closes() {
    let state = exchange_arena_fixture().await;
    sql(
        &state,
        "UPDATE exchange_position_history SET close_type='5' WHERE pos_id='e1' AND opened_at=6;
         UPDATE exchange_position_history SET close_type='6' WHERE pos_id='e1' AND opened_at=8;
         INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type,opening_side)
         VALUES ('acct_x','cross',5,'ETH-USDT-SWAP',50,'10','2',NULL);",
    )
    .await;
    let arena = get(&state, "/api/arena").await;
    let c = arena
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agentId"] == "agent_c")
        .unwrap();
    assert_eq!(c["realizedPnl"], "0.95");
    assert_eq!(c["tradeCount"], 1);
    assert_eq!(c["winRatePct"], 0);
    assert_eq!(c.get("pnl"), Some(&Value::Null));
    state.runtime.shutdown().await;
}

/// Local fills alone, exits, and ambiguous exchange boundaries cannot establish ownership.
#[tokio::test]
async fn arena_requires_unambiguous_opening_execution_evidence() {
    for (change, pnl, trades, win_rate) in [
        (
            "DELETE FROM exchange_order_executions",
            "0",
            0,
            Value::Null,
        ),
        (
            "UPDATE orders SET reduce_only=1 WHERE agent_id='agent_c'",
            "0",
            0,
            Value::Null,
        ),
        (
            "UPDATE orders SET side='SELL' WHERE agent_id='agent_c'",
            "0",
            0,
            Value::Null,
        ),
        (
            "UPDATE agents SET created_at=8 WHERE id='agent_c'",
            "-0.5",
            1,
            json!(0),
        ),
        (
            "UPDATE exchange_position_history SET closed_at=8 WHERE opened_at=6",
            "1.45",
            1,
            json!(100),
        ),
        (
            "UPDATE exchange_position_history SET opening_side=NULL WHERE opened_at=6",
            "-0.5",
            1,
            json!(0),
        ),
        (
            "UPDATE exchange_position_history SET realized_pnl='0' WHERE opened_at IN (6,8)",
            "0",
            2,
            json!(0),
        ),
        (
            "UPDATE exchange_position_history SET realized_pnl='0.000000000000000001' WHERE opened_at=6;\n             UPDATE exchange_position_history SET realized_pnl='-0.000000000000000002' WHERE opened_at=8",
            "-0.000000000000000001",
            2,
            json!(50),
        ),
    ] {
        let state = exchange_arena_fixture().await;
        sql(&state, change).await;
        let arena = get(&state, "/api/arena").await;
        let row = arena
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agentId"] == "agent_c")
            .unwrap();
        assert_eq!(row["attribution"], "AGENT", "{change}");
        assert_eq!(row["pnl"], pnl, "{change}");
        assert_eq!(row["realizedPnl"], pnl, "{change}");
        assert_eq!(row["tradeCount"], trades, "{change}");
        assert_eq!(row["winRatePct"], win_rate, "{change}");
        assert_eq!(row["returnPct"], Value::Null, "{change}");
        assert_eq!(row["maxDrawdownPct"], Value::Null, "{change}");
        assert_eq!(row["curve"], json!([]), "{change}");
        state.runtime.shutdown().await;
    }
}

/// Without the OKX plugin the exchange history cannot be matched to pairs, so the agent's row
/// says why its results are missing instead of showing what an empty match would give. With the
/// plugin the same rows have their numbers and no marker.
#[tokio::test]
async fn arena_without_the_okx_plugin_marks_exchange_results_unavailable() {
    let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    let without = AppState::new(Arc::new(config()), RuntimeHandle::start(options).unwrap());
    let without = exchange_arena_fixture_on(without).await;
    let with = exchange_arena_fixture().await;
    let row = |arena: &Value, id: &str| {
        arena
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agentId"] == id)
            .unwrap()
            .clone()
    };
    let arena = get(&without, "/api/arena").await;
    let c = row(&arena, "agent_c");
    assert_eq!(c["attribution"], "AGENT");
    assert_eq!(c["historyUnavailable"], "Needs the OKX plugin");
    for key in [
        "pnl",
        "realizedPnl",
        "returnPct",
        "maxDrawdownPct",
        "winRatePct",
    ] {
        assert_eq!(c[key], Value::Null, "{key}");
    }
    assert_eq!(c["pnlCurve"], json!([]));
    // Shared rows show no results either way.
    assert_eq!(row(&arena, "agent_a")["attribution"], "SHARED");

    let arena = get(&with, "/api/arena").await;
    let c = row(&arena, "agent_c");
    assert_eq!(c["pnl"], "0.95");
    assert_eq!(c["winRatePct"], json!(50));
    for row in arena.as_array().unwrap() {
        assert!(row.get("historyUnavailable").is_none(), "{row}");
    }
    without.runtime.shutdown().await;
    with.runtime.shutdown().await;
}
