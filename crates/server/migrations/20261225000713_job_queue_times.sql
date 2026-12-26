-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- When a run joined the server's job queue, and when it left it because its
-- turn had come and its repository was free. Both are the server's own times,
-- so their difference does not depend on the agent's clock. NULL for runs
-- from before this migration, and dequeued_at for a run that never started.
ALTER TABLE backup_reports
    ADD COLUMN queued_at TIMESTAMPTZ,
    ADD COLUMN dequeued_at TIMESTAMPTZ;

-- Finds the last run of each schedule target that left the queue.
CREATE INDEX idx_backup_reports_dequeued
    ON backup_reports (schedule_id, agent_id, repo_id, dequeued_at DESC)
    WHERE dequeued_at IS NOT NULL;
