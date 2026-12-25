-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Single sign-on with one OpenID Connect provider.

-- An account made at a first sign-in through the provider has a random password
-- nobody knows. FALSE until somebody sets a real one.
ALTER TABLE users ADD COLUMN has_password BOOLEAN NOT NULL DEFAULT TRUE;

-- The provider: one row at most. The client secret is AES-256-GCM
-- `nonce || ciphertext` under the server's encryption key, the same scheme as a
-- repository passphrase. While
-- `break_glass_user_id` is set, only that user can sign in with a password.
CREATE TABLE oidc_provider (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    enabled BOOLEAN NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_secret_encrypted BYTEA,
    scopes TEXT NOT NULL,
    button_label TEXT NOT NULL,
    username_claim TEXT NOT NULL,
    groups_claim TEXT,
    auto_provision BOOLEAN NOT NULL,
    break_glass_user_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (enabled OR break_glass_user_id IS NULL)
);

-- What being in a group at the provider gives a user here: a role or a group.
CREATE TABLE oidc_group_mappings (
    id BIGSERIAL PRIMARY KEY,
    claim_value TEXT NOT NULL,
    role_id BIGINT REFERENCES roles(id) ON DELETE CASCADE,
    group_id BIGINT REFERENCES groups(id) ON DELETE CASCADE,
    CHECK (num_nonnulls(role_id, group_id) = 1),
    UNIQUE NULLS NOT DISTINCT (claim_value, role_id, group_id)
);

-- Which account a user at the provider signs in to. Only the issuer and the
-- `sub` claim identify them; names and email addresses can change hands.
CREATE TABLE oidc_identities (
    user_id BIGINT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    linked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_login_at TIMESTAMPTZ,
    UNIQUE (issuer, subject)
);

-- Sign-ins that were sent to the provider and have not come back. A row is
-- deleted by the callback that uses it, so each works once. The state and the
-- secret in the browser's cookie are stored as SHA-256 hashes only.
CREATE TABLE oidc_logins (
    state_hash TEXT PRIMARY KEY,
    browser_hash TEXT NOT NULL,
    nonce TEXT NOT NULL,
    pkce_verifier TEXT NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    redirect_to TEXT NOT NULL,
    -- Set when a signed-in user is linking their account.
    link_user_id BIGINT REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_oidc_logins_expires_at ON oidc_logins(expires_at);
