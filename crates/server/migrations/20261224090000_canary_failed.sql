-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Whether the canary check of a run's archive passed; NULL when none ran.
ALTER TABLE backup_reports ADD COLUMN canary_passed BOOLEAN;

-- notifications::EventType gained canary_failed: the archive a backup just
-- wrote did not pass its canary check. The new name is added to whatever the
-- constraint lists now, rather than to a copied list, which would drop the
-- event types of any other migration that lands beside this one.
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
        || replace(listed, 'ARRAY[', 'ARRAY[''canary_failed''::text, ');
END
$$;

-- A failed canary used to go unreported. An archive that may not restore is
-- as urgent as a failed backup, so whoever hears about those hears about it.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT channel_id, 'canary_failed', repo_id, agent_id, schedule_id, enabled
FROM notification_rules
WHERE event_type = 'backup_failed';
