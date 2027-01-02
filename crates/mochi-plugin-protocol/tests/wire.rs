use mochi_plugin_protocol::manifest::{InstrumentIdRule, Manifest};
use mochi_plugin_protocol::messages::{Envelope, Line, Request, VenueCall, WireError};
use mochi_plugin_protocol::venue::{
    AccountModeIssue, AttachedRef, RejectKind, VenueAccountConfig, VenueAlgo, VenueContract,
    VenueError, VenueField, VenueOrder,
};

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
fn market_summary_request_shape() {
    let envelope = Envelope {
        id: 2,
        request: Request::MarketSummary,
    };
    let json = serde_json::to_string(&envelope).unwrap();
    assert_eq!(json, r#"{"id":2,"method":"market_summary"}"#);
    assert_eq!(serde_json::from_str::<Envelope>(&json).unwrap(), envelope);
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

/// The manifest the OKX plugin 0.1.1 shipped in phase 1b, before `attached_algo_ids` existed.
/// Frozen here as it was (`git show 5aefa0e:crates/mochi-exchange-okx/manifest.json`): an
/// installed 0.1.1 plugin keeps this manifest whatever the live file becomes.
const OKX_0_1_1_MANIFEST: &str = r#"{
  "id": "okx",
  "name": "OKX",
  "version": "0.1.1",
  "protocol_version": 1,
  "environments": ["demo", "live"],
  "credential_fields": [
    { "name": "api_key", "label": "API key", "secret": true },
    { "name": "secret_key", "label": "Secret key", "secret": true },
    { "name": "passphrase", "label": "Passphrase", "secret": true }
  ],
  "capabilities": {
    "native_protection": { "stop_loss": true, "take_profit": true, "trailing": true },
    "key_permissions": true,
    "demo": true,
    "client_order_lookup_window_secs": null
  },
  "domains": ["www.okx.com", "openapi.okx.com", "ws.okx.com"],
  "instrument_ids": {
    "quote_suffix": "USDT",
    "template": "{base}-USDT-SWAP",
    "keep_if_contains": "-"
  },
  "pages": {
    "recent_fills": 100,
    "execution_history": 100,
    "positions_history": 100
  },
  "feed": { "provider": "OKX public", "history_page": 100 }
}"#;

#[test]
fn okx_0_1_1_manifest_decodes() {
    let manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert!(manifest.capabilities.attached_algo_ids);
    assert_eq!(manifest.version, "0.1.1");
}

/// OKX's hello writes its capabilities as the 0.1.1 plugin did: `attached_algo_ids` is left out
/// while true (and decodes as true), and written only when false.
#[test]
fn okx_capabilities_are_written_as_before() {
    let mut manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert_eq!(
        serde_json::to_value(&manifest.capabilities).unwrap(),
        serde_json::json!({
            "native_protection": { "stop_loss": true, "take_profit": true, "trailing": true },
            "key_permissions": true,
            "demo": true
        })
    );
    manifest.capabilities.attached_algo_ids = false;
    let written = serde_json::to_value(&manifest.capabilities).unwrap();
    assert_eq!(written["attached_algo_ids"], false);
    let read: mochi_plugin_protocol::manifest::Capabilities =
        serde_json::from_value(written).unwrap();
    assert!(!read.attached_algo_ids);
}

/// A manifest without `ip_refusal_codes` reads as none and is written without it; one with
/// codes keeps them.
#[test]
fn manifest_ip_refusal_codes_are_optional() {
    let mut manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert!(manifest.ip_refusal_codes.is_empty());
    assert!(serde_json::to_value(&manifest)
        .unwrap()
        .get("ip_refusal_codes")
        .is_none());
    manifest.ip_refusal_codes = vec!["50110".into()];
    let written = serde_json::to_value(&manifest).unwrap();
    assert_eq!(written["ip_refusal_codes"], serde_json::json!(["50110"]));
    let read: Manifest = serde_json::from_value(written).unwrap();
    assert_eq!(read.ip_refusal_codes, vec!["50110".to_string()]);
}

#[test]
fn okx_requests_unchanged() {
    let call = VenueCall::GetAlgo {
        client_algo_id: "a1".into(),
        attached: None,
    };
    assert_eq!(
        serde_json::to_string(&call).unwrap(),
        r#"{"call":"get_algo","client_algo_id":"a1"}"#
    );
    let old: VenueCall =
        serde_json::from_str(r#"{"call":"get_algo","client_algo_id":"a1"}"#).unwrap();
    assert_eq!(old, call);
}

#[test]
fn okx_account_config_and_algo_unchanged() {
    let config = VenueAccountConfig::default();
    let json = serde_json::to_string(&config).unwrap();
    assert!(!json.contains("can_transfer") && !json.contains("account_mode_issue"));
    let algo = serde_json::to_string(&VenueAlgo::default()).unwrap();
    assert_eq!(algo, "{}");
    let old: VenueAccountConfig = serde_json::from_str(
        r#"{"can_withdraw":false,"can_trade":true,"one_way_mode":true,"account_mode_ok":true}"#,
    )
    .unwrap();
    assert!(!old.can_transfer && old.account_mode_issue.is_none());
}

#[test]
fn new_fields_round_trip() {
    let config = VenueAccountConfig {
        can_transfer: true,
        account_mode_issue: Some(AccountModeIssue::NotIsolatedMargin),
        ..VenueAccountConfig::default()
    };
    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains(r#""can_transfer":true"#));
    assert!(json.contains(r#""account_mode_issue":"not_isolated_margin""#));
    assert_eq!(
        serde_json::from_str::<VenueAccountConfig>(&json).unwrap(),
        config
    );
    assert_eq!(
        serde_json::to_string(&AccountModeIssue::NotUnified).unwrap(),
        r#""not_unified""#
    );

    let algo = VenueAlgo {
        parent_client_order_id: Some(VenueField::Text("p1".into())),
        leg: Some(VenueField::Text("sl".into())),
        ..VenueAlgo::default()
    };
    let json = serde_json::to_string(&algo).unwrap();
    assert_eq!(
        json,
        r#"{"parent_client_order_id":{"text":"p1"},"leg":{"text":"sl"}}"#
    );
    assert_eq!(serde_json::from_str::<VenueAlgo>(&json).unwrap(), algo);

    let call = VenueCall::GetAlgo {
        client_algo_id: "a1".into(),
        attached: Some(AttachedRef {
            symbol: "BTCUSDT".into(),
            parent_client_order_id: "p1".into(),
            leg: "tp".into(),
        }),
    };
    let json = serde_json::to_string(&call).unwrap();
    assert!(json
        .contains(r#""attached":{"symbol":"BTCUSDT","parent_client_order_id":"p1","leg":"tp"}"#));
    assert_eq!(serde_json::from_str::<VenueCall>(&json).unwrap(), call);

    let mut manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    manifest.capabilities.attached_algo_ids = false;
    let json = serde_json::to_string(&manifest).unwrap();
    assert!(json.contains(r#""attached_algo_ids":false"#));
    assert!(
        !serde_json::from_str::<Manifest>(&json)
            .unwrap()
            .capabilities
            .attached_algo_ids
    );
}

/// The Bybit plugin's manifest as it stood before phase 3 (`crates/mochi-exchange-bybit/manifest.json`).
const BYBIT_MANIFEST: &str = r#"{
  "id": "bybit",
  "name": "Bybit",
  "version": "0.1.1",
  "protocol_version": 1,
  "environments": ["demo", "live"],
  "credential_fields": [
    { "name": "api_key", "label": "API key", "secret": true },
    { "name": "secret_key", "label": "Secret key", "secret": true }
  ],
  "capabilities": {
    "native_protection": { "stop_loss": true, "take_profit": true, "trailing": false },
    "key_permissions": true,
    "demo": true,
    "client_order_lookup_window_secs": null,
    "attached_algo_ids": false
  },
  "domains": ["api.bybit.com", "api-demo.bybit.com", "stream.bybit.com"],
  "instrument_ids": {
    "quote_suffix": "USDT",
    "template": "{base}USDT",
    "keep_if_contains": ""
  },
  "pages": {
    "recent_fills": 100,
    "execution_history": 100,
    "positions_history": 100
  },
  "feed": { "provider": "Bybit public", "history_page": 0 }
}"#;

#[test]
fn okx_0_1_1_manifest_has_the_new_defaults() {
    let manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert!(manifest.capabilities.attached_protection);
    assert!(!manifest.capabilities.replaces_lost_stops);
    assert!(manifest.capabilities.native_protection.trailing_spread);
    assert!(!manifest.feed.unwrap().instruments_partial);
}

/// A plugin from before the field says nothing, and is never asked.
#[test]
fn market_summary_is_off_unless_declared() {
    let mut manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert!(!manifest.feed.as_ref().unwrap().market_summary);
    assert!(!serde_json::to_string(&manifest)
        .unwrap()
        .contains("market_summary"));
    manifest.feed.as_mut().unwrap().market_summary = true;
    let json = serde_json::to_string(&manifest).unwrap();
    assert!(json.contains(r#""market_summary":true"#));
    assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), manifest);
}

/// Only a plugin that says so may be sent several trailing stops: one built before the field
/// existed says nothing.
#[test]
fn only_okx_declares_trailing_stages() {
    let stages = |file: &str| {
        let manifest: Manifest = serde_json::from_str(file).unwrap();
        manifest.capabilities.native_protection.trailing_stages
    };
    assert!(stages(include_str!(
        "../../mochi-exchange-okx/manifest.json"
    )));
    for (case, file) in [
        ("OKX 0.1.1", OKX_0_1_1_MANIFEST),
        (
            "Bybit",
            include_str!("../../mochi-exchange-bybit/manifest.json"),
        ),
        (
            "Binance",
            include_str!("../../mochi-exchange-binance/manifest.json"),
        ),
    ] {
        assert!(!stages(file), "{case}");
    }
}

#[test]
fn bybit_manifest_decodes() {
    let manifest: Manifest = serde_json::from_str(BYBIT_MANIFEST).unwrap();
    assert_eq!(manifest.id, "bybit");
    assert!(!manifest.capabilities.attached_algo_ids);
    assert!(manifest.capabilities.attached_protection);
    assert!(manifest.capabilities.native_protection.trailing_spread);
    assert!(!manifest.feed.unwrap().instruments_partial);
}

/// Writing a manifest back must add no key: an old core and a new plugin (and the reverse) see
/// the same JSON as before the new fields existed.
fn written_as_before(file: &str) {
    let manifest: Manifest = serde_json::from_str(file).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(file).unwrap();
    // The files spell an absent lookup window as null; the manifest has always left it out.
    expected["capabilities"]
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    assert_eq!(serde_json::to_value(&manifest).unwrap(), expected);
}

#[test]
fn okx_hello_unchanged() {
    written_as_before(OKX_0_1_1_MANIFEST);
    written_as_before(include_str!("../../mochi-exchange-okx/manifest.json"));
}

#[test]
fn bybit_hello_unchanged() {
    written_as_before(BYBIT_MANIFEST);
    written_as_before(include_str!("../../mochi-exchange-bybit/manifest.json"));
}

#[test]
fn phase_3_fields_round_trip() {
    let mut manifest: Manifest = serde_json::from_str(BYBIT_MANIFEST).unwrap();
    manifest.capabilities.attached_protection = false;
    manifest.capabilities.replaces_lost_stops = true;
    manifest.capabilities.native_protection.trailing_spread = false;
    manifest.feed.as_mut().unwrap().instruments_partial = true;
    let json = serde_json::to_string(&manifest).unwrap();
    assert!(json.contains(r#""attached_protection":false"#));
    assert!(json.contains(r#""replaces_lost_stops":true"#));
    assert!(json.contains(r#""trailing_spread":false"#));
    assert!(json.contains(r#""instruments_partial":true"#));
    assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), manifest);

    assert_eq!(
        serde_json::to_string(&AccountModeIssue::MultiAssets).unwrap(),
        r#""multi_assets""#
    );
    assert_eq!(
        serde_json::to_string(&AccountModeIssue::PortfolioMargin).unwrap(),
        r#""portfolio_margin""#
    );
    assert_eq!(
        serde_json::from_str::<AccountModeIssue>(r#""portfolio_margin""#).unwrap(),
        AccountModeIssue::PortfolioMargin
    );

    let plain = VenueContract::default();
    let json = serde_json::to_string(&plain).unwrap();
    assert!(!json.contains("max_leverage") && !json.contains("maintenance_margin_rate"));
    let contract = VenueContract {
        contract_value: "1".into(),
        lot_size: "0.001".into(),
        max_leverage: Some(125),
        maintenance_margin_rate: Some("0.004".into()),
    };
    let json = serde_json::to_string(&contract).unwrap();
    assert!(json.contains(r#""max_leverage":125"#));
    assert!(json.contains(r#""maintenance_margin_rate":"0.004""#));
    assert_eq!(
        serde_json::from_str::<VenueContract>(&json).unwrap(),
        contract
    );
}

/// Owner decision A of phase 3: a key whose permissions could not be read says so. The field is
/// left out when false, so every answer an older plugin or core knows stays the same bytes.
#[test]
fn permissions_unverified_round_trips() {
    let plain = VenueAccountConfig::default();
    assert!(!serde_json::to_string(&plain)
        .unwrap()
        .contains("permissions_unverified"));
    let unverified = VenueAccountConfig {
        can_trade: true,
        permissions_unverified: true,
        ..VenueAccountConfig::default()
    };
    let json = serde_json::to_string(&unverified).unwrap();
    assert!(json.contains(r#""permissions_unverified":true"#));
    assert_eq!(
        serde_json::from_str::<VenueAccountConfig>(&json).unwrap(),
        unverified
    );
    let old: VenueAccountConfig = serde_json::from_str(
        r#"{"can_withdraw":false,"can_trade":true,"one_way_mode":true,"account_mode_ok":true}"#,
    )
    .unwrap();
    assert!(!old.permissions_unverified);
}
