# 03 — Library, feeds, search, artwork

Covers R5, R6, R7, R8, R9, R15, L2, L6.

## Schema (v1; migrations via rusqlite_migration or refinery)
```sql
CREATE TABLE podcast (
  id                 INTEGER PRIMARY KEY,
  feed_url           TEXT NOT NULL UNIQUE,
  title              TEXT NOT NULL,
  author             TEXT,
  description        TEXT,
  artwork_url        TEXT,
  itunes_type        TEXT,                 -- 'serial' | 'episodic' | NULL
  episode_order      TEXT NOT NULL CHECK (episode_order IN ('oldest_first','newest_first')),
  order_set_by_user  INTEGER NOT NULL DEFAULT 0,
  auto_play_next     INTEGER NOT NULL DEFAULT 1,
  auto_download      INTEGER NOT NULL DEFAULT 1,
  keep_downloaded    INTEGER NOT NULL DEFAULT 2,
  default_speed      REAL    NOT NULL DEFAULT 1.0,
  played_tail_s      INTEGER NOT NULL DEFAULT 30,   -- 0 disables the tail rule
  skip_start_s       INTEGER NOT NULL DEFAULT 0,    -- 0 = off
  skip_start_snap    INTEGER NOT NULL DEFAULT 0,
  smart_single_tap   INTEGER,                       -- NULL = use global setting
  http_etag          TEXT,
  http_last_modified TEXT,
  last_checked_at    INTEGER,
  added_at           INTEGER NOT NULL
);

CREATE TABLE episode (
  id               INTEGER PRIMARY KEY,
  podcast_id       INTEGER NOT NULL REFERENCES podcast(id) ON DELETE CASCADE,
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
  -- listening state (never overwritten by feed refresh)
  position_ms      INTEGER NOT NULL DEFAULT 0,
  played           INTEGER NOT NULL DEFAULT 0,
  played_at        INTEGER,
  last_listened_at INTEGER,
  kept             INTEGER NOT NULL DEFAULT 0,
  state_updated_at INTEGER NOT NULL,
  -- download state
  download_state   TEXT NOT NULL DEFAULT 'none'
                   CHECK (download_state IN ('none','queued','partial','complete','failed')),
  file_path        TEXT,
  file_bytes       INTEGER,
  file_etag        TEXT,
  downloaded_at    INTEGER,
  UNIQUE (podcast_id, guid)
);

CREATE TABLE listen_session (
  id          INTEGER PRIMARY KEY,
  episode_id  INTEGER NOT NULL REFERENCES episode(id) ON DELETE CASCADE,
  started_at  INTEGER NOT NULL,
  ended_at    INTEGER NOT NULL,
  from_ms     INTEGER NOT NULL,
  to_ms       INTEGER NOT NULL
);

CREATE TABLE silence (                      -- see 10
  episode_id  INTEGER NOT NULL REFERENCES episode(id) ON DELETE CASCADE,
  file_etag   TEXT,
  start_ms    INTEGER NOT NULL,
  end_ms      INTEGER NOT NULL,
  PRIMARY KEY (episode_id, start_ms)
);

CREATE TABLE artwork (
  url        TEXT PRIMARY KEY,
  orig_path  TEXT, large_path TEXT, medium_path TEXT, small_path TEXT,
  width      INTEGER, height INTEGER,
  fetched_at INTEGER
);

CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
```

## Feed refresh
- Conditional GET with `If-None-Match` / `If-Modified-Since`; store new validators.
- Parse with `feed-rs` (RSS 2.0, Atom, iTunes and Podcasting 2.0 tags as available).
- Episode identity: `guid`; fall back to a hash of the enclosure URL when missing.
- Refresh updates metadata only; never the listening-state columns (L2).
- Feed moves: on HTTP 301 or `itunes:new-feed-url`, update `feed_url`.
- If `itunes:type` changes and `order_set_by_user = 0`, update `episode_order`.
- Concurrency: 4 feeds at a time, 20 s timeout each, per-host politeness.

## Episode order default
On subscribe: `itunes:type = serial` → `oldest_first`; anything else → `newest_first`.
The user can override per podcast (sets `order_set_by_user = 1`). Order is shown and
changed only on the podcast screen.

## Listening state rules (L2)
- Position changes only from engine playback or an explicit user seek/mark action.
- Mark played / unplayed are explicit user actions with `state_updated_at`.
- Each listen writes a `listen_session` row (input for smart downloads, 04).

## Played rule
An episode is marked played when either:
1. The engine reports end-of-stream with the full expected length consumed (02), or
2. Playback stops with less than `played_tail_s` remaining AND the file is a verified
   complete download (04).
A stream that ends short, or a partial file, never counts as played.

## Next-episode policy (R5)
`fn next_episode(current, podcast) -> Option<EpisodeId>`, pure and unit-tested.
There is no global queue: each podcast continues to its own next episode.
- `oldest_first`: order by (season, number, published_at, id); first unplayed after current.
- `newest_first`: order by published_at desc; first unplayed published before current;
  if none, the newest unplayed overall.
- `auto_play_next = 0`, or nothing unplayed → `None` (playback stops).

## Import (R8)
- Paste a URL. If not a feed, try `<link rel="alternate" type="application/rss+xml">`
  discovery on the HTML page, then Apple Podcasts links via Podcast Index
  `/podcasts/byitunesid`. No requests go to Apple.
- OPML import (subscribe to each outline) and export (all subscriptions).

## Search (R7, L6)
- Podcast Index `/search/byterm` with a read-only app key committed in source (standard
  practice for server-less open-source apps), proper `User-Agent`.
  Auth headers per their docs: `User-Agent`, `X-Auth-Date` (unix seconds), `X-Auth-Key`,
  `Authorization` = sha1 hex of key+secret+date. Verify against current docs in M4.
- Fallback: the keyless Podcast Index `/search` endpoint.
- Cache results 24 h. The search screen always offers "paste a feed URL".

## Artwork (R9)
- Prefer the largest image the feed offers (`itunes:image`, Podcasting 2.0 image tags).
- Store the original untouched. Derive `large` (1080 px long edge, now playing),
  `medium` (512 px, notification and Android Auto) and `small` (192 px, lists) with the
  `image` crate; JPEG q90 or WebP.
- Episode artwork overrides podcast artwork when present.
- Re-fetch when the URL changes; conditional GET otherwise.
- Compose loads by file path (Coil).
