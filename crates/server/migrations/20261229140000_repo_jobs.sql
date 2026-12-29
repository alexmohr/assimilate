-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Jobs handed to an agent that need a repository and that it has not reported
-- the end of. The SSH relay signs a login only while one is outstanding. Kept
-- in the database because an agent carries on with its job while the server
-- restarts.
CREATE TABLE repo_jobs (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    kind TEXT NOT NULL
        CHECK (kind IN ('backup', 'cancelled_backup', 'check', 'verify', 'restore',
                        'restore_test', 'dry_run', 'delete_archives', 'mount')),
    -- The run id of a backup, the request id of anything else that has one.
    request_id TEXT,
    -- The agent process it was handed to; NULL when not known.
    agent_instance TEXT,
    sent_at TIMESTAMPTZ NOT NULL,
    -- When the agent said it began, for a backup.
    started_at TIMESTAMPTZ
);

CREATE INDEX idx_repo_jobs_agent ON repo_jobs (agent_id, repo_id);

-- What agents are running while the server is upgraded must still be able to
-- log in, to prune after a long upload for example.
INSERT INTO repo_jobs (agent_id, repo_id, kind, request_id, sent_at)
SELECT agent_id, repo_id, 'backup', run_id, NOW()
FROM backup_reports
WHERE status IN ('pending', 'started');

INSERT INTO repo_jobs (agent_id, repo_id, kind, request_id, agent_instance, sent_at)
SELECT agent_id, repo_id, 'restore', id::TEXT, agent_instance, NOW()
FROM restore_runs
WHERE status = 'running';

INSERT INTO repo_jobs (agent_id, repo_id, kind, request_id, sent_at)
SELECT o.agent_id, o.repo_id, s.schedule_type, NULL, o.sent_at
FROM open_check_runs o
JOIN schedules s ON s.id = o.schedule_id
WHERE o.sent_at IS NOT NULL
  AND s.schedule_type IN ('check', 'verify');
