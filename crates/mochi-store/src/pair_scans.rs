//! Scans of the agents that choose their own pairs: one JSON record each, as decisions are kept.

use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::Value;

use crate::rows::{bodies, count_and_cost};
use crate::StoreError;

// The indexed fields: a record without them is refused before anything is written.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScanIndex {
    id: String,
    agent_id: String,
    ts: i64,
}

pub fn insert_pair_scan(conn: &Connection, record: &Value) -> Result<(), StoreError> {
    let i: ScanIndex = serde_json::from_value(record.clone())?;
    conn.execute(
        "INSERT INTO pair_scans (id,agent_id,ts,body) VALUES (?,?,?,?)",
        params![i.id, i.agent_id, i.ts, serde_json::to_string(record)?],
    )?;
    Ok(())
}

/// The agent's scans, newest first.
pub fn list_pair_scans(
    conn: &Connection,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<Box<RawValue>>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT body FROM pair_scans WHERE agent_id=? ORDER BY ts DESC, rowid DESC LIMIT ?",
    )?;
    bodies(&mut stmt, params![agent_id, limit])
}

/// What the agent's scans cost, summed as [`crate::rows::decision_stats`] sums decisions.
pub fn pair_scan_cost(conn: &Connection, agent_id: &str) -> Result<Option<f64>, StoreError> {
    let mut stmt = conn.prepare("SELECT body FROM pair_scans WHERE agent_id=?")?;
    let texts = stmt.query_map([agent_id], |row| row.get::<_, String>(0))?;
    Ok(count_and_cost(texts)?.1)
}

#[cfg(test)]
mod tests {
    use crate::rows::{
        delete_agent, get_agent, insert_agent, insert_pair_scan, list_agents, list_pair_scans,
        pair_scan_cost, save_agent, Agent, AutoPairs,
    };
    use rusqlite::Connection;
    use serde_json::{json, Value};

    fn database() -> Connection {
        let conn = crate::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO providers (id,name,kind,default_model,extra_headers,created_at)
               VALUES ('p','P','OPENAI','m','{}',1);
             INSERT INTO accounts (id,name,source,initial_balance,wallet_balance,used_margin,
                 realized_pnl,fees_paid,funding_paid,config,created_at)
               VALUES ('acct','A','LIVE','0','0','0','0','0','0','{}',1);",
        )
        .unwrap();
        conn
    }

    fn agent(id: &str) -> Agent {
        serde_json::from_value(json!({
            "id": id, "name": "Agent", "providerId": "p", "model": "m", "symbol": "BTCUSDT",
            "timeframe": "1m", "strategy": "", "accountId": "acct", "risk": {},
            "intervalSec": 60, "executionMode": "SIGNAL", "useNews": false,
            "allowTrailingStop": false, "status": "IDLE", "running": false, "nextRunAt": null,
            "lastRunAt": null, "statusDetail": null, "consecutiveErrors": 0, "isDemo": false,
            "createdAt": 1
        }))
        .unwrap()
    }

    fn auto() -> AutoPairs {
        AutoPairs {
            max_pairs: 5,
            scan_hours: 4,
            exclude: vec!["DOGEUSDT".into()],
            next_scan_at: Some(7),
            failures: 2,
            leaving: vec!["ETHUSDT".into()],
            problem: Some("No answer".into()),
        }
    }

    fn scan(id: &str, agent_id: &str, ts: i64, cost: Value) -> Value {
        json!({"id": id, "agentId": agent_id, "ts": ts, "estimatedCost": cost})
    }

    #[test]
    fn an_auto_agent_may_have_no_pairs() {
        let conn = database();
        let mut stored = agent("a");
        stored.auto_pairs = Some(auto());
        stored.set_pairs(vec![]);
        insert_agent(&conn, &stored).unwrap();
        let mut read = get_agent(&conn, "a").unwrap().unwrap();
        assert_eq!((read.symbol.as_str(), read.symbols.len()), ("", 0));
        assert_eq!(read.auto_pairs, Some(auto()));

        read.set_pairs(vec!["SOLUSDT".into(), "XRPUSDT".into()]);
        read.auto_pairs.as_mut().unwrap().next_scan_at = None;
        save_agent(&conn, &read).unwrap();
        let read = list_agents(&conn).unwrap().remove(0);
        assert_eq!(read.symbol, "SOLUSDT");
        assert_eq!(read.symbols, ["SOLUSDT", "XRPUSDT"]);
        assert_eq!(read.auto_pairs.unwrap().next_scan_at, None);
    }

    #[test]
    fn an_agent_without_auto_still_falls_back_to_its_symbol() {
        let conn = database();
        insert_agent(&conn, &agent("a")).unwrap();
        conn.execute("UPDATE agents SET symbols='[]'", []).unwrap();
        let read = get_agent(&conn, "a").unwrap().unwrap();
        assert_eq!(read.symbols, ["BTCUSDT"]);
        let shown = serde_json::to_value(&read).unwrap();
        assert!(shown.get("autoPairs").is_none(), "{shown}");
    }

    #[test]
    fn scans_are_listed_newest_first_for_their_agent() {
        let conn = database();
        for (id, agent_id, ts) in [
            ("1", "a", 10),
            ("2", "a", 30),
            ("3", "a", 20),
            ("4", "b", 40),
        ] {
            insert_pair_scan(&conn, &scan(id, agent_id, ts, Value::Null)).unwrap();
        }
        let ids: Vec<Value> = list_pair_scans(&conn, "a", 2)
            .unwrap()
            .iter()
            .map(|body| serde_json::from_str::<Value>(body.get()).unwrap()["id"].clone())
            .collect();
        assert_eq!(ids, ["2", "3"]);
    }

    #[test]
    fn deleting_an_agent_deletes_its_scans() {
        let conn = database();
        for id in ["a", "b"] {
            insert_agent(&conn, &agent(id)).unwrap();
            insert_pair_scan(&conn, &scan(id, id, 1, Value::Null)).unwrap();
        }
        delete_agent(&conn, "a").unwrap();
        assert!(list_pair_scans(&conn, "a", 9).unwrap().is_empty());
        assert_eq!(list_pair_scans(&conn, "b", 9).unwrap().len(), 1);
    }

    #[test]
    fn scan_costs_are_summed() {
        let conn = database();
        for (id, cost) in [
            ("1", json!("0.01")),
            ("2", Value::Null),
            ("3", json!("0.02")),
        ] {
            insert_pair_scan(&conn, &scan(id, "a", 1, cost)).unwrap();
        }
        assert_eq!(pair_scan_cost(&conn, "a").unwrap(), Some(0.01 + 0.02));
        assert_eq!(pair_scan_cost(&conn, "b").unwrap(), None);
    }
}
