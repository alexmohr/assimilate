-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Checks and verifies the server has asked for and not heard back about. They
-- used to be recorded as pending backup_reports, which nothing ever settled:
-- they read as backups that never finished. A row goes away once its result is
-- in; what the check found is kept in check_results.
CREATE TABLE open_check_runs (
    run_id TEXT NOT NULL,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    -- Started by the server itself. One a person asked for is kept for an
    -- agent that is away, and sent when it reconnects.
    automatic BOOLEAN NOT NULL,
    requested_at TIMESTAMPTZ NOT NULL,
    -- When it went to its agent; NULL while it has not.
    sent_at TIMESTAMPTZ,
    PRIMARY KEY (run_id, agent_id, repo_id)
);

CREATE INDEX idx_open_check_runs_agent_id ON open_check_runs (agent_id, repo_id);
CREATE INDEX idx_open_check_runs_repo_id ON open_check_runs (repo_id);
CREATE INDEX idx_open_check_runs_schedule_id ON open_check_runs (schedule_id);

-- Remove the reports those checks and verifies left behind. The type of a
-- schedule cannot be changed, so no row of a check or verify schedule was meant
-- to be a backup. The exception is a check that a reconnecting agent ran as a
-- backup: that one has a command line, an archive or an error of its own, and
-- stays. Everything below was only ever written by the server.
DELETE FROM backup_reports br
USING schedules s
WHERE s.id = br.schedule_id
  AND s.schedule_type IN ('check', 'verify')
  AND br.run_id IS NOT NULL
  AND br.archive_name IS NULL
  AND br.borg_command IS NULL
  AND (br.status IN ('pending', 'skipped', 'cancelled')
       OR (br.status = 'failed'
           AND (br.abandoned
                OR br.error_message LIKE 'not run: %'
                OR br.error_message LIKE 'Agent ''%backup abandoned')));
