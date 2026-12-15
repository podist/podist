-- SPDX-License-Identifier: GPL-3.0-or-later
-- cache.db v3 (10): which file version an episode's silences were found in. A row means
-- the whole file was analysed (no row: not yet); its silences are in `silence`. A new
-- download (another `file_etag` or length) makes them stale.

CREATE TABLE cache.silence_analysis (
  episode_id  INTEGER PRIMARY KEY REFERENCES episode(id) ON DELETE CASCADE,
  file_etag   TEXT,
  file_bytes  INTEGER
);
