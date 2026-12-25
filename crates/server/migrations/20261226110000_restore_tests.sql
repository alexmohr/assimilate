-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- How often a schedule's archives are tested by restoring a sample of their
-- files, in days. 0 means never, which every existing schedule starts with.
ALTER TABLE schedules
    ADD COLUMN restore_test_interval_days INTEGER NOT NULL DEFAULT 0
    CHECK (restore_test_interval_days BETWEEN 0 AND 365);

-- One row per restore test of one host's archive in one repository.
--
-- `not_run` is a test that could not be carried out: it says nothing about
-- the archive, so the target keeps the verdict of its latest passed or failed
-- test. `files_verified` and `bytes_verified` count what came back exactly as
-- the archive describes it.
CREATE TABLE restore_tests (
    id UUID PRIMARY KEY,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('running', 'passed', 'failed', 'not_run')),
    files_verified INTEGER NOT NULL DEFAULT 0,
    bytes_verified BIGINT NOT NULL DEFAULT 0,
    error_message TEXT,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ
);

CREATE INDEX restore_tests_target_idx
    ON restore_tests (schedule_id, agent_id, repo_id, started_at DESC);

-- A target has at most one test under way.
CREATE UNIQUE INDEX restore_tests_running_idx
    ON restore_tests (schedule_id, agent_id, repo_id) WHERE status = 'running';

-- shared::types::SystemEventType gained restore_test_passed,
-- restore_test_failed and restore_test_not_run, and notifications::EventType
-- gained restore_test_failed. The new names are added to whatever the
-- constraints list now, rather than to a copied list, which would drop the
-- event types of any other migration that lands beside this one.
DO $$
DECLARE
    listed TEXT;
BEGIN
    SELECT pg_get_constraintdef(oid) INTO STRICT listed
    FROM pg_constraint
    WHERE conname = 'system_events_event_type_check'
        AND conrelid = 'system_events'::regclass;
    IF position('ARRAY[' IN listed) = 0 THEN
        RAISE EXCEPTION 'unexpected system_events_event_type_check: %', listed;
    END IF;
    ALTER TABLE system_events DROP CONSTRAINT system_events_event_type_check;
    -- The definition read above ends in NOT VALID where the constraint was
    -- added that way, so events of long gone types stay as they are.
    EXECUTE 'ALTER TABLE system_events ADD CONSTRAINT system_events_event_type_check '
        || replace(
            listed,
            'ARRAY[',
            'ARRAY[''restore_test_passed''::text, ''restore_test_failed''::text, '
                || '''restore_test_not_run''::text, '
        );

    SELECT pg_get_constraintdef(oid) INTO STRICT listed
    FROM pg_constraint
    WHERE conname = 'notification_rules_event_type_check'
        AND conrelid = 'notification_rules'::regclass;
    IF position('ARRAY[' IN listed) = 0 THEN
        RAISE EXCEPTION 'unexpected notification_rules_event_type_check: %', listed;
    END IF;
    ALTER TABLE notification_rules DROP CONSTRAINT notification_rules_event_type_check;
    EXECUTE 'ALTER TABLE notification_rules ADD CONSTRAINT notification_rules_event_type_check '
        || replace(listed, 'ARRAY[', 'ARRAY[''restore_test_failed''::text, ');
END
$$;

-- An archive that does not restore is as urgent as a failed backup, so
-- whoever hears about those hears about it.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT channel_id, 'restore_test_failed', repo_id, agent_id, schedule_id, enabled
FROM notification_rules
WHERE event_type = 'backup_failed';
