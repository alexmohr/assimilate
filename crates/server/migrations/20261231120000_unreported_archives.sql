-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Maintenance prunes by the name and time of archives, which whoever holds the
-- agents' key chooses. It takes an archive into account once a backup run
-- accounts for it, or an admin accepted it.

-- When maintenance last found every archive accounted for. An archive that is
-- new since then cannot be older. NULL until the first run, which takes the
-- repository as it is.
ALTER TABLE repo_maintenance ADD COLUMN archives_accepted_at TIMESTAMPTZ;

ALTER TABLE archives ADD COLUMN accepted BOOLEAN NOT NULL DEFAULT false;

-- The archives that keep maintenance from running.
CREATE TABLE repo_unreported_archives (
    repo_id BIGINT NOT NULL REFERENCES repos (id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    -- The time borg has for it, which a report that arrives late is compared
    -- with. NULL when borg gave none.
    archived_at TIMESTAMPTZ,
    found_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- When the notification channels were told. NULL until they are.
    notified_at TIMESTAMPTZ,
    PRIMARY KEY (repo_id, archive_name)
);
CREATE INDEX idx_repo_unreported_archives_unnotified
    ON repo_unreported_archives (repo_id) WHERE notified_at IS NULL;
