// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    io::SeekFrom,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use russh::{
    client,
    keys::{PrivateKey, PublicKey, PublicKeyOrCertificate, key::PrivateKeyWithHashAlg},
};
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError, fs::File},
    protocol::{FileAttributes, OpenFlags, StatusCode},
};
use serde::{Deserialize, Serialize};
use shared::{
    borg::{CommandLine, version::BorgVersion},
    responses::DeployStep,
    ssh_host_keys::SshHostKeyScan,
};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tracing::{info, warn};

use self::agent_unit::AgentUnit;
pub use self::agent_unit::ServerUrl;

/// Errors that can occur while connecting to, authenticating with, or
/// running commands on a remote host over SSH/SFTP.
#[derive(Debug, thiserror::Error)]
pub enum SshError {
    /// Establishing the SSH connection itself failed (DNS, TCP, protocol negotiation, etc.).
    #[error("SSH connection failed: {0}")]
    Connection(String),
    /// The remote host rejected our credentials (password or public key).
    #[error("SSH authentication failed: {0}")]
    Auth(String),
    /// An SFTP subsystem operation (open, read, write, create directory) failed.
    #[error("SFTP error: {0}")]
    Sftp(String),
    /// Running a remote shell command failed or the channel could not be opened.
    #[error("command execution failed: {0}")]
    Exec(String),
    /// The server's own SSH public key was not found at the expected path.
    #[error("server public key not found at {0}")]
    PublicKeyNotFound(PathBuf),
    /// A local I/O error occurred while preparing or reading data for the SSH operation.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    /// The host is not pinned, or presents another key than the pinned one,
    /// so the server did not log in. Carries the key it presents, for an
    /// admin to confirm and pin.
    #[error("{}", host_keys::refusal_message(.0))]
    HostKey(Box<SshHostKeyScan>),
    /// The deploy may not set the server URL it was asked for, or has none
    /// to set.
    #[error("{0}")]
    ServerUrl(String),
}

impl SshError {
    /// `on_error`'s answer for this error, unless the host key is why the
    /// connection failed: that refusal is returned instead, so the caller
    /// can answer 409 and let an admin confirm the key.
    ///
    /// # Errors
    ///
    /// Returns the scan of the refused host for [`SshError::HostKey`].
    pub fn unless_refused<T>(
        self,
        on_error: impl FnOnce(String) -> T,
    ) -> Result<T, Box<SshHostKeyScan>> {
        match self {
            Self::HostKey(scan) => Err(scan),
            other => Ok(on_error(other.to_string())),
        }
    }
}

/// Request payload for testing SSH connectivity and borg availability on a candidate host.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct TestConnectionRequest {
    /// Hostname or IP address of the remote machine to test.
    pub ssh_host: String,
    /// SSH user to authenticate as; defaults to `borg`.
    #[serde(default = "default_ssh_user")]
    pub ssh_user: String,
    /// SSH port to connect to; defaults to 22 when unset.
    pub ssh_port: Option<u16>,
    /// The hosting service, whose borg binary the probe asks for. Left out,
    /// the API uses the provider of the host if it is registered, and plain
    /// `borg` otherwise.
    #[serde(default)]
    pub provider: Option<shared::provider::HostProvider>,
}

/// The command that asks the remote side which borg it runs: the provider's
/// binary where it names one (rsync.net's `borg14`, say), plain `borg`
/// otherwise.
fn borg_version_command(provider: Option<shared::provider::HostProvider>) -> String {
    let executable = shared::provider::remote_executable(
        provider.and_then(|provider| provider.defaults().remote_borg),
    );
    format!("{executable} --version")
}

/// Result of a [`test_connection`] probe against a remote host.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TestConnectionResponse {
    /// Whether the SSH connection and authentication succeeded.
    pub ssh_ok: bool,
    /// Whether the `borg` binary was found and runnable on the remote host.
    pub borg_installed: bool,
    /// Version string reported by `borg --version`, if borg was found.
    pub borg_version: Option<String>,
    /// Human-readable error message, present when the connection or the borg check failed, or
    /// when the borg found there cannot serve repositories to Assimilate.
    pub error: Option<String>,
}

/// Request payload for deploying the server's SSH public key to a remote host's
/// `authorized_keys`, authenticating with a password for the initial connection.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct DeployKeyRequest {
    /// Hostname or IP address of the remote machine to deploy the key to.
    pub ssh_host: String,
    /// SSH user to authenticate as; defaults to `borg`.
    #[serde(default = "default_ssh_user")]
    pub ssh_user: String,
    /// SSH port to connect to; defaults to 22 when unset.
    pub ssh_port: Option<u16>,
    /// Password used for the initial password-authenticated connection.
    pub password: String,
    /// Whether to deploy the key via SFTP (default) rather than a raw shell command.
    #[serde(default = "default_use_sftp")]
    pub use_sftp: bool,
}

shared::redacted_debug!(struct DeployKeyRequest {
    ssh_host,
    ssh_user,
    ssh_port,
    password: _,
    use_sftp,
});

fn default_ssh_user() -> String {
    "borg".to_string()
}

fn default_use_sftp() -> bool {
    true
}

/// Result of a [`deploy_key`] attempt.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeployKeyResponse {
    /// Whether the key ended up authorized on the remote host (either just now or already).
    pub success: bool,
    /// Whether the key was already present in `authorized_keys` before this call.
    pub already_deployed: bool,
    /// Human-readable error message, present when deployment or verification failed.
    pub error: Option<String>,
}

/// Plain host key offered by the server; host certificates are not supported
/// because host keys are pinned by their OpenSSH public key.
pub(crate) fn plain_host_key(offered: &PublicKeyOrCertificate) -> Option<&PublicKey> {
    match offered {
        PublicKeyOrCertificate::PublicKey { key, .. } => Some(key),
        PublicKeyOrCertificate::Certificate(_) => None,
    }
}

pub(crate) struct SshClientHandler {
    pub expected_host_key: Option<String>,
}

/// Whether the host key `offered` is the pinned `expected` one; any key is
/// accepted while none is pinned. `connection` names the kind of connection in
/// the error logged for a key that is refused.
pub(crate) fn host_key_accepted(
    expected: Option<&str>,
    offered: &PublicKeyOrCertificate,
    connection: &str,
) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    let Some(key) = plain_host_key(offered) else {
        tracing::error!("{connection} host certificates are not supported");
        return false;
    };
    let actual = key.to_openssh().unwrap_or_default();
    if actual.trim() == expected.trim() {
        true
    } else {
        tracing::error!("{connection} host key mismatch: expected {expected}, got {actual}");
        false
    }
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> {
        std::future::ready(Ok(host_key_accepted(
            self.expected_host_key.as_deref(),
            server_public_key,
            "SSH",
        )))
    }
}

struct HostKeyCaptureHandler {
    host_key: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostKeyCaptureHandler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> {
        let offered = plain_host_key(server_public_key).and_then(|key| key.to_openssh().ok());
        if let Ok(mut host_key) = self.host_key.lock() {
            *host_key = offered;
        }
        std::future::ready(Ok(true))
    }
}

fn ssh_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(30)),
        ..client::Config::default()
    })
}

/// # Errors
///
/// Returns [`SshError::Connection`] if the operation fails.
pub async fn scan_host_key(host: &str, port: u16) -> Result<String, SshError> {
    let host_key = Arc::new(Mutex::new(None));
    let handler = HostKeyCaptureHandler {
        host_key: Arc::clone(&host_key),
    };
    let session = client::connect(ssh_config(), (host, port), handler)
        .await
        .map_err(|e| SshError::Connection(format!("{host}:{port}: {e}")))?;
    drop(session);

    host_key
        .lock()
        .map_err(|_| SshError::Connection("SSH host key capture lock poisoned".to_owned()))?
        .clone()
        .ok_or_else(|| SshError::Connection(format!("{host}:{port}: no SSH host key received")))
}

/// Directory where per-repository pinned SSH `known_hosts` files are written,
/// so server-side borg invocations can pin against a repo's accepted host key
/// the same way the agent does, instead of relying on the process's own
/// default `~/.ssh/known_hosts`. Lives alongside the server's own SSH keypair
/// (`SSH_KEY_DIR`) rather than the shared OS temp dir: both hold SSH material
/// that shouldn't sit under a predictable name in a directory other
/// principals on the host/container can read or write.
fn pinned_known_hosts_dir() -> PathBuf {
    #[cfg(test)]
    if TEST_KEY_DIR.try_with(|_| ()).is_err() && std::env::var_os("SSH_KEY_DIR").is_none() {
        return test_known_hosts_dir();
    }
    ssh_key_dir().join("known-hosts")
}

/// Where the tests that name no key directory pin host keys: a server that
/// cannot write a pinned key refuses to connect, and whoever runs the tests
/// may not be allowed to write to the container's default directory.
#[cfg(test)]
fn test_known_hosts_dir() -> PathBuf {
    static DIR: std::sync::LazyLock<tempfile::TempDir> =
        std::sync::LazyLock::new(|| tempfile::tempdir().unwrap());
    DIR.path().join("known-hosts")
}

/// Path of the pinned `known_hosts` file for `repo_id`, without writing it.
fn pinned_known_hosts_path(repo_id: i64) -> PathBuf {
    pinned_known_hosts_dir().join(pinned_known_hosts_name(repo_id))
}

fn pinned_known_hosts_name(repo_id: i64) -> String {
    format!("repo-{repo_id}")
}

/// The file name of the certificate the server's borg uses for `repo_id`.
pub(crate) fn repo_certificate_name(repo_id: i64) -> String {
    format!("repo-{repo_id}-cert.pub")
}

/// Creates [`pinned_known_hosts_dir`] and hardens its permissions, skipping
/// the `create_dir_all`/`set_permissions` syscalls when they were already
/// done for this exact path. `write_pinned_known_hosts` is reachable from
/// many concurrent, unserialized request paths, and the directory doesn't
/// change once set, so re-running setup on every single call is pure
/// overhead in the common case - but the cache key is the resolved path
/// itself, not just a bare "ready" flag, so a call that ever sees a
/// different `SSH_KEY_DIR` (only possible in tests today, via
/// `unsafe { std::env::set_var(...) }`) still gets its own directory
/// created instead of silently reusing another path's readiness. A failed
/// attempt is not cached, so a transient error (e.g. disk full) doesn't
/// wedge every future write.
async fn ensure_pinned_known_hosts_dir() -> Result<PathBuf, SshError> {
    static LAST_READY: tokio::sync::Mutex<Option<PathBuf>> = tokio::sync::Mutex::const_new(None);
    let dir = pinned_known_hosts_dir();

    let mut last_ready = LAST_READY.lock().await;
    if last_ready.as_deref() != Some(dir.as_path()) {
        tokio::fs::create_dir_all(&dir).await?;
        #[cfg(unix)]
        set_permissions(&dir, 0o700).await?;
        *last_ready = Some(dir.clone());
    }

    Ok(dir)
}

/// Writes (or refreshes) the pinned `known_hosts` entry for `repo_id`, so
/// borg's SSH transport can be pointed at a stable, repository-scoped file via
/// [`shared::ssh::borg_rsh_with_known_hosts`]. The file lives at a stable path
/// (keyed by `repo_id`, not a temp file that gets deleted), so it stays valid
/// across background tasks that reuse the same `BORG_RSH` value after the
/// call that wrote it has already returned.
///
/// `get_repo_env`/`borg_env_for_repo` is reachable from many concurrent,
/// unserialized request paths for the same repository (diff, search, export,
/// restore, keys, archive indexing, ...), so this writes through a per-call
/// temp file and renames it into place (atomic on the same filesystem)
/// instead of truncating the target path directly - a borg subprocess
/// reading this file mid-write would otherwise risk seeing a truncated/empty
/// `known_hosts`, which `StrictHostKeyChecking=yes` treats as an unknown
/// host and refuses to connect to.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the directory or file cannot be written.
pub async fn write_pinned_known_hosts(
    repo_id: i64,
    host: &str,
    port: u16,
    host_key: &str,
) -> Result<PathBuf, SshError> {
    let content = format!("{} {host_key}\n", shared::ssh::known_hosts_host(host, port));
    write_repo_file(&pinned_known_hosts_name(repo_id), &content).await
}

/// Writes `content` to the file `name` next to the pinned `known_hosts`
/// files, private to the server and in one step, and returns where.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the directory or file cannot be written.
pub(crate) async fn write_repo_file(name: &str, content: &str) -> Result<PathBuf, SshError> {
    let dir = ensure_pinned_known_hosts_dir().await?;
    let path = dir.join(name);
    let tmp_path = dir.join(format!(
        "{name}.tmp-{}",
        crate::api::helpers::generate_random_hex(8)
    ));

    tokio::fs::write(&tmp_path, content).await?;
    #[cfg(unix)]
    set_permissions(&tmp_path, 0o600).await?;
    tokio::fs::rename(&tmp_path, &path).await?;

    Ok(path)
}

#[cfg(unix)]
async fn set_permissions(path: &std::path::Path, mode: u32) -> Result<(), SshError> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .await
        .map_err(SshError::from)
}

/// Removes the pinned `known_hosts` file and the certificate for `repo_id`, if
/// one was ever written. Best-effort: a missing file is not an error, and any other
/// failure is only logged, not propagated - this runs as part of repository
/// deletion, where leaving a stale pinned-key file behind is a minor
/// disk-space leak, not a reason to fail the deletion itself.
pub async fn remove_pinned_known_hosts(repo_id: i64) {
    remove_repo_file(&pinned_known_hosts_path(repo_id)).await;
    remove_repo_file(&pinned_known_hosts_dir().join(repo_certificate_name(repo_id))).await;
}

/// Removes the file at `path`; a missing one is fine, any other failure is
/// logged.
pub(crate) async fn remove_repo_file(path: &std::path::Path) {
    if let Err(e) = tokio::fs::remove_file(path).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!(
            error = %e,
            path = %path.display(),
            "failed to remove a repository's SSH file"
        );
    }
}

#[cfg(test)]
tokio::task_local! {
    /// Where a test keeps the server's keys, for the task running it. Unlike
    /// `SSH_KEY_DIR`, which is the whole process's, it cannot race with
    /// another test.
    pub(crate) static TEST_KEY_DIR: PathBuf;
}

/// `future` with the keys of the test that is running, for work it hands to
/// another task.
#[cfg(test)]
pub(crate) fn with_the_same_test_keys<F: Future>(
    future: F,
) -> futures_util::future::Either<F, tokio::task::futures::TaskLocalFuture<PathBuf, F>> {
    match TEST_KEY_DIR.try_with(PathBuf::clone) {
        Ok(dir) => futures_util::future::Either::Right(TEST_KEY_DIR.scope(dir, future)),
        Err(_) => futures_util::future::Either::Left(future),
    }
}

/// Directory holding the server's own SSH keypair (`id_ed25519`/`id_ed25519.pub`).
pub(crate) fn ssh_key_dir() -> PathBuf {
    #[cfg(test)]
    if let Ok(dir) = TEST_KEY_DIR.try_with(PathBuf::clone) {
        return dir;
    }
    PathBuf::from(std::env::var("SSH_KEY_DIR").unwrap_or_else(|_| "/ssh-keys".to_string()))
}

/// Which of the server's SSH keys a connection uses.
///
/// The backup key is the one the agents borrow through the SSH agent relay;
/// once a login is append-only the repository host restricts it to
/// `borg serve --append-only`. The maintenance key never leaves the server and
/// keeps full access, so only the server can delete from such a repository.
/// The admin key never leaves the server either: it is the one agent hosts
/// authorise for the server's own logins there, so an agent holding the backup
/// key cannot use it to log in to another agent's host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRole {
    /// The key the agents use.
    Backup,
    /// The key only the server uses, for append-only repository hosts.
    Maintenance,
    /// The key only the server uses, for agent hosts.
    Admin,
}

/// # Errors
///
/// Returns [`SshError::PublicKeyNotFound`] if the operation fails.
pub async fn read_server_public_key() -> Result<String, SshError> {
    let pub_key_path = ssh_key_dir().join("id_ed25519.pub");

    tokio::fs::read_to_string(&pub_key_path)
        .await
        .map(|s| s.trim().to_string())
        .map_err(|_| SshError::PublicKeyNotFound(pub_key_path))
}

/// # Errors
///
/// Returns an error if:
/// - [`SshError::PublicKeyNotFound`]: the operation fails
/// - [`SshError::Auth`]: SSH authentication fails
pub async fn load_server_private_key() -> Result<PrivateKey, SshError> {
    load_private_key(KeyRole::Backup).await
}

/// # Errors
///
/// Returns [`SshError::PublicKeyNotFound`] if the key does not exist yet, and
/// [`SshError::Auth`] if it cannot be decoded.
pub async fn load_private_key(role: KeyRole) -> Result<PrivateKey, SshError> {
    let key_path = match role {
        KeyRole::Backup => ssh_key_dir().join("id_ed25519"),
        KeyRole::Maintenance => keys::maintenance_key_path(),
        KeyRole::Admin => {
            keys::ensure_admin_key().await?;
            keys::admin_key_path()
        }
    };

    let key_data = tokio::fs::read_to_string(&key_path)
        .await
        .map_err(|_| SshError::PublicKeyNotFound(key_path.clone()))?;

    russh::keys::decode_secret_key(&key_data, None).map_err(|e| {
        SshError::Auth(format!(
            "failed to decode private key at {}: {e}",
            key_path.display()
        ))
    })
}

/// The logins (lowercase host, user) whose repository host restricts the
/// server's own key to `borg serve --append-only`. Everything the server does
/// over SSH on such a login besides borg - browsing folders, a shell command,
/// a shutdown - has to use the maintenance key instead, so
/// [`connect_with_key`] consults this.
static APPEND_ONLY_LOGINS: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashSet<(String, String)>>,
> = std::sync::LazyLock::new(Default::default);

/// The key a login is locked and recorded under: host names compare without
/// case, user names exactly.
pub(crate) fn login_key(host: &str, user: &str) -> (String, String) {
    (host.to_lowercase(), user.to_owned())
}

/// Records whether the login is append-only, for [`connect_with_key`].
pub fn set_login_append_only(host: &str, user: &str, append_only: bool) {
    let mut logins = APPEND_ONLY_LOGINS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if append_only {
        logins.insert(login_key(host, user));
    } else {
        logins.remove(&login_key(host, user));
    }
}

/// Replaces the set of append-only logins, as loaded at startup.
pub fn replace_append_only_logins(logins: impl IntoIterator<Item = (String, String)>) {
    let mut current = APPEND_ONLY_LOGINS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *current = logins
        .into_iter()
        .map(|(host, user)| login_key(&host, &user))
        .collect();
}

/// One lock per login, so that turning append-only on or off, reapplying it
/// and letting a new repository in never rewrite the same `authorized_keys`
/// at once.
///
/// Entries are never removed: the map holds one small mutex per distinct login
/// ever locked, which is bounded by the logins the server has managed. It is
/// kept apart from [`crate::repo_lock::RepoLock`] because a login is not a
/// repository, and the locks it serialises are short, so they need none of
/// that lock's long-wait diagnostics or its admin reset.
static LOGIN_LOCKS: std::sync::LazyLock<std::sync::Mutex<LoginLocks>> =
    std::sync::LazyLock::new(Default::default);

type LoginLocks =
    std::collections::HashMap<(String, String), std::sync::Arc<tokio::sync::Mutex<()>>>;

/// Waits for, then holds, the lock of the login `user` on `host`.
pub async fn lock_login(host: &str, user: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = std::sync::Arc::clone(
        LOGIN_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(login_key(host, user))
            .or_default(),
    );
    lock.lock_owned().await
}

/// The key the server uses to log in as `user` on `host`.
#[must_use]
pub fn key_role_for(host: &str, user: &str) -> KeyRole {
    let logins = APPEND_ONLY_LOGINS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if logins.contains(&login_key(host, user)) {
        KeyRole::Maintenance
    } else {
        KeyRole::Backup
    }
}

/// Connects to `host` the way the server does for everything but borg: with
/// the maintenance key where the login is append-only, otherwise with the
/// server's own key.
pub(crate) async fn connect_with_key(
    host: &str,
    user: &str,
    port: u16,
    expected_host_key: Option<String>,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    connect_as(
        key_role_for(host, user),
        host,
        user,
        port,
        expected_host_key,
    )
    .await
}

/// Opens an SSH connection to `host`, not authenticated yet, accepting only
/// a pinned host key: `expected_host_key` where the caller has one (a
/// repository host's own), otherwise the one pinned for the host and port
/// ([`host_keys`]). A host with neither, or one that presents another key
/// than the pinned one there, is refused with [`SshError::HostKey`] before
/// anything is sent to it.
pub(crate) async fn open_session(
    host: &str,
    port: u16,
    expected_host_key: Option<String>,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    if let Some(expected) = expected_host_key {
        return connect_expecting(host, port, expected)
            .await
            .map_err(|e| SshError::Connection(format!("{host}:{port}: {e}")));
    }
    let Some(pinned) = host_keys::pinned(host, port) else {
        return Err(host_keys::refusal(host, port).await);
    };
    match connect_expecting(host, port, pinned).await {
        Ok(session) => Ok(session),
        Err(russh::Error::UnknownKey) => Err(host_keys::refusal(host, port).await),
        Err(e) => Err(SshError::Connection(format!("{host}:{port}: {e}"))),
    }
}

async fn connect_expecting(
    host: &str,
    port: u16,
    expected: String,
) -> Result<client::Handle<SshClientHandler>, russh::Error> {
    let handler = SshClientHandler {
        expected_host_key: Some(expected),
    };
    client::connect(ssh_config(), (host, port), handler).await
}

/// Connects and authenticates with the server's key for `role`.
pub(crate) async fn connect_as(
    role: KeyRole,
    host: &str,
    user: &str,
    port: u16,
    expected_host_key: Option<String>,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    let mut session = open_session(host, port, expected_host_key).await?;
    let key = load_private_key(role).await?;
    let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), None);

    let auth_result = session
        .authenticate_publickey(user, key_with_alg)
        .await
        .map_err(|e| SshError::Auth(e.to_string()))?;

    if !auth_result.success() {
        return Err(SshError::Auth(
            "public key authentication rejected".to_string(),
        ));
    }

    Ok(session)
}

pub(crate) async fn connect_with_password_pinned(
    host: &str,
    user: &str,
    port: u16,
    password: &str,
    expected_host_key: Option<String>,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    let mut session = open_session(host, port, expected_host_key).await?;
    let auth_result = session
        .authenticate_password(user, password)
        .await
        .map_err(|e| SshError::Auth(e.to_string()))?;

    if !auth_result.success() {
        return Err(SshError::Auth("password authentication failed".to_string()));
    }

    Ok(session)
}

/// [`connect_with_password_pinned`] against the key pinned for the host and
/// port: deploying a key or the agent, or reading a file. The password is
/// only sent once the host has presented that key.
async fn connect_with_password(
    host: &str,
    user: &str,
    port: u16,
    password: &str,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    connect_with_password_pinned(host, user, port, password, None).await
}

/// Logs in to `host` as `user` with the server's key and opens an SFTP
/// session; the login handle is returned with it, since dropping it closes
/// the connection.
async fn sftp_with_key(
    host: &str,
    user: &str,
    port: u16,
) -> Result<(client::Handle<SshClientHandler>, SftpSession), SshError> {
    let session = connect_with_key(host, user, port, None).await?;
    let sftp = open_sftp(&session).await?;
    Ok((session, sftp))
}

pub(crate) async fn open_sftp(
    session: &client::Handle<SshClientHandler>,
) -> Result<SftpSession, SshError> {
    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| SshError::Sftp(format!("failed to open channel: {e}")))?;

    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| SshError::Sftp(format!("failed to request sftp subsystem: {e}")))?;

    SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| SshError::Sftp(format!("failed to init sftp session: {e}")))
}

pub(crate) async fn exec_command(
    session: &client::Handle<SshClientHandler>,
    command: &str,
) -> Result<(u32, String, String), SshError> {
    exec_command_with_input(session, command, None).await
}

/// [`exec_command`], writing `input` to the command's standard input first.
/// A secret travels this way: the remote command line can be read by every
/// user on that host.
async fn exec_command_with_input(
    session: &client::Handle<SshClientHandler>,
    command: &str,
    input: Option<&[u8]>,
) -> Result<(u32, String, String), SshError> {
    let (exit_status, stdout, stderr) = exec_to_end(session, command, input).await?;
    Ok((exit_status.unwrap_or(0), stdout, stderr))
}

/// How often [`exec_until_done`] asks whether the host is still there.
const PING_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(10)
};

/// How long the host may take to answer that.
const PING_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(30)
};

/// Runs a command that may take hours without printing anything, and waits
/// for its end however long that is, as long as the host answers. Returns the
/// exit status and what the command wrote to standard error.
///
/// # Errors
///
/// Returns [`SshError::Exec`] if the host stops answering, or the connection
/// ends before the host reported how the command went.
pub(crate) async fn exec_until_done(
    session: &client::Handle<SshClientHandler>,
    command: &str,
) -> Result<(u32, String), SshError> {
    let done = exec_to_end(session, command, None);
    tokio::pin!(done);
    let (status, _stdout, stderr) = loop {
        match tokio::time::timeout(PING_INTERVAL, &mut done).await {
            Ok(ended) => break ended?,
            // The answer also keeps the session from being closed as inactive.
            Err(_) => tokio::time::timeout(PING_TIMEOUT, session.send_ping())
                .await
                .map_err(|_| SshError::Exec("the host stopped answering".to_owned()))?
                .map_err(|e| SshError::Exec(format!("the connection ended: {e}")))?,
        }
    };
    let status = status.ok_or_else(|| {
        SshError::Exec("the connection ended before the host said how the command went".to_owned())
    })?;
    Ok((status, stderr))
}

/// [`exec_command_with_input`], with `None` as the exit status of a command
/// whose connection ended before the host reported one.
async fn exec_to_end(
    session: &client::Handle<SshClientHandler>,
    command: &str,
    input: Option<&[u8]>,
) -> Result<(Option<u32>, String, String), SshError> {
    let mut channel = session
        .channel_open_session()
        .await
        .map_err(|e| SshError::Exec(format!("failed to open channel: {e}")))?;

    channel
        .exec(true, command)
        .await
        .map_err(|e| SshError::Exec(format!("failed to exec command: {e}")))?;
    if let Some(input) = input {
        channel
            .data(input)
            .await
            .map_err(|e| SshError::Exec(format!("failed to write command input: {e}")))?;
        channel
            .eof()
            .await
            .map_err(|e| SshError::Exec(format!("failed to close command input: {e}")))?;
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;

    loop {
        let Some(msg) = channel.wait().await else {
            break;
        };
        match msg {
            russh::ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            russh::ChannelMsg::ExtendedData { data, ext: 1 } => {
                stderr.extend_from_slice(&data);
            }
            russh::ChannelMsg::ExitStatus { exit_status: code } => exit_status = Some(code),
            _ => {}
        }
    }

    Ok((
        exit_status,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    ))
}

/// Connect to a candidate host via SSH and check whether its `borg` (the
/// provider's binary, if it has one) is installed, reporting connectivity and
/// borg availability without mutating remote state.
///
/// # Errors
///
/// Returns the host's scan when its key is not pinned or changed.
pub async fn test_connection(
    req: &TestConnectionRequest,
) -> Result<TestConnectionResponse, Box<SshHostKeyScan>> {
    let port = req.ssh_port.unwrap_or(22);

    let session = match connect_with_key(&req.ssh_host, &req.ssh_user, port, None).await {
        Ok(s) => s,
        Err(e) => {
            return e.unless_refused(|error| TestConnectionResponse {
                ssh_ok: false,
                borg_installed: false,
                borg_version: None,
                error: Some(error),
            });
        }
    };

    let command = borg_version_command(req.provider);
    let (exit_code, stdout, _stderr) = match exec_command(&session, &command).await {
        Ok(result) => result,
        Err(e) => {
            return Ok(TestConnectionResponse {
                ssh_ok: true,
                borg_installed: false,
                borg_version: None,
                error: Some(format!("SSH ok, but failed to check borg: {e}")),
            });
        }
    };

    let answer = borg_answer(exit_code, &stdout);
    info!(host = %req.ssh_host, version = ?answer.borg_version, "connection test: borg checked");
    Ok(answer)
}

/// What a reachable host's answer to `borg --version` says about its borg.
fn borg_answer(exit_code: u32, stdout: &str) -> TestConnectionResponse {
    let version = (exit_code == 0).then(|| stdout.trim().to_owned());
    TestConnectionResponse {
        ssh_ok: true,
        borg_installed: version.is_some(),
        error: version
            .as_deref()
            .and_then(BorgVersion::from_output)
            .filter(|version| CommandLine::try_from(version).is_err())
            .map(|version| {
                format!(
                    "borg {version} on this host cannot serve repositories to borg 1.x, which \
                     Assimilate needs: install borg 1.4 there"
                )
            }),
        borg_version: version,
    }
}

/// Which of the server's keys a "Deploy SSH key" installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeployedKey {
    /// The key the agents borrow, for a repository host.
    Repository,
    /// The admin key, for an agent host.
    Admin,
}

impl DeployedKey {
    /// The `authorized_keys` line that installs the key.
    async fn public_line(self) -> Result<String, SshError> {
        match self {
            Self::Repository => read_server_public_key().await,
            Self::Admin => keys::admin_authorized_line(&keys::ensure_admin_key().await?),
        }
    }

    /// Logs in with the key, and nothing else: the admin key's fallback to
    /// the backup key would report a host that lacks the admin key as having
    /// it.
    async fn log_in(self, host: &str, user: &str, port: u16) -> Result<(), SshError> {
        match self {
            Self::Repository => connect_with_key(host, user, port, None).await.map(drop),
            Self::Admin => connect_as(KeyRole::Admin, host, user, port, None)
                .await
                .map(drop),
        }
    }
}

/// Deploy the server's SSH public key (the one the agents borrow) to a
/// repository host's `authorized_keys`, authenticating with the supplied
/// password, then verify the key works.
///
/// # Errors
///
/// Returns the host's scan when its key is not pinned or changed: the
/// password is never sent to such a host.
pub async fn deploy_key(req: &DeployKeyRequest) -> Result<DeployKeyResponse, Box<SshHostKeyScan>> {
    deploy(req, DeployedKey::Repository).await
}

/// Deploy the server's admin key to an agent host's `authorized_keys`,
/// authenticating with the supplied password, then verify the key works. The
/// admin key is what the server logs in to agent hosts with; it is never in
/// the SSH agent the relay offers to agents.
///
/// # Errors
///
/// Returns the host's scan when its key is not pinned or changed: the
/// password is never sent to such a host.
pub async fn deploy_admin_key(
    req: &DeployKeyRequest,
) -> Result<DeployKeyResponse, Box<SshHostKeyScan>> {
    deploy(req, DeployedKey::Admin).await
}

fn deploy_failed(error: String) -> DeployKeyResponse {
    DeployKeyResponse {
        success: false,
        already_deployed: false,
        error: Some(error),
    }
}

async fn deploy(
    req: &DeployKeyRequest,
    key: DeployedKey,
) -> Result<DeployKeyResponse, Box<SshHostKeyScan>> {
    let port = req.ssh_port.unwrap_or(22);

    match key.log_in(&req.ssh_host, &req.ssh_user, port).await {
        Ok(()) => {
            info!(host = %req.ssh_host, ?key, "key already deployed");
            return Ok(DeployKeyResponse {
                success: true,
                already_deployed: true,
                error: None,
            });
        }
        Err(SshError::HostKey(scan)) => return Err(scan),
        Err(_) => {}
    }

    let our_key = match key.public_line().await {
        Ok(k) => k,
        Err(e) => return Ok(deploy_failed(e.to_string())),
    };

    let session =
        match connect_with_password(&req.ssh_host, &req.ssh_user, port, &req.password).await {
            Ok(s) => s,
            Err(e) => return e.unless_refused(deploy_failed),
        };

    let deploy_result = if req.use_sftp {
        deploy_key_sftp(&session, &our_key).await
    } else {
        deploy_key_shell(&session, &our_key).await
    };

    if let Err(e) = deploy_result {
        return Ok(deploy_failed(e.to_string()));
    }

    Ok(match key.log_in(&req.ssh_host, &req.ssh_user, port).await {
        Ok(()) => {
            info!(host = %req.ssh_host, ?key, "key deployed and verified");
            DeployKeyResponse {
                success: true,
                already_deployed: false,
                error: None,
            }
        }
        Err(e) => {
            warn!(host = %req.ssh_host, error = %e, "key deployed but verification failed");
            deploy_failed(format!("key was uploaded but verification failed: {e}"))
        }
    })
}

async fn deploy_key_sftp(
    session: &client::Handle<SshClientHandler>,
    public_key: &str,
) -> Result<(), SshError> {
    let sftp = open_sftp(session).await?;

    if let Err(e) = sftp.create_dir(".ssh").await {
        tracing::debug!(error = %e, "sftp create_dir .ssh failed (may already exist)");
    }

    // Only a missing file is an empty one. Any other failure leaves the keys in
    // it unknown, so nothing is written.
    let existing = match sftp.read(".ssh/authorized_keys").await {
        Ok(data) => data,
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Vec::new()
        }
        Err(e) => {
            return Err(SshError::Sftp(format!(
                "failed to read authorized_keys: {e}"
            )));
        }
    };

    if String::from_utf8_lossy(&existing).contains(public_key) {
        return Ok(());
    }

    let separator = if existing.is_empty() || existing.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };

    // The key goes after what the file holds, which is never truncated: a
    // write that fails half way leaves the other keys as they were.
    let mut file = sftp
        .open_with_flags(
            ".ssh/authorized_keys",
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::APPEND,
        )
        .await
        .map_err(|e| SshError::Sftp(format!("failed to open authorized_keys: {e}")))?;
    let end = u64::try_from(existing.len())
        .map_err(|e| SshError::Sftp(format!("authorized_keys is too large: {e}")))?;
    file.seek(SeekFrom::Start(end))
        .await
        .map_err(|e| SshError::Sftp(format!("failed to open authorized_keys: {e}")))?;
    write_and_close(file, format!("{separator}{public_key}\n").as_bytes())
        .await
        .map_err(|e| SshError::Sftp(format!("failed to save authorized_keys: {e}")))
}

/// Why [`write_and_close`] could not save a file. Carries the host's answer,
/// never the bytes that were written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FileWriteError {
    /// The host refused or did not confirm a write, or could not sync the
    /// file to disk.
    #[error("writing failed: {0}")]
    Write(std::io::Error),
    /// The host could not close the file.
    #[error("closing failed: {0}")]
    Close(std::io::Error),
}

/// Writes `bytes` to `file` and closes it, waiting for the host to confirm
/// each step.
///
/// `write_all` only sends the writes: the host answers them later, so a write
/// it refuses is not seen until the file is flushed. Flushing waits for every
/// answer and, where the host offers it, syncs the file to disk; closing then
/// confirms the host kept it. A file that is merely dropped is closed without
/// waiting for any of that, and a failed write is lost.
pub(crate) async fn write_and_close(mut file: File, bytes: &[u8]) -> Result<(), FileWriteError> {
    file.write_all(bytes).await.map_err(FileWriteError::Write)?;
    file.flush().await.map_err(FileWriteError::Write)?;
    file.shutdown().await.map_err(FileWriteError::Close)
}

async fn deploy_key_shell(
    session: &client::Handle<SshClientHandler>,
    public_key: &str,
) -> Result<(), SshError> {
    let mut channel = session
        .channel_open_session()
        .await
        .map_err(|e| SshError::Exec(format!("failed to open channel: {e}")))?;

    channel
        .exec(true, "mkdir -p ~/.ssh && cat >> ~/.ssh/authorized_keys")
        .await
        .map_err(|e| SshError::Exec(format!("failed to exec: {e}")))?;

    channel
        .data(format!("{public_key}\n").as_bytes())
        .await
        .map_err(|e| SshError::Exec(format!("failed to send key data: {e}")))?;

    channel
        .eof()
        .await
        .map_err(|e| SshError::Exec(format!("failed to send eof: {e}")))?;

    loop {
        let Some(msg) = channel.wait().await else {
            break;
        };
        if let russh::ChannelMsg::ExitStatus { exit_status } = msg
            && exit_status != 0
        {
            return Err(SshError::Exec(format!(
                "shell deploy command exited with status {exit_status}"
            )));
        }
    }

    Ok(())
}

/// Request payload for listing the contents of a directory on a remote host over SFTP.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ListDirRequest {
    /// Hostname or IP address of the remote machine.
    pub ssh_host: String,
    /// SSH user to authenticate as; defaults to `borg`.
    #[serde(default = "default_ssh_user")]
    pub ssh_user: String,
    /// SSH port to connect to; defaults to 22 when unset.
    pub ssh_port: Option<u16>,
    /// Directory path to list on the remote host; empty means the filesystem root.
    pub path: String,
}

/// A single entry returned when listing a remote directory.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DirEntryInfo {
    /// File or directory name (without the parent path).
    pub name: String,
    /// Whether the entry is a directory rather than a regular file.
    pub is_dir: bool,
}

/// Result of a [`list_dir`] call.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ListDirResponse {
    /// Canonicalized path that was actually listed.
    pub path: String,
    /// Directory entries, sorted with directories first, then alphabetically.
    pub entries: Vec<DirEntryInfo>,
    /// Human-readable error message, present when the connection or listing failed.
    pub error: Option<String>,
}

/// List the contents of a directory on a remote host over SFTP, resolving `req.path`
/// to its canonical form and sorting directories before files.
///
/// # Errors
///
/// Returns the host's scan when its key is not pinned or changed.
pub async fn list_dir(req: &ListDirRequest) -> Result<ListDirResponse, Box<SshHostKeyScan>> {
    let port = req.ssh_port.unwrap_or(22);
    let path = if req.path.is_empty() { "/" } else { &req.path };
    let failed = |error: String| ListDirResponse {
        path: path.to_string(),
        entries: Vec::new(),
        error: Some(error),
    };

    let (_session, sftp) = match sftp_with_key(&req.ssh_host, &req.ssh_user, port).await {
        Ok(opened) => opened,
        Err(e) => return e.unless_refused(failed),
    };

    let canonical = sftp
        .canonicalize(path.to_string())
        .await
        .unwrap_or_else(|_| path.to_string());

    let read_dir = match sftp.read_dir(canonical.clone()).await {
        Ok(rd) => rd,
        Err(e) => {
            return Ok(ListDirResponse {
                path: canonical,
                entries: Vec::new(),
                error: Some(format!("failed to read directory: {e}")),
            });
        }
    };

    let mut entries: Vec<DirEntryInfo> = read_dir
        .map(|entry| DirEntryInfo {
            name: entry.file_name(),
            is_dir: entry.file_type().is_dir(),
        })
        .collect();

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));

    Ok(ListDirResponse {
        path: canonical,
        entries,
        error: None,
    })
}

/// Request payload for creating a directory on a remote host over SFTP.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MkdirRequest {
    /// Hostname or IP address of the remote machine.
    pub ssh_host: String,
    /// SSH user to authenticate as; defaults to `borg`.
    #[serde(default = "default_ssh_user")]
    pub ssh_user: String,
    /// SSH port to connect to; defaults to 22 when unset.
    pub ssh_port: Option<u16>,
    /// Directory path to create on the remote host; must not be empty.
    pub path: String,
}

/// Result of a [`mkdir`] call.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MkdirResponse {
    /// Whether the directory was created successfully.
    pub success: bool,
    /// Canonicalized path of the created directory, or the requested path on failure.
    pub path: String,
    /// Human-readable error message, present when the connection or creation failed.
    pub error: Option<String>,
}

/// Create a directory on a remote host over SFTP and return its canonical path.
///
/// # Errors
///
/// Returns the host's scan when its key is not pinned or changed.
pub async fn mkdir(req: &MkdirRequest) -> Result<MkdirResponse, Box<SshHostKeyScan>> {
    let port = req.ssh_port.unwrap_or(22);
    let path = &req.path;
    let failed = |error: String| MkdirResponse {
        success: false,
        path: path.clone(),
        error: Some(error),
    };
    if path.is_empty() {
        return Ok(failed("path must not be empty".to_string()));
    }

    let (_session, sftp) = match sftp_with_key(&req.ssh_host, &req.ssh_user, port).await {
        Ok(opened) => opened,
        Err(e) => return e.unless_refused(failed),
    };

    if let Err(e) = sftp.create_dir(path.clone()).await {
        return Ok(failed(format!("failed to create directory: {e}")));
    }

    let canonical = sftp
        .canonicalize(path.clone())
        .await
        .unwrap_or_else(|_| path.clone());

    Ok(MkdirResponse {
        success: true,
        path: canonical,
        error: None,
    })
}

/// Parameters for deploying (or upgrading) the agent binary and its systemd
/// unit on a remote host over SSH/SFTP.
pub struct DeployAgentParams<'a> {
    /// Hostname or IP address of the remote machine to deploy to.
    pub host: &'a str,
    /// SSH user to authenticate as on the remote machine.
    pub user: &'a str,
    /// SSH port to connect to.
    pub port: u16,
    /// Local directory containing the agent binaries to choose from by architecture.
    pub binary_dir: &'a std::path::Path,
    /// The URL the deployed agent should connect back to.
    pub server_url: &'a ServerUrl,
    /// Agent authentication token, installed in the root-only
    /// [`TOKEN_FILE_PATH`] the unit loads.
    pub token: &'a str,
    /// The server's agent channel key the deployed agent pins.
    pub server_key: &'a str,
    /// Password for the initial SSH connection; omit to log in with the admin key.
    pub password: Option<&'a str>,
    /// The hostname the agent is registered under, which the deployed agent
    /// reports as `BORG_HOSTNAME` instead of the host's own name.
    pub agent_hostname: &'a str,
}

/// What the deploy sets on the agent's unit, beside the token in
/// [`TOKEN_FILE_PATH`].
struct UnitEnvironment<'a> {
    server_url: &'a str,
    server_key: &'a str,
    agent_hostname: &'a str,
}

/// Where the agent's token is installed, readable by root only. The unit
/// loads it with `EnvironmentFile=` instead of holding the token itself:
/// `systemctl show` gives every user on the host a unit's `Environment=`
/// values, but only the path of an `EnvironmentFile=`.
const TOKEN_FILE_PATH: &str = "/etc/assimilate-agent.env";

fn default_unit_content(remote_path: &str, env: &UnitEnvironment<'_>) -> String {
    let server_url = unit_env::assignment("BORG_SERVER_URL", env.server_url);
    let server_key = unit_env::assignment("BORG_SERVER_KEY", env.server_key);
    let hostname = unit_env::assignment("BORG_HOSTNAME", env.agent_hostname);
    format!(
        "\
[Unit]
Description=Assimilate Backup Agent
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={remote_path}
Environment={server_url}
EnvironmentFile={TOKEN_FILE_PATH}
Environment={server_key}
Environment={hostname}
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
"
    )
}

/// What the agent reads from [`TOKEN_FILE_PATH`]. Tokens are hex, so the
/// value needs no quoting.
fn token_file_content(token: &str) -> String {
    format!("BORG_AGENT_TOKEN={token}\n")
}

/// Build a sudo command string from a base command, and whether sudo reads a
/// password. The password itself never goes in the command, which every user
/// on the remote host can read: [`sudo_input`] sends it on standard input. A
/// command run with a password reads its own input from `/dev/null`, so the
/// password line is never handed on if sudo did not need it.
fn build_sudo_cmd(command: &str, with_password: bool) -> String {
    if with_password {
        format!(
            "sudo -S -p '' sh -c {}",
            shell_escape(&format!("exec </dev/null; {command}"))
        )
    } else {
        format!("sudo sh -c {}", shell_escape(command))
    }
}

/// What sudo reads on standard input for `password`.
fn sudo_input(password: &str) -> Vec<u8> {
    format!("{password}\n").into_bytes()
}

async fn exec_sudo_command(
    session: &client::Handle<SshClientHandler>,
    command: &str,
    password: Option<&str>,
) -> Result<(u32, String, String), SshError> {
    let input = password.map(sudo_input);
    exec_command_with_input(
        session,
        &build_sudo_cmd(command, password.is_some()),
        input.as_deref(),
    )
    .await
}

/// Execute a command with sudo, or without it on a host where sudo cannot be
/// used: not installed, the user not in sudoers, or a password required that
/// was not given.
///
/// This ensures the deploy works for both root users (where sudo is unnecessary but harmless),
/// non-root users with passwordless sudo, and machines where sudo is not installed at all.
/// A command that sudo did run is never run again: its failure is the answer, and it may
/// already have changed the host.
async fn exec_with_sudo_fallback(
    session: &client::Handle<SshClientHandler>,
    command: &str,
    password: Option<&str>,
) -> Result<(u32, String, String), SshError> {
    let (exit_code, stdout, stderr) = exec_sudo_command(session, command, password).await?;
    if exit_code != 0 && !sudo_is_unavailable(session, password).await {
        return Ok((exit_code, stdout, stderr));
    }
    resolve_fallback(exit_code, stdout, stderr, || exec_command(session, command)).await
}

/// Whether sudo refuses to run even `true`. A failed command does not say by
/// itself whether sudo or the command failed: sudo passes the command's exit
/// status on, exits 1 for its own refusals as many commands do, and words them
/// in the host's language. A host that no longer answers counts as sudo
/// working, so the failure already at hand is what gets reported.
async fn sudo_is_unavailable(
    session: &client::Handle<SshClientHandler>,
    password: Option<&str>,
) -> bool {
    exec_sudo_command(session, "true", password)
        .await
        .is_ok_and(|(exit_code, _, _)| exit_code != 0)
}

/// If sudo could not run the command, run the same command without sudo.
///
/// When that fails as well, sudo's own error is added to the command's: the
/// reason is often that the command needed the rights sudo did not give.
async fn resolve_fallback<F, Fut>(
    exit_code: u32,
    stdout: String,
    stderr: String,
    fallback: F,
) -> Result<(u32, String, String), SshError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(u32, String, String), SshError>>,
{
    if exit_code == 0 {
        return Ok((exit_code, stdout, stderr));
    }
    let (fallback_code, fallback_stdout, fallback_stderr) = fallback().await?;
    if fallback_code == 0 {
        return Ok((fallback_code, fallback_stdout, fallback_stderr));
    }
    let explained = format!(
        "{} (run without sudo because sudo failed with exit {exit_code}: {})",
        fallback_stderr.trim(),
        stderr.trim()
    );
    Ok((fallback_code, fallback_stdout, explained))
}

/// Where the agent's systemd unit is installed.
const UNIT_PATH: &str = "/etc/systemd/system/assimilate-agent.service";

/// What a deploy uploads, named for the temporary file and for errors.
#[derive(Debug, Clone, Copy)]
enum Upload {
    /// The agent executable.
    Binary,
    /// The systemd unit.
    Unit,
    /// The file holding the agent's token.
    TokenFile,
    /// The updater's service unit.
    UpdaterService,
    /// The path unit that starts the updater.
    UpdaterPath,
}

impl Upload {
    const fn name(self) -> &'static str {
        match self {
            Self::Binary => "agent-binary",
            Self::Unit => "agent-unit",
            Self::TokenFile => "agent-token",
            Self::UpdaterService => "updater-service",
            Self::UpdaterPath => "updater-path",
        }
    }
}

/// Uploads `content` to a new temporary file on the remote host that only
/// the SSH user can read, and returns its path. The token file holds the
/// agent's token, so it is never written through a command line. The name is random
/// and the file must not exist yet, so nothing planted in `/tmp` is reused.
async fn upload_private(
    sftp: &SftpSession,
    upload: Upload,
    content: &[u8],
) -> Result<String, SshError> {
    let path = format!("/tmp/assimilate-{}-{}", upload.name(), uuid::Uuid::new_v4());
    let failed = |e| SshError::Sftp(format!("failed to upload the {}: {e}", upload.name()));
    let file = sftp
        .open_with_flags_and_attributes(
            path.clone(),
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            FileAttributes {
                permissions: Some(0o600),
                ..FileAttributes::empty()
            },
        )
        .await
        .map_err(|e| failed(e.to_string()))?;
    write_and_close(file, content)
        .await
        .map_err(|e| failed(e.to_string()))?;
    Ok(path)
}

/// Installs the file uploaded to `uploaded` at `destination`, owned by root
/// with `mode`, and removes the upload either way. Systemd runs the agent as
/// root, so neither its binary nor its unit may be writable by anyone else.
fn install_cmd(uploaded: &str, destination: &str, mode: &str) -> String {
    let uploaded = shell_escape(uploaded);
    format!(
        "install -m {mode} -o root -g root {uploaded} {}; status=$?; rm -f {uploaded}; exit \
         $status",
        shell_escape(destination)
    )
}

pub(crate) fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Sets the server URL and key in a custom unit, and has it load the token
/// from [`TOKEN_FILE_PATH`] instead of holding it: a token left in the unit,
/// such as one read back as `[REDACTED]` from an agent deployed before, is
/// removed.
fn inject_env_vars(content: &str, env: &UnitEnvironment<'_>) -> String {
    let result = replace_or_insert_environment(content, "BORG_SERVER_URL", env.server_url);
    let result = replace_or_insert_environment(&result, "BORG_SERVER_KEY", env.server_key);
    let result = replace_or_insert_environment(&result, "BORG_HOSTNAME", env.agent_hostname);
    let result = rewrite_agent_token(&result, None);
    let loads_token_file = result.lines().any(|line| {
        line.trim()
            .strip_prefix("EnvironmentFile=")
            .is_some_and(|path| path.trim().trim_start_matches('-') == TOKEN_FILE_PATH)
    });
    if loads_token_file {
        result
    } else {
        insert_in_service_section(&result, &format!("EnvironmentFile={TOKEN_FILE_PATH}"))
    }
}

/// Returns the assignments of a systemd `Environment=` directive line, or
/// `None` if the line is not an `Environment=` line. Quotes are left in place,
/// so each assignment keeps its own when the line is rewritten.
fn environment_content(line: &str) -> Option<&str> {
    line.trim().strip_prefix("Environment=").map(str::trim)
}

/// Strips surrounding single or double quotes from a string slice.
fn strip_env_quotes(s: &str) -> &str {
    s.trim_matches(|c| c == '"' || c == '\'')
}

/// Sets `key` to `value` in a custom unit: the `key` assignment on an
/// `Environment=` line is replaced, keeping the line's other assignments,
/// and a unit without one gets an `Environment=` line for it in `[Service]`.
fn replace_or_insert_environment(content: &str, key: &str, value: &str) -> String {
    let assignment = unit_env::assignment(key, value);
    let (result, replaced) = rewrite_environment_assignment(content, key, Some(&assignment));
    if replaced {
        result
    } else {
        insert_in_service_section(&result, &format!("Environment={assignment}"))
    }
}

/// Inserts `line` at the start of the unit's `[Service]` section; a unit
/// without one is returned unchanged.
#[allow(
    unknown_lints,
    reason = "no_string_control_flow is a workspace-local dylint lint, unknown to plain \
              rustc/clippy"
)]
#[allow(
    no_string_control_flow,
    reason = "\"[Service]\" is a systemd unit-file section header token, not domain state"
)]
fn insert_in_service_section(content: &str, line: &str) -> String {
    let mut lines = content.lines().map(str::to_owned).collect::<Vec<_>>();
    if let Some(service_index) = lines.iter().position(|line| line.trim() == "[Service]") {
        lines.insert(service_index.saturating_add(1), line.to_owned());
    }
    join_lines(&lines, content)
}

/// Joins `lines` back into unit content, ending in a newline if `original`
/// did.
fn join_lines(lines: &[String], original: &str) -> String {
    let mut result = lines.join("\n");
    if original.ends_with('\n') {
        result.push('\n');
    }
    result
}

/// Redacts the value of any `BORG_AGENT_TOKEN` environment assignment in systemd unit
/// file content, so a real token read from a remote host never reaches a log. Handles
/// both a single assignment per `Environment=` line and systemd's space-separated
/// multi-assignment form (`Environment=A=1 BORG_AGENT_TOKEN=secret`), redacting only
/// the matching assignment and leaving the rest of the line intact.
/// Only `Environment=` lines are processed -- non-`Environment=` lines are passed
/// through unchanged regardless of their content.
///
/// Unlike [`replace_or_insert_environment`], this never inserts a line when the key is
/// absent - content without a token assignment is returned unchanged.
fn redact_agent_token(content: &str) -> String {
    rewrite_agent_token(content, Some("BORG_AGENT_TOKEN=[REDACTED]"))
}

/// Replaces each `BORG_AGENT_TOKEN` assignment on the unit's `Environment=`
/// lines with `replacement`, or removes it when there is none, dropping a line
/// left with no assignment. Other assignments and lines are kept as they are.
fn rewrite_agent_token(content: &str, replacement: Option<&str>) -> String {
    rewrite_environment_assignment(content, "BORG_AGENT_TOKEN", replacement).0
}

/// Replaces each `key` assignment, quoted or not, on the unit's
/// `Environment=` lines with `replacement`, or removes it when there is none,
/// dropping a line left with no assignment. Other assignments and lines are
/// kept as they are, except that a rewritten line loses any word that is not
/// an assignment: systemd ignores those, and they are what is left of a
/// placeholder such as `BORG_SERVER_URL=<will be set automatically>`. Also
/// returns whether any `key` assignment was found.
fn rewrite_environment_assignment(
    content: &str,
    key: &str,
    replacement: Option<&str>,
) -> (String, bool) {
    let assignment = format!("{key}=");
    let matches = |token: &str| strip_env_quotes(token).starts_with(&assignment);
    let mut found = false;
    let lines = content
        .lines()
        .filter_map(|line| {
            let Some(assignments) = environment_content(line) else {
                return Some(line.to_owned());
            };
            let words = unit_env::split_words(assignments);
            if !words.iter().copied().any(matches) {
                return Some(line.to_owned());
            }
            found = true;

            let rewritten = words
                .into_iter()
                .filter(|word| unit_env::is_assignment(word))
                .filter_map(|word| {
                    if matches(word) {
                        replacement
                    } else {
                        Some(word)
                    }
                })
                .collect::<Vec<_>>();
            (!rewritten.is_empty()).then(|| format!("Environment={}", rewritten.join(" ")))
        })
        .collect::<Vec<_>>();

    (join_lines(&lines, content), found)
}

/// Canonical CPU architecture names used to pick the right agent binary.
/// `Other` passes unrecognized `uname -m` output through unchanged.
enum Architecture {
    X86_64,
    Aarch64,
    Armv7,
    Other(String),
}

impl From<&str> for Architecture {
    fn from(raw: &str) -> Self {
        match raw {
            "x86_64" => Self::X86_64,
            "aarch64" | "arm64" => Self::Aarch64,
            "armv7l" | "armhf" => Self::Armv7,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl std::fmt::Display for Architecture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::X86_64 => write!(f, "x86_64"),
            Self::Aarch64 => write!(f, "aarch64"),
            Self::Armv7 => write!(f, "armv7"),
            Self::Other(raw) => write!(f, "{raw}"),
        }
    }
}

fn canonical_arch(raw: &str) -> String {
    Architecture::from(raw.trim()).to_string()
}

async fn detect_remote_arch(
    session: &client::Handle<SshClientHandler>,
) -> Result<String, SshError> {
    let (exit_code, stdout, stderr) = exec_command(session, "uname -m").await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "uname -m failed (exit {exit_code}): {stderr}"
        )));
    }
    Ok(canonical_arch(&stdout))
}

/// Whether `name` names an agent binary in the binary directory, and not the
/// signature CI stages beside one.
fn is_agent_binary_name(name: &str) -> bool {
    name.starts_with("agent-") && !name.ends_with(".minisig")
}

pub(crate) async fn list_agent_binaries(dir: &std::path::Path) -> Vec<String> {
    let mut available = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_agent_binary_name(&name) {
                available.push(name);
            }
        }
    }
    available
}

/// Deploys the agent, calling `on_step` as each [`DeployStep`] begins. The deploy
/// ends with the service's restart; waiting for the agent to reconnect is the
/// caller's.
///
/// # Errors
///
/// Returns an error if:
/// - [`SshError::Io`]: an I/O error occurs over the SSH connection
/// - [`SshError::Sftp`]: the SFTP operation fails
/// - [`SshError::Exec`]: the operation fails
pub async fn deploy_agent(
    params: &DeployAgentParams<'_>,
    on_step: &(dyn Fn(DeployStep) + Send + Sync),
) -> Result<(), SshError> {
    on_step(DeployStep::Connect);
    let session =
        admin::connect_or_password(params.host, params.user, params.port, params.password).await?;
    let sftp = open_sftp(&session).await?;

    let arch = detect_remote_arch(&session).await?;
    let existing = read_existing_unit(&session, params.password).await?;
    let server_url = params.server_url.resolve(existing.as_deref())?;
    let env = UnitEnvironment {
        server_url: &server_url,
        server_key: params.server_key,
        agent_hostname: params.agent_hostname,
    };
    let unit = AgentUnit::plan(existing.as_deref(), &env)?;

    // Everything from here is about getting the binary onto the host: finding
    // the one for its architecture here counts with uploading it, since a
    // missing binary is not a failure to connect.
    on_step(DeployStep::Upload);
    let binary_path = params.binary_dir.join(format!("agent-{arch}"));

    if !tokio::fs::try_exists(&binary_path).await.unwrap_or(false) {
        let available = list_agent_binaries(params.binary_dir).await;
        return Err(SshError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "no agent binary found for arch {arch} in {}; available binaries: {available:?}",
                params.binary_dir.display()
            ),
        )));
    }

    let binary_data = tokio::fs::read(&binary_path).await.map_err(|e| {
        SshError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("failed to read agent binary: {e}"),
        ))
    })?;

    // Always upload to /tmp first - SFTP write to the final path often fails due to
    // missing directories or permission issues (SFTP reports these as "No such file").
    let uploaded = upload_private(&sftp, Upload::Binary, &binary_data).await?;
    on_step(DeployStep::Install);
    let install = install_cmd(&uploaded, &unit.binary_path, "0755");
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(&session, &install, params.password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to install the agent binary (exit {exit_code}): {stderr}"
        )));
    }

    let token_file = token_file_content(params.token);
    let uploaded = upload_private(&sftp, Upload::TokenFile, token_file.as_bytes()).await?;
    let install = install_cmd(&uploaded, TOKEN_FILE_PATH, "0600");
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(&session, &install, params.password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to install the agent token file (exit {exit_code}): {stderr}"
        )));
    }

    let uploaded = upload_private(&sftp, Upload::Unit, unit.content.as_bytes()).await?;
    let install = install_cmd(&uploaded, UNIT_PATH, "0600");
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(&session, &install, params.password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to write systemd unit (exit {exit_code}): {stderr}"
        )));
    }

    install_updater(&session, &sftp, &unit, params.password).await?;
    let refresh = updater::refresh_vm_helper_cmd(&unit.binary_path);
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(&session, &refresh, params.password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to refresh the virtual machine helper (exit {exit_code}): {stderr}"
        )));
    }

    on_step(DeployStep::Restart);
    let enable_cmd = format!(
        "systemctl daemon-reload && systemctl enable assimilate-agent && systemctl enable --now \
         {} && systemctl restart assimilate-agent",
        updater::PATH_UNIT_NAME
    );
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(&session, &enable_cmd, params.password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "systemctl enable/restart failed (exit {exit_code}): {stderr}"
        )));
    }

    info!(host = %params.host, "agent deployed and service restarted");
    Ok(())
}

/// Uploads `content` and installs it at `destination` as root's, failing
/// with `what` and the host's reason.
async fn upload_and_install(
    session: &client::Handle<SshClientHandler>,
    sftp: &SftpSession,
    (upload, content): (Upload, &str),
    (destination, mode): (&str, &str),
    password: Option<&str>,
) -> Result<(), SshError> {
    let uploaded = upload_private(sftp, upload, content.as_bytes()).await?;
    let install = install_cmd(&uploaded, destination, mode);
    let (exit_code, _, stderr) = exec_with_sudo_fallback(session, &install, password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to install {destination} (exit {exit_code}): {stderr}"
        )));
    }
    Ok(())
}

/// Installs the host's updater for the agent `unit` runs: its two units, and
/// the directory the agent stages builds in, owned by the agent's user.
async fn install_updater(
    session: &client::Handle<SshClientHandler>,
    sftp: &SftpSession,
    unit: &AgentUnit,
    password: Option<&str>,
) -> Result<(), SshError> {
    let owner = updater::Owner::of_unit(&unit.content)?;
    let service = updater::service_unit(&unit.binary_path);
    upload_and_install(
        session,
        sftp,
        (Upload::UpdaterService, &service),
        (updater::SERVICE_PATH, "0644"),
        password,
    )
    .await?;
    upload_and_install(
        session,
        sftp,
        (Upload::UpdaterPath, &updater::path_unit()),
        (updater::PATH_UNIT_PATH, "0644"),
        password,
    )
    .await?;
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(session, &owner.create_dir_cmd(), password).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "failed to create {} (exit {exit_code}): {stderr}",
            updater::UPDATE_DIR
        )));
    }
    Ok(())
}

/// Action to take on a remote systemd unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemctlAction {
    /// Start the unit if it isn't already running.
    Start,
    /// Stop the unit if it's running.
    Stop,
}

impl SystemctlAction {
    const fn as_verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Starts or stops a systemd unit on an agent host, connecting with the
/// server's admin key (the one "Deploy SSH key" installs on the host). Used to
/// bring the agent process up before a backup on hosts where it doesn't run as
/// a persistent service, and to stop it again afterward.
///
/// # Errors
///
/// Returns an error if the connection fails or the remote command exits
/// non-zero.
pub(crate) async fn set_systemd_service(
    host: &str,
    user: &str,
    port: u16,
    service_name: &str,
    action: SystemctlAction,
) -> Result<(), SshError> {
    let (session, _) = admin::connect(host, user, port).await?;
    let cmd = format!(
        "systemctl {} {}",
        action.as_verb(),
        shell_escape(service_name)
    );
    let (exit_code, _, stderr) = exec_with_sudo_fallback(&session, &cmd, None).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "systemctl {} {service_name} failed (exit {exit_code}): {stderr}",
            action.as_verb(),
        )));
    }
    Ok(())
}

/// Shuts a repository host down over SSH, connecting with the key the server
/// uses on its login. Used after a backup to power off a host this run woke.
///
/// # Errors
///
/// Returns an error if the connection fails or the remote command exits
/// non-zero.
pub(crate) async fn shutdown_host(host: &str, user: &str, port: u16) -> Result<(), SshError> {
    shut_down(&connect_with_key(host, user, port, None).await?).await
}

/// Shuts an agent host down over SSH, connecting with the server's admin key.
/// Used after a backup to power off a host this run woke.
///
/// # Errors
///
/// Returns an error if the connection fails or the remote command exits
/// non-zero.
pub(crate) async fn shutdown_agent_host(host: &str, user: &str, port: u16) -> Result<(), SshError> {
    shut_down(&admin::connect(host, user, port).await?.0).await
}

async fn shut_down(session: &client::Handle<SshClientHandler>) -> Result<(), SshError> {
    // Backgrounded and detached from the session: `shutdown -h now` run in the
    // foreground would tear down the SSH connection out from under this exec
    // and never report an exit status, since the host goes down mid-command.
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(session, "nohup shutdown -h now >/dev/null 2>&1 &", None).await?;
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "shutdown failed (exit {exit_code}): {stderr}"
        )));
    }
    Ok(())
}

/// The agent unit the host has now, read as root; `None` when it has none.
/// Whether it is there is checked first, so a unit that cannot be read is an
/// error instead of being taken for a missing one and replaced.
async fn read_existing_unit(
    session: &client::Handle<SshClientHandler>,
    password: Option<&str>,
) -> Result<Option<String>, SshError> {
    let path = shell_escape(UNIT_PATH);
    let (exit_code, _, stderr) =
        exec_with_sudo_fallback(session, &format!("test -e {path}"), password).await?;
    if !agent_unit::unit_exists(exit_code, &stderr)? {
        return Ok(None);
    }
    let (exit_code, stdout, stderr) =
        exec_with_sudo_fallback(session, &format!("cat {path}"), password).await?;
    agent_unit::unit_content(exit_code, stdout, &stderr).map(Some)
}

/// Logging in to agent hosts with the admin key.
pub(crate) mod admin;
/// The systemd unit a deploy installs.
mod agent_unit;
/// Setting append-only access up on, checking and removing it from a host.
pub mod append_only;
/// Editing a host's `authorized_keys` for append-only access.
pub mod authorized_keys;
/// Regenerating the server's backup key and reloading the SSH agent with it.
pub mod backup_key;
/// The server's certificate authority, and the certificates it signs.
pub mod certificates;
/// Switching an append-only login between the restricted key and
/// certificates.
pub mod host_certificates;
/// The SSH host key pinned for each host and port the server logs in to.
pub mod host_keys;
/// The server's maintenance and admin keys.
pub mod keys;
/// Asking the storage for a snapshot of a repository.
pub mod snapshot;
/// Keys in RFC 4716 format in an `authorized_keys` file.
mod ssh2_keys;
/// The assignments on a systemd unit's `Environment=` lines.
mod unit_env;
/// The host's updater for agent self-updates.
mod updater;

#[cfg(test)]
#[macro_use]
mod stand_in;
#[cfg(test)]
pub(crate) mod append_only_tests;
#[cfg(test)]
pub(crate) mod deploy_tests;
#[cfg(test)]
mod host_certificates_tests;

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "tests use std::fs for simple synchronous setup/assertions"
)]
mod tests {
    /// What the deploy sets on the unit in these tests.
    const TEST_ENV: UnitEnvironment<'static> = UnitEnvironment {
        server_url: "https://example.com",
        server_key: "S3rverKey=",
        agent_hostname: "test-host",
    };

    #[test]
    fn a_host_serving_borg_2_is_reported_as_unusable() {
        let answer = super::borg_answer(0, "borg 2.0.0b25\n");
        assert!(answer.ssh_ok && answer.borg_installed);
        assert_eq!(answer.borg_version.as_deref(), Some("borg 2.0.0b25"));
        let error = answer.error.unwrap();
        assert!(error.contains("borg 2.0.0b25"), "{error}");
        assert!(error.contains("install borg 1.4"), "{error}");
    }

    #[test]
    fn a_host_with_any_other_borg_is_reported_as_it_answered() {
        for version in ["borg 1.4.1", "borg14 1.4.0", "a wrapper's own words"] {
            let answer = super::borg_answer(0, &format!("{version}\n"));
            assert!(answer.ssh_ok && answer.borg_installed);
            assert_eq!(answer.borg_version.as_deref(), Some(version));
            assert_eq!(answer.error, None);
        }
        let without = super::borg_answer(127, "");
        assert!(without.ssh_ok && !without.borg_installed);
        assert_eq!((without.borg_version, without.error), (None, None));
    }

    #[test]
    fn the_borg_probe_asks_for_the_providers_binary() {
        use shared::provider::HostProvider;

        assert_eq!(super::borg_version_command(None), "borg --version");
        assert_eq!(
            super::borg_version_command(Some(HostProvider::Generic)),
            "borg --version"
        );
        assert_eq!(
            super::borg_version_command(Some(HostProvider::RsyncNet)),
            "borg14 --version"
        );
        assert_eq!(
            super::borg_version_command(Some(HostProvider::Hetzner)),
            "borg-1.4 --version"
        );
    }

    const HOST_KEY_B64: &str =
        "AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S";

    fn offered_key() -> PublicKeyOrCertificate {
        PublicKeyOrCertificate::from(russh::keys::parse_public_key_base64(HOST_KEY_B64).unwrap())
    }

    fn offered_certificate() -> PublicKeyOrCertificate {
        PublicKeyOrCertificate::Certificate(crate::test_support::generate_test_host_certificate())
    }

    #[test]
    fn plain_host_key_yields_keys_but_not_certificates() {
        assert!(plain_host_key(&offered_key()).is_some());
        assert!(plain_host_key(&offered_certificate()).is_none());
    }

    #[tokio::test]
    async fn client_handler_rejects_certificates_when_a_key_is_pinned() {
        use russh::client::Handler as _;

        let pinned = russh::keys::parse_public_key_base64(HOST_KEY_B64)
            .unwrap()
            .to_openssh()
            .unwrap();
        let mut handler = SshClientHandler {
            expected_host_key: Some(pinned),
        };
        assert!(handler.check_server_key(&offered_key()).await.unwrap());
        assert!(
            !handler
                .check_server_key(&offered_certificate())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn host_key_capture_records_keys_but_not_certificates() {
        use russh::client::Handler as _;

        let captured = Arc::new(Mutex::new(None));
        let mut handler = HostKeyCaptureHandler {
            host_key: Arc::clone(&captured),
        };
        assert!(handler.check_server_key(&offered_key()).await.unwrap());
        assert!(captured.lock().unwrap().is_some());

        assert!(
            handler
                .check_server_key(&offered_certificate())
                .await
                .unwrap()
        );
        assert!(captured.lock().unwrap().is_none());
    }

    use super::*;

    #[tokio::test]
    async fn one_login_is_locked_at_a_time_and_hosts_are_case_insensitive() {
        let first = lock_login("Lock.Example", "u").await;
        let waiting = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            lock_login("lock.example", "u"),
        )
        .await;
        assert!(waiting.is_err());
        let other_user = lock_login("lock.example", "v").await;
        drop(other_user);
        drop(first);
        drop(lock_login("lock.example", "u").await);
    }

    #[test]
    fn shell_escape_plain_string() {
        assert_eq!(shell_escape("hello"), "'hello'");
    }

    #[test]
    fn shell_escape_string_with_spaces() {
        assert_eq!(shell_escape("hello world"), "'hello world'");
    }

    #[test]
    fn canonical_arch_maps_known_values() {
        assert_eq!(canonical_arch("x86_64"), "x86_64");
        assert_eq!(canonical_arch("aarch64"), "aarch64");
        assert_eq!(canonical_arch("arm64"), "aarch64");
        assert_eq!(canonical_arch("armv7l"), "armv7");
        assert_eq!(canonical_arch("armhf"), "armv7");
    }

    #[test]
    fn canonical_arch_passes_through_unknown() {
        assert_eq!(canonical_arch("riscv64"), "riscv64");
    }

    #[test]
    fn canonical_arch_trims_whitespace() {
        assert_eq!(canonical_arch("x86_64\n"), "x86_64");
        assert_eq!(canonical_arch("  aarch64  "), "aarch64");
    }

    #[test]
    fn shell_escape_string_with_single_quote() {
        assert_eq!(shell_escape("it's"), "'it'\\''s'");
    }

    #[test]
    fn shell_escape_empty_string() {
        assert_eq!(shell_escape(""), "''");
    }

    #[test]
    fn shell_escape_simple_path() {
        assert_eq!(shell_escape("/data/repo"), "'/data/repo'");
    }

    #[test]
    fn shell_escape_path_with_spaces() {
        assert_eq!(shell_escape("/my repo/x"), "'/my repo/x'");
    }

    #[test]
    fn shell_escape_path_with_single_quote() {
        assert_eq!(shell_escape("a'b"), "'a'\\''b'");
    }

    #[test]
    fn inject_env_vars_replaces_placeholders() {
        let content = concat!(
            "[Service]\n",
            "BORG_SERVER_URL=<will be set automatically>\n",
            "BORG_AGENT_TOKEN=<will be set automatically>\n",
        );
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(result.contains("BORG_SERVER_URL=https://example.com"));
        assert!(result.contains("BORG_SERVER_KEY=S3rverKey="));
        assert!(result.contains("EnvironmentFile=/etc/assimilate-agent.env"));
    }

    #[test]
    fn inject_env_vars_injects_missing_vars() {
        let content = "[Service]\nExecStart=/usr/local/bin/agent\n";
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(result.contains("Environment=BORG_SERVER_URL=https://example.com"));
        assert!(result.contains("EnvironmentFile=/etc/assimilate-agent.env"));
        assert!(result.contains("Environment=BORG_SERVER_KEY=S3rverKey="));
        assert!(!result.contains("BORG_AGENT_TOKEN"), "{result}");
    }

    /// A unit read back from an agent deployed before holds its token, shown
    /// as `[REDACTED]`; the token now comes from the token file instead.
    #[test]
    fn inject_env_vars_refreshes_existing_vars_and_moves_the_token_out() {
        let content = concat!(
            "[Service]\n",
            "Environment=BORG_SERVER_URL=https://other.com\n",
            "Environment=\"BORG_AGENT_TOKEN=[REDACTED]\"\n",
            "Environment=BORG_SERVER_KEY=0ldKey=\n",
        );
        let result = inject_env_vars(content, &TEST_ENV);
        assert_eq!(
            result,
            concat!(
                "[Service]\n",
                "EnvironmentFile=/etc/assimilate-agent.env\n",
                "Environment=BORG_HOSTNAME=test-host\n",
                "Environment=BORG_SERVER_URL=https://example.com\n",
                "Environment=BORG_SERVER_KEY=S3rverKey=\n",
            )
        );
    }

    #[test]
    fn inject_env_vars_keeps_the_other_assignments_on_a_token_line() {
        let content = "[Service]\nEnvironment=RUST_LOG=debug BORG_AGENT_TOKEN=[REDACTED] TZ=UTC\n";
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(
            result.contains("Environment=RUST_LOG=debug TZ=UTC\n"),
            "{result}"
        );
        assert!(!result.contains("BORG_AGENT_TOKEN"), "{result}");
    }

    /// Redeploying a unit that already loads the token file, or loads it
    /// only if present (`-`), does not add a second line for it.
    #[test]
    fn inject_env_vars_loads_the_token_file_once() {
        for line in [
            "EnvironmentFile=/etc/assimilate-agent.env",
            "EnvironmentFile=-/etc/assimilate-agent.env",
        ] {
            let content = format!("[Service]\n{line}\n");
            let result = inject_env_vars(&content, &TEST_ENV);
            assert_eq!(result.matches("EnvironmentFile=").count(), 1, "{result}");
            assert!(result.contains(line), "{result}");
        }
    }

    #[test]
    fn inject_env_vars_adds_the_token_file_next_to_another_environment_file() {
        let content = "[Service]\nEnvironmentFile=/etc/default/proxy\n";
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(
            result.contains("EnvironmentFile=/etc/default/proxy\n"),
            "{result}"
        );
        assert!(
            result.contains("EnvironmentFile=/etc/assimilate-agent.env\n"),
            "{result}"
        );
    }

    #[test]
    fn replace_or_insert_environment_keeps_the_other_assignments_on_a_line() {
        let content = "[Service]\nEnvironment=RUST_LOG=debug BORG_SERVER_URL=https://old TZ=UTC\n";
        let result = replace_or_insert_environment(content, "BORG_SERVER_URL", "https://new");
        assert_eq!(
            result,
            "[Service]\nEnvironment=RUST_LOG=debug BORG_SERVER_URL=https://new TZ=UTC\n"
        );
    }

    #[test]
    fn replace_or_insert_environment_matches_quoted_assignments() {
        for quoted in ["\"BORG_SERVER_KEY=0ldKey=\"", "'BORG_SERVER_KEY=0ldKey='"] {
            let content = format!("[Service]\nEnvironment=RUST_LOG=debug {quoted} TZ=UTC\n");
            let result = replace_or_insert_environment(&content, "BORG_SERVER_KEY", "S3rverKey=");
            assert_eq!(
                result,
                "[Service]\nEnvironment=RUST_LOG=debug BORG_SERVER_KEY=S3rverKey= TZ=UTC\n"
            );
        }
    }

    #[test]
    fn replace_or_insert_environment_keeps_the_quotes_of_other_assignments() {
        let content = "[Service]\nEnvironment=\"RUST_LOG=debug\" \"BORG_SERVER_URL=https://old\"\n";
        let result = replace_or_insert_environment(content, "BORG_SERVER_URL", "https://new");
        assert_eq!(
            result,
            "[Service]\nEnvironment=\"RUST_LOG=debug\" BORG_SERVER_URL=https://new\n"
        );
    }

    #[test]
    fn replace_or_insert_environment_replaces_a_single_assignment_line() {
        let content = "[Service]\nEnvironment=\"BORG_SERVER_URL=https://old\"\nExecStart=/a\n";
        let result = replace_or_insert_environment(content, "BORG_SERVER_URL", "https://new");
        assert_eq!(
            result,
            "[Service]\nEnvironment=BORG_SERVER_URL=https://new\nExecStart=/a\n"
        );
    }

    #[test]
    fn replace_or_insert_environment_inserts_only_when_no_line_has_the_key() {
        let content = "[Service]\nEnvironment=RUST_LOG=debug\n";
        let result = replace_or_insert_environment(content, "BORG_SERVER_URL", "https://new");
        assert_eq!(
            result,
            "[Service]\nEnvironment=BORG_SERVER_URL=https://new\nEnvironment=RUST_LOG=debug\n"
        );
    }

    #[test]
    fn inject_env_vars_keeps_the_other_assignments_on_a_server_line() {
        let content = concat!(
            "[Service]\n",
            "EnvironmentFile=/etc/assimilate-agent.env\n",
            "Environment=BORG_SERVER_URL=https://old RUST_LOG=debug BORG_SERVER_KEY=0ldKey=\n",
        );
        let result = inject_env_vars(content, &TEST_ENV);
        assert_eq!(
            result,
            concat!(
                "[Service]\n",
                "Environment=BORG_HOSTNAME=test-host\n",
                "EnvironmentFile=/etc/assimilate-agent.env\n",
                "Environment=BORG_SERVER_URL=https://example.com RUST_LOG=debug \
                 BORG_SERVER_KEY=S3rverKey=\n",
            )
        );
    }

    /// The default unit the deploy dialog shows holds placeholders; every
    /// word of each is replaced, so none is left behind for systemd to warn
    /// about.
    #[test]
    fn inject_env_vars_leaves_nothing_of_the_dialog_placeholders() {
        let content = concat!(
            "[Service]\n",
            "Environment=BORG_SERVER_URL=<will be set automatically>\n",
            "EnvironmentFile=/etc/assimilate-agent.env\n",
            "Environment=BORG_SERVER_KEY=<will be set automatically>\n",
            "Environment=BORG_HOSTNAME=<will be set automatically>\n",
        );
        let result = inject_env_vars(content, &TEST_ENV);
        assert_eq!(
            result,
            concat!(
                "[Service]\n",
                "Environment=BORG_SERVER_URL=https://example.com\n",
                "EnvironmentFile=/etc/assimilate-agent.env\n",
                "Environment=BORG_SERVER_KEY=S3rverKey=\n",
                "Environment=BORG_HOSTNAME=test-host\n",
            )
        );
    }

    /// A unit deployed before the placeholders were cleaned up still holds
    /// their leftover words; the next deploy drops them.
    #[test]
    fn inject_env_vars_cleans_up_placeholder_leftovers_of_an_earlier_deploy() {
        let content = concat!(
            "[Service]\n",
            "Environment=BORG_SERVER_URL=https://old be set automatically>\n",
            "EnvironmentFile=/etc/assimilate-agent.env\n",
            "Environment=BORG_SERVER_KEY=0ldKey= be set automatically>\n",
        );
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(!result.contains("automatically"), "{result}");
        assert!(
            result.contains("Environment=BORG_SERVER_URL=https://example.com\n"),
            "{result}"
        );
        assert!(
            result.contains("Environment=BORG_SERVER_KEY=S3rverKey=\n"),
            "{result}"
        );
    }

    /// Splitting a line on whitespace would cut a quoted value with a space
    /// in two; the other assignments on a rewritten line are kept whole.
    #[test]
    fn inject_env_vars_keeps_a_quoted_value_with_spaces_whole() {
        let content =
            "[Service]\nEnvironment=\"JAVA_OPTS=-Xmx1g -Xms1g\" BORG_SERVER_URL=https://old\n";
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(
            result.contains(
                "Environment=\"JAVA_OPTS=-Xmx1g -Xms1g\" BORG_SERVER_URL=https://example.com\n"
            ),
            "{result}"
        );
    }

    /// The deployed agent reports the hostname it is registered under,
    /// whatever the host calls itself; a name systemd would not read
    /// literally is quoted, so it can neither split nor end the line.
    #[test]
    fn inject_env_vars_sets_the_registered_hostname() {
        let content = "[Service]\nEnvironment=BORG_HOSTNAME=old-name\n";
        let result = inject_env_vars(content, &TEST_ENV);
        assert!(
            result.contains("Environment=BORG_HOSTNAME=test-host\n"),
            "{result}"
        );
        assert!(!result.contains("old-name"), "{result}");

        let env = UnitEnvironment {
            agent_hostname: "web server\nExecStartPre=/bin/false",
            ..TEST_ENV
        };
        let result = inject_env_vars("[Service]\n", &env);
        assert!(
            result.contains("Environment=\"BORG_HOSTNAME=web server\\nExecStartPre=/bin/false\"\n"),
            "{result}"
        );
        assert!(
            !result.lines().any(|line| line.starts_with("ExecStartPre")),
            "{result}"
        );
    }

    #[test]
    fn the_token_file_sets_the_token() {
        assert_eq!(token_file_content("abc123"), "BORG_AGENT_TOKEN=abc123\n");
    }

    #[test]
    fn redact_agent_token_masks_unquoted_value() {
        let content = concat!(
            "[Service]\n",
            "Environment=BORG_SERVER_URL=https://example.com\n",
            "Environment=BORG_AGENT_TOKEN=supersecrettoken\n",
        );
        let result = redact_agent_token(content);
        assert!(result.contains("Environment=BORG_AGENT_TOKEN=[REDACTED]"));
        assert!(!result.contains("supersecrettoken"));
        assert!(result.contains("Environment=BORG_SERVER_URL=https://example.com"));
    }

    #[test]
    fn redact_agent_token_masks_quoted_value() {
        let content = "[Service]\nEnvironment=\"BORG_AGENT_TOKEN=supersecrettoken\"\n";
        let result = redact_agent_token(content);
        assert!(result.contains("Environment=BORG_AGENT_TOKEN=[REDACTED]"));
        assert!(!result.contains("supersecrettoken"));
    }

    #[test]
    fn redact_agent_token_leaves_content_without_token_unchanged() {
        let content = "[Service]\nExecStart=/usr/local/bin/agent\n";
        assert_eq!(redact_agent_token(content), content);
    }

    #[test]
    fn redact_agent_token_masks_value_within_multi_assignment_line() {
        let content = "[Service]\nEnvironment=BORG_SERVER_URL=https://example.com \
                       BORG_AGENT_TOKEN=supersecrettoken\n";
        let result = redact_agent_token(content);
        assert!(result.contains(
            "Environment=BORG_SERVER_URL=https://example.com BORG_AGENT_TOKEN=[REDACTED]"
        ));
        assert!(!result.contains("supersecrettoken"));
    }

    #[test]
    fn redact_agent_token_masks_single_quoted_value() {
        let content = "[Service]\nEnvironment='BORG_AGENT_TOKEN=supersecrettoken'\n";
        let result = redact_agent_token(content);
        assert!(result.contains("Environment=BORG_AGENT_TOKEN=[REDACTED]"));
        assert!(!result.contains("supersecrettoken"));
    }

    #[test]
    fn redact_agent_token_ignores_non_environment_lines() {
        let content = "[Service]\nExecStart=/usr/local/bin/BORG_AGENT_TOKEN=not-a-real-token\n";
        assert_eq!(redact_agent_token(content), content);
    }

    #[test]
    fn redact_agent_token_masks_single_quoted_within_multi_assignment() {
        let content = "[Service]\nEnvironment=BORG_SERVER_URL=https://example.com \
                       'BORG_AGENT_TOKEN=supersecrettoken'\n";
        let result = redact_agent_token(content);
        assert!(result.contains(
            "Environment=BORG_SERVER_URL=https://example.com BORG_AGENT_TOKEN=[REDACTED]"
        ));
        assert!(!result.contains("supersecrettoken"));
    }

    #[test]
    fn build_sudo_cmd_no_password() {
        let cmd = build_sudo_cmd("echo hello", false);
        assert_eq!(cmd, "sudo sh -c 'echo hello'");
    }

    #[test]
    fn build_sudo_cmd_with_password() {
        let cmd = build_sudo_cmd("echo hello", true);
        assert_eq!(cmd, "sudo -S -p '' sh -c 'exec </dev/null; echo hello'");
    }

    /// A command line is readable by every user on the remote host, so the
    /// password goes to sudo on its standard input instead.
    #[test]
    fn the_sudo_password_is_sent_as_input_not_in_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        // Stands in for sudo: records the arguments it was started with and
        // the password line it reads.
        stub(
            &bin,
            "sudo",
            &format!(
                "printf '%s\\n' \"$@\" > '{0}/args'\nIFS= read -r password\nprintf '%s' \
                 \"$password\" > '{0}/password'",
                dir.path().display()
            ),
        );
        let password = "pa$$word ' quote";

        let output = run_with_stubs(
            &bin,
            &build_sudo_cmd("echo test", true),
            &sudo_input(password),
        );

        assert!(output.status.success());
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("echo test"), "{args}");
        assert!(!args.contains("pa$$word"), "{args}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("password")).unwrap(),
            password
        );
    }

    /// When sudo does not ask for the password (a `NOPASSWD` rule), the line
    /// it would have read must not reach the command instead.
    #[test]
    fn a_password_sudo_does_not_read_is_not_handed_to_the_command() {
        let dir = tempfile::tempdir().unwrap();
        // Stands in for `sudo -S -p ''` under a NOPASSWD rule: it runs the
        // command without reading a password.
        stub(dir.path(), "sudo", "shift 3\nexec \"$@\"");

        let output = run_with_stubs(
            dir.path(),
            &build_sudo_cmd("cat", true),
            &sudo_input("s3cret"),
        );

        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    }

    #[test]
    fn build_sudo_cmd_with_special_chars_in_command() {
        let cmd = build_sudo_cmd("cat /etc/sys d/it's.service", false);
        assert_eq!(cmd, "sudo sh -c 'cat /etc/sys d/it'\\''s.service'");
    }

    #[tokio::test]
    async fn resolve_fallback_calls_fallback_on_exit_127() {
        let result = resolve_fallback(127, String::new(), String::new(), || async {
            Ok((0, "fallback-executed".to_string(), String::new()))
        })
        .await;
        let (code, stdout, _) = result.unwrap();
        assert_eq!(code, 0);
        assert_eq!(stdout, "fallback-executed");
    }

    #[tokio::test]
    async fn resolve_fallback_returns_original_on_exit_0() {
        let result = resolve_fallback(0, "sudo-ok".to_string(), String::new(), || async {
            panic!("fallback must not be called for exit code 0")
        })
        .await;
        let (code, stdout, _) = result.unwrap();
        assert_eq!(code, 0);
        assert_eq!(stdout, "sudo-ok");
    }

    #[tokio::test]
    async fn resolve_fallback_preserves_stderr_and_stdout_on_success() {
        let result = resolve_fallback(0, "output".to_string(), "error-msg".to_string(), || async {
            panic!("fallback must not be called for exit code 0")
        })
        .await;
        let (code, stdout, stderr) = result.unwrap();
        assert_eq!(code, 0);
        assert_eq!(stdout, "output");
        assert_eq!(stderr, "error-msg");
    }

    #[tokio::test]
    async fn resolve_fallback_retries_on_sudo_auth_failure() {
        let result = resolve_fallback(
            1,
            String::new(),
            "sudo: a password is required".to_string(),
            || async { Ok((0, "ran-without-sudo".to_string(), String::new())) },
        )
        .await;
        let (code, stdout, _) = result.unwrap();
        assert_eq!(code, 0);
        assert_eq!(stdout, "ran-without-sudo");
    }

    #[tokio::test]
    async fn resolve_fallback_propagates_fallback_error() {
        let err = resolve_fallback(127, String::new(), String::new(), || async {
            Err(SshError::Exec("fallback failed".to_string()))
        })
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("fallback failed"),
            "error should propagate from fallback"
        );
    }

    #[tokio::test]
    async fn resolve_fallback_reports_sudos_error_with_the_commands() {
        let (code, _, stderr) = resolve_fallback(
            1,
            String::new(),
            "sudo: a password is required\n".to_string(),
            || async { Ok((4, String::new(), "Access denied\n".to_string())) },
        )
        .await
        .unwrap();
        assert_eq!(code, 4);
        assert_eq!(
            stderr,
            "Access denied (run without sudo because sudo failed with exit 1: sudo: a password is \
             required)"
        );
    }

    #[test]
    fn default_unit_content_contains_exec_and_env() {
        let content = default_unit_content("/usr/local/bin/agent", &TEST_ENV);
        assert!(content.contains("ExecStart=/usr/local/bin/agent"));
        assert!(content.contains("BORG_SERVER_URL=https://example.com"));
        assert!(content.contains("EnvironmentFile=/etc/assimilate-agent.env"));
        assert!(!content.contains("BORG_AGENT_TOKEN"), "{content}");
        assert!(content.contains("Environment=BORG_SERVER_KEY=S3rverKey="));
        assert!(content.contains("Environment=BORG_HOSTNAME=test-host"));
        assert!(content.contains("[Unit]"));
        assert!(content.contains("[Service]"));
        assert!(content.contains("[Install]"));
    }

    /// Runs `command` through `sh` with `stdin`, finding the stand-in
    /// programs in `bin` first.
    fn run_with_stubs(bin: &std::path::Path, command: &str, stdin: &[u8]) -> std::process::Output {
        use std::io::Write as _;

        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .env("PATH", path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        child.wait_with_output().unwrap()
    }

    fn stub(bin: &std::path::Path, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt as _;

        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_install_command_escapes_its_paths_and_installs_for_root() {
        let cmd = install_cmd("/tmp/it's here", "/opt/my agent", "0755");

        assert!(
            cmd.starts_with(
                "install -m 0755 -o root -g root '/tmp/it'\\''s here' '/opt/my agent';"
            ),
            "{cmd}"
        );
        assert!(cmd.contains("rm -f '/tmp/it'\\''s here'"), "{cmd}");
    }

    /// The upload holds the agent token, so it is removed even when the
    /// install fails, and the install's own status is what is reported.
    #[test]
    fn the_upload_is_removed_whether_or_not_the_install_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        stub(&bin, "install", "exit 3");
        let upload = dir.path().join("unit");
        std::fs::write(&upload, "[Service]").unwrap();

        let output = run_with_stubs(
            &bin,
            &install_cmd(upload.to_str().unwrap(), UNIT_PATH, "0600"),
            b"",
        );

        assert_eq!(output.status.code(), Some(3));
        assert!(!upload.exists());
    }

    #[tokio::test]
    async fn list_agent_binaries_filters_by_prefix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("agent-x86_64"), b"").unwrap();
        std::fs::write(dir.path().join("agent-aarch64"), b"").unwrap();
        std::fs::write(dir.path().join("README.md"), b"").unwrap();

        let mut found = list_agent_binaries(dir.path()).await;
        found.sort();
        assert_eq!(found, vec!["agent-aarch64", "agent-x86_64"]);
    }

    #[tokio::test]
    async fn list_agent_binaries_ignores_the_signatures_beside_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("agent-x86_64"), b"").unwrap();
        std::fs::write(dir.path().join("agent-x86_64.minisig"), b"").unwrap();
        std::fs::write(dir.path().join("agent-aarch64.minisig"), b"").unwrap();

        assert_eq!(list_agent_binaries(dir.path()).await, vec!["agent-x86_64"]);
    }

    #[tokio::test]
    async fn list_agent_binaries_empty_for_missing_dir() {
        let found = list_agent_binaries(std::path::Path::new("/no-such-dir-assimilate-test")).await;
        assert_eq!(found.len(), 0);
    }

    // Combined into one test: every helper below reads SSH_KEY_DIR (directly,
    // or via pinned_known_hosts_dir), so mutating the shared env var races if
    // split across parallel tests.
    #[tokio::test]
    async fn ssh_key_dir_scoped_helpers() {
        let dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("SSH_KEY_DIR", dir.path()) };

        assert!(matches!(
            read_server_public_key().await,
            Err(SshError::PublicKeyNotFound(_))
        ));
        assert!(matches!(
            load_server_private_key().await,
            Err(SshError::PublicKeyNotFound(_))
        ));

        let private_key = crate::test_support::generate_ed25519_key();
        let private_pem = private_key.to_openssh(ssh_key::LineEnding::LF).unwrap();
        std::fs::write(dir.path().join("id_ed25519"), private_pem.as_bytes()).unwrap();
        let public_str = private_key.public_key().to_openssh().unwrap();
        let public_line = format!("{public_str} assimilate-test");
        std::fs::write(
            dir.path().join("id_ed25519.pub"),
            format!("{public_line}\n"),
        )
        .unwrap();

        assert_eq!(read_server_public_key().await.unwrap(), public_line);
        assert!(load_server_private_key().await.is_ok());

        write_pinned_known_hosts_writes_expected_content_for_default_port().await;
        write_pinned_known_hosts_brackets_nonstandard_port().await;
        write_pinned_known_hosts_refreshes_existing_entry().await;
        write_pinned_known_hosts_keeps_different_repos_separate().await;
        write_pinned_known_hosts_sets_restrictive_permissions().await;
        remove_pinned_known_hosts_deletes_the_file().await;
        remove_pinned_known_hosts_is_a_noop_when_nothing_was_written().await;
        borg_env_for_repo_pins_known_hosts_when_host_key_present().await;
        ensure_pinned_known_hosts_dir_recreates_when_ssh_key_dir_changes().await;

        unsafe { std::env::remove_var("SSH_KEY_DIR") };
    }

    // Regression test: ensure_pinned_known_hosts_dir used to cache readiness
    // behind a bare OnceCell<()>, keyed only on the first SSH_KEY_DIR it ever
    // saw - a later call with a different SSH_KEY_DIR would silently return
    // a directory that was never actually created, and the write after it
    // would fail. Must run after the other pinning tests above (which
    // "win" the cache for the first tempdir) to actually exercise the
    // mismatch.
    async fn ensure_pinned_known_hosts_dir_recreates_when_ssh_key_dir_changes() {
        let second_dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("SSH_KEY_DIR", second_dir.path()) };

        let repo_id = 987_654_321_009;
        let path = write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 AAAA")
            .await
            .unwrap();

        assert!(
            path.starts_with(second_dir.path()),
            "expected the pinned file under the new SSH_KEY_DIR, got: {}",
            path.display()
        );
        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "repo.example.com ssh-ed25519 AAAA\n");
    }

    // Lives here rather than in helpers.rs: it exercises borg_env_for_repo's
    // pinned-known-hosts path, which writes a real file under SSH_KEY_DIR -
    // that env var is exclusively owned by this combined test to avoid races
    // between parallel tests mutating the same process-global var.
    async fn borg_env_for_repo_pins_known_hosts_when_host_key_present() {
        let env = crate::api::helpers::borg_env_for_repo(
            "hunter2",
            555_000_001,
            "repo.example.com",
            22,
            Some("ssh-ed25519 AAAA"),
            shared::provider::HostProvider::Generic,
        )
        .await
        .unwrap();

        let rsh = env.get("BORG_RSH").unwrap();
        assert!(
            rsh.contains("StrictHostKeyChecking=yes"),
            "expected pinned host-key checking, got: {rsh}"
        );
        assert!(
            rsh.contains("UserKnownHostsFile="),
            "expected a pinned known_hosts file, got: {rsh}"
        );

        tokio::fs::remove_file(pinned_known_hosts_path(555_000_001))
            .await
            .unwrap();
    }

    async fn write_pinned_known_hosts_writes_expected_content_for_default_port() {
        let repo_id = 987_654_321_001;
        let path = write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 AAAA")
            .await
            .unwrap();

        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "repo.example.com ssh-ed25519 AAAA\n");

        tokio::fs::remove_file(&path).await.unwrap();
    }

    async fn write_pinned_known_hosts_brackets_nonstandard_port() {
        let repo_id = 987_654_321_002;
        let path = write_pinned_known_hosts(repo_id, "repo.example.com", 2222, "ssh-ed25519 AAAA")
            .await
            .unwrap();

        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "[repo.example.com]:2222 ssh-ed25519 AAAA\n");

        tokio::fs::remove_file(&path).await.unwrap();
    }

    async fn write_pinned_known_hosts_refreshes_existing_entry() {
        let repo_id = 987_654_321_003;

        let first = write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 OLDKEY")
            .await
            .unwrap();
        let second =
            write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 NEWKEY")
                .await
                .unwrap();

        assert_eq!(first, second, "same repo_id must resolve to the same path");
        let content = tokio::fs::read_to_string(&second).await.unwrap();
        assert_eq!(content, "repo.example.com ssh-ed25519 NEWKEY\n");
        assert!(!content.contains("OLDKEY"));

        tokio::fs::remove_file(&second).await.unwrap();
    }

    async fn write_pinned_known_hosts_keeps_different_repos_separate() {
        let path_a = write_pinned_known_hosts(987_654_321_004, "host-a", 22, "key-a")
            .await
            .unwrap();
        let path_b = write_pinned_known_hosts(987_654_321_005, "host-b", 22, "key-b")
            .await
            .unwrap();

        assert_ne!(path_a, path_b);
        assert_eq!(
            tokio::fs::read_to_string(&path_a).await.unwrap(),
            "host-a key-a\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(&path_b).await.unwrap(),
            "host-b key-b\n"
        );

        tokio::fs::remove_file(&path_a).await.unwrap();
        tokio::fs::remove_file(&path_b).await.unwrap();
    }

    #[cfg(unix)]
    async fn write_pinned_known_hosts_sets_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let repo_id = 987_654_321_006;
        let path = write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 AAAA")
            .await
            .unwrap();

        let file_mode = tokio::fs::metadata(&path)
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "pinned known_hosts file must be 0600");

        let dir_mode = tokio::fs::metadata(path.parent().unwrap())
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "pinned known_hosts dir must be 0700");

        tokio::fs::remove_file(&path).await.unwrap();
    }

    #[cfg(not(unix))]
    async fn write_pinned_known_hosts_sets_restrictive_permissions() {}

    async fn remove_pinned_known_hosts_deletes_the_file() {
        let repo_id = 987_654_321_007;
        let path = write_pinned_known_hosts(repo_id, "repo.example.com", 22, "ssh-ed25519 AAAA")
            .await
            .unwrap();
        assert!(tokio::fs::try_exists(&path).await.unwrap());

        remove_pinned_known_hosts(repo_id).await;

        assert!(!tokio::fs::try_exists(&path).await.unwrap());
    }

    async fn remove_pinned_known_hosts_is_a_noop_when_nothing_was_written() {
        // No known_hosts file was ever written for this repo_id - must not panic or error.
        remove_pinned_known_hosts(987_654_321_008).await;
    }
}

#[cfg(test)]
mod login_role_tests {
    use super::*;

    /// The append-only logins are one process-wide set, and the tests below
    /// change it, one of them by replacing all of it. Tests run on several
    /// threads, so each holds this while it does.
    static LOGIN_SET: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn own_the_login_set() -> std::sync::MutexGuard<'static, ()> {
        LOGIN_SET
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn a_login_uses_the_maintenance_key_only_while_it_is_append_only() {
        let _set = own_the_login_set();
        assert_eq!(key_role_for("role-test.lan", "borg"), KeyRole::Backup);

        set_login_append_only("role-test.lan", "borg", true);
        assert_eq!(key_role_for("role-test.lan", "borg"), KeyRole::Maintenance);
        // The host name is not case sensitive, the user is.
        assert_eq!(key_role_for("ROLE-TEST.lan", "borg"), KeyRole::Maintenance);
        assert_eq!(key_role_for("role-test.lan", "Borg"), KeyRole::Backup);
        // Another user on the same host is a different login.
        assert_eq!(key_role_for("role-test.lan", "root"), KeyRole::Backup);

        set_login_append_only("role-test.lan", "borg", false);
        assert_eq!(key_role_for("role-test.lan", "borg"), KeyRole::Backup);
    }

    #[test]
    fn startup_replaces_the_set_of_append_only_logins() {
        let _set = own_the_login_set();
        set_login_append_only("stale-test.lan", "borg", true);
        replace_append_only_logins([("fresh-test.lan".to_owned(), "borg".to_owned())]);
        assert_eq!(key_role_for("fresh-test.lan", "borg"), KeyRole::Maintenance);
        assert_eq!(key_role_for("stale-test.lan", "borg"), KeyRole::Backup);
        set_login_append_only("fresh-test.lan", "borg", false);
    }
}
