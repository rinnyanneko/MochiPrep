//! The notifications the RSS feed holds (`rss_items`).

use rusqlite::{params, Connection};

use crate::StoreError;

/// One entry, as text: whoever renders it escapes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RssItem {
    /// Never used again, even after [`clear_rss_items`].
    pub id: i64,
    pub at_ms: i64,
    pub title: String,
    pub body: String,
}

/// Adds an entry and drops all but the newest `keep`.
pub fn add_rss_item(
    conn: &Connection,
    at_ms: i64,
    title: &str,
    body: &str,
    keep: usize,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO rss_items (at_ms,title,body) VALUES (?,?,?)",
        params![at_ms, title, body],
    )?;
    conn.execute(
        "DELETE FROM rss_items WHERE id NOT IN (SELECT id FROM rss_items ORDER BY id DESC LIMIT ?)",
        [i64::try_from(keep).unwrap_or(i64::MAX)],
    )?;
    Ok(())
}

/// Every entry, newest first.
pub fn rss_items(conn: &Connection) -> Result<Vec<RssItem>, StoreError> {
    let mut statement =
        conn.prepare("SELECT id,at_ms,title,body FROM rss_items ORDER BY id DESC")?;
    let items = statement.query_map([], |r| {
        Ok(RssItem {
            id: r.get(0)?,
            at_ms: r.get(1)?,
            title: r.get(2)?,
            body: r.get(3)?,
        })
    })?;
    Ok(items.collect::<Result<_, _>>()?)
}

pub fn clear_rss_items(conn: &Connection) -> Result<(), StoreError> {
    conn.execute("DELETE FROM rss_items", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_in_memory;

    #[test]
    fn keeps_the_newest_and_never_uses_an_id_again() {
        let conn = open_in_memory().unwrap();
        for n in 1..=5 {
            add_rss_item(&conn, n * 1000, &format!("t{n}"), "b", 3).unwrap();
        }
        let titles = |conn: &Connection| -> Vec<(i64, String)> {
            let items = rss_items(conn).unwrap();
            items
                .into_iter()
                .map(|item| (item.id, item.title))
                .collect()
        };
        let named = |id: i64| (id, format!("t{id}"));
        assert_eq!(titles(&conn), [named(5), named(4), named(3)]);
        clear_rss_items(&conn).unwrap();
        assert!(rss_items(&conn).unwrap().is_empty());
        add_rss_item(&conn, 6000, "t6", "b", 3).unwrap();
        assert_eq!(titles(&conn), [named(6)]);
    }
}
