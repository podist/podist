-- SPDX-License-Identifier: GPL-3.0-or-later
-- userdata.db v3 (D85): the podcast's new episodes are announced in a notification (while
-- new-episode notifications are on in settings). Off by default.

ALTER TABLE subscription ADD COLUMN notify INTEGER NOT NULL DEFAULT 0;
