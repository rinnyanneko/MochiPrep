use mochi_plugin_protocol::manifest::{InstrumentIdRule, Manifest};
use mochi_plugin_protocol::messages::{Envelope, Line, Request, VenueCall, WireError};
use mochi_plugin_protocol::venue::{RejectKind, VenueError, VenueField, VenueOrder};

fn round_trip(order: &VenueOrder) -> VenueOrder {
    serde_json::from_str(&serde_json::to_string(order).unwrap()).unwrap()
}

#[test]
fn venue_field_round_trips_all_four_states() {
    let order = VenueOrder {
        exchange_order_id: None,
        state: Some(VenueField::Null),
        filled_size: Some(VenueField::Text(String::new())),
        average_price: Some(VenueField::Text("1.50".into())),
        fee: Some(VenueField::Scalar("1.50".into())),
        ..VenueOrder::default()
    };
    let json = serde_json::to_string(&order).unwrap();
    assert!(!json.contains("exchange_order_id"));
    assert!(json.contains(r#""state":{"null":true}"#));
    assert!(json.contains(r#""fee":{"scalar":"1.50"}"#));
    assert_eq!(round_trip(&order), order);
}

#[test]
fn scalar_keeps_number_text() {
    let order = VenueOrder {
        fee: Some(VenueField::Scalar("0.10000000000000001".into())),
        ..VenueOrder::default()
    };
    assert!(serde_json::to_string(&order)
        .unwrap()
        .contains(r#"{"scalar":"0.10000000000000001"}"#));
    assert_eq!(round_trip(&order), order);
}

#[test]
fn request_envelope_shape() {
    let envelope = Envelope {
        id: 7,
        request: Request::Venue {
            session: 1,
            call: Box::new(VenueCall::GetOrder {
                symbol: "BTCUSDT".into(),
                client_order_id: "abc".into(),
            }),
        },
    };
    let json = serde_json::to_string(&envelope).unwrap();
    assert_eq!(
        json,
        r#"{"id":7,"method":"venue","params":{"session":1,"call":{"call":"get_order","symbol":"BTCUSDT","client_order_id":"abc"}}}"#
    );
    assert_eq!(serde_json::from_str::<Envelope>(&json).unwrap(), envelope);
}

#[test]
fn wire_error_round_trips_venue_error() {
    let errors = [
        VenueError::Rejection {
            code: "51000".into(),
            message: "Parameter error".into(),
            display: "OKX 51000: Parameter error".into(),
            kind: Some(RejectKind::NotFound),
        },
        VenueError::Unknown("lost".into()),
        VenueError::Invalid("bad".into()),
    ];
    for error in errors {
        let wire = WireError::from(error.clone());
        let json = serde_json::to_string(&wire).unwrap();
        let back: WireError = serde_json::from_str(&json).unwrap();
        assert_eq!(VenueError::from(back), error);
    }
    let feed = WireError::Feed {
        text: "feed down".into(),
    };
    assert_eq!(VenueError::from(feed).to_string(), "feed down");
    // A missing session is its own kind on the wire, so the core can tell it from any refusal,
    // and reads as not done.
    let gone: WireError = serde_json::from_str(r#"{"kind":"no_session","session":4}"#).unwrap();
    assert_eq!(gone, WireError::NoSession { session: 4 });
    assert_eq!(
        VenueError::from(gone),
        VenueError::Invalid("No session 4".into())
    );
}

#[test]
fn lines_tell_reply_from_event() {
    let reply: Line = serde_json::from_str(r#"{"id":3,"outcome":{"ok":{"a":1}}}"#).unwrap();
    assert!(matches!(reply, Line::Reply(r) if r.id == 3));
    let progress: Line =
        serde_json::from_str(r#"{"event":"history_progress","id":3,"minutes":60}"#).unwrap();
    assert!(matches!(progress, Line::Event(_)));
}

#[test]
fn okx_rule_matches_adapter() {
    let rule = InstrumentIdRule {
        quote_suffix: "USDT".into(),
        template: "{base}-USDT-SWAP".into(),
        keep_if_contains: "-".into(),
    };
    assert_eq!(rule.apply("BTCUSDT"), "BTC-USDT-SWAP");
    assert_eq!(rule.apply("BTC-USD-SWAP"), "BTC-USD-SWAP");
    assert_eq!(rule.apply(""), "");
    assert_eq!(rule.apply("PEPEUSDT"), "PEPE-USDT-SWAP");
}

#[test]
fn schema_file_is_current() {
    let schema = serde_json::json!({
        "envelope": schemars::schema_for!(Envelope),
        "line": schemars::schema_for!(Line),
        "manifest": schemars::schema_for!(Manifest),
    });
    let text = format!("{}\n", serde_json::to_string_pretty(&schema).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/plugin-protocol.schema.json");
    if std::env::var_os("MOCHI_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let current = std::fs::read_to_string(&path).expect("docs/plugin-protocol.schema.json");
    assert_eq!(
        current.replace("\r\n", "\n"),
        text,
        "run with MOCHI_UPDATE_SCHEMA=1"
    );
}

fn field(json: &str) -> Result<VenueField, String> {
    serde_json::from_str::<VenueField>(json).map_err(|error| error.to_string())
}

#[test]
fn venue_field_null_must_be_true() {
    assert_eq!(field(r#"{"null":true}"#), Ok(VenueField::Null));
    let error = field(r#"{"null":false}"#).unwrap_err();
    assert!(error.contains(r#""null" must be true"#), "{error}");
}

#[test]
fn venue_field_unknown_key_is_an_error() {
    let error = field(r#"{"number":"1"}"#).unwrap_err();
    assert!(error.contains("unknown field `number`"), "{error}");
}

#[test]
fn venue_field_extra_key_is_an_error() {
    let error = field(r#"{"text":"1","scalar":"1"}"#).unwrap_err();
    assert!(error.contains("exactly one key"), "{error}");
    let error = field(r#"{"null":true,"null":true}"#).unwrap_err();
    assert!(error.contains("exactly one key"), "{error}");
}

#[test]
fn venue_field_needs_one_key() {
    assert!(field("{}").is_err());
    assert!(field(r#""1.5""#).is_err());
    assert!(field("null").is_err());
}

#[test]
fn venue_field_strict_inside_a_row() {
    let error = serde_json::from_str::<VenueOrder>(r#"{"state":{"null":false}}"#).unwrap_err();
    assert!(
        error.to_string().contains(r#""null" must be true"#),
        "{error}"
    );
}

#[test]
fn malformed_reply_reports_its_own_error() {
    let error = serde_json::from_str::<Line>(r#"{"id":3,"outcome":{"maybe":1}}"#)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("did not match any variant"), "{error}");
    assert!(error.contains("unknown variant `maybe`"), "{error}");
}

#[test]
fn malformed_event_reports_its_own_error() {
    let error = serde_json::from_str::<Line>(r#"{"event":"history_progress","id":3}"#)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("did not match any variant"), "{error}");
    assert!(error.contains("missing field `minutes`"), "{error}");
}

#[test]
fn a_line_must_be_an_object() {
    let error = serde_json::from_str::<Line>("[1]").unwrap_err().to_string();
    assert!(error.contains("must be a JSON object"), "{error}");
}
