-- SPDX-License-Identifier: GPL-3.0-or-later
-- cache.db v4 (D85): a refresh found this episode in a podcast that already had episodes,
-- and it hasn't been announced (or seen in the app) yet. A podcast's first fill (a new
-- subscription, a rebuilt cache) never sets it.

ALTER TABLE cache.episode ADD COLUMN announce INTEGER NOT NULL DEFAULT 0;
