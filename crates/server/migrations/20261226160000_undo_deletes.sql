-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Deletes on append-only repositories: an alert of their own as soon as they
-- are noticed, a check for data deleted from archives that are still listed,
-- and undoing them from the UI.

-- When the alert about a vanished archive was sent; NULL while it is due.
-- Where maintenance has already stopped, its alert named the archives.
ALTER TABLE repo_vanished_archives ADD COLUMN notified_at TIMESTAMPTZ;
UPDATE repo_vanished_archives v SET notified_at = NOW()
FROM repo_maintenance m
WHERE m.repo_id = v.repo_id AND m.stopped_at IS NOT NULL;

-- How far maintenance has looked through the repository's segments for
-- deleted data, and the borg ids of the archives listed then. NULL until the
-- first look, which takes the repository as it is.
ALTER TABLE repo_maintenance ADD COLUMN scanned_transaction BIGINT;
ALTER TABLE repo_maintenance ADD COLUMN scanned_archives TEXT[] NOT NULL DEFAULT '{}';

-- Data an append-only connection deleted although archives still need it.
CREATE TABLE repo_deleted_data (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    -- The first transaction that deleted any, which an undo goes back before.
    first_transaction BIGINT NOT NULL,
    objects BIGINT NOT NULL CHECK (objects > 0),
    found_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    notified_at TIMESTAMPTZ
);

-- Each time a repository was rolled back to undo deletes.
CREATE TABLE repo_undo_runs (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    requested_by TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'running'
        CHECK (state IN ('running', 'done', 'failed', 'put_back')),
    target_transaction BIGINT NOT NULL,
    last_transaction BIGINT NOT NULL,
    restored_archives TEXT[] NOT NULL,
    lost_archives TEXT[] NOT NULL,
    -- What borg on every client is told to accept: its id of the repository
    -- and the time of the manifest the repository went back to.
    borg_repository_id TEXT NOT NULL,
    manifest_timestamp TEXT NOT NULL,
    detail TEXT,
    -- Until when the newer files stay on the host, set aside; NULL when there
    -- are none.
    files_kept_until TIMESTAMPTZ
);

CREATE INDEX idx_repo_undo_runs_repo ON repo_undo_runs (repo_id, id DESC);

-- notifications::EventType gained archives_vanished and RepoOpKind gained
-- undo_deletes. Each new name is added to whatever its constraint lists now,
-- rather than to a copied list, which would drop what any other migration
-- that lands beside this one adds.
DO $$
DECLARE
    added RECORD;
    listed TEXT;
BEGIN
    FOR added IN
        SELECT * FROM (VALUES
            ('notification_rules', 'notification_rules_event_type_check', 'archives_vanished'),
            ('repo_last_op', 'repo_last_op_kind_check', 'undo_deletes')
        ) AS t(tab, con, val)
    LOOP
        SELECT pg_get_constraintdef(oid) INTO STRICT listed
        FROM pg_constraint
        WHERE conname = added.con AND conrelid = added.tab::regclass;
        IF position('ARRAY[' IN listed) = 0 THEN
            RAISE EXCEPTION 'unexpected %: %', added.con, listed;
        END IF;
        EXECUTE format('ALTER TABLE %I DROP CONSTRAINT %I', added.tab, added.con);
        EXECUTE format('ALTER TABLE %I ADD CONSTRAINT %I ', added.tab, added.con)
            || replace(listed, 'ARRAY[', format('ARRAY[%L::text, ', added.val));
    END LOOP;
END
$$;

-- Vanished archives used to be reported as a failed check, so whoever hears
-- about those keeps hearing about them.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT channel_id, 'archives_vanished', repo_id, agent_id, schedule_id, enabled
FROM notification_rules
WHERE event_type = 'check_failed';
