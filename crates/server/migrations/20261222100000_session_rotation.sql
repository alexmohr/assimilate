-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Refreshing a remember-me session replaces the secret in its cookie while
-- the row keeps its id, so the session stays the same entry in the session
-- list. Hashes only, like `id`. A session that was never refreshed has no
-- credential_hash: its cookie is the bare id, whose hash is `id`.
ALTER TABLE sessions ADD COLUMN credential_hash TEXT;
-- The cookie replaced by the last refresh, accepted until
-- previous_credential_expires_at so requests already under way (another tab,
-- say) are not refused.
ALTER TABLE sessions ADD COLUMN previous_credential_hash TEXT;
ALTER TABLE sessions ADD COLUMN previous_credential_expires_at TIMESTAMPTZ;

-- Remember-me sessions could be renewed without limit. They now last at most
-- 30 days from login (MAX_SESSION_LIFETIME_HOURS); one already older ends.
UPDATE sessions
SET expires_at = LEAST(expires_at, created_at + INTERVAL '720 hours')
WHERE remember_me;
