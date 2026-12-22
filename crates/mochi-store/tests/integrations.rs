use std::collections::BTreeMap;

use mochi_store::{
    delete_integration, delete_vault, integration_access, integration_configs,
    integration_destinations, integrations, open_in_memory, save_integration_config,
    save_sealed_integration_config, saved_integration_config_ids, sealed_integration_configs,
    set_integration_access, set_integration_destinations, upsert_integration, IntegrationAccess,
    IntegrationChat, IntegrationRecord, IntegrationUser, OPENABLE,
};
use rusqlite::Connection;

fn record(version: &str, key: &str) -> IntegrationRecord {
    IntegrationRecord {
        id: "acme".into(),
        version: version.into(),
        publisher_key: key.into(),
        official: false,
        enabled: true,
        approved_at: None,
        scopes: vec!["notify".into()],
    }
}

fn access() -> IntegrationAccess {
    IntegrationAccess {
        users: vec![IntegrationUser {
            id: "42".into(),
            label: "Me".into(),
            ping: true,
        }],
        chats: vec![IntegrationChat {
            id: "-100".into(),
            label: "Alerts".into(),
        }],
        open: vec!["chart".into()],
    }
}

const DESTINATIONS: &str = r#"[{"id":"dm:42"}]"#;

/// An approved plugin with everything the owner can set for it.
fn installed(key: &str) -> Connection {
    let conn = open_in_memory().unwrap();
    let mut first = record("1.0.0", key);
    first.approved_at = Some(5);
    upsert_integration(&conn, &first).unwrap();
    set_integration_access(&conn, "acme", &access()).unwrap();
    set_integration_destinations(&conn, "acme", DESTINATIONS).unwrap();
    save_integration_config(&conn, "acme", "{\"token\":\"t\"}", 1).unwrap();
    conn
}

#[test]
fn integrations_round_trip() {
    let conn = installed("key");
    let mut expected = record("1.0.0", "key");
    expected.approved_at = Some(5);
    assert_eq!(integrations(&conn).unwrap(), [expected]);
    assert_eq!(integration_access(&conn, "acme").unwrap(), access());
    assert_eq!(
        integration_destinations(&conn, "acme").unwrap(),
        DESTINATIONS
    );
    // One that is not installed has no one allowed and nowhere to post.
    assert_eq!(
        integration_access(&conn, "other").unwrap(),
        IntegrationAccess::default()
    );
    assert_eq!(integration_destinations(&conn, "other").unwrap(), "[]");
}

#[test]
fn a_new_key_drops_the_old_whitelist_and_config() {
    for sealed in [false, true] {
        let conn = installed("comment\nkey one");
        if sealed {
            save_sealed_integration_config(&conn, "acme", "sealed", 2).unwrap();
        }
        upsert_integration(&conn, &record("1.1.0", "comment\nkey two")).unwrap();
        assert_eq!(integrations(&conn).unwrap()[0].approved_at, None);
        assert_eq!(
            integration_access(&conn, "acme").unwrap(),
            IntegrationAccess::default()
        );
        assert_eq!(integration_destinations(&conn, "acme").unwrap(), "[]");
        assert!(saved_integration_config_ids(&conn).unwrap().is_empty());
    }
}

/// The release and the Dev channel sign with different keys, and both are MochiPrep's.
#[test]
fn official_plugins_keep_the_whitelist_and_config_under_another_official_key() {
    for (before, after, kept) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
    ] {
        let conn = installed("comment\nkey one");
        let mut first = record("1.1.0", "comment\nkey one");
        first.official = before;
        upsert_integration(&conn, &first).unwrap();
        let mut second = record("1.2.0", "comment\nkey two");
        second.official = after;
        upsert_integration(&conn, &second).unwrap();
        let access_after = integration_access(&conn, "acme").unwrap();
        assert_eq!(access_after == access(), kept, "{before} to {after}");
        let configs = saved_integration_config_ids(&conn).unwrap();
        assert_eq!(configs == ["acme"], kept, "{before} to {after}");
        // An approval was for the key it named.
        assert_eq!(integrations(&conn).unwrap()[0].approved_at, None);
    }
}

#[test]
fn the_same_key_keeps_the_whitelist_and_config() {
    let conn = installed("comment\nkey one");
    // Only the free comment line differs.
    upsert_integration(&conn, &record("1.1.0", "another comment\nkey one")).unwrap();
    let row = integrations(&conn).unwrap().remove(0);
    assert_eq!((row.version.as_str(), row.approved_at), ("1.1.0", Some(5)));
    assert_eq!(integration_access(&conn, "acme").unwrap(), access());
    assert_eq!(
        integration_destinations(&conn, "acme").unwrap(),
        DESTINATIONS
    );
    assert_eq!(saved_integration_config_ids(&conn).unwrap(), ["acme"]);
}

#[test]
fn sealing_a_config_removes_its_plaintext() {
    let conn = installed("key");
    save_sealed_integration_config(&conn, "acme", "sealed", 2).unwrap();
    assert!(integration_configs(&conn).unwrap().is_empty());
    assert_eq!(
        sealed_integration_configs(&conn).unwrap(),
        [("acme".to_string(), "sealed".to_string())]
    );
    assert_eq!(saved_integration_config_ids(&conn).unwrap(), ["acme"]);
}

#[test]
fn deleting_an_integration_removes_every_row() {
    let conn = installed("key");
    save_sealed_integration_config(&conn, "acme", "sealed", 2).unwrap();
    save_integration_config(&conn, "acme", "{}", 3).unwrap();
    delete_integration(&conn, "acme").unwrap();
    let rows: BTreeMap<&str, i64> = [
        "integration_plugins",
        "integration_configs",
        "sealed_integration_configs",
    ]
    .into_iter()
    .map(|table| {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        (table, conn.query_row(&sql, [], |r| r.get(0)).unwrap())
    })
    .collect();
    assert!(rows.values().all(|count| *count == 0), "{rows:?}");
}

#[test]
fn deleting_the_vault_removes_sealed_configs() {
    let conn = installed("key");
    save_sealed_integration_config(&conn, "acme", "sealed", 2).unwrap();
    delete_vault(&conn).unwrap();
    assert!(sealed_integration_configs(&conn).unwrap().is_empty());
    // The plugin itself stays installed.
    assert_eq!(integrations(&conn).unwrap().len(), 1);
}

#[test]
fn an_old_access_row_opens_the_market_chart() {
    let conn = installed("key");
    conn.execute(
        "UPDATE integration_plugins SET access=? WHERE id='acme'",
        [r#"{"users":[],"chats":[]}"#],
    )
    .unwrap();
    assert_eq!(integration_access(&conn, "acme").unwrap().open, ["chart"]);
    assert!(IntegrationAccess::closed().open.is_empty());
    assert!(OPENABLE.contains(&"chart_account") && !OPENABLE.contains(&"close"));
}
