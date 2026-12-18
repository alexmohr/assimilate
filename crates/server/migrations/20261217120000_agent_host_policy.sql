-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The host policy the agent last reported (/etc/assimilate/policy.toml on its
-- host, which the server cannot change), kept so the UI shows what the host
-- refuses while the agent is offline. NULL for an agent that never reported
-- one, such as one too old to.
ALTER TABLE agents ADD COLUMN host_policy JSONB;
