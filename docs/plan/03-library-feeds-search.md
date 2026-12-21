# 03 — Library, feeds, search, artwork

Covers R5, R6, R7, R8, R9, R15, L2, L6.

## Databases (D25)
Two SQLite files, split by one question: can it be re-downloaded or recomputed?
- `userdata.db`: only what the user created and we can't fetch again: subscriptions,
  per-podcast and global settings, listening state, listen history. The only file backed up
  (05). Small: stays far below Auto Backup's 25 MB cap.
- `cache.db`: everything rebuilt by refreshing feeds or re-running analysis: feed and episode
  metadata, download state, silences, artwork. Never backed up; deleting it loses nothing.

Both open on one connection (`cache.db` via `ATTACH ... AS cache`) so queries can join them.
Foreign keys can't span files, so the link is by value: `subscription_id` plus episode `guid`.
Nothing in `userdata.db` references a `cache.db` row id, so a rebuilt cache lines up again.
Writes that touch both commit `userdata.db` first; on startup, delete `cache.db` rows whose
`subscription_id` no longer exists. Migrations per file: numbered SQL steps, each file's
version in its own `PRAGMA user_version` (`cache.user_version` for the attached one), run on
open. Timestamps are Unix seconds.

## Schema v1: userdata.db
```sql
CREATE TABLE subscription (
  id                 INTEGER PRIMARY KEY,
  feed_url           TEXT NOT NULL UNIQUE,
  added_at           INTEGER NOT NULL,
  episode_order      TEXT CHECK (episode_order IN ('oldest_first','newest_first')),
                                            -- NULL = follow the feed's itunes:type
  auto_play_next     INTEGER NOT NULL DEFAULT 1,
  auto_download      INTEGER NOT NULL DEFAULT 1,
  keep_downloaded    INTEGER NOT NULL DEFAULT 2,
  default_speed      REAL    NOT NULL DEFAULT 1.0,  -- last speed used for this podcast (D39)
  played_tail_s      INTEGER NOT NULL DEFAULT 30,   -- 0 disables the tail rule
  skip_start_s       INTEGER NOT NULL DEFAULT 0,    -- 0 = off
  skip_start_snap    INTEGER NOT NULL DEFAULT 0,
  smart_single_tap   INTEGER                        -- NULL = use global setting
  -- v3 (D85): notify   INTEGER NOT NULL DEFAULT 0   -- announce its new episodes
);

CREATE TABLE episode_state (                -- never written by feed refresh (L2)
  subscription_id  INTEGER NOT NULL REFERENCES subscription(id) ON DELETE CASCADE,
  guid             TEXT NOT NULL,
  position_ms      INTEGER NOT NULL DEFAULT 0,
  played           INTEGER NOT NULL DEFAULT 0,
  played_at        INTEGER,
  last_listened_at INTEGER,
  kept             INTEGER NOT NULL DEFAULT 0,
  declined         INTEGER NOT NULL DEFAULT 0,  -- v2 (D71): the user deleted its download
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
-- includes the last played episode as (subscription_id, guid) for playback resumption
```
A row in `episode_state` exists only once the user has touched the episode; no row means
unplayed at position 0.

## Schema v1: cache.db
```sql
CREATE TABLE feed (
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

CREATE TABLE episode (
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
  first_seen_at    INTEGER,   -- v2 (D67): the first refresh that saw it; `new` uses it when undated
  announce         INTEGER NOT NULL DEFAULT 0,  -- v4 (D85): a refresh found it, not yet announced or seen on `new` (D100)
  UNIQUE (subscription_id, guid)
);

CREATE TABLE silence (                      -- see 10
  episode_id  INTEGER NOT NULL REFERENCES episode(id) ON DELETE CASCADE,
  file_etag   TEXT,
  start_ms    INTEGER NOT NULL,
  end_ms      INTEGER NOT NULL,
  PRIMARY KEY (episode_id, start_ms)
);

CREATE TABLE silence_analysis (             -- v3 (10): the file version a whole-file
  episode_id  INTEGER PRIMARY KEY REFERENCES episode(id) ON DELETE CASCADE,  -- analysis
  file_etag   TEXT,                         -- read; another etag or length = stale
  file_bytes  INTEGER
);

CREATE TABLE artwork (
  url        TEXT PRIMARY KEY,
  orig_path  TEXT, large_path TEXT, medium_path TEXT, small_path TEXT,
  width      INTEGER, height INTEGER,
  fetched_at INTEGER
);
```
After a restore, `cache.db` is empty: the app refreshes every subscription and the listening
state reattaches by `(subscription_id, guid)`.

## Feed refresh
- Conditional GET with `If-None-Match` / `If-Modified-Since`; store new validators.
- Parse with `feed-rs` (RSS 2.0, Atom, iTunes and Podcasting 2.0 tags as available).
  Workarounds for feed-rs 3.1: elements with no attributes and no content are dropped before
  parsing (one empty `<itunes:summary>` fails the whole feed); a quick-xml scan reads
  `itunes:type` and `itunes:new-feed-url` (not modelled) and each item's `itunes:duration`,
  `season`, `episode` and `image` (dropped when the item has no other iTunes text; `MM:SS`
  durations misread). Atom enclosures come from `rel="enclosure"` links. The scan also reads
  each item's RSS `<enclosure>`, which wins over feed-rs's media objects unless they offer
  something more playable (audio over video): feed-rs replaces a `media:content` URL with a
  nested `media:player`'s web page (Omny/iHeart feeds, e.g. X-Ray Vision).
- Items without an audio or video enclosure (or an untyped one) are skipped. Episodes that
  leave the feed stay in the cache (they may be downloaded or in progress).
- Subscribing to a URL already in the library returns that subscription; nothing is stored
  when the first fetch or parse fails.
- Episode identity: `guid`; fall back to a hash of the enclosure URL when missing.
- Refresh writes only `cache.db`; it never touches `userdata.db` listening state (L2).
- Feed moves: on HTTP 301/308 (an unbroken chain from the stored URL) or
  `itunes:new-feed-url`, update `subscription.feed_url`. A `new-feed-url` is followed only if
  it is an http(s) URL that serves a feed right then, and never onto a URL another
  subscription has.
- Limits per feed: 20 s per request, 64 MB body (larger is not a feed). A 304 may carry
  fresh validators; they replace the stored ones.
- If `itunes:type` changes, podcasts with `episode_order` NULL follow it automatically.
- Concurrency: 4 feeds at a time, 20 s timeout each, per-host politeness.

## Episode order default
Effective order = `subscription.episode_order` if set, else from the feed:
`itunes:type = serial` → `oldest_first`; anything else → `newest_first`.
The user can override per podcast (stores a non-NULL `episode_order`). Order is shown and
changed only on the podcast screen.

## Listening state rules (L2)
- Position changes only from engine playback or an explicit user seek/mark action.
- Mark played / unplayed are explicit user actions with `state_updated_at`.
- Each listen writes a `listen_session` row (input for smart downloads, 04).

## Played rule
An episode is marked played when either:
1. The engine reports end-of-stream with the full expected length consumed (02), or
2. Playback stops with less than `played_tail_s` remaining AND the file is a verified
   complete download (04) AND the episode is longer than the tail (a shorter one counts only
   by rule 1).
A stream that ends short, or a partial file, never counts as played.

## Next-episode policy (R5)
`fn next_episode(current, podcast) -> Option<EpisodeId>`, pure and unit-tested.
There is no global queue: each podcast continues to its own next episode.
- `oldest_first`: numbered episodes by (season, number, published_at, id), episodes without a
  number placed by publish date among them, undated ones last (D43); first unplayed after
  current; none after the last.
- `newest_first`: order by published_at desc (undated episodes count as oldest; ties by id,
  i.e. release order); first unplayed published before current; if none, the newest
  unplayed overall.
- `auto_play_next = 0`, or nothing unplayed → `None` (playback stops).

## Import (R8)
- Paste a URL. If not a feed, try `<link rel="alternate" type="application/rss+xml">`
  discovery on the HTML page (D80: Atom if there's no RSS link; the page's first 512 KB,
  comments and scripts skipped, `<base href>` honoured; followed once; a feed already
  subscribed is that podcast), then Apple Podcasts links via Podcast Index
  `/podcasts/byitunesid` (with the key). No requests go to Apple. The same applies to an
  OPML outline whose URL is a page.
- OPML import (subscribe to each outline with an `xmlUrl`, however nested, 4 at a time;
  ones already subscribed aren't fetched; reports added / already / failed) and export
  (all subscriptions, OPML 2.0). Files go through the system file picker (SAF).

## Search (R7, L6)
- Podcast Index `/search/byterm` with a read-only app key committed in source (standard
  practice for server-less open-source apps), proper `User-Agent`.
  Auth headers per their docs: `User-Agent`, `X-Auth-Date` (unix seconds), `X-Auth-Key`,
  `Authorization` = sha1 hex of key+secret+date. Verify against current docs in M4.
- Fallback: the keyless `https://api.podcastindex.org/search?term=<q>` endpoint. Returns
  iTunes-Search-compatible JSON (`results[].feedUrl`, `collectionName`, `artworkUrl600`);
  verified working without auth on 2026-12-08. The keyed `/api/1.0/search/byterm` returns 401
  without auth headers.
- Cache results 24 h. The search screen always offers "add by feed URL" (a pop-over from
  the line under its field, D103). Results without a feed URL are left out, each feed once. A feed often
  moves on subscribe (`itunes:new-feed-url`, redirects), so the search screen remembers
  which result became which podcast instead of matching URLs (for the session; after a
  restart such a result offers "subscribe" again, which finds the existing podcast).

## Artwork (R9)
- Prefer the largest image the feed offers (`itunes:image`, Podcasting 2.0 image tags).
- Store the original untouched. Derive `large` (1080 px long edge, now playing),
  `medium` (512 px, notification and Android Auto) and `small` (192 px, lists) with the
  `image` crate; JPEG q90 or WebP.
- Episode artwork overrides podcast artwork when present.
- Re-fetch when the URL changes; conditional GET otherwise.
- Compose loads by file path with `BitmapFactory` on the precomputed sizes (D51).
- Implementation: fetched on first use (podcast artwork when a list shows it, episode
  artwork when the episode plays), stored under `<data>/artwork/<row id>…` with paths in
  `cache.artwork`; a missing file is fetched again. Derived sizes are JPEG q90 and never
  larger than the original, the smaller ones made from the 1080 px one; transparency sits on
  black. Two fetches at once, one per URL; a failure waits a day. Files are named by a hash
  of the URL. For now Compose decodes the files with `BitmapFactory` off the main thread,
  sampled to the size shown (D51). Not yet:
  conditional re-fetch of an unchanged URL, and removing files of artwork no longer used
  (cleanup, M5).
