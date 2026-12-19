use std::collections::{BTreeMap, BTreeSet};

use mochi_plugin_protocol::integration::{
    Card, CardDelivery, CardField, ConnectionState, IntegrationEnvelope, IntegrationEvent,
    IntegrationLine, IntegrationManifest, IntegrationRequest, Scope,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::Line;
use serde_json::{json, Value};

fn manifest_json() -> Value {
    json!({
        "kind": "integration",
        "id": "acme",
        "name": "Acme",
        "version": "1.0.0",
        "protocol_version": 1,
        "config_fields": [{ "name": "token", "label": "Bot token", "secret": true }],
        "domains": ["api.acme.test"],
        "scopes": ["notify"]
    })
}

#[test]
fn a_manifest_round_trips() {
    let manifest: IntegrationManifest = serde_json::from_value(manifest_json()).unwrap();
    assert_eq!(manifest.scopes, BTreeSet::from([Scope::Notify]));
    assert_eq!(serde_json::to_value(&manifest).unwrap(), manifest_json());
}

#[test]
fn deliver_round_trips() {
    let line = json!({
        "id": 4,
        "method": "deliver",
        "params": {
            "destination": "dm:1",
            "delivery": "ping",
            "users": ["1"],
            "card": {
                "color": 255,
                "mark": "!",
                "title": "Agent paused",
                "fields": [{ "name": "Agent", "value": "momo" }],
                "note": "Why",
                "at_ms": 1_700_000_000_000_i64
            }
        }
    });
    let envelope: IntegrationEnvelope = serde_json::from_value(line.clone()).unwrap();
    assert_eq!(
        envelope.request,
        IntegrationRequest::Deliver {
            destination: "dm:1".into(),
            delivery: CardDelivery::Ping,
            users: vec!["1".into()],
            card: Card {
                color: 255,
                mark: "!".into(),
                title: "Agent paused".into(),
                fields: vec![CardField {
                    name: "Agent".into(),
                    value: "momo".into(),
                }],
                note: Some("Why".into()),
                at_ms: 1_700_000_000_000,
            },
        }
    );
    assert_eq!(serde_json::to_value(&envelope).unwrap(), line);
}

#[test]
fn an_unknown_scope_is_refused() {
    let mut manifest = manifest_json();
    manifest["scopes"] = json!(["notify", "withdraw"]);
    let error = serde_json::from_value::<IntegrationManifest>(manifest).unwrap_err();
    assert!(error.to_string().contains("withdraw"), "{error}");
}

#[test]
fn neither_kind_reads_as_the_other() {
    assert!(serde_json::from_value::<Manifest>(manifest_json()).is_err());
    let okx = include_str!("../../mochi-exchange-okx/manifest.json");
    assert!(serde_json::from_str::<Manifest>(okx).is_ok());
    assert!(serde_json::from_str::<IntegrationManifest>(okx).is_err());
    let mut no_kind = manifest_json();
    no_kind.as_object_mut().unwrap().remove("kind");
    assert!(serde_json::from_value::<IntegrationManifest>(no_kind).is_err());
}

#[test]
fn configure_debug_hides_values() {
    let request = IntegrationRequest::Configure {
        config: BTreeMap::from([("token".to_string(), "hunter2-secret".to_string())]),
        users: vec!["42".into()],
        chats: Vec::new(),
    };
    let text = format!(
        "{:?}",
        IntegrationEnvelope {
            id: 1,
            request: request.clone()
        }
    );
    assert!(text.contains("token"), "{text}");
    assert!(!text.contains("hunter2-secret"), "{text}");
    // Only the debug text hides it: the plugin still gets the value.
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["params"]["config"]["token"], "hunter2-secret");
}

#[test]
fn an_event_line_is_an_event() {
    let line: IntegrationLine =
        serde_json::from_str(r#"{"event":"status","state":"refused","reason":"bad token"}"#)
            .unwrap();
    assert_eq!(
        line,
        Line::Event(IntegrationEvent::Status {
            state: ConnectionState::Refused,
            reason: Some("bad token".into()),
        })
    );
    let line: IntegrationLine =
        serde_json::from_str(r#"{"id":3,"outcome":{"err":{"kind":"refused","text":"no"}}}"#)
            .unwrap();
    assert!(matches!(line, Line::Reply(reply) if reply.id == 3));
}

#[test]
fn integration_schema_file_is_current() {
    let schema = json!({
        "envelope": schemars::schema_for!(IntegrationEnvelope),
        "line": schemars::schema_for!(IntegrationLine),
        "manifest": schemars::schema_for!(IntegrationManifest),
    });
    let text = format!("{}\n", serde_json::to_string_pretty(&schema).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/integration-protocol.schema.json");
    if std::env::var_os("MOCHI_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let current = std::fs::read_to_string(&path).expect("docs/integration-protocol.schema.json");
    assert_eq!(
        current.replace("\r\n", "\n"),
        text,
        "run with MOCHI_UPDATE_SCHEMA=1"
    );
}

/// An object with an `event` key is always read as an event, so no reply may have one.
#[test]
fn the_schema_allows_no_event_key_in_a_reply() {
    let schema = serde_json::to_value(schemars::schema_for!(IntegrationLine)).unwrap();
    assert_eq!(
        schema["$defs"]["Reply"]["not"],
        json!({ "required": ["event"] })
    );
}
