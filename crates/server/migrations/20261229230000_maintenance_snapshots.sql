-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The SSH login a repository's maintenance asks for a storage snapshot before
-- it writes anything. No row means it takes none. The login is allowed to run
-- one command, which the storage's admin chooses, and is reached with the
-- maintenance key, so there is no secret to keep here.
CREATE TABLE repo_snapshot_logins (
    repo_id BIGINT PRIMARY KEY REFERENCES repo_maintenance(repo_id) ON DELETE CASCADE,
    ssh_host TEXT NOT NULL CHECK (ssh_host <> ''),
    ssh_port INTEGER NOT NULL CHECK (ssh_port BETWEEN 1 AND 65535),
    ssh_user TEXT NOT NULL CHECK (ssh_user <> '')
);
