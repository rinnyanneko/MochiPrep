-- AUTO pairs: the agent's settings and scan state as JSON. NULL: the owner picks its pairs.
ALTER TABLE agents ADD COLUMN auto_pairs TEXT;
-- One record per scan. Deleted with its agent.
CREATE TABLE pair_scans (
  id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  ts INTEGER NOT NULL,
  body TEXT NOT NULL
);
CREATE INDEX pair_scans_agent ON pair_scans (agent_id, ts);
