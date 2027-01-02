-- The notifications the RSS feed holds, while the owner has it on. AUTOINCREMENT, so an id is never
-- used again after the feed was emptied: a reader knows an entry by it.
CREATE TABLE rss_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at_ms INTEGER NOT NULL,
  title TEXT NOT NULL,
  body TEXT NOT NULL
);
