-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The protection score reads how the latest checks of a repository ended. That
-- includes the check the server itself runs before it prunes an append-only
-- repository, which no agent ran, and what a host found out before it was
-- removed: the repository is as well checked as it was.
ALTER TABLE check_results
    ALTER COLUMN agent_id DROP NOT NULL,
    DROP CONSTRAINT check_results_agent_id_fkey,
    ADD CONSTRAINT check_results_agent_id_fkey
        FOREIGN KEY (agent_id) REFERENCES agents(id) ON DELETE SET NULL;
