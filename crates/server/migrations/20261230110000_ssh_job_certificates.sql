-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The server's own SSH certificate authority. It signs a short-lived
-- certificate for each login a job needs, on the append-only logins that are
-- switched to certificates. One row at most. The private key is AES-256-GCM
-- `nonce || ciphertext` under the server's encryption key, the same scheme as
-- a repository passphrase, over the key in OpenSSH format.
CREATE TABLE ssh_certificate_authority (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    private_key_encrypted BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Whether the login's host trusts the authority instead of holding the key
-- the agents use. Off for every login that is set up already: an admin
-- switches one over.
ALTER TABLE append_only_logins ADD COLUMN certificates BOOLEAN NOT NULL DEFAULT FALSE;
