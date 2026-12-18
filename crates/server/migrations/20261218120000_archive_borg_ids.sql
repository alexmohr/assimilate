-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The id borg gives an archive (`borg list --json` prints it), recorded the
-- first time an append-only repository's archive is seen. An archive deleted
-- over the agents' restricted key and created again under the same name has
-- the same name but a new id, so tamper detection compares ids, not names.
--
-- Rows from before this column existed have no id: the first look at the
-- repository after the upgrade records them without flagging anything.
ALTER TABLE archives ADD COLUMN borg_id TEXT CHECK (borg_id ~ '^[0-9a-f]{1,128}$');
