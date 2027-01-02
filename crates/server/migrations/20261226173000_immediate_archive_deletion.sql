-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A deletion on an append-only repository waits for a fixed time, in which it
-- can be taken back, and is then carried out by a short run of its own.
ALTER TABLE repo_maintenance
    ADD COLUMN deletion_delay_days INTEGER NOT NULL DEFAULT 7
        CHECK (deletion_delay_days BETWEEN 0 AND 90);

-- When a deletion may be carried out, when it was handed to a run, and what
-- kept that run from carrying it out.
ALTER TABLE repo_pending_deletions
    ADD COLUMN due_at TIMESTAMPTZ,
    ADD COLUMN started_at TIMESTAMPTZ,
    ADD COLUMN waiting_reason TEXT;

UPDATE repo_pending_deletions SET due_at = requested_at + INTERVAL '7 days';

ALTER TABLE repo_pending_deletions ALTER COLUMN due_at SET NOT NULL;

-- Whether a run did everything maintenance does or only the deletions users
-- asked for, so the short run is never read as one that checked and pruned.
ALTER TABLE repo_maintenance_runs
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'full' CHECK (kind IN ('full', 'deletion'));

-- notifications::EventType gained archive_deletion_requested. It is added to
-- whatever the constraint lists now, as in 20261225071600_offsite_copies.sql.
DO $$
DECLARE
    listed TEXT;
BEGIN
    SELECT pg_get_constraintdef(oid) INTO STRICT listed
    FROM pg_constraint
    WHERE conname = 'notification_rules_event_type_check'
        AND conrelid = 'notification_rules'::regclass;
    IF position('ARRAY[' IN listed) = 0 THEN
        RAISE EXCEPTION 'unexpected notification_rules_event_type_check: %', listed;
    END IF;
    ALTER TABLE notification_rules DROP CONSTRAINT notification_rules_event_type_check;
    EXECUTE 'ALTER TABLE notification_rules ADD CONSTRAINT notification_rules_event_type_check '
        || replace(listed, 'ARRAY[', 'ARRAY[''archive_deletion_requested''::text, ');
END
$$;

-- Whoever hears about failed backups or checks has to hear about archives
-- somebody deletes, without another step.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT channel_id, 'archive_deletion_requested', repo_id, agent_id, schedule_id, bool_or(enabled)
FROM notification_rules
WHERE event_type IN ('backup_failed', 'check_failed')
GROUP BY channel_id, repo_id, agent_id, schedule_id;
