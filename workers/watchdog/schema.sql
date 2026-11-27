-- One row: the hub's latest heartbeat and what's needed to alert phones without it.
CREATE TABLE IF NOT EXISTS hub (
  id            INTEGER PRIMARY KEY CHECK (id = 1),
  last_ms       INTEGER NOT NULL,
  hub_name      TEXT NOT NULL,
  endpoints     TEXT NOT NULL,  -- JSON array of push endpoints
  vapid         TEXT NOT NULL,  -- JSON {private, public, subject}
  down_notified INTEGER NOT NULL DEFAULT 0
);
