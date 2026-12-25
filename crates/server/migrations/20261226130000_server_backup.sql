-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The server's backup of itself: its database, SSH keys and settings, written
-- into repositories the server already manages.
CREATE TABLE server_backup_settings (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    cron_expression TEXT NOT NULL DEFAULT '15 3 * * *',
    keep_daily INTEGER NOT NULL DEFAULT 7 CHECK (keep_daily >= 0),
    keep_weekly INTEGER NOT NULL DEFAULT 4 CHECK (keep_weekly >= 0),
    keep_monthly INTEGER NOT NULL DEFAULT 6 CHECK (keep_monthly >= 0),
    next_run_at TIMESTAMPTZ,
    -- When a recovery kit was last exported, and a keyed digest of what it
    -- held. The kit itself is never stored.
    kit_exported_at TIMESTAMPTZ,
    kit_fingerprint BYTEA
);

INSERT INTO server_backup_settings DEFAULT VALUES;

CREATE TABLE server_backup_repos (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE
);

CREATE TABLE server_backup_runs (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    -- Absent while the run is under way.
    outcome TEXT CHECK (outcome IN ('ok', 'warning', 'failed', 'cancelled')),
    archive_name TEXT,
    size_bytes BIGINT CHECK (size_bytes >= 0),
    error TEXT
);

CREATE INDEX idx_server_backup_runs_repo ON server_backup_runs (repo_id, started_at DESC);

-- shared::protocol::RepoOpKind gained server_backup. It is added to whatever
-- the constraint lists now, rather than to a copied list, which would drop the
-- operations of any other migration that lands beside this one.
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
        || replace(listed, 'ARRAY[', 'ARRAY[''server_backup''::text, ');
END
$$;
