// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The files a server backup consists of, and the private directory they are
//! staged in.
//!
//! Every agent backing up into a repository knows its passphrase, so borg's
//! encryption alone would hand the server's SSH keys to each of them. The keys
//! are therefore sealed a second time, under the server's own key, which only
//! the recovery kit takes elsewhere. The sealed part also names the dump's
//! digest, so that recovery notices a dump somebody else put in its place.

use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{crypto, time::Timestamp};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::pg::{PgConnection, PgToolError, PgTools};

/// The database dump's name in the archive.
pub const DUMP_FILE: &str = "database.dump";
/// The sealed part's name in the archive.
pub const SEALED_FILE: &str = "server.enc";
/// The explanation for whoever finds the archive without the documentation.
const README_FILE: &str = "README.txt";
/// Every file in the archive.
pub const FILES: [&str; 3] = [DUMP_FILE, SEALED_FILE, README_FILE];

/// The sealed layout this version writes, and the newest it reads.
const FORMAT: u32 = 1;

/// What the staging directories' names start with.
const STAGING_PREFIX: &str = "assimilate-server-backup-";

/// What recovery renames a file to that it replaces.
const REPLACED_SUFFIX: &str = ".before-recovery";

/// The settings worth having on a new server. Nothing secret belongs here: the
/// list names what is copied, so a secret added to the server later stays out.
const SETTINGS: [&str; 14] = [
    "AGENT_BINARY_DIR",
    "ASSIMILATE_ALLOWED_ORIGINS",
    "ASSIMILATE_BIND_ADDR",
    "ASSIMILATE_BORG_LIST_STAGE_TIMEOUT_SECS",
    "ASSIMILATE_DB_MAX_CONN",
    "ASSIMILATE_DEPLOYMENT_MODE",
    "ASSIMILATE_DOCS_DIR",
    "ASSIMILATE_SECURE_COOKIES",
    "ASSIMILATE_STATIC_DIR",
    "ASSIMILATE_TRUSTED_PROXIES",
    "BORG_BINARY",
    "BORG_KILL_ESCALATION_SECS",
    "RUST_LOG",
    "SSH_KEY_DIR",
];

const README: &str = "This is a backup of an Assimilate server.\n\ndatabase.dump  The server's \
                      database, for pg_restore (custom format).\nserver.enc     The server's SSH \
                      keys and settings, encrypted with the server's\n\x20              secret \
                      key.\n\nRestoring it takes the recovery kit exported from the server and \
                      the kit's\npassphrase. See \"Back up the server\" in the documentation.\n";

/// A file of the SSH key directory.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct KeyFile {
    name: String,
    /// Base64.
    content: String,
    /// Whether it was readable by its owner only.
    private: bool,
}

shared::redacted_debug!(struct KeyFile { name, content: _, private });

/// The part of a server backup only the server's secret key opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedServer {
    format: u32,
    /// The version of the server that wrote it.
    pub server_version: String,
    /// When it was written.
    pub created_at: Timestamp,
    /// The archive it was written for. A server before this was added left it
    /// out.
    #[serde(default)]
    archive_name: Option<String>,
    dump_sha256: String,
    /// The server's settings, by environment variable.
    pub settings: BTreeMap<String, String>,
    keys: Vec<KeyFile>,
}

/// Why a server backup could not be put together or taken apart.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The database could not be dumped.
    #[error(transparent)]
    Database(#[from] PgToolError),
    /// A file of the staging directory failed.
    #[error("could not use the staging directory: {0}")]
    Staging(#[source] std::io::Error),
    /// The SSH key directory cannot be read or written.
    #[error("could not use the SSH key directory {0}: {1}")]
    Keys(String, #[source] std::io::Error),
    /// The key directory holds no key.
    #[error("the SSH key directory {0} holds no keys, so there is nothing to recover from it")]
    NoKeys(String),
    /// Encryption failed, or the key does not open the file.
    #[error("the server's secret key does not open this backup: {0}")]
    Crypto(#[from] crypto::CryptoError),
    /// The sealed part is not what a server writes.
    #[error("the server backup is damaged: {0}")]
    Malformed(String),
    /// The backup is from a newer server.
    #[error(
        "this backup was written by server version {0}, which is newer than this one; recover \
         with that version"
    )]
    TooNew(String),
    /// The sealed part belongs to another archive than the one it was in.
    #[error(
        "this archive holds what the server wrote as {0}, so somebody else put it there under \
         another name; it was not restored"
    )]
    OtherArchive(String),
    /// The dump is not the one the sealed part was written with.
    #[error(
        "the database dump in this archive is not the one the server wrote, so it was not restored"
    )]
    DumpChanged,
}

/// A private directory for the files of one server backup: only the server's
/// user can enter it. It is removed when this is dropped, however the backup
/// ends.
///
/// # Errors
///
/// Returns [`BundleError::Staging`] if it cannot be created.
pub fn staging_dir() -> Result<TempDir, BundleError> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(STAGING_PREFIX);
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    builder.tempdir().map_err(BundleError::Staging)
}

/// Removes staging directories in `parent` that a server which was killed left
/// behind. Those of other users are out of reach and stay.
pub async fn remove_leftovers(parent: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(parent).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
        {
            continue;
        }
        let path = entry.path();
        match tokio::fs::remove_dir_all(&path).await {
            Ok(()) => tracing::info!(path = %path.display(), "removed a leftover server backup"),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "leftover server backup stays");
            }
        }
    }
}

/// Creates `path`, which must not exist, readable by the server's user only.
async fn create_private(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).await
}

async fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut file = create_private(path).await?;
    file.write_all(content).await?;
    file.flush().await
}

/// The SHA-256 digest of the file at `path`, in hex.
async fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            return Ok(hex::encode(digest.finalize()));
        };
        digest.update(chunk);
    }
}

#[cfg(unix)]
fn is_private(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    // The lowest six bits are the group's and everybody else's.
    metadata.permissions().mode().trailing_zeros() >= 6
}

#[cfg(not(unix))]
fn is_private(_: &std::fs::Metadata) -> bool {
    true
}

/// The files directly in the key directory. What lies deeper, such as the
/// pinned host keys, is written anew from the database.
async fn read_keys(dir: &Path) -> std::io::Result<Vec<KeyFile>> {
    let mut entries = tokio::fs::read_dir(dir).await?;
    let mut keys = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().await?.is_file() || name.ends_with(REPLACED_SUFFIX) {
            continue;
        }
        keys.push(KeyFile {
            name,
            content: BASE64.encode(tokio::fs::read(entry.path()).await?),
            private: is_private(&entry.metadata().await?),
        });
    }
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(keys)
}

/// What goes into a server backup.
pub struct Sources<'a> {
    /// The database.
    pub connection: PgConnection,
    /// The programs that dump it.
    pub tools: PgTools,
    /// The server's SSH keys.
    pub key_dir: &'a Path,
    /// The key the sealed part is encrypted under.
    pub encryption_key: &'a [u8; 32],
    /// The name of the archive the backup goes into.
    pub archive_name: &'a str,
}

/// Writes the files of a server backup into `staging`.
///
/// # Errors
///
/// Returns a [`BundleError`] if any part cannot be read or written: a backup
/// without its keys or its database is not one.
pub async fn stage(sources: &Sources<'_>, staging: &Path) -> Result<(), BundleError> {
    let key_dir = sources.key_dir.display().to_string();
    let keys = read_keys(sources.key_dir)
        .await
        .map_err(|e| BundleError::Keys(key_dir.clone(), e))?;
    if keys.is_empty() {
        return Err(BundleError::NoKeys(key_dir));
    }
    let dump = staging.join(DUMP_FILE);
    create_private(&dump).await.map_err(BundleError::Staging)?;
    sources.tools.dump(&sources.connection, &dump).await?;

    let sealed = SealedServer {
        format: FORMAT,
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        created_at: Timestamp::now(),
        archive_name: Some(sources.archive_name.to_owned()),
        dump_sha256: sha256_of(&dump).await.map_err(BundleError::Staging)?,
        settings: SETTINGS
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .collect(),
        keys,
    };
    let sealed = serde_json::to_string(&sealed)
        .map_err(|e| BundleError::Malformed(e.to_string()))
        .and_then(|json| Ok(crypto::encrypt_passphrase(&json, sources.encryption_key)?))?;
    for (name, content) in [
        (SEALED_FILE, sealed.as_slice()),
        (README_FILE, README.as_bytes()),
    ] {
        write_private(&staging.join(name), content)
            .await
            .map_err(BundleError::Staging)?;
    }
    Ok(())
}

/// Opens the sealed part extracted into `staging`.
///
/// # Errors
///
/// Returns a [`BundleError`] if the key does not fit or the file was changed.
pub async fn open(staging: &Path, encryption_key: &[u8; 32]) -> Result<SealedServer, BundleError> {
    let sealed = tokio::fs::read(staging.join(SEALED_FILE))
        .await
        .map_err(BundleError::Staging)?;
    let json = crypto::decrypt_passphrase(&sealed, encryption_key)?;
    let sealed: SealedServer =
        serde_json::from_str(&json).map_err(|e| BundleError::Malformed(e.to_string()))?;
    if sealed.format > FORMAT {
        return Err(BundleError::TooNew(sealed.server_version));
    }
    Ok(sealed)
}

/// Opens the sealed part extracted into `staging` and checks that the dump
/// beside it is the one it was written with.
///
/// # Errors
///
/// Returns a [`BundleError`] if the key does not fit or either file was
/// changed.
pub async fn unseal(
    staging: &Path,
    encryption_key: &[u8; 32],
) -> Result<SealedServer, BundleError> {
    let sealed = open(staging, encryption_key).await?;
    let dump = sha256_of(&staging.join(DUMP_FILE))
        .await
        .map_err(BundleError::Staging)?;
    if dump != sealed.dump_sha256 {
        return Err(BundleError::DumpChanged);
    }
    Ok(sealed)
}

/// Whether `name` is a plain file name, so that joining it to a directory
/// stays inside it.
fn is_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(only)), None) if only == name
    )
}

/// Whether the sealed part proves which archive it was written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// It names the archive it was in.
    Bound,
    /// An older server wrote it, which did not name the archive.
    Unnamed,
}

impl SealedServer {
    /// Checks that this was written for the archive `name`. Whoever may write
    /// into the repository could otherwise pass an old backup off as the
    /// newest one.
    ///
    /// # Errors
    ///
    /// Returns [`BundleError::OtherArchive`] if it names another archive.
    pub fn check_archive(&self, name: &str) -> Result<Binding, BundleError> {
        match &self.archive_name {
            None => Ok(Binding::Unnamed),
            Some(own) if own == name => Ok(Binding::Bound),
            Some(own) => Err(BundleError::OtherArchive(own.clone())),
        }
    }

    /// Puts the server's SSH keys into `dir`. A different key already there,
    /// such as the one a new server generated, is kept beside it, renamed.
    ///
    /// # Errors
    ///
    /// Returns a [`BundleError`] if a file cannot be written.
    pub async fn install_keys(&self, dir: &Path) -> Result<(), BundleError> {
        let failed = |e| BundleError::Keys(dir.display().to_string(), e);
        tokio::fs::create_dir_all(dir).await.map_err(failed)?;
        for key in &self.keys {
            let content = BASE64
                .decode(&key.content)
                .ok()
                .filter(|_| is_file_name(&key.name))
                .ok_or_else(|| BundleError::Malformed(format!("SSH key file {:?}", key.name)))?;
            install_key(dir, key, &content).await.map_err(failed)?;
        }
        Ok(())
    }
}

async fn install_key(dir: &Path, key: &KeyFile, content: &[u8]) -> std::io::Result<()> {
    let path = dir.join(&key.name);
    let replaced = match tokio::fs::read(&path).await {
        Ok(current) if current == content => return Ok(()),
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if replaced {
        tokio::fs::rename(&path, dir.join(format!("{}{REPLACED_SUFFIX}", key.name))).await?;
    }
    write_private(&path, content).await?;
    #[cfg(unix)]
    if !key.private {
        let permissions = std::os::unix::fs::PermissionsExt::from_mode(0o644);
        tokio::fs::set_permissions(&path, permissions).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::test_support::write_script;

    const KEY: [u8; 32] = [7; 32];
    const ARCHIVE: &str = "assimilate-server:2026-12-26T03:15:00";

    async fn mode_of(path: &Path) -> u32 {
        tokio::fs::metadata(path)
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    /// A key directory and a directory with a `pg_dump` that prints `dump`.
    async fn server(dump: &str) -> (TempDir, TempDir) {
        let keys = tempfile::tempdir().unwrap();
        write_private(&keys.path().join("id_ed25519"), b"private key")
            .await
            .unwrap();
        tokio::fs::write(keys.path().join("id_ed25519.pub"), "public key")
            .await
            .unwrap();
        tokio::fs::write(keys.path().join("id_ed25519.before-recovery"), "old")
            .await
            .unwrap();
        tokio::fs::create_dir(keys.path().join("known-hosts"))
            .await
            .unwrap();
        let programs = tempfile::tempdir().unwrap();
        write_script(
            &programs.path().join("pg_dump"),
            &format!("#!/bin/sh\nprintf '{dump}'\n"),
        )
        .await;
        (keys, programs)
    }

    async fn staged(keys: &Path, programs: &Path) -> Result<TempDir, BundleError> {
        let staging = staging_dir()?;
        let sources = Sources {
            connection: PgConnection::of(&"postgres://borg@localhost/borg".parse().unwrap()),
            tools: PgTools::in_dir(programs),
            key_dir: keys,
            encryption_key: &KEY,
            archive_name: ARCHIVE,
        };
        stage(&sources, staging.path()).await?;
        Ok(staging)
    }

    #[tokio::test]
    async fn a_staged_backup_is_private_and_holds_no_key_in_the_clear() {
        let (keys, programs) = server("the dump").await;

        let staging = staged(keys.path(), programs.path()).await.unwrap();

        assert_eq!(mode_of(staging.path()).await, 0o700);
        for name in FILES {
            let path = staging.path().join(name);
            assert_eq!(mode_of(&path).await, 0o600, "{name}");
            let content = tokio::fs::read(&path).await.unwrap();
            let shown = String::from_utf8_lossy(&content);
            assert!(!shown.contains("private key"), "{name}");
            assert!(!shown.contains(&BASE64.encode("private key")), "{name}");
        }
        let path = staging.path().to_path_buf();
        drop(staging);
        assert!(!tokio::fs::try_exists(&path).await.unwrap());
    }

    #[tokio::test]
    async fn the_keys_come_back_and_a_new_servers_own_are_kept_aside() {
        let (keys, programs) = server("the dump").await;
        let staging = staged(keys.path(), programs.path()).await.unwrap();
        let fresh = tempfile::tempdir().unwrap();
        let fresh = fresh.path().join("ssh");
        tokio::fs::create_dir(&fresh).await.unwrap();
        tokio::fs::write(fresh.join("id_ed25519"), "fresh")
            .await
            .unwrap();

        let sealed = unseal(staging.path(), &KEY).await.unwrap();
        assert_eq!(sealed.server_version, env!("CARGO_PKG_VERSION"));
        assert!(!format!("{sealed:?}").contains(&BASE64.encode("private key")));
        // A second run finds everything in place and changes nothing.
        for _ in 0..2 {
            sealed.install_keys(&fresh).await.unwrap();
        }

        for (name, content, mode) in [
            ("id_ed25519", "private key", 0o600),
            ("id_ed25519.pub", "public key", 0o644),
            ("id_ed25519.before-recovery", "fresh", 0o644),
        ] {
            let path = fresh.join(name);
            assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), content);
            assert_eq!(mode_of(&path).await, mode, "{name}");
        }
        assert!(
            !tokio::fs::try_exists(fresh.join("known-hosts"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_dump_put_in_its_place_or_another_key_is_noticed() {
        let (keys, programs) = server("the dump").await;
        let staging = staged(keys.path(), programs.path()).await.unwrap();

        assert!(matches!(
            unseal(staging.path(), &[8; 32]).await,
            Err(BundleError::Crypto(_))
        ));
        tokio::fs::write(staging.path().join(DUMP_FILE), "another")
            .await
            .unwrap();
        assert!(matches!(
            unseal(staging.path(), &KEY).await,
            Err(BundleError::DumpChanged)
        ));
        tokio::fs::remove_file(staging.path().join(DUMP_FILE))
            .await
            .unwrap();
        assert!(matches!(
            unseal(staging.path(), &KEY).await,
            Err(BundleError::Staging(_))
        ));
        tokio::fs::remove_file(staging.path().join(SEALED_FILE))
            .await
            .unwrap();
        assert!(matches!(
            unseal(staging.path(), &KEY).await,
            Err(BundleError::Staging(_))
        ));
    }

    #[tokio::test]
    async fn a_backup_only_fits_the_archive_it_was_written_for() {
        let (keys, programs) = server("the dump").await;
        let staging = staged(keys.path(), programs.path()).await.unwrap();
        let sealed = unseal(staging.path(), &KEY).await.unwrap();

        assert_eq!(sealed.check_archive(ARCHIVE).unwrap(), Binding::Bound);
        let error = sealed
            .check_archive("assimilate-server:9999-01-01T00:00:00")
            .unwrap_err();
        assert!(matches!(&error, BundleError::OtherArchive(own) if own == ARCHIVE));

        // An older server did not write the name.
        let mut json = serde_json::to_value(&sealed).unwrap();
        json.as_object_mut().unwrap().remove("archive_name");
        let older: SealedServer = serde_json::from_value(json).unwrap();
        assert_eq!(older.check_archive(ARCHIVE).unwrap(), Binding::Unnamed);
    }

    #[tokio::test]
    async fn a_sealed_part_from_a_newer_server_or_of_another_kind_is_refused() {
        let (keys, programs) = server("the dump").await;
        let staging = staged(keys.path(), programs.path()).await.unwrap();
        let mut sealed = unseal(staging.path(), &KEY).await.unwrap();
        sealed.format = FORMAT + 1;

        for (json, newer) in [
            (serde_json::to_string(&sealed).unwrap(), true),
            ("[]".to_owned(), false),
        ] {
            let content = crypto::encrypt_passphrase(&json, &KEY).unwrap();
            tokio::fs::write(staging.path().join(SEALED_FILE), content)
                .await
                .unwrap();
            let error = unseal(staging.path(), &KEY).await.unwrap_err();
            assert_eq!(matches!(error, BundleError::TooNew(_)), newer, "{error}");
            assert_eq!(
                matches!(error, BundleError::Malformed(_)),
                !newer,
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn key_files_only_land_in_the_key_directory() {
        let (keys, programs) = server("the dump").await;
        let staging = staged(keys.path(), programs.path()).await.unwrap();
        let sealed = unseal(staging.path(), &KEY).await.unwrap();
        let dir = tempfile::tempdir().unwrap();

        for (name, content) in [
            ("../out", "eA=="),
            ("/etc/x", "eA=="),
            ("a/", "eA=="),
            ("a", "%"),
        ] {
            let mut sealed = sealed.clone();
            sealed.keys = vec![KeyFile {
                name: name.to_owned(),
                content: content.to_owned(),
                private: true,
            }];
            assert!(matches!(
                sealed.install_keys(dir.path()).await,
                Err(BundleError::Malformed(_))
            ));
        }
        // A directory in a key's place, and a file in the directory's.
        tokio::fs::create_dir(dir.path().join("id_ed25519"))
            .await
            .unwrap();
        assert!(matches!(
            sealed.install_keys(dir.path()).await,
            Err(BundleError::Keys(..))
        ));
        let file = dir.path().join("file");
        tokio::fs::write(&file, "").await.unwrap();
        assert!(matches!(
            sealed.install_keys(&file).await,
            Err(BundleError::Keys(..))
        ));
    }

    #[tokio::test]
    async fn a_server_without_keys_or_without_a_dump_is_not_backed_up() {
        let (keys, programs) = server("the dump").await;
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            staged(empty.path(), programs.path()).await,
            Err(BundleError::NoKeys(_))
        ));
        assert!(matches!(
            staged(&empty.path().join("gone"), programs.path()).await,
            Err(BundleError::Keys(..))
        ));
        assert!(matches!(
            staged(keys.path(), empty.path()).await,
            Err(BundleError::Database(PgToolError::NotInstalled(..)))
        ));
    }

    #[tokio::test]
    async fn leftovers_are_removed_and_nothing_else() {
        let parent = tempfile::tempdir().unwrap();
        let leftover = parent.path().join(format!("{STAGING_PREFIX}abc"));
        let other = parent.path().join("other");
        // Not a directory, so it cannot be removed as one.
        let file = parent.path().join(format!("{STAGING_PREFIX}file"));
        tokio::fs::create_dir(&leftover).await.unwrap();
        tokio::fs::write(leftover.join(DUMP_FILE), "x")
            .await
            .unwrap();
        tokio::fs::create_dir(&other).await.unwrap();
        tokio::fs::write(&file, "x").await.unwrap();

        remove_leftovers(parent.path()).await;
        remove_leftovers(&parent.path().join("missing")).await;

        assert!(!tokio::fs::try_exists(&leftover).await.unwrap());
        assert!(tokio::fs::try_exists(&other).await.unwrap());
        assert!(tokio::fs::try_exists(&file).await.unwrap());
    }

    #[test]
    fn no_setting_that_is_copied_is_a_secret() {
        for name in SETTINGS {
            for word in ["SECRET", "PASSWORD", "TOKEN", "PRIVATE", "DATABASE_URL"] {
                assert!(!name.contains(word), "{name}");
            }
        }
    }
}
