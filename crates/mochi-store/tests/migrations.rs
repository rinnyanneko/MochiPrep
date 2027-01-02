use mochi_core::paper::PaperStore;
use mochi_store::{migrate_with, open_database, open_in_memory, scrub, StoreError, MIGRATIONS};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

/// Migrations the Node backend knew. Its frozen goldens (`schema.json`, `node-created.sqlite`)
/// stop there; later ones are Rust's own.
const NODE_MIGRATIONS: usize = 8;

fn golden_path(name: &str) -> String {
    format!("{}/../golden/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        > 0
}

fn migration_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM schema_migrations ORDER BY name")
        .unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.map(|r| r.unwrap()).collect()
}

#[test]
fn fresh_schema_matches_node() {
    let conn = open_in_memory_bare();
    migrate_with(&conn, &MIGRATIONS[..NODE_MIGRATIONS]).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .unwrap();
    let objects: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "type": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "tbl_name": r.get::<_, String>(2)?,
                "sql": r.get::<_, Option<String>>(3)?,
            }))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let actual = json!({ "objects": objects, "migrations": migration_names(&conn) });
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(golden_path("schema.json")).unwrap())
            .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn migration_list_matches_directory() {
    let dir = format!("{}/migrations", env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".sql"))
        .collect();
    files.sort();
    let listed: Vec<&str> = MIGRATIONS.iter().map(|(name, _)| *name).collect();
    assert_eq!(listed, files);
}

#[test]
fn upgrades_node_database_without_reapplying_its_migrations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.sqlite");
    std::fs::copy(golden_path("node-created.sqlite"), &path).unwrap();

    let applied_before = {
        let raw = Connection::open(&path).unwrap();
        applied_at(&raw)
    };
    let conn = open_database(&path).unwrap();
    // Node's own migrations are kept as they were; only the later ones are applied.
    let applied = applied_at(&conn);
    assert_eq!(applied_before.len(), NODE_MIGRATIONS);
    assert_eq!(applied[..NODE_MIGRATIONS], applied_before[..]);
    let added: Vec<&str> = applied[NODE_MIGRATIONS..]
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    let expected: Vec<&str> = MIGRATIONS[NODE_MIGRATIONS..]
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(added, expected);
    assert!(table_exists(&conn, "deferred_target_replacements"));
    let name: String = conn
        .query_row(
            "SELECT name FROM accounts WHERE id = 'acct_golden'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(name, "Golden");
    drop(conn);
    assert_eq!(applied_at(&open_database(&path).unwrap()), applied);
}

fn applied_at(conn: &Connection) -> Vec<(String, i64)> {
    let mut stmt = conn
        .prepare("SELECT name, applied_at FROM schema_migrations ORDER BY name")
        .unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    rows.map(|r| r.unwrap()).collect()
}

#[test]
fn older_schema_gets_only_the_new_migration() {
    let conn = open_in_memory_bare();
    let replacement_migration = "009_deferred_target_replacements.sql";
    let older: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|(name, _)| *name != replacement_migration)
        .collect();
    migrate_with(&conn, &older).unwrap();
    conn.execute_batch(
        "INSERT INTO providers (id, name, kind, default_model, created_at) \
         VALUES ('p1', 'P', 'mock', 'm', 1)",
    )
    .unwrap();
    let before = migration_names(&conn);
    assert_eq!(before.len(), older.len());

    migrate_with(&conn, MIGRATIONS).unwrap();
    let after = migration_names(&conn);
    let added: Vec<&String> = after.iter().filter(|n| !before.contains(n)).collect();
    assert_eq!(added, vec![replacement_migration]);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn close_quantity_upgrade_preserves_fraction_selections() {
    let conn = open_in_memory_bare();
    let quantity_migration = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "013_okx_close_quantities.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..quantity_migration]).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','0','0','0','0','0','0','{}',1);
         INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,quantity,leverage,
            reduce_only,close_position,status,filled_quantity,reserved_margin,created_at,updated_at)
         VALUES ('o','a','key','BTCUSDT','SELL','MARKET','0.001',1,1,0,'FILLED','0.001','0',1,1);
         INSERT INTO okx_close_intents (order_id, position_id, fraction)
         VALUES ('o', 'isolated-long', 0.5);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let saved = conn
        .query_row(
            "SELECT position_id, fraction, quantity FROM okx_close_selections WHERE order_id='o'",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, f64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(saved, ("isolated-long".to_owned(), 0.5, None));
}

/// A connection with no migrations run, unlike `open_in_memory`.
fn open_in_memory_bare() -> Connection {
    Connection::open_in_memory().unwrap()
}

#[test]
fn failed_migration_leaves_nothing() {
    let conn = open_in_memory_bare();
    let result = migrate_with(
        &conn,
        &[("999_bad.sql", "CREATE TABLE t(x); SELECT * FROM nope;")],
    );
    match result {
        Err(StoreError::Migration { name, .. }) => assert_eq!(name, "999_bad.sql"),
        other => panic!("expected a Migration error, got {other:?}"),
    }
    // A rollback that left the transaction open would wedge every later write.
    assert!(conn.is_autocommit());
    assert!(!table_exists(&conn, "t"));
    assert!(migration_names(&conn).is_empty());
}

fn pragma_i64(conn: &Connection, name: &str) -> i64 {
    conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn pragmas_are_set() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open_database(&dir.path().join("sub").join("db.sqlite")).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
    assert_eq!(pragma_i64(&conn, "secure_delete"), 1);
}

#[test]
fn scrub_empties_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let conn = open_database(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO providers (id, name, kind, default_model, created_at) \
         VALUES ('p1', 'P', 'mock', 'm', 1)",
    )
    .unwrap();
    let wal = wal_path(&path);
    assert!(std::fs::metadata(&wal).unwrap().len() > 0);
    scrub(&conn).unwrap();
    assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
}

#[test]
fn scrub_reports_a_blocked_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let conn = open_database(&path).unwrap();
    // No waiting: the test wants the busy answer, not a five-second retry.
    conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let insert = |id: &str| {
        conn.execute(
            "INSERT INTO providers (id, name, kind, default_model, created_at) \
             VALUES (?1, 'P', 'mock', 'm', 1)",
            [id],
        )
        .unwrap();
    };
    insert("p1");
    // A reader holding a snapshot pins the WAL, so it cannot be truncated.
    let reader = Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
        .unwrap();
    insert("p2");
    assert!(matches!(scrub(&conn), Err(StoreError::CheckpointBlocked)));
    reader.execute_batch("COMMIT").unwrap();
    scrub(&conn).unwrap();
    assert_eq!(std::fs::metadata(wal_path(&path)).unwrap().len(), 0);
}

fn wal_path(path: &Path) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push("-wal");
    s.into()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn sibling(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

#[cfg(unix)]
#[test]
fn new_database_files_are_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let _conn = open_database(&path).unwrap();
    for file in [path.clone(), sibling(&path, "-wal"), sibling(&path, "-shm")] {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

// open_database relies on this: by pre-creating the main file 0600 it never has to chmod a
// -wal or -shm file that was briefly readable, because SQLite copies the main file's mode.
#[cfg(unix)]
#[test]
fn sqlite_gives_wal_and_shm_the_main_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    drop(open_database(&path).unwrap()); // closing removes -wal and -shm
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE IF NOT EXISTS t (x)")
        .unwrap();
    assert_eq!(mode(&sibling(&path, "-wal")), 0o640);
    assert_eq!(mode(&sibling(&path, "-shm")), 0o640);
}

#[test]
fn exchange_position_history_keys_a_reused_pos_id_by_its_open_time() {
    let conn = open_in_memory().unwrap();
    assert!(table_exists(&conn, "exchange_position_history"));
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','0','0','0','0','0','0','{}',1);
         INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type)
         VALUES ('a','p',1,'BTC-USDT-SWAP',2,'1','2'),('a','p',3,'BTC-USDT-SWAP',4,'2','2');",
    )
    .unwrap();
    let duplicate = conn.execute(
        "INSERT INTO exchange_position_history (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type) VALUES ('a','p',1,'BTC-USDT-SWAP',5,'3','2')",
        [],
    );
    assert!(duplicate.is_err());
}

#[test]
fn execution_evidence_upgrade_reopens_completed_position_history_backfill() {
    let conn = open_in_memory_bare();
    let evidence = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "010_exchange_execution_evidence.sql")
        .unwrap();
    let old = &MIGRATIONS[..evidence];
    migrate_with(&conn, old).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','0','0','0','0','0','0','{}',1);
         INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type)
         VALUES ('a','p',1,'BTC-USDT-SWAP',10,'1','2'),('a','p',11,'BTC-USDT-SWAP',20,'2','2');
         INSERT INTO exchange_history_cursor(account_id,backfill_before) VALUES ('a',NULL);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let before: Option<i64> = conn
        .query_row(
            "SELECT backfill_before FROM exchange_history_cursor WHERE account_id='a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(before, Some(21));
    let history: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM exchange_position_history WHERE opening_side IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        history, 2,
        "keep older records without guessing their direction"
    );
}

#[test]
fn exchange_plugins_migration_applies_on_an_018_database() {
    let conn = open_in_memory_bare();
    let plugins = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "019_exchange_plugins.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..plugins]).unwrap();
    assert_eq!(MIGRATIONS[plugins - 1].0, "018_replay_coverage.sql");
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','10','9.5','1','0.25','0.01','0','{\"x\":1}',1),
                ('b','B','REPLAY','100','100','0','0','0','0','{}',2);",
    )
    .unwrap();
    let accounts = |conn: &Connection| -> Vec<Vec<String>> {
        let mut stmt = conn.prepare("SELECT * FROM accounts ORDER BY id").unwrap();
        let columns = stmt.column_count();
        stmt.query_map([], |row| {
            (0..columns)
                .map(|i| {
                    row.get::<_, rusqlite::types::Value>(i)
                        .map(|v| format!("{v:?}"))
                })
                .collect()
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    };
    let before = accounts(&conn);
    assert!(!table_exists(&conn, "exchange_plugins"));

    // Stops at 019: the later account columns are checked in their own test.
    migrate_with(&conn, &MIGRATIONS[..=plugins]).unwrap();
    assert!(table_exists(&conn, "exchange_plugins"));
    assert_eq!(accounts(&conn), before);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM exchange_plugins", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn account_groups_migration_adds_null_columns() {
    let conn = open_in_memory_bare();
    let groups = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "020_account_groups.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..groups]).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','10','9.5','1','0.25','0.01','0','{}',1);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let (master, label): (Option<String>, Option<String>) = conn
        .query_row("SELECT master_uid, group_label FROM accounts", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((master, label), (None, None));
}

#[test]
fn replay_bars_saved_before_belong_to_okx() {
    let conn = open_in_memory_bare();
    let replay = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "024_replay_exchange.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..replay]).unwrap();
    conn.execute_batch(
        "INSERT INTO replay_bars (symbol,ts,open,high,low,close,volume)
           VALUES ('BTCUSDT',60000,1,2,0.5,1.5,3), ('BTCUSDT',120000,1.5,2,1,1.75,0);
         INSERT INTO replay_coverage (symbol,start,end) VALUES ('BTCUSDT',60000,180000);",
    )
    .unwrap();
    migrate_with(&conn, &MIGRATIONS[..=replay]).unwrap();

    let okx = mochi_store::load_replay_bars(&conn, "okx", "BTCUSDT", (0, 600_000)).unwrap();
    assert_eq!(okx.len(), 2);
    assert_eq!((okx[1].time, okx[1].close), (120_000, 1.75));
    assert_eq!(
        mochi_store::replay_coverage_of(&conn, "okx", "BTCUSDT").unwrap(),
        [(60_000, 180_000)]
    );
    // The same symbol on another exchange is another pair.
    assert!(mochi_store::replay_coverage_of(&conn, "bybit", "BTCUSDT")
        .unwrap()
        .is_empty());
    let bar = okx[0].clone();
    mochi_store::save_replay_bars(&conn, "bybit", "BTCUSDT", (60_000, 120_000), &[bar]).unwrap();
    assert_eq!(
        mochi_store::load_replay_bars(&conn, "okx", "BTCUSDT", (0, 600_000))
            .unwrap()
            .len(),
        2
    );
    let covered = mochi_store::replay_coverage(&conn).unwrap();
    assert_eq!(covered.len(), 2, "{covered:?}");
    mochi_store::delete_replay_span(&conn, (0, 600_000)).unwrap();
    assert!(mochi_store::replay_coverage(&conn).unwrap().is_empty());
}

#[test]
fn closed_position_details_keep_older_records_and_wait_for_the_plugin() {
    let conn = open_in_memory_bare();
    let details = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "026_closed_position_details.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..details]).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
           realized_pnl,fees_paid,funding_paid,config,created_at)
         VALUES ('a','A','LIVE','0','0','0','0','0','0','{}',1);
         INSERT INTO exchange_position_history
           (account_id,pos_id,opened_at,inst_id,closed_at,realized_pnl,close_type,opening_side)
         VALUES ('a','p',1,'BTC-USDT-SWAP',10,'1.5','2','BUY');
         INSERT INTO exchange_history_cursor(account_id,backfill_before) VALUES ('a',NULL);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let store = mochi_store::SqlitePaperStore::new(conn);
    let kept = store.list_closed_position_records("a", 10).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].realized_pnl, "1.5");
    assert_eq!(kept[0].opening_side.as_deref(), Some("BUY"));
    assert_eq!((&kept[0].symbol, &kept[0].side), (&None, &None));
    assert!(!store.position_details_read("a").unwrap());
    assert_eq!(store.position_history_backfill("a").unwrap(), None);
}

/// The owner never said how risky an older template is, so no level is made up for it.
#[test]
fn templates_saved_before_the_risk_level_have_none() {
    let conn = open_in_memory_bare();
    let level = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "030_template_risk_level.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..level]).unwrap();
    conn.execute(
        "INSERT INTO agent_templates (id,name,description,strategy,timeframe,interval_sec,
           execution_mode,risk,use_news,allow_trailing_stop,learn_from_trades,created_at,updated_at)
         VALUES ('tpl_1','Mine','','Buy dips','5m',300,'SIGNAL',?,0,0,0,1,1)",
        [serde_json::to_string(&mochi_domain::default_risk_settings()).unwrap()],
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let kept = mochi_store::templates::get_agent_template(&conn, "tpl_1")
        .unwrap()
        .unwrap();
    assert_eq!((kept.name.as_str(), kept.risk_level), ("Mine", None));
}

#[test]
fn an_agent_from_before_auto_pairs_reads_the_same() {
    let conn = open_in_memory_bare();
    let auto = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "031_auto_pairs.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..auto]).unwrap();
    conn.execute_batch(
        "INSERT INTO providers (id,name,kind,default_model,extra_headers,created_at)
           VALUES ('p','P','OPENAI','m','{}',1);
         INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
             realized_pnl,fees_paid,funding_paid,config,created_at)
           VALUES ('acct','A','LIVE','0','0','0','0','0','0','{}',1);
         INSERT INTO agents (id,name,provider_id,model,symbol,symbols,timeframe,strategy,
             account_id,risk,interval_sec,execution_mode,use_news,allow_trailing_stop,
             learn_from_trades,status,running,consecutive_errors,is_demo,created_at)
           VALUES ('a','Mine','p','m','BTCUSDT','[\"BTCUSDT\",\"ETHUSDT\"]','5m','Buy dips',
             'acct','{}',300,'AUTO',0,0,0,'IDLE',0,0,0,1);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    let kept = mochi_store::rows::get_agent(&conn, "a").unwrap().unwrap();
    assert_eq!(kept.symbols, ["BTCUSDT", "ETHUSDT"]);
    assert_eq!(kept.auto_pairs, None);
}

#[test]
fn the_built_in_telegram_channel_is_deleted_and_discord_kept() {
    let conn = open_in_memory_bare();
    let removal = MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "028_remove_builtin_telegram.sql")
        .unwrap();
    migrate_with(&conn, &MIGRATIONS[..removal]).unwrap();
    conn.execute_batch(
        "INSERT INTO notification_channels (channel,config,updated_at)
           VALUES ('telegram','{}',1), ('discord','{}',1);
         INSERT INTO sealed_notification_channels (channel,sealed,updated_at)
           VALUES ('telegram','x',1), ('discord','y',1);",
    )
    .unwrap();
    migrate_with(&conn, MIGRATIONS).unwrap();
    assert_eq!(
        mochi_store::saved_notification_channel_names(&conn).unwrap(),
        vec!["discord".to_string()]
    );
    let sealed = mochi_store::sealed_notification_channels(&conn).unwrap();
    assert_eq!(sealed.len(), 1);
    assert_eq!(sealed[0].0, "discord");
}
