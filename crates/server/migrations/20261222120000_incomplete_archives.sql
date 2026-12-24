-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Whether the run lost a backup source while borg was reading it, so its
-- archive lacks files the source holds. Agents that predate this never say so.
ALTER TABLE backup_reports ADD COLUMN incomplete BOOLEAN NOT NULL DEFAULT false;

CREATE INDEX idx_backup_reports_incomplete ON backup_reports (repo_id) WHERE incomplete;

-- The one catch-up an incomplete backup gets. The row outlives its run until
-- the schedule's next regular run is due (expires_at), so a source that stays
-- broken does not start another one.
CREATE TABLE incomplete_catch_ups (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    run_started_at TIMESTAMPTZ NOT NULL,
    not_before TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    dispatched_at TIMESTAMPTZ,
    PRIMARY KEY (schedule_id, agent_id, repo_id)
);

-- notifications::EventType gained backup_incomplete, split out of
-- backup_warning. The new name is added to whatever the constraint lists now,
-- rather than to a copied list, which would drop the event types of any other
-- migration that lands beside this one.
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
        || replace(listed, 'ARRAY[', 'ARRAY[''backup_incomplete''::text, ');
END
$$;

-- A channel that heard about these as a backup_warning keeps hearing about
-- them: every existing rule for it gets a twin with the same scope and state.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT channel_id, 'backup_incomplete', repo_id, agent_id, schedule_id, enabled
FROM notification_rules
WHERE event_type = 'backup_warning';
