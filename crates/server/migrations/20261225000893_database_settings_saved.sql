-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A new host starts with every database runtime off, and a host whose operator
-- turned them all off looks just the same. Only the second one has no
-- databases on purpose, so remember whether the settings were ever saved. The
-- stored columns cannot tell for existing hosts: they stay FALSE until their
-- settings are saved again, and keep the warning until then.
ALTER TABLE agents
    ADD COLUMN database_settings_saved BOOLEAN NOT NULL DEFAULT FALSE;
