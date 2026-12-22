-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A repository's compression and encryption are read back as typed values,
-- so a row holding anything else fails every query that lists repositories.
-- Only what those types read is allowed from now on: the compression names,
-- with an optional level for zstd and zlib, and borg's encryption modes.
--
-- A config import used to store both as uploaded. A row it left unreadable
-- that way is repaired first, to the columns' defaults: compression only
-- affects chunks written from now on, and a sync reads the repository's real
-- encryption from borg again.
UPDATE repos
SET compression = 'lz4'
WHERE compression !~ '^(none|lz4|zstd|zlib|zstd,-?[0-9]{1,9}|zlib,-?[0-9]{1,9})$';

UPDATE repos
SET encryption = 'repokey'
WHERE encryption NOT IN (
    'repokey', 'repokey-blake2', 'keyfile', 'keyfile-blake2', 'authenticated',
    'authenticated-blake2', 'none'
);

ALTER TABLE repos
    ADD CONSTRAINT repos_compression_known
        CHECK (compression ~ '^(none|lz4|zstd|zlib|zstd,-?[0-9]{1,9}|zlib,-?[0-9]{1,9})$'),
    ADD CONSTRAINT repos_encryption_known
        CHECK (encryption IN (
            'repokey', 'repokey-blake2', 'keyfile', 'keyfile-blake2', 'authenticated',
            'authenticated-blake2', 'none'
        ));
