//! What the exchange-plugin tests share: requests through the app, OKX's fixed market data for the
//! tests that need both exchanges', the model agents ask, and agents on a runtime. Each test file
//! keeps its own world; its methods call these with its runtime, state or model, and the exchange
//! it tests.

// Each test binary that includes this uses only part of it.
#![allow(dead_code)]

use std::sync::Mutex;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_ai::{AiProvider, AiRequest, AiResponse, CompletionFuture, ProviderKind};
use mochi_domain::{
    default_risk_settings, Candle, DataSource, ExchangeId, FeedState, FeedStatus, Quote, Timeframe,
};
use mochi_server::runtime::agents::CycleTrigger;
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::{LiveFeed, PluginStatus, Runtime, ARM_PHRASE};
use mochi_server::{app, ApiError, AppState, RuntimeHandle};
use mochi_store::rows;
use serde_json::{json, Value};
use tower::ServiceExt;

pub const HOST: &str = "localhost:8787";
/// The OKX feed's price and candle close in the tests that have one.
pub const OKX_PRICE: &str = "70000";
pub const FIFTEEN_MINUTES: i64 = 15 * 60_000;

pub fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The session `account` has now, which arming names; `None` while disconnected.
pub fn session_of(r: &Runtime, account: &str) -> Option<String> {
    let statuses = r.exchange_statuses().unwrap();
    statuses
        .into_iter()
        .find(|status| status.account_id == account)?
        .session_id
}

/// Arms the session `account` has now.
pub fn arm_now(r: &mut Runtime, account: &str) -> Result<(), ApiError> {
    let session = session_of(r, account);
    r.arm(account, ARM_PHRASE, session.as_deref())
}

/// Arms the session `account` has now through `exchange`'s route, as the web app does: the
/// status first, then the phrase with the session it named.
pub async fn arm(state: &AppState, exchange: &str, account: &str) -> (u16, Value) {
    let (_, statuses) = send(state, "GET", "/api/exchange/status", None).await;
    let shown = statuses.as_array().unwrap();
    let shown = shown.iter().find(|status| status["accountId"] == account);
    let body = json!({
        "confirmation": ARM_PHRASE, "sessionId": shown.unwrap()["sessionId"],
    });
    let path = format!("/api/exchange/{exchange}/{account}/arm");
    send(state, "POST", &path, Some(body)).await
}

/// One authenticated request through the app: its status, and its body as JSON (null if none).
pub async fn send(state: &AppState, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", state.token));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let response = app(state.clone())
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

// ---- OKX market data, for the tests that need both exchanges' ------------------------------

/// A fresh OKX quote of `symbol` at [`OKX_PRICE`].
pub fn okx_quote(symbol: &str) -> Quote {
    Quote {
        source: DataSource::Live,
        symbol: symbol.into(),
        bid: OKX_PRICE.into(),
        ask: OKX_PRICE.into(),
        last: OKX_PRICE.into(),
        mark: OKX_PRICE.into(),
        mark_estimated: false,
        funding_rate: None,
        next_funding_time: None,
        ts: wall_clock(),
    }
}

/// OKX's live feed in these tests: a fresh quote at [`OKX_PRICE`] for any pair, and 60 closed
/// 15-minute candles closing there. It lists no instruments.
pub struct OkxFeed;

impl LiveFeed for OkxFeed {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        Some(okx_quote(symbol))
    }
    fn status(&self) -> FeedStatus {
        FeedStatus {
            source: DataSource::Live,
            provider: "OKX public".into(),
            state: FeedState::Connected,
            last_message_at: None,
            detail: None,
        }
    }
    fn candles<'a>(&'a self, _: &'a str, _: Timeframe, _: usize) -> FeedResult<'a, Vec<Candle>> {
        let last = wall_clock() / FIFTEEN_MINUTES * FIFTEEN_MINUTES;
        let close: f64 = OKX_PRICE.parse().unwrap();
        let candles = (1..=60)
            .rev()
            .map(|n| Candle {
                time: last - n * FIFTEEN_MINUTES,
                open: close,
                high: close,
                low: close,
                close,
                volume: 1.,
                closed: true,
            })
            .collect();
        Box::pin(async move { Ok(candles) })
    }
}

// ---- agents -------------------------------------------------------------------------------------

/// The model the agents ask: answers `answer`, and keeps every request.
pub struct Model {
    pub answer: Mutex<String>,
    pub requests: Mutex<Vec<AiRequest>>,
}

impl Model {
    pub fn answering(answer: String) -> Self {
        Model {
            answer: Mutex::new(answer),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn answer(&self, text: String) {
        *self.answer.lock().unwrap() = text;
    }

    /// The user prompts the model was sent, in order.
    pub fn prompts(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|r| r.user.clone()).collect()
    }
}

impl AiProvider for Model {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            Ok(AiResponse {
                text: self.answer.lock().unwrap().clone(),
                input_tokens: None,
                output_tokens: None,
            })
        })
    }
}

/// One market decision for `symbol`, as the model answers it.
pub fn decision(symbol: &str, action: &str, stop: Option<f64>, take: Option<f64>) -> Value {
    json!({
        "symbol": symbol, "action": action, "orderType": "MARKET", "entryPrice": null,
        "stopLoss": stop, "takeProfit": take, "reason": "test", "confidence": 0.8,
        "expiresAt": null,
    })
}

/// Agent `agent` on `account`, trading `symbols` in execution `mode`, with its provider and key.
pub async fn add_agent(rt: &RuntimeHandle, account: &str, symbols: &[&str], mode: &str) {
    let mode = mode.to_string();
    let account = account.to_string();
    let symbols: Vec<String> = symbols.iter().map(|s| s.to_string()).collect();
    rt.call(move |r| {
        let provider = json!({"id":"provider","name":"test","kind":"OPENAI","baseUrl":null,"defaultModel":"test","inputPricePerMTok":1,"outputPricePerMTok":2,"createdAt":1});
        rows::insert_provider(r.connection(), &serde_json::from_value(provider).unwrap()).unwrap();
        r.set_key("provider", "agent-provider-key").unwrap();
        rows::insert_agent(
            r.connection(),
            &rows::Agent {
                id: "agent".into(),
                name: "agent".into(),
                provider_id: "provider".into(),
                model: "test".into(),
                symbol: symbols[0].clone(),
                symbols,
                timeframe: "15m".into(),
                strategy: "test".into(),
                account_id: account,
                risk: serde_json::value::to_raw_value(&default_risk_settings()).unwrap(),
                interval_sec: 900,
                execution_mode: mode,
                use_news: false,
                allow_trailing_stop: false,
                learn_from_trades: false,
                auto_pairs: None,
                status: "IDLE".into(),
                running: false,
                next_run_at: None,
                last_run_at: None,
                status_detail: None,
                consecutive_errors: 0,
                is_demo: false,
                created_at: 1,
            },
        )
        .unwrap();
    })
    .await
    .unwrap();
}

/// One cycle of agent `agent`: its first record.
pub async fn cycle(rt: &RuntimeHandle) -> Value {
    rt.run_cycle("agent", CycleTrigger::RunOnce)
        .await
        .unwrap()
        .unwrap()
}

// ---- plugins ------------------------------------------------------------------------------------

/// The state of `exchange`'s plugin.
pub async fn plugin_state(rt: &RuntimeHandle, exchange: &'static str) -> PluginStatus {
    rt.call(move |r| r.plugins().state(&ExchangeId::new(exchange).unwrap()))
        .await
        .unwrap()
}

/// Waits until `exchange`'s plugin, called `name` in the failure, is in `state`.
pub async fn wait_for_plugin(
    rt: &RuntimeHandle,
    exchange: &'static str,
    name: &str,
    state: PluginStatus,
) {
    for _ in 0..400 {
        if plugin_state(rt, exchange).await == state {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "the {name} plugin is {:?}, not {state:?}",
        plugin_state(rt, exchange).await
    );
}

/// The launcher's note of `title`, once there is one.
async fn note_titled(rt: &RuntimeHandle, title: &'static str) -> String {
    for _ in 0..200 {
        let notes = rt.call(|r| r.desktop_notes(0)).await.unwrap();
        if let Some(note) = notes.into_iter().find(|note| note.title == title) {
            return note.body;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let notes = rt.call(|r| r.desktop_notes(0)).await.unwrap();
    panic!("no note titled {title}: {notes:?}");
}

/// The launcher's notes saying an exchange refused the key's IP: (title, body).
pub async fn ip_refusals(rt: &RuntimeHandle) -> Vec<(String, String)> {
    rt.call(|r| r.desktop_notes(0))
        .await
        .unwrap()
        .into_iter()
        .filter(|n| n.title.contains("refused the key's IP"))
        .map(|n| (n.title, n.body))
        .collect()
}

/// Waits longer than a close must be from the position's last change to count as its close.
pub async fn let_a_close_count() {
    tokio::time::sleep(Duration::from_millis(1_100)).await;
}

/// The alert of the account's BTC long, which `close` closes on the exchange after a sync has
/// seen it.
pub async fn close_alert(rt: &RuntimeHandle, close: impl FnOnce()) -> String {
    rt.sync_exchanges().await.unwrap();
    let_a_close_count().await;
    close();
    rt.sync_exchanges().await.unwrap();
    note_titled(rt, "CLOSE LONG BTCUSDT").await
}
