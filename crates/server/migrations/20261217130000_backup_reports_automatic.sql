-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Whether a report row was queued by the server on its own - a scheduled run
-- or a catch-up - rather than by a person pressing Run now. Only a person's
-- run that never reached its agent is handed to the agent when it reconnects:
-- a scheduled occurrence it missed is the catch-up's to decide on, and handing
-- every one of them over as well would stack a backup per missed occurrence.
--
-- Rows that predate this column keep being handed over, as they were.
ALTER TABLE backup_reports ADD COLUMN automatic BOOLEAN NOT NULL DEFAULT false;
