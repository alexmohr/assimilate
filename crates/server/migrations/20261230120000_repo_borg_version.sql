-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The major version of the borg a repository was created with, which every
-- command on it is run with. A repository keeps it for life. The two versions
-- share no encryption mode, so no change of a repository's encryption can
-- make it one of the other version.
ALTER TABLE repos
    ADD COLUMN borg_version TEXT NOT NULL DEFAULT '1',
    DROP CONSTRAINT repos_encryption_known,
    ADD CONSTRAINT repos_encryption_known
        CHECK (
            (borg_version = '1' AND encryption IN (
                'repokey', 'repokey-blake2', 'keyfile', 'keyfile-blake2', 'authenticated',
                'authenticated-blake2', 'none'
            ))
            OR (borg_version = '2' AND encryption IN (
                'aes256-ocb', 'chacha20-poly1305', 'authenticated-sha256', 'authenticated-blake3'
            ))
        );

-- A new repository gets the version its encryption mode belongs to.
CREATE FUNCTION set_repo_borg_version() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.encryption IN (
        'aes256-ocb', 'chacha20-poly1305', 'authenticated-sha256', 'authenticated-blake3'
    ) THEN
        NEW.borg_version := '2';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_repos_borg_version
    BEFORE INSERT ON repos
    FOR EACH ROW EXECUTE FUNCTION set_repo_borg_version();
