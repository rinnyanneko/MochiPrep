-- The exchange plugins installed under the data directory's plugins folder. The files are checked
-- against their signature before every start; this row records whose key that is and whether the
-- owner approved it. official = 1 is signed by the MochiPrep updater key and needs no approval.
-- A third-party plugin is approved for one publisher_key (approved_at, unix ms): another key for the
-- same id is a new plugin and needs approval again.
CREATE TABLE exchange_plugins (
  id TEXT PRIMARY KEY,
  version TEXT NOT NULL,
  publisher_key TEXT NOT NULL,
  official INTEGER NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  approved_at INTEGER
);
