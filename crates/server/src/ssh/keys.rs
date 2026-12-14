// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's own SSH keys besides the one the agents borrow: the
//! maintenance key, used only for maintenance of append-only repositories, and
//! the admin key, used to log in to agent hosts (deploying the agent, starting
//! and stopping it, shutting the host down, the reverse tunnel).
//!
//! Both sit next to the server's backup key in `SSH_KEY_DIR`, but unlike that
//! key they are never loaded into the SSH agent: the relay hands every key in
//! the agent to every agent, and these must stay out of their reach. The
//! server uses them directly.

use std::path::{Path, PathBuf};

use rand::{rand_core::UnwrapErr, rngs::SysRng};
use ssh_key::{Algorithm, HashAlg, LineEnding, PrivateKey, PublicKey};
use tokio::io::AsyncWriteExt;

use super::{SshError, ssh_key_dir};

const MAINTENANCE_KEY_FILE: &str = "id_ed25519_maintenance";
const ADMIN_KEY_FILE: &str = "id_ed25519_admin";

/// The comment on the admin key's `authorized_keys` line, so it can be told
/// apart from the key the agents borrow (`assimilate-server`).
pub const ADMIN_COMMENT: &str = "assimilate-admin";

/// Where the maintenance private key is stored.
pub(crate) fn maintenance_key_path() -> PathBuf {
    ssh_key_dir().join(MAINTENANCE_KEY_FILE)
}

/// Where the admin private key is stored.
pub(crate) fn admin_key_path() -> PathBuf {
    ssh_key_dir().join(ADMIN_KEY_FILE)
}

fn key_error(what: &str, e: impl std::fmt::Display) -> SshError {
    SshError::Auth(format!("{what}: {e}"))
}

/// Reads the maintenance key, if it has been generated.
///
/// # Errors
///
/// Returns [`SshError::Auth`] if the file exists but is not a usable key.
pub async fn read_maintenance_key() -> Result<Option<PrivateKey>, SshError> {
    read_key_at(&maintenance_key_path()).await
}

pub(super) async fn read_key_at(path: &Path) -> Result<Option<PrivateKey>, SshError> {
    let text = match tokio::fs::read_to_string(path).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SshError::Io(e)),
    };
    PrivateKey::from_openssh(&text).map(Some).map_err(|e| {
        key_error(
            &format!("failed to decode the key at {}", path.display()),
            e,
        )
    })
}

/// Returns the maintenance key, generating it first if the server has none.
///
/// The key is written with mode 0600 from the start, so it is never readable
/// by anyone else, not even briefly.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the key cannot be stored, and
/// [`SshError::Auth`] if an existing file is not a usable key.
pub async fn ensure_maintenance_key() -> Result<PrivateKey, SshError> {
    ensure_key_at(&maintenance_key_path()).await
}

/// Returns the admin key, generating it first if the server has none.
///
/// The key is written with mode 0600 from the start, like the maintenance
/// key.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the key cannot be stored, and
/// [`SshError::Auth`] if an existing file is not a usable key.
pub async fn ensure_admin_key() -> Result<PrivateKey, SshError> {
    ensure_key_at(&admin_key_path()).await
}

/// Replaces the admin key with a newly generated one and returns it. Agent
/// hosts that accepted the old key no longer accept the server until the new
/// one is deployed to them.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the new key cannot be stored; the old key is
/// then left in place.
pub async fn regenerate_admin_key() -> Result<PrivateKey, SshError> {
    replace_key_at(&admin_key_path()).await
}

/// The admin key's public half as an `authorized_keys` line, with
/// [`ADMIN_COMMENT`].
///
/// # Errors
///
/// Returns [`SshError::Auth`] if the key cannot be encoded.
pub fn admin_authorized_line(key: &PrivateKey) -> Result<String, SshError> {
    authorized_line(key, ADMIN_COMMENT)
}

/// `key`'s public half as an `authorized_keys` line with `comment`.
pub(super) fn authorized_line(key: &PrivateKey, comment: &str) -> Result<String, SshError> {
    let mut public = key.public_key().clone();
    public.set_comment(comment);
    public
        .to_openssh()
        .map_err(|e| key_error("failed to encode the admin key", e))
}

/// The admin key's `authorized_keys` line, generating the key first if the
/// server has none yet.
///
/// # Errors
///
/// As [`ensure_admin_key`] and [`admin_authorized_line`].
pub async fn ensure_admin_line() -> Result<String, SshError> {
    admin_authorized_line(&ensure_admin_key().await?)
}

/// Generates the admin key on first start, so its public half can be
/// deployed to agent hosts before the server first needs it, and logs its
/// fingerprint and public half. The key is never loaded into the SSH agent the
/// relay offers to agents. A failure is only logged: the key is generated
/// again the first time it is needed.
pub async fn prepare_admin_key() {
    let prepared = ensure_admin_key()
        .await
        .and_then(|key| Ok((fingerprint(key.public_key()), admin_authorized_line(&key)?)));
    match prepared {
        Ok((fingerprint, line)) => {
            tracing::info!(%fingerprint, public_key = %line, "admin SSH key ready");
        }
        Err(e) => tracing::warn!("failed to prepare the admin SSH key: {e}"),
    }
}

pub(super) fn generate() -> Result<(PrivateKey, impl std::ops::Deref<Target = String>), SshError> {
    let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
        .map_err(|e| key_error("failed to generate a key", e))?;
    let pem = key
        .to_openssh(LineEnding::LF)
        .map_err(|e| key_error("failed to encode a key", e))?;
    Ok((key, pem))
}

async fn ensure_key_at(path: &Path) -> Result<PrivateKey, SshError> {
    if let Some(key) = read_key_at(path).await? {
        return Ok(key);
    }

    let (key, pem) = generate()?;
    keep_stored(store_new(path, &pem).await?, key, path).await
}

/// Held while a key is replaced, so concurrent replacements (a double-clicked
/// "Regenerate", a retried request) do not share the staging file: each would
/// otherwise remove the other's staged key and fail its rename.
static REPLACING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Writes a new key next to `path`, private from the start, then moves it
/// over `path` in one step, so the key at `path` is always a whole one.
async fn replace_key_at(path: &Path) -> Result<PrivateKey, SshError> {
    let _replacing = REPLACING.lock().await;
    let (key, pem) = generate()?;
    let staged = stage_next_to(path, &pem).await?;
    tokio::fs::rename(&staged, path).await?;
    Ok(key)
}

/// Writes `contents` to a new file next to `path` (its name with `.new`
/// added), private from the start, and returns where. A leftover from an
/// interrupted replacement is removed first. Renaming the staged file over
/// `path` then replaces it in one step.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the file cannot be written, and
/// [`SshError::Auth`] if another file appeared there while it was.
pub(super) async fn stage_next_to(path: &Path, contents: &str) -> Result<PathBuf, SshError> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(".new");
    let staged = PathBuf::from(staged);
    match tokio::fs::remove_file(&staged).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(SshError::Io(e)),
    }
    staged_as_written(&store_new(&staged, contents).await?, &staged)?;
    Ok(staged)
}

/// Fails unless `stored` says the key staged at `staged` is the one just
/// written, rather than a file that appeared there in the meantime.
fn staged_as_written(stored: &Stored, staged: &Path) -> Result<(), SshError> {
    match stored {
        Stored::Written => Ok(()),
        Stored::AlreadyThere => Err(key_error(
            "failed to stage the new key",
            format!("{} appeared while it was being written", staged.display()),
        )),
    }
}

/// The key to use once `stored` says what became of the one just generated.
async fn keep_stored(stored: Stored, key: PrivateKey, path: &Path) -> Result<PrivateKey, SshError> {
    match stored {
        Stored::Written => Ok(key),
        // Another request generated it first; use that one so both agree.
        Stored::AlreadyThere => read_key_at(path).await?.ok_or(SshError::Auth(format!(
            "the key at {} disappeared",
            path.display()
        ))),
    }
}

/// What storing a freshly generated key found.
#[derive(Debug, PartialEq, Eq)]
enum Stored {
    Written,
    AlreadyThere,
}

/// Writes `pem` to a new file at `path`, which is private from the start.
async fn store_new(path: &Path, pem: &str) -> Result<Stored, SshError> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    match options.open(path).await {
        Ok(mut file) => {
            file.write_all(pem.as_bytes()).await?;
            file.flush().await?;
            Ok(Stored::Written)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Stored::AlreadyThere),
        Err(e) => Err(SshError::Io(e)),
    }
}

/// `SHA256:...` fingerprint of `key`.
#[must_use]
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// The server's backup key (the one the agents use), as an `ssh-key` key.
///
/// # Errors
///
/// Returns [`SshError::PublicKeyNotFound`] if the server has no key yet, and
/// [`SshError::Auth`] if the file is not a usable key.
pub async fn read_backup_public_key() -> Result<PublicKey, SshError> {
    let path = ssh_key_dir().join("id_ed25519.pub");
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|_| SshError::PublicKeyNotFound(path))?;
    PublicKey::from_openssh(text.trim())
        .map_err(|e| key_error("failed to decode the server's public key", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_maintenance_key_is_generated_once_and_kept_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAINTENANCE_KEY_FILE);

        assert!(read_key_at(&path).await.unwrap().is_none());
        let first = ensure_key_at(&path).await.unwrap();
        let second = ensure_key_at(&path).await.unwrap();
        assert_eq!(
            first.public_key().key_data(),
            second.public_key().key_data()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = tokio::fs::metadata(&path)
                .await
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn the_key_directory_is_created_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(MAINTENANCE_KEY_FILE);
        ensure_key_at(&path).await.unwrap();
        assert!(tokio::fs::try_exists(&path).await.unwrap());
    }

    #[tokio::test]
    async fn a_corrupt_maintenance_key_is_reported_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAINTENANCE_KEY_FILE);
        tokio::fs::write(&path, b"not a key").await.unwrap();

        let result = ensure_key_at(&path).await;
        assert!(matches!(result, Err(SshError::Auth(_))), "{result:?}");
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"not a key");
    }

    #[tokio::test]
    async fn a_path_that_cannot_be_read_is_an_io_error_not_a_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the key should be.
        let result = read_key_at(dir.path()).await;
        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[tokio::test]
    async fn storing_a_key_twice_leaves_the_first_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAINTENANCE_KEY_FILE);

        assert_eq!(store_new(&path, "first").await.unwrap(), Stored::Written);
        assert_eq!(
            store_new(&path, "second").await.unwrap(),
            Stored::AlreadyThere
        );
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"first");
    }

    #[tokio::test]
    async fn a_file_name_the_system_refuses_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let result = store_new(&dir.path().join("bad\0name"), "x").await;
        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[tokio::test]
    async fn the_key_another_request_stored_first_is_the_one_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAINTENANCE_KEY_FILE);
        let theirs = ensure_key_at(&path).await.unwrap();
        let ours = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();

        let used = keep_stored(Stored::AlreadyThere, ours, &path)
            .await
            .unwrap();

        assert_eq!(used.public_key().key_data(), theirs.public_key().key_data());
    }

    #[tokio::test]
    async fn a_key_that_vanished_after_it_was_found_stored_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let ours = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();

        let result = keep_stored(
            Stored::AlreadyThere,
            ours,
            &dir.path().join(MAINTENANCE_KEY_FILE),
        )
        .await;

        assert!(matches!(result, Err(SshError::Auth(_))), "{result:?}");
    }

    #[tokio::test]
    async fn a_path_with_no_directory_part_is_an_io_error() {
        let result = store_new(Path::new(""), "x").await;
        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[tokio::test]
    async fn storing_a_key_under_a_file_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("a-file");
        tokio::fs::write(&blocker, b"x").await.unwrap();

        let result = store_new(&blocker.join("keys").join(MAINTENANCE_KEY_FILE), "x").await;

        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[tokio::test]
    async fn a_key_directory_that_cannot_be_created_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("a-file");
        tokio::fs::write(&blocker, b"x").await.unwrap();

        let result = ensure_key_at(&blocker.join("keys").join(MAINTENANCE_KEY_FILE)).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[cfg(unix)]
    async fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::metadata(path)
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[tokio::test]
    async fn the_admin_key_is_its_own_key_next_to_the_maintenance_key() {
        let dir = tempfile::tempdir().unwrap();
        let (admin, again, maintenance) = super::super::TEST_KEY_DIR
            .scope(dir.path().to_owned(), async {
                (
                    ensure_admin_key().await.unwrap(),
                    ensure_admin_key().await.unwrap(),
                    ensure_maintenance_key().await.unwrap(),
                )
            })
            .await;

        assert_eq!(admin.public_key().key_data(), again.public_key().key_data());
        assert_ne!(
            admin.public_key().key_data(),
            maintenance.public_key().key_data()
        );
        let path = dir.path().join(ADMIN_KEY_FILE);
        assert!(tokio::fs::try_exists(&path).await.unwrap());
        #[cfg(unix)]
        assert_eq!(mode_of(&path).await, 0o600);
    }

    #[tokio::test]
    async fn regenerating_the_admin_key_replaces_it_and_keeps_it_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ADMIN_KEY_FILE);
        let old = replace_key_at(&path).await.unwrap();
        // A leftover from an interrupted regeneration does not get in the way.
        tokio::fs::write(dir.path().join(format!("{ADMIN_KEY_FILE}.new")), b"half")
            .await
            .unwrap();

        let new = replace_key_at(&path).await.unwrap();

        assert_ne!(old.public_key().key_data(), new.public_key().key_data());
        let stored = read_key_at(&path).await.unwrap().unwrap();
        assert_eq!(stored.public_key().key_data(), new.public_key().key_data());
        assert!(
            !tokio::fs::try_exists(dir.path().join(format!("{ADMIN_KEY_FILE}.new")))
                .await
                .unwrap()
        );
        #[cfg(unix)]
        assert_eq!(mode_of(&path).await, 0o600);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_regenerations_all_succeed_and_one_of_them_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = std::sync::Arc::new(dir.path().join(ADMIN_KEY_FILE));

        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let path = std::sync::Arc::clone(&path);
                tokio::spawn(async move { replace_key_at(&path).await })
            })
            .collect();
        let mut keys = Vec::new();
        for task in tasks {
            keys.push(task.await.unwrap().unwrap());
        }

        let stored = read_key_at(&path).await.unwrap().unwrap();
        assert!(
            keys.iter()
                .any(|key| key.public_key().key_data() == stored.public_key().key_data())
        );
        assert!(
            !tokio::fs::try_exists(dir.path().join(format!("{ADMIN_KEY_FILE}.new")))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn regenerating_into_a_directory_that_cannot_be_created_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("a-file");
        tokio::fs::write(&blocker, b"x").await.unwrap();

        let result = replace_key_at(&blocker.join("keys").join(ADMIN_KEY_FILE)).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{result:?}");
    }

    #[test]
    fn the_admin_keys_line_names_it() {
        let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();
        let line = admin_authorized_line(&key).unwrap();
        assert!(line.starts_with("ssh-ed25519 "), "{line}");
        assert!(line.ends_with(" assimilate-admin"), "{line}");
        assert!(!line.contains("PRIVATE"), "{line}");
    }

    #[test]
    fn a_staged_key_someone_else_put_there_is_not_used() {
        let staged = Path::new("/keys/id_ed25519_admin.new");

        assert!(staged_as_written(&Stored::Written, staged).is_ok());
        let result = staged_as_written(&Stored::AlreadyThere, staged);
        assert!(
            matches!(&result, Err(SshError::Auth(m)) if m.contains("id_ed25519_admin.new appeared")),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn preparing_the_admin_key_logs_its_public_half_only() {
        let dir = tempfile::tempdir().unwrap();
        let ((), logs) = crate::test_support::formatted_logs_while(
            super::super::TEST_KEY_DIR.scope(dir.path().to_owned(), prepare_admin_key()),
        )
        .await;

        let key = read_key_at(&dir.path().join(ADMIN_KEY_FILE))
            .await
            .unwrap()
            .unwrap();
        assert!(logs.contains("admin SSH key ready"), "{logs}");
        assert!(logs.contains(&fingerprint(key.public_key())), "{logs}");
        assert!(
            logs.contains(&admin_authorized_line(&key).unwrap()),
            "{logs}"
        );
        assert!(!logs.contains("PRIVATE KEY"), "{logs}");
    }

    #[tokio::test]
    async fn an_admin_key_that_cannot_be_prepared_is_only_warned_about() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(ADMIN_KEY_FILE), b"not a key")
            .await
            .unwrap();

        let ((), logs) = crate::test_support::formatted_logs_while(
            super::super::TEST_KEY_DIR.scope(dir.path().to_owned(), prepare_admin_key()),
        )
        .await;

        assert!(logs.contains("WARN"), "{logs}");
        assert!(
            logs.contains("failed to prepare the admin SSH key"),
            "{logs}"
        );
        assert!(!logs.contains("admin SSH key ready"), "{logs}");
    }

    #[test]
    fn a_fingerprint_is_a_sha256_one() {
        let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();
        assert!(fingerprint(key.public_key()).starts_with("SHA256:"));
    }
}
