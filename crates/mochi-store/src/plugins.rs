//! `exchange_plugins`: which exchange plugins are installed, whose key signed each, and whether
//! the owner approved it. The files themselves live under the plugins folder and are verified
//! before every start (`mochi-plugin-host`); this table only remembers the owner's decisions.

use rusqlite::{params, Connection};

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
/// approval becomes the new record's own (none, until the owner approves the new key).
pub fn upsert_plugin(conn: &Connection, record: &PluginRecord) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO exchange_plugins (id,version,publisher_key,official,enabled,approved_at)
         VALUES (?,?,?,?,?,?)
         ON CONFLICT(id) DO UPDATE SET
           version=excluded.version,
           official=excluded.official,
           enabled=excluded.enabled,
           approved_at=CASE WHEN exchange_plugins.publisher_key=excluded.publisher_key
                         THEN COALESCE(excluded.approved_at, exchange_plugins.approved_at)
                         ELSE excluded.approved_at END,
           publisher_key=excluded.publisher_key",
        params![
            record.id,
            record.version,
            record.publisher_key,
            record.official,
            record.enabled,
            record.approved_at
        ],
    )?;
    Ok(())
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
