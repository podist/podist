-- SPDX-License-Identifier: GPL-3.0-or-later
-- userdata.db v2 (D71): the user deleted this episode's download, so automatic downloads
-- leave it alone. A download the user asks for clears it.

ALTER TABLE episode_state ADD COLUMN declined INTEGER NOT NULL DEFAULT 0;
