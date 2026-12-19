//! A scripted plugin for the host's real-process tests; it is never packaged. It answers `hello`
//! with a minimal manifest, then follows the scenario named by its first argument:
//!
//! - `echo`: writes each request line to stderr as it came (credentials included, so the host's
//!   masking is tested; a `track` of `LONG` also writes one over-long line) and answers it with its method, params and the names of its environment.
//! - `crash-on-call`: exits on the first request after `hello`.
//! - `hang-hello`: never answers, `hello` included.
//! - `bad-hello`: answers `hello` with no manifest, then follows `hang`.
//! - `hang`: never answers after `hello`, and keeps running after its stdin ends.
//! - `integration`: an integration plugin, with that protocol's manifest. It writes each request
//!   line to stderr as it came and answers it with `null`.
//!
//! It speaks the protocol with plain serde_json, so it tests the wire format rather than
//! sharing the host's types.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

fn manifest() -> Value {
    json!({
        "id": "test",
        "name": "Test",
        "version": "0.0.0",
        "protocol_version": 1,
        "environments": ["demo"],
        "credential_fields": [],
        "capabilities": {
            "native_protection": { "stop_loss": false, "take_profit": false, "trailing": false },
            "key_permissions": false,
            "demo": true
        },
        "domains": [],
        "instrument_ids": { "quote_suffix": "USDT", "template": "{base}-USDT", "keep_if_contains": "-" },
        "pages": { "recent_fills": 10, "execution_history": 10, "positions_history": 10 }
    })
}

fn integration_manifest() -> Value {
    json!({
        "kind": "integration",
        "id": "test",
        "name": "Test",
        "version": "0.0.0",
        "protocol_version": 1,
        "config_fields": [{ "name": "token", "label": "Token", "secret": true }],
        "domains": [],
        "scopes": ["notify"]
    })
}

fn reply(id: &Value, value: Value) {
    let line = json!({ "id": id, "outcome": { "ok": value } });
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

fn main() {
    let scenario = std::env::args().nth(1).unwrap_or_default();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = &request["id"];
        if request["method"] == "hello" && scenario != "hang-hello" {
            let manifest = match scenario.as_str() {
                "integration" => integration_manifest(),
                "bad-hello" => json!({}),
                _ => manifest(),
            };
            reply(id, manifest);
            continue;
        }
        match scenario.as_str() {
            "echo" => {
                eprintln!("request: {line}");
                if request["params"]["symbol"] == "LONG" {
                    // Over the host's 64 KiB log line cap, with a secret past the cap.
                    eprintln!("{}hunter2-secret", "x".repeat(100_000));
                }
                let env: Vec<String> = std::env::vars_os()
                    .map(|(key, _)| key.to_string_lossy().into_owned())
                    .collect();
                reply(
                    id,
                    json!({ "method": request["method"], "params": request["params"], "env": env }),
                );
            }
            "integration" => {
                eprintln!("request: {line}");
                reply(id, Value::Null);
            }
            "crash-on-call" => std::process::exit(3),
            _ => {}
        }
    }
    if matches!(scenario.as_str(), "hang" | "bad-hello") {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}
