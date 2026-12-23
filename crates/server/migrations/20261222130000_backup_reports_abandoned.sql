-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Whether the server marked this run failed on its own, without a result from
-- the agent: its connection was replaced, it came back without the run, it
-- started another backup, or the run went past its time limit. The agent may
-- have been running it all the same, so such a row is the one kind of settled
-- report the run's real result may still correct, once: that clears the flag.
--
-- Rows failed before this column existed stay as they are.
ALTER TABLE backup_reports
    ADD COLUMN abandoned BOOLEAN NOT NULL DEFAULT false,
    ADD CONSTRAINT backup_reports_abandoned_is_failed CHECK (NOT abandoned OR status = 'failed');
