//! Setting the stages of a trailing stop by hand, through the protection route.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use mochi_server::config::config_from;
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use serde_json::{json, Value};
use tower::ServiceExt;

struct World {
    state: AppState,
    account: String,
    entry: f64,
}

impl World {
    async fn new() -> Self {
        let mut config = config_from(|_| None);
        config.data_dir = PathBuf::from(".");
        let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
        options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
        let state = AppState::new(Arc::new(config), RuntimeHandle::start(options).unwrap());
        let mut world = Self {
            state,
            account: String::new(),
            entry: 0.0,
        };
        let body = json!({ "name": "Stages", "source": "REPLAY", "initialBalance": "10000" });
        let (_, account) = world.send("POST", "/api/accounts", Some(body)).await;
        world.account = account["id"].as_str().unwrap().to_string();
        world
            .send("POST", "/api/replay", Some(json!({ "steps": 1 })))
            .await;
        let order = json!({
            "accountId": world.account, "clientOrderId": "open", "symbol": "BTCUSDT",
            "side": "BUY", "type": "MARKET", "quantity": "0.1", "leverage": 3,
        });
        let (status, placed) = world.send("POST", "/api/orders", Some(order)).await;
        assert_eq!(status, 200, "{placed}");
        let entry = world.position().await["entryPrice"].clone();
        world.entry = entry.as_str().unwrap().parse().unwrap();
        world
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost:8787")
            .header("authorization", format!("Bearer {}", self.state.token));
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let response = app(self.state.clone())
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn position(&self) -> Value {
        let path = format!("/api/accounts/{}/positions", self.account);
        let (_, positions) = self.send("GET", &path, None).await;
        positions[0].clone()
    }

    async fn protect(&self, body: Value) -> (u16, Value) {
        let path = format!("/api/positions/{}/BTCUSDT/protection", self.account);
        self.send("PUT", &path, Some(body)).await
    }

    fn price(&self, factor: f64) -> String {
        format!("{:.1}", self.entry * factor)
    }

    fn stages(&self) -> Value {
        json!([
            { "kind": "RATIO", "callback": "0.02", "sizePct": 100, "start": null },
            { "kind": "RATIO", "callback": "0.012", "sizePct": 50, "start": "BREAKEVEN" },
            { "kind": "RATIO", "callback": "0.005", "sizePct": 100, "start": self.price(1.05) },
        ])
    }
}

fn numbers(position: &Value) -> Vec<u64> {
    let stages = position["trailingStages"].as_array();
    stages
        .into_iter()
        .flatten()
        .map(|s| s["stage"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn protection_route_sets_keeps_and_removes_stages() {
    let w = World::new().await;
    let target = w.price(1.2);
    let (status, body) = w
        .protect(json!({ "stopLoss": null, "takeProfit": target, "trailingStages": w.stages() }))
        .await;
    assert_eq!(status, 200, "{body}");
    let position = w.position().await;
    assert_eq!(numbers(&position), [1, 2, 3], "{position}");
    assert_eq!(
        position["takeProfit"],
        json!(target),
        "a target may sit beside stages"
    );
    let start: f64 = position["trailingStages"][1]["activationPrice"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // (1 + 0.0012 costs + 0.002 profit) / 0.98 of the entry.
    let from_entry = start / w.entry;
    assert!((1.0236..1.0238).contains(&from_entry), "{from_entry}");

    // Absent keeps them.
    let stop = w.price(0.95);
    let edit = json!({ "stopLoss": stop, "takeProfit": null });
    assert_eq!(w.protect(edit).await.0, 200);
    let kept = w.position().await;
    assert_eq!(kept["trailingStages"], position["trailingStages"]);
    assert_eq!(kept["stopLoss"], json!(stop));

    // Restating two of three by their prices keeps their numbers; the new one takes the free one.
    let row = |i: usize| {
        let s = &position["trailingStages"][i];
        json!({ "kind": s["kind"], "callback": s["callback"], "sizePct": s["sizePct"],
                "start": s["activationPrice"] })
    };
    let changed = json!([row(0), { "kind": "RATIO", "callback": "0.01", "sizePct": 30, "start": w.price(1.03) }, row(2)]);
    let edit = json!({ "stopLoss": null, "takeProfit": null, "trailingStages": changed });
    assert_eq!(w.protect(edit).await.0, 200);
    let edited = w.position().await;
    assert_eq!(numbers(&edited), [1, 2, 3]);
    assert_eq!(edited["trailingStages"][1]["callback"], "0.01");
    assert_eq!(edited["trailingStages"][2], position["trailingStages"][2]);

    let edit = json!({ "stopLoss": null, "takeProfit": null, "trailingStages": null });
    assert_eq!(w.protect(edit).await.0, 200);
    assert_eq!(numbers(&w.position().await), [0u64; 0]);
}

#[tokio::test]
async fn a_single_trailing_stop_and_stages_replace_each_other() {
    let w = World::new().await;
    let single = json!({ "kind": "RATIO", "callback": "0.02", "activationPrice": null });
    let base = json!({ "stopLoss": null, "takeProfit": null });
    let with = |key: &str, value: Value| {
        let mut body = base.clone();
        body[key] = value;
        body
    };
    assert_eq!(w.protect(with("trailingStop", single.clone())).await.0, 200);
    assert_eq!(w.protect(with("trailingStages", w.stages())).await.0, 200);
    let staged = w.position().await;
    assert_eq!(staged["trailingStop"], Value::Null);
    assert_eq!(numbers(&staged), [1, 2, 3]);
    // Null removes the single one only.
    assert_eq!(w.protect(with("trailingStop", Value::Null)).await.0, 200);
    assert_eq!(numbers(&w.position().await), [1, 2, 3]);
    assert_eq!(w.protect(with("trailingStop", single.clone())).await.0, 200);
    let back = w.position().await;
    assert_eq!(back["trailingStop"]["callback"], "0.02");
    assert_eq!(numbers(&back), [0u64; 0]);
    // An empty list has nothing to do with it.
    assert_eq!(w.protect(with("trailingStages", json!([]))).await.0, 200);
    assert_eq!(w.position().await["trailingStop"]["callback"], "0.02");

    let mut both = with("trailingStop", single);
    both["trailingStages"] = w.stages();
    assert_eq!(w.protect(both).await.0, 400);
}

#[tokio::test]
async fn what_cannot_work_is_refused_and_changes_nothing() {
    let w = World::new().await;
    let set =
        |stages: Value| json!({ "stopLoss": null, "takeProfit": null, "trailingStages": stages });
    assert_eq!(w.protect(set(w.stages())).await.0, 200);
    let before = w.position().await["trailingStages"].clone();
    let row = |field: &str, value: Value| {
        let mut row = w.stages()[1].clone();
        row[field] = value;
        json!([row])
    };
    for stages in [
        json!([1, 2, 3, 4, 5, 6].map(|_| w.stages()[0].clone())),
        row("sizePct", json!(5)),
        row("sizePct", json!(50.5)),
        row("callback", json!("0.5")),
        row("start", json!("SOON")),
        row("start", json!(w.price(0.9))),
        row("extra", json!(1)),
        json!("BREAKEVEN"),
    ] {
        let (status, body) = w.protect(set(stages.clone())).await;
        assert_eq!(status, 400, "{stages}: {body}");
    }
    assert_eq!(w.position().await["trailingStages"], before);
}
