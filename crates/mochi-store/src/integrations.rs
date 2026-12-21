//! `integration_plugins` and their configs: which chat plugins are installed, what the owner
//! granted each, whom it may serve, and its config (plaintext, or sealed by the master password).
//! As for exchange plugins, the files are verified before every start; this only remembers the
//! owner's decisions.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::plugins::key_line;
use crate::vault::{grouped, pairs};
use crate::StoreError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrationRecord {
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
    /// What the owner granted.
    pub scopes: Vec<String>,
}

impl IntegrationRecord {
    /// A third-party plugin starts only once the owner approved its key.
    pub fn needs_approval(&self) -> bool {
        !self.official && self.approved_at.is_none()
    }

    /// Whether `other` is from the same publisher, who may keep this one's config and access:
    /// signed by the same key, or both official, since each release channel has a key of its own.
    /// Keys compare by the key line only, as in `upsert_plugin`.
    pub fn same_publisher(&self, other: &IntegrationRecord) -> bool {
        (self.official && other.official) || same_key(self, other)
    }
}

fn same_key(a: &IntegrationRecord, b: &IntegrationRecord) -> bool {
    key_line(&a.publisher_key) == key_line(&b.publisher_key)
}

/// Someone on the platform the owner allows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationUser {
    pub id: String,
    /// The owner's own name for them.
    pub label: String,
    /// Whether a ping mentions them.
    pub ping: bool,
}

/// A group or channel the owner allows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationChat {
    pub id: String,
    pub label: String,
}

/// The commands the owner can open to everyone in a listed group or channel. `chart` is the
/// market alone; `chart_account` is a chart with an account's fills on it.
pub const OPENABLE: [&str; 8] = [
    "chart",
    "chart_account",
    "status",
    "positions",
    "agents",
    "agent",
    "signals",
    "trades",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationAccess {
    pub users: Vec<IntegrationUser>,
    pub chats: Vec<IntegrationChat>,
    /// Names of [`OPENABLE`] that anyone in a listed chat may use.
    pub open: Vec<String>,
}

/// No one listed, and the market chart open, as a list saved before `open` existed reads.
impl Default for IntegrationAccess {
    fn default() -> IntegrationAccess {
        IntegrationAccess {
            open: vec!["chart".into()],
            ..IntegrationAccess::closed()
        }
    }
}

impl IntegrationAccess {
    /// No one, and nothing open: what a list that cannot be read allows.
    pub fn closed() -> IntegrationAccess {
        IntegrationAccess {
            users: Vec::new(),
            chats: Vec::new(),
            open: Vec::new(),
        }
    }
}

/// Every recorded integration, by id.
pub fn integrations(conn: &Connection) -> Result<Vec<IntegrationRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id,version,publisher_key,official,enabled,approved_at,scopes
         FROM integration_plugins ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        let scopes: String = r.get(6)?;
        Ok((
            IntegrationRecord {
                id: r.get(0)?,
                version: r.get(1)?,
                publisher_key: r.get(2)?,
                official: r.get(3)?,
                enabled: r.get(4)?,
                approved_at: r.get(5)?,
                scopes: Vec::new(),
            },
            scopes,
        ))
    })?;
    rows.map(|row| {
        let (record, scopes) = row?;
        Ok(IntegrationRecord {
            scopes: serde_json::from_str(&scopes)?,
            ..record
        })
    })
    .collect()
}

/// Records an integration, or replaces the record for its id. An update by the same publisher
/// ([`IntegrationRecord::same_publisher`]) keeps the access and the config, and one signed by the
/// same key the earlier approval too (when the new record has none). Another publisher must not
/// receive the earlier one's bot token, so all of it is dropped.
pub fn upsert_integration(conn: &Connection, record: &IntegrationRecord) -> Result<(), StoreError> {
    let scopes = serde_json::to_string(&record.scopes)?;
    grouped(conn, |conn| {
        let stored = integrations(conn)?
            .into_iter()
            .find(|stored| stored.id == record.id);
        if !stored
            .as_ref()
            .is_some_and(|stored| stored.same_publisher(record))
        {
            delete_rows(conn, &record.id)?;
        }
        let approved_at = record.approved_at.or(stored
            .filter(|stored| same_key(stored, record))
            .and_then(|stored| stored.approved_at));
        conn.execute(
            "INSERT INTO integration_plugins
               (id,version,publisher_key,official,enabled,approved_at,scopes)
             VALUES (?,?,?,?,?,?,?)
             ON CONFLICT(id) DO UPDATE SET
               version=excluded.version,
               publisher_key=excluded.publisher_key,
               official=excluded.official,
               enabled=excluded.enabled,
               approved_at=excluded.approved_at,
               scopes=excluded.scopes",
            params![
                record.id,
                record.version,
                record.publisher_key,
                record.official,
                record.enabled,
                approved_at,
                scopes
            ],
        )?;
        Ok(())
    })
}

/// Removes an integration with its access and its config in either form.
pub fn delete_integration(conn: &Connection, id: &str) -> Result<(), StoreError> {
    grouped(conn, |conn| delete_rows(conn, id))
}

fn delete_rows(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM integration_plugins WHERE id=?", [id])?;
    conn.execute("DELETE FROM integration_configs WHERE id=?", [id])?;
    conn.execute("DELETE FROM sealed_integration_configs WHERE id=?", [id])?;
    Ok(())
}

/// Whom the integration may serve; no one when it is not installed.
pub fn integration_access(conn: &Connection, id: &str) -> Result<IntegrationAccess, StoreError> {
    match text(
        conn,
        "SELECT access FROM integration_plugins WHERE id=?",
        id,
    )? {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => Ok(IntegrationAccess::default()),
    }
}

pub fn set_integration_access(
    conn: &Connection,
    id: &str,
    access: &IntegrationAccess,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE integration_plugins SET access=? WHERE id=?",
        params![serde_json::to_string(access)?, id],
    )?;
    Ok(())
}

/// The JSON list of where it last said it can post.
pub fn integration_destinations(conn: &Connection, id: &str) -> Result<String, StoreError> {
    let sql = "SELECT destinations FROM integration_plugins WHERE id=?";
    Ok(text(conn, sql, id)?.unwrap_or_else(|| "[]".into()))
}

pub fn set_integration_destinations(
    conn: &Connection,
    id: &str,
    destinations: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE integration_plugins SET destinations=? WHERE id=?",
        [destinations, id],
    )?;
    Ok(())
}

/// `(id, config)` pairs stored without a master password.
pub fn integration_configs(conn: &Connection) -> Result<Vec<(String, String)>, StoreError> {
    pairs(conn, "SELECT id, config FROM integration_configs")
}

/// `(id, sealed text)` pairs sealed by the master password.
pub fn sealed_integration_configs(conn: &Connection) -> Result<Vec<(String, String)>, StoreError> {
    pairs(conn, "SELECT id, sealed FROM sealed_integration_configs")
}

/// The integrations with a saved config in either form, without reading the stored values: a
/// damaged value must not hide that there is one.
pub fn saved_integration_config_ids(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id FROM integration_configs UNION SELECT id FROM sealed_integration_configs",
    )?;
    let ids = stmt.query_map([], |r| r.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Stores a config in plaintext, for use while no master password is set.
pub fn save_integration_config(
    conn: &Connection,
    id: &str,
    config: &str,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO integration_configs (id,config,updated_at) VALUES (?,?,?)
         ON CONFLICT(id) DO UPDATE SET config=excluded.config, updated_at=excluded.updated_at",
        params![id, config, now],
    )?;
    Ok(())
}

/// Stores the sealed config and deletes the plaintext one in the same savepoint, so a config is
/// never stored in both forms.
pub fn save_sealed_integration_config(
    conn: &Connection,
    id: &str,
    sealed: &str,
    now: i64,
) -> Result<(), StoreError> {
    grouped(conn, |conn| {
        conn.execute(
            "INSERT INTO sealed_integration_configs (id,sealed,updated_at) VALUES (?,?,?)
             ON CONFLICT(id) DO UPDATE SET sealed=excluded.sealed, updated_at=excluded.updated_at",
            params![id, sealed, now],
        )?;
        conn.execute("DELETE FROM integration_configs WHERE id=?", [id])?;
        Ok(())
    })
}

fn text(conn: &Connection, sql: &str, id: &str) -> Result<Option<String>, StoreError> {
    Ok(conn.query_row(sql, [id], |r| r.get(0)).optional()?)
}
