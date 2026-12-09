-- SPDX-License-Identifier: GPL-3.0-or-later
-- userdata.db v1 (03): only what the user created and we can't fetch again.

CREATE TABLE subscription (
  id                 INTEGER PRIMARY KEY,
  feed_url           TEXT NOT NULL UNIQUE,
  added_at           INTEGER NOT NULL,
  episode_order      TEXT CHECK (episode_order IN ('oldest_first','newest_first')),
                                            -- NULL = follow the feed's itunes:type
  auto_play_next     INTEGER NOT NULL DEFAULT 1,
  auto_download      INTEGER NOT NULL DEFAULT 1,
  keep_downloaded    INTEGER NOT NULL DEFAULT 2,
  default_speed      REAL    NOT NULL DEFAULT 1.0,
  played_tail_s      INTEGER NOT NULL DEFAULT 30,   -- 0 disables the tail rule
  skip_start_s       INTEGER NOT NULL DEFAULT 0,    -- 0 = off
  skip_start_snap    INTEGER NOT NULL DEFAULT 0,
  smart_single_tap   INTEGER                        -- NULL = use global setting
);

CREATE TABLE episode_state (                -- never written by feed refresh (L2)
  subscription_id  INTEGER NOT NULL REFERENCES subscription(id) ON DELETE CASCADE,
  guid             TEXT NOT NULL,
  position_ms      INTEGER NOT NULL DEFAULT 0,
  played           INTEGER NOT NULL DEFAULT 0,
  played_at        INTEGER,
  last_listened_at INTEGER,
  kept             INTEGER NOT NULL DEFAULT 0,
  state_updated_at INTEGER NOT NULL,
  PRIMARY KEY (subscription_id, guid)
);

CREATE TABLE listen_session (
  id              INTEGER PRIMARY KEY,
  subscription_id INTEGER NOT NULL REFERENCES subscription(id) ON DELETE CASCADE,
  guid            TEXT NOT NULL,
  started_at      INTEGER NOT NULL,
  ended_at        INTEGER NOT NULL,
  from_ms         INTEGER NOT NULL,
  to_ms           INTEGER NOT NULL
);

CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
