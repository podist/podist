-- SPDX-License-Identifier: GPL-3.0-or-later
-- cache.db v1 (03): everything a refresh or re-analysis rebuilds. Attached as `cache`.

CREATE TABLE cache.feed (
  subscription_id    INTEGER PRIMARY KEY,   -- = userdata subscription.id
  title              TEXT NOT NULL,
  author             TEXT,
  description        TEXT,
  artwork_url        TEXT,
  itunes_type        TEXT,                  -- 'serial' | 'episodic' | NULL
  http_etag          TEXT,
  http_last_modified TEXT,
  last_checked_at    INTEGER
);

CREATE TABLE cache.episode (
  id               INTEGER PRIMARY KEY,     -- EpisodeId over FFI; not stable across cache rebuilds
  subscription_id  INTEGER NOT NULL REFERENCES feed(subscription_id) ON DELETE CASCADE,
  guid             TEXT NOT NULL,
  title            TEXT NOT NULL,
  description      TEXT,
  published_at     INTEGER,
  season           INTEGER,
  number           INTEGER,
  duration_ms      INTEGER,
  enclosure_url    TEXT NOT NULL,
  enclosure_type   TEXT,
  enclosure_length INTEGER,
  artwork_url      TEXT,
  download_state   TEXT NOT NULL DEFAULT 'none'
                   CHECK (download_state IN ('none','queued','partial','complete','failed')),
  file_path        TEXT,
  file_bytes       INTEGER,
  file_etag        TEXT,
  downloaded_at    INTEGER,
  UNIQUE (subscription_id, guid)
);

CREATE TABLE cache.silence (                -- see 10
  episode_id  INTEGER NOT NULL REFERENCES episode(id) ON DELETE CASCADE,
  file_etag   TEXT,
  start_ms    INTEGER NOT NULL,
  end_ms      INTEGER NOT NULL,
  PRIMARY KEY (episode_id, start_ms)
);

CREATE TABLE cache.artwork (
  url        TEXT PRIMARY KEY,
  orig_path  TEXT, large_path TEXT, medium_path TEXT, small_path TEXT,
  width      INTEGER, height INTEGER,
  fetched_at INTEGER
);
