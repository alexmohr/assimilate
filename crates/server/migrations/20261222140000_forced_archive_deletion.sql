-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Whether an admin asked for the archive to be deleted even though borg cannot
-- read its item metadata (`borg delete --force`). On an append-only repository
-- the maintenance run that carries the deletion out has to know.
ALTER TABLE repo_pending_deletions
    ADD COLUMN forced BOOLEAN NOT NULL DEFAULT FALSE;
