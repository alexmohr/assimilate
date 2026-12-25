-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A channel's scheduled summary report: off, daily or weekly, at a local time
-- in the server's timezone. The weekday only matters to a weekly one.
-- report_covered_until is the last scheduled time accounted for: the next
-- report is due at the first scheduled time after it, which is what keeps a
-- restart from skipping a report or sending one twice.
ALTER TABLE notification_channels
    ADD COLUMN report_frequency TEXT NOT NULL DEFAULT 'off'
        CHECK (report_frequency IN ('off', 'daily', 'weekly')),
    ADD COLUMN report_weekday TEXT NOT NULL DEFAULT 'monday'
        CHECK (report_weekday IN ('monday', 'tuesday', 'wednesday', 'thursday', 'friday',
                                  'saturday', 'sunday')),
    ADD COLUMN report_time TEXT NOT NULL DEFAULT '07:00'
        CHECK (report_time ~ '^([01][0-9]|2[0-3]):[0-5][0-9]$'),
    ADD COLUMN report_covered_until TIMESTAMPTZ NOT NULL DEFAULT NOW();

-- What an agent's scheduled `borg check` or archive verification found. Until
-- now only a notification said so.
CREATE TABLE check_results (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('check', 'verify')),
    success BOOLEAN NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_check_results_finished_at ON check_results (finished_at);
CREATE INDEX idx_check_results_repo_id ON check_results (repo_id);
CREATE INDEX idx_check_results_agent_id ON check_results (agent_id);
CREATE INDEX idx_check_results_schedule_id ON check_results (schedule_id);
