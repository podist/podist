-- SPDX-License-Identifier: GPL-3.0-or-later
-- cache.db v2 (D67): when an episode was first seen, the date `new` uses when the feed
-- gives none. Episodes from before this version have none.

ALTER TABLE cache.episode ADD COLUMN first_seen_at INTEGER;
