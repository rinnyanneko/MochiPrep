-- Where outside notifications go. A config holds a webhook URL or a bot token, so it is kept like
-- an AI key: here while no master password is set, and only in the sealed table once one is.
CREATE TABLE notification_channels (
  channel TEXT PRIMARY KEY,
  config TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE sealed_notification_channels (
  channel TEXT PRIMARY KEY,
  sealed TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
