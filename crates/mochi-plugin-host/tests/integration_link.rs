//! The link and supervisor over the integration protocol. What both protocols share (timeouts,
//! crashes, masking) is tested in `link.rs`; this checks the parts that differ.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_plugin_host::{
    HostError, IntegrationCallError, IntegrationLink, IntegrationSource, IntegrationSupervisor,
    PluginState, Redact, RestartPolicy,
};
use mochi_plugin_protocol::integration::{
    ConnectionState, IntegrationError, IntegrationEvent, IntegrationRequest,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(10);

fn redact() -> Redact {
    Arc::new(|text: &str| text.to_string())
}

/// A plugin in this process: `hello` gets a manifest of `protocol`, and every other request the
/// lines `answer` gives for it.
fn fake(protocol: u32, answer: fn(&Value) -> Vec<Value>) -> IntegrationSource {
    IntegrationSource::InProcess(Arc::new(move |input, mut output| {
        Box::pin(async move {
            let mut lines = BufReader::new(input).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let answers = match request["method"] == "hello" {
                    true => vec![json!({ "id": request["id"], "outcome": { "ok": {
                        "kind": "integration",
                        "id": "fake",
                        "name": "Fake",
                        "version": "1.0.0",
                        "protocol_version": protocol,
                        "config_fields": [],
                        "domains": [],
                        "scopes": ["notify"]
                    } } })],
                    false => answer(&request),
                };
                for answer in answers {
                    output
                        .write_all(format!("{answer}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        })
    }))
}

fn configure(token: &str) -> IntegrationRequest {
    IntegrationRequest::Configure {
        config: BTreeMap::from([("token".to_string(), token.to_string())]),
        users: vec!["42".into()],
        chats: Vec::new(),
        open: Vec::new(),
    }
}

#[tokio::test]
async fn an_integration_answers_hello_and_calls() {
    let source = fake(1, |request| match request["method"].as_str() {
        Some("destinations") => {
            vec![json!({ "id": request["id"], "outcome": { "err": {
                "kind": "refused", "text": "not connected"
            } } })]
        }
        _ => vec![json!({ "id": request["id"], "outcome": { "ok": request["params"] } })],
    });
    let (link, manifest) = IntegrationLink::connect(source, redact()).await.unwrap();
    assert_eq!(manifest.name, "Fake");
    let answer = link.call(configure("abc"), TIMEOUT).await.unwrap();
    assert_eq!(
        answer,
        json!({ "config": { "token": "abc" }, "users": ["42"], "chats": [], "open": [] })
    );
    assert_eq!(
        link.call(IntegrationRequest::Destinations, TIMEOUT).await,
        Err(IntegrationCallError::Wire(IntegrationError::Refused {
            text: "not connected".into()
        }))
    );
}

#[tokio::test]
async fn its_events_reach_a_subscriber() {
    let source = fake(1, |request| {
        vec![
            json!({ "event": "status", "state": "connected" }),
            json!({ "id": request["id"], "outcome": { "ok": null } }),
        ]
    });
    let (link, _) = IntegrationLink::connect(source, redact()).await.unwrap();
    let mut events = link.events();
    link.call(configure("abc"), TIMEOUT).await.unwrap();
    assert_eq!(
        events.recv().await.unwrap(),
        IntegrationEvent::Status {
            state: ConnectionState::Connected,
            reason: None,
        }
    );
}

#[tokio::test]
async fn a_wrong_protocol_version_is_refused() {
    let error = IntegrationLink::connect(fake(2, |_| Vec::new()), redact())
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "The Fake plugin speaks protocol 2; this MochiPrep needs 1"
    );
}

#[tokio::test(start_paused = true)]
async fn an_integration_supervisor_restarts_then_crashes() {
    let starts = Arc::new(AtomicUsize::new(0));
    let counter = starts.clone();
    let source = IntegrationSource::InProcess(Arc::new(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }));
    let supervisor = IntegrationSupervisor::new(source, redact(), RestartPolicy::default());
    let error = supervisor.link().await.err().unwrap();
    assert!(matches!(error, HostError::Crashed(_)), "{error}");
    // The first start and 5 restarts.
    assert_eq!(starts.load(Ordering::SeqCst), 6);
    assert!(matches!(supervisor.state(), PluginState::Crashed { .. }));
}

/// Collects what the fmt subscriber writes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

#[tokio::test]
async fn its_config_secrets_are_masked_in_its_log() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let source = IntegrationSource::ProcessWithArgs {
        executable: env!("CARGO_BIN_EXE_mochi-test-plugin").into(),
        args: vec!["integration".to_string()],
    };
    let (link, _) = IntegrationLink::connect(source, redact()).await.unwrap();
    link.add_secret(Zeroizing::new("hunter2-secret".into()));
    let answer = link
        .call(configure("hunter2-secret"), TIMEOUT)
        .await
        .unwrap();
    assert_eq!(answer, Value::Null);

    let deadline = Instant::now() + TIMEOUT;
    while !captured.text().contains("configure") {
        assert!(Instant::now() < deadline, "{}", captured.text());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let logs = captured.text();
    assert!(logs.contains(r#""token":"***""#), "{logs}");
    assert!(!logs.contains("hunter2-secret"), "{logs}");
}
