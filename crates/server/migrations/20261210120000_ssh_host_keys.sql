-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The SSH host key an admin pinned for each host and port. Every SSH
-- connection the server opens itself, besides reverse tunnels and the
-- repository hosts that have a key of their own, logs in only to a host that
-- presents the key pinned here.
CREATE TABLE ssh_host_keys (
    id BIGSERIAL PRIMARY KEY,
    ssh_host TEXT NOT NULL CHECK (ssh_host <> ''),
    ssh_port INTEGER NOT NULL CHECK (ssh_port BETWEEN 1 AND 65535),
    host_key TEXT NOT NULL CHECK (host_key <> ''),
    pinned_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Host names are not case sensitive.
CREATE UNIQUE INDEX ssh_host_keys_address ON ssh_host_keys (LOWER(ssh_host), ssh_port);

-- The keys already pinned for repository hosts stay trusted for the other
-- connections to the same host, such as shutting it down.
INSERT INTO ssh_host_keys (ssh_host, ssh_port, host_key)
SELECT ssh_host, ssh_port, ssh_host_key
FROM repo_hosts
WHERE ssh_host_key IS NOT NULL AND ssh_host_key <> ''
ON CONFLICT DO NOTHING;
