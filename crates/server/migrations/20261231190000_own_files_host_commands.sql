-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2027 Alexander Mohr

-- Lets a schedule with its own files also run each host's pre- and post-backup
-- commands, around its own. A column of its own, off for every schedule there
-- is: run_host_commands is TRUE on 'own' schedules as well, where it never had
-- an effect, so reading it for them would start commands on an upgrade.
ALTER TABLE schedules
    ADD COLUMN run_host_commands_with_own_files BOOLEAN NOT NULL DEFAULT FALSE;
