-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Agents were recorded by hostname, which is only unique within a domain: one
-- agent's backup confirmed the new location for every agent of that name.
ALTER TABLE repo_relocation_pending_hosts
    DROP CONSTRAINT repo_relocation_pending_hosts_pkey,
    ADD COLUMN agent_id BIGINT REFERENCES agents (id) ON DELETE CASCADE;

-- Of agents sharing the hostname, only those that back up into the repository
-- were meant, and only those will ever confirm it.
INSERT INTO repo_relocation_pending_hosts (repo_id, hostname, agent_id)
SELECT DISTINCT p.repo_id, p.hostname, a.id
FROM repo_relocation_pending_hosts p
JOIN agents a ON a.hostname = p.hostname
JOIN schedule_targets st ON st.agent_id = a.id
JOIN schedule_repos sr ON sr.schedule_id = st.schedule_id AND sr.repo_id = p.repo_id;

DELETE FROM repo_relocation_pending_hosts WHERE agent_id IS NULL;

ALTER TABLE repo_relocation_pending_hosts
    DROP COLUMN hostname,
    ADD PRIMARY KEY (repo_id, agent_id);

CREATE INDEX idx_repo_relocation_pending_hosts_agent_id
    ON repo_relocation_pending_hosts (agent_id);
