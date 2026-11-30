use mochi_store::{delete_plugin, open_in_memory, plugins, upsert_plugin, PluginRecord};

fn record(
    id: &str,
    version: &str,
    key: &str,
    official: bool,
    approved_at: Option<i64>,
) -> PluginRecord {
    PluginRecord {
        id: id.into(),
        version: version.into(),
        publisher_key: key.into(),
        official,
        enabled: true,
        approved_at,
    }
}

#[test]
fn plugins_round_trip_and_delete() {
    let conn = open_in_memory().unwrap();
    assert!(plugins(&conn).unwrap().is_empty());
    upsert_plugin(&conn, &record("okx", "0.1.1", "official key", true, None)).unwrap();
    upsert_plugin(&conn, &record("acme", "1.0.0", "acme key", false, Some(5))).unwrap();
    let rows = plugins(&conn).unwrap();
    assert_eq!(
        rows,
        vec![
            record("acme", "1.0.0", "acme key", false, Some(5)),
            record("okx", "0.1.1", "official key", true, None),
        ]
    );
    assert!(!rows[0].needs_approval());
    assert!(!rows[1].needs_approval());
    delete_plugin(&conn, "acme").unwrap();
    assert_eq!(plugins(&conn).unwrap().len(), 1);
}

#[test]
fn an_update_by_the_same_key_keeps_its_approval() {
    let conn = open_in_memory().unwrap();
    upsert_plugin(&conn, &record("acme", "1.0.0", "acme key", false, Some(5))).unwrap();
    let mut update = record("acme", "1.1.0", "acme key", false, None);
    update.enabled = false;
    upsert_plugin(&conn, &update).unwrap();
    let row = plugins(&conn).unwrap().remove(0);
    assert_eq!(row.version, "1.1.0");
    assert!(!row.enabled);
    assert_eq!(row.approved_at, Some(5));
}

#[test]
fn another_publisher_key_is_a_new_plugin_that_needs_approval() {
    let conn = open_in_memory().unwrap();
    upsert_plugin(&conn, &record("acme", "1.0.0", "acme key", false, Some(5))).unwrap();
    upsert_plugin(&conn, &record("acme", "1.1.0", "someone else", false, None)).unwrap();
    let row = plugins(&conn).unwrap().remove(0);
    assert_eq!(row.publisher_key, "someone else");
    assert_eq!(row.approved_at, None);
    assert!(row.needs_approval());
}

#[test]
fn another_comment_line_on_the_same_key_keeps_its_approval() {
    let conn = open_in_memory().unwrap();
    let key = "untrusted comment: minisign public key: 0123456789ABCDEF
RWQBAgM=
";
    let recommented = "untrusted comment: anything at all
RWQBAgM=
";
    upsert_plugin(&conn, &record("acme", "1.0.0", key, false, Some(5))).unwrap();
    upsert_plugin(&conn, &record("acme", "1.1.0", recommented, false, None)).unwrap();
    let row = plugins(&conn).unwrap().remove(0);
    assert_eq!(row.publisher_key, recommented);
    assert_eq!(row.approved_at, Some(5));
    assert!(!row.needs_approval());

    let other = "untrusted comment: minisign public key: 0123456789ABCDEF
RWQEBQY=
";
    upsert_plugin(&conn, &record("acme", "1.2.0", other, false, None)).unwrap();
    assert!(plugins(&conn).unwrap()[0].needs_approval());
}
