use std::collections::{BTreeMap, BTreeSet};

use mochi_plugin_protocol::integration::{
    choices_fit, Answer, Button, Card, CardDelivery, CardField, Choice, ConnectionState, FieldKind,
    IntegrationEnvelope, IntegrationEvent, IntegrationLine, IntegrationManifest,
    IntegrationRequest, Origin, Scope,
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

/// `manifest_json` is one from before fields had a type.
#[test]
fn a_phase_2_manifest_reads_as_before() {
    let manifest: IntegrationManifest = serde_json::from_value(manifest_json()).unwrap();
    let field = &manifest.config_fields[0];
    assert_eq!(field.kind, FieldKind::Text);
    assert!(field.secret && !field.optional && field.default.is_none());
    assert!(manifest.translations.is_empty());
    assert_eq!(serde_json::to_value(&manifest).unwrap(), manifest_json());
}

#[test]
fn a_field_of_each_kind_round_trips() {
    let mut json = manifest_json();
    json["config_fields"] = json!([
        { "name": "token", "label": "Bot token", "secret": true, "help": "From the portal" },
        { "name": "room", "label": "Room", "secret": false, "optional": true, "section": "Posting" },
        { "name": "limit", "label": "Limit", "secret": false, "type": "number", "min": -1, "max": 9, "default": "3" },
        { "name": "loud", "label": "Loud", "secret": false, "type": "toggle", "default": "false" },
        { "name": "size", "label": "Size", "secret": false, "type": "select", "default": "s",
          "options": [{ "value": "s", "label": "Small" }, { "value": "l", "label": "Large" }] }
    ]);
    json["translations"] = json!({ "ja": { "Small": "小" } });
    let manifest: IntegrationManifest = serde_json::from_value(json.clone()).unwrap();
    let kinds: Vec<_> = manifest.config_fields.iter().map(|f| f.kind).collect();
    use FieldKind::{Number, Select, Text, Toggle};
    assert_eq!(kinds, [Text, Text, Number, Toggle, Select]);
    assert_eq!(serde_json::to_value(&manifest).unwrap(), json);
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
                buttons: Vec::new(),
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
        open: vec!["chart".into()],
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

fn origin() -> Origin {
    Origin {
        interaction: "i-1".into(),
        user: "42".into(),
        chat: "-100".into(),
        private: false,
        sent_at_ms: 1_700_000_000_000,
    }
}

/// `line` reads as `event`, and `event` is written as `line`.
fn is_event(line: &Value, event: IntegrationEvent) {
    let read: IntegrationLine = serde_json::from_value(line.clone()).unwrap();
    let event = Line::Event(event);
    assert_eq!(read, event);
    assert_eq!(&serde_json::to_value(&event).unwrap(), line);
}

#[test]
fn a_command_is_an_event() {
    let line = json!({
        "event": "command", "interaction": "i-1", "user": "42", "chat": "-100",
        "private": false, "sent_at_ms": 1_700_000_000_000_i64,
        "name": "tell", "args": "momo be careful"
    });
    let event = IntegrationEvent::Command {
        origin: origin(),
        name: "tell".into(),
        args: "momo be careful".into(),
    };
    is_event(&line, event);
}

#[test]
fn a_press_is_an_event() {
    let line = json!({
        "event": "press", "interaction": "i-1", "user": "42", "chat": "-100",
        "private": false, "sent_at_ms": 1_700_000_000_000_i64, "value": "confirm:abc"
    });
    let value = "confirm:abc".into();
    let origin = origin();
    is_event(&line, IntegrationEvent::Press { origin, value });
}

#[test]
fn respond_round_trips() {
    let card = json!({
        "color": 1, "mark": "", "title": "Close?", "fields": [], "at_ms": 5,
        "buttons": [{ "label": "Confirm", "value": "confirm:abc" }]
    });
    for answer in [
        json!({ "kind": "card", "card": card, "image": "iVBORw0KGgo=" }),
        json!({ "kind": "denied" }),
    ] {
        let line = json!({
            "id": 9, "method": "respond", "params": { "interaction": "i-1", "answer": answer }
        });
        let envelope: IntegrationEnvelope = serde_json::from_value(line.clone()).unwrap();
        assert_eq!(serde_json::to_value(&envelope).unwrap(), line);
    }
}

/// Neither what someone typed, nor a code that confirms, nor a whole picture.
#[test]
fn debug_hides_what_was_said() {
    let command = IntegrationEvent::Command {
        origin: origin(),
        name: "hunter2-name".into(),
        args: "hunter2-args".into(),
    };
    let press = IntegrationEvent::Press {
        origin: origin(),
        value: "confirm:hunter2".into(),
    };
    let button = Button {
        label: "Confirm".into(),
        value: "confirm:hunter2".into(),
    };
    let answer = Answer::Card {
        card: Card {
            color: 0,
            mark: String::new(),
            title: "Close?".into(),
            fields: Vec::new(),
            note: None,
            at_ms: 0,
            buttons: vec![button],
        },
        image: Some("hunter2-image".into()),
    };
    let text = format!("{command:?} {press:?} {answer:?}");
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("args_len: 12"), "{text}");
}

/// A core from before `open` sends none, and opens nothing; one with it is read by a plugin that
/// does not know it, which ignores it.
#[test]
fn configure_without_open_still_reads() {
    let old =
        json!({ "method": "configure", "params": { "config": {}, "users": ["42"], "chats": [] } });
    match serde_json::from_value::<IntegrationRequest>(old).unwrap() {
        IntegrationRequest::Configure { open, users, .. } => {
            assert!(open.is_empty());
            assert_eq!(users, ["42"]);
        }
        other => panic!("{other:?}"),
    }
    let new = IntegrationRequest::Configure {
        config: BTreeMap::new(),
        users: Vec::new(),
        chats: Vec::new(),
        open: vec!["chart".into()],
    };
    let wire = serde_json::to_value(&new).unwrap();
    assert_eq!(wire["params"]["open"], json!(["chart"]));
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct OldConfigure {
        config: BTreeMap<String, String>,
        users: Vec<String>,
        chats: Vec<String>,
    }
    serde_json::from_value::<OldConfigure>(wire["params"].clone()).unwrap();
}

#[test]
fn hello_without_features_still_reads() {
    let old = json!({ "method": "hello", "params": { "protocol_version": 1 } });
    match serde_json::from_value::<IntegrationRequest>(old).unwrap() {
        IntegrationRequest::Hello {
            protocol_version,
            features,
        } => assert_eq!((protocol_version, features.len()), (1, 0)),
        other => panic!("{other:?}"),
    }
    let suggest = json!({
        "event": "suggest", "interaction": "i", "user": "42", "chat": "42", "private": true,
        "sent_at_ms": 1, "name": "agent", "option": "agent", "typed": "mo"
    });
    let event: IntegrationEvent = serde_json::from_value(suggest).unwrap();
    assert!(matches!(event, IntegrationEvent::Suggest { ref typed, .. } if typed == "mo"));
}

#[test]
fn choices_are_limited() {
    let choice = |name: &str, value: &str| Choice {
        name: name.into(),
        value: value.into(),
    };
    let fine: Vec<Choice> = (0..25)
        .map(|n| choice(&format!("Bot {n}"), "agent_1"))
        .collect();
    assert!(choices_fit(&fine));
    let mut many = fine.clone();
    many.push(choice("one more", "x"));
    assert!(!choices_fit(&many));
    assert!(!choices_fit(&[choice(&"名".repeat(101), "x")]));
    assert!(choices_fit(&[choice(&"名".repeat(100), "x")]));
    assert!(!choices_fit(&[choice("Bot", "")]));
    assert!(!choices_fit(&[choice("", "x")]));
    assert!(!choices_fit(&[choice("Bot", &"x".repeat(101))]));
    let wire = serde_json::to_value(Answer::Choices { choices: fine }).unwrap();
    assert_eq!(
        wire["choices"][0],
        json!({ "name": "Bot 0", "value": "agent_1" })
    );
}
