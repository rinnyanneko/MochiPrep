-- Integration plugins (chat platforms), apart from `exchange_plugins` because every reader of
-- that table treats its rows as exchanges.
CREATE TABLE integration_plugins (
  id TEXT PRIMARY KEY,
  version TEXT NOT NULL,
  publisher_key TEXT NOT NULL,
  official INTEGER NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  approved_at INTEGER,
  -- What the owner granted, as a JSON list.
  scopes TEXT NOT NULL DEFAULT '[]',
  -- The users and chats the owner allows, as JSON.
  access TEXT NOT NULL DEFAULT '{}',
  -- Where it last said it can post, as a JSON list, so routing shows while it is stopped.
  destinations TEXT NOT NULL DEFAULT '[]'
);

-- A plugin's config holds secrets such as a bot token. Plaintext while there is no master
-- password, sealed once there is one; never both.
CREATE TABLE integration_configs (
  id TEXT PRIMARY KEY,
  config TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE sealed_integration_configs (
  id TEXT PRIMARY KEY,
  sealed TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
