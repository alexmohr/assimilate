-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Copies of a repository's directory in S3-compatible storage: where to, when,
-- and how the last one went. What a copy consists of is recorded in the bucket.
CREATE TABLE offsite_copies (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL,
    endpoint TEXT NOT NULL,
    region TEXT NOT NULL,
    bucket TEXT NOT NULL,
    prefix TEXT NOT NULL,
    access_key_id TEXT NOT NULL,
    -- AES-256-GCM, like repos.passphrase_encrypted.
    secret_access_key_encrypted BYTEA NOT NULL,
    cron_expression TEXT NOT NULL,
    after_maintenance BOOLEAN NOT NULL,
    max_lag_hours INTEGER CHECK (max_lag_hours > 0),
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    last_outcome TEXT CHECK (last_outcome IN ('ok', 'needs_confirmation', 'failed')),
    last_error TEXT,
    last_synced_at TIMESTAMPTZ,
    synced_files BIGINT,
    synced_bytes BIGINT,
    uploaded_bytes BIGINT,
    -- Set once the copy was reported as behind, until one succeeds.
    behind_notified_at TIMESTAMPTZ,
    -- What the lag counts from until the first copy succeeds.
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Two repositories in one folder would delete each other's files.
    UNIQUE (endpoint, bucket, prefix)
);

-- notifications::EventType gained the first two names below and
-- protocol::RepoOpKind the third. They are added to whatever the constraints
-- list now, as in 20261224090000_canary_failed.sql.
DO $$
DECLARE
    gained RECORD;
    listed TEXT;
BEGIN
    FOR gained IN
        SELECT *
        FROM (VALUES
            ('notification_rules', 'notification_rules_event_type_check',
                '''offsite_copy_failed''::text, ''offsite_copy_behind''::text, '),
            ('repo_last_op', 'repo_last_op_kind_check', '''offsite_copy''::text, ')
        ) AS added (table_name, constraint_name, names)
    LOOP
        SELECT pg_get_constraintdef(oid) INTO STRICT listed
        FROM pg_constraint
        WHERE conname = gained.constraint_name
            AND conrelid = gained.table_name::regclass;
        IF position('ARRAY[' IN listed) = 0 THEN
            RAISE EXCEPTION 'unexpected %: %', gained.constraint_name, listed;
        END IF;
        EXECUTE format(
            'ALTER TABLE %I DROP CONSTRAINT %I',
            gained.table_name, gained.constraint_name
        );
        EXECUTE format('ALTER TABLE %I ADD CONSTRAINT %I ', gained.table_name, gained.constraint_name)
            || replace(listed, 'ARRAY[', 'ARRAY[' || gained.names);
    END LOOP;
END
$$;

-- Nothing sends these until an admin sets up an offsite copy. Whoever hears
-- about failed backups then hears about it going wrong, without another step.
INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, schedule_id, enabled)
SELECT rule.channel_id, event.type, rule.repo_id, rule.agent_id, rule.schedule_id, rule.enabled
FROM notification_rules rule
CROSS JOIN (VALUES ('offsite_copy_failed'), ('offsite_copy_behind')) AS event (type)
WHERE rule.event_type = 'backup_failed';
