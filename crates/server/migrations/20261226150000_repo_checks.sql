-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- How the latest `borg check` and the latest verify of each repository ended.
-- Until now a result was only announced, so nothing could tell later whether a
-- repository had been checked.
CREATE TABLE repo_checks (
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('check', 'verify')),
    passed BOOLEAN NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_passed_at TIMESTAMPTZ,
    PRIMARY KEY (repo_id, kind)
);
