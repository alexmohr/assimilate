-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Where the pre- or post-backup command that failed a run was defined when it
-- ran; NULL when no command failed it. Mirrors shared::hooks::HookSource.
ALTER TABLE backup_reports
    ADD COLUMN failed_command_source TEXT
        CHECK (failed_command_source IN ('host', 'schedule'));
