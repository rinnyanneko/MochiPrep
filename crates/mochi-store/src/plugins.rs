//! `exchange_plugins`: which exchange plugins are installed, whose key signed each, and whether
//! the owner approved it. The files themselves live under the plugins folder and are verified
//! before every start (`mochi-plugin-host`); this table only remembers the owner's decisions.

use rusqlite::{params, Connection, OptionalExtension};

use crate::StoreError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginRecord {
    /// The manifest id, lowercase.
    pub id: String,
    pub version: String,
    /// The minisign public key text the plugin's signature is checked against.
    pub publisher_key: String,
    /// Signed by the MochiPrep updater key.
    pub official: bool,
    pub enabled: bool,
    /// When the owner approved this publisher key (unix ms). Official plugins need none.
    pub approved_at: Option<i64>,
}

impl PluginRecord {
    /// A third-party plugin starts only once the owner approved its key.
    pub fn needs_approval(&self) -> bool {
        !self.official && self.approved_at.is_none()
    }
}

/// Records a plugin, or replaces the record for its id. An update signed by the same key keeps
/// the earlier approval when the new record has none; a different key is a new plugin, so the
/// approval becomes the new record's own (none, until the owner approves the new key). "The same
/// key" compares the key line only, as the signature check does: the untrusted comment line above
/// it is free text anyone can change.
pub fn upsert_plugin(conn: &Connection, record: &PluginRecord) -> Result<(), StoreError> {
    conn.execute_batch("SAVEPOINT upsert_plugin")?;
    let result = write_plugin(conn, record);
    if result.is_err() {
        // The original error matters more than a failed rollback.
        let _ = conn.execute_batch("ROLLBACK TO upsert_plugin");
    }
    conn.execute_batch("RELEASE upsert_plugin")?;
    result
}

fn write_plugin(conn: &Connection, record: &PluginRecord) -> Result<(), StoreError> {
    let stored: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT publisher_key, approved_at FROM exchange_plugins WHERE id=?",
            [&record.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let approved_at = match stored {
        Some((key, approved_at)) if key_line(&key) == key_line(&record.publisher_key) => {
            record.approved_at.or(approved_at)
        }
        _ => record.approved_at,
    };
    conn.execute(
        "INSERT INTO exchange_plugins (id,version,publisher_key,official,enabled,approved_at)
         VALUES (?,?,?,?,?,?)
         ON CONFLICT(id) DO UPDATE SET
           version=excluded.version,
           publisher_key=excluded.publisher_key,
           official=excluded.official,
           enabled=excluded.enabled,
           approved_at=excluded.approved_at",
        params![
            record.id,
            record.version,
            record.publisher_key,
            record.official,
            record.enabled,
            approved_at
        ],
    )?;
    Ok(())
}

/// The key line of a minisign public key text (the line after the comment), or the whole text
/// when it has no second line. What the owner is shown as the key, and what "the same key"
/// compares.
pub fn key_line(key_text: &str) -> &str {
    key_text.lines().nth(1).unwrap_or(key_text).trim()
}

/// Every recorded plugin, by id.
pub fn plugins(conn: &Connection) -> Result<Vec<PluginRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id,version,publisher_key,official,enabled,approved_at
         FROM exchange_plugins ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(PluginRecord {
            id: r.get(0)?,
            version: r.get(1)?,
            publisher_key: r.get(2)?,
            official: r.get(3)?,
            enabled: r.get(4)?,
            approved_at: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn delete_plugin(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM exchange_plugins WHERE id=?", [id])?;
    Ok(())
}
