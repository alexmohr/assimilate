-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The hash of the token a running deploy is installing on the agent's host.
-- The agent's current token stays valid beside it, so a deploy that fails or
-- is aborted never locks the running agent out; the first connection that
-- presents the new token makes it the agent's only token.
ALTER TABLE agents ADD COLUMN pending_token_hash TEXT;
