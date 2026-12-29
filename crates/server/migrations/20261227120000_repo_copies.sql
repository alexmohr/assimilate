-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Copies of a repository's archives in another repository: which one, when,
-- and how the last run went. The same shape as offsite_copies, whose copies
-- go to a bucket; a repository may have one of each.
CREATE TABLE repo_copies (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    target_repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL,
    after_backup BOOLEAN NOT NULL,
    cron_expression TEXT NOT NULL,
    max_lag_hours INTEGER CHECK (max_lag_hours > 0),
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    last_outcome TEXT CHECK (last_outcome IN ('ok', 'failed')),
    last_error TEXT,
    last_synced_at TIMESTAMPTZ,
    -- Set once the copy was reported as behind, until one succeeds.
    behind_notified_at TIMESTAMPTZ,
    -- What the lag counts from until the first copy succeeds.
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (repo_id <> target_repo_id)
);

CREATE INDEX idx_repo_copies_target ON repo_copies (target_repo_id);

-- The archives that made it to the target, by the id borg gave them in the
-- source. One that the target's own retention deleted since is not copied
-- again because of it. The name finds those an undo took out of the target.
CREATE TABLE repo_copy_archives (
    repo_id BIGINT NOT NULL REFERENCES repo_copies(repo_id) ON DELETE CASCADE,
    archive_id TEXT NOT NULL,
    archive_name TEXT NOT NULL,
    PRIMARY KEY (repo_id, archive_id)
);

-- shared::protocol::RepoOpKind gained repo_copy. It is added to whatever the
-- constraint lists now, as in 20261225071600_offsite_copies.sql.
DO $$
DECLARE
    listed TEXT;
BEGIN
    SELECT pg_get_constraintdef(oid) INTO STRICT listed
    FROM pg_constraint
    WHERE conname = 'repo_last_op_kind_check'
        AND conrelid = 'repo_last_op'::regclass;
    IF position('ARRAY[' IN listed) = 0 THEN
        RAISE EXCEPTION 'unexpected repo_last_op_kind_check: %', listed;
    END IF;
    ALTER TABLE repo_last_op DROP CONSTRAINT repo_last_op_kind_check;
    EXECUTE 'ALTER TABLE repo_last_op ADD CONSTRAINT repo_last_op_kind_check '
        || replace(listed, 'ARRAY[', 'ARRAY[''repo_copy''::text, ');
END
$$;
