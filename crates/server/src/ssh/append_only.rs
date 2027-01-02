// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Setting append-only access up on a repository host, checking it, and taking
//! it away again, by editing the login's `~/.ssh/authorized_keys` over SFTP.
//!
//! The order of the steps keeps the server from locking itself out: the
//! maintenance key is added and proven first, and only then is the key the
//! agents use restricted, through the maintenance key. SFTP cannot replace a
//! file atomically, so the file as Assimilate first found it is copied to
//! [`BACKUP_COPY`] before anything changes.

use std::{future::Future, time::Duration};

use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::StatusCode,
};
use shared::{provider::RemoteBorg, ssh_host_keys::SshHostKeyScan};
use ssh_key::PublicKey;
use tracing::{info, warn};

use super::{
    KeyRole, SshClientHandler, SshError,
    authorized_keys::{self, AuthorizedKeysError, Restriction},
    certificates::CertificateError,
    connect_as, connect_with_password_pinned,
    host_certificates::ClockDifference,
    keys, open_sftp, write_and_close,
};

const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";

/// Where the file is kept as Assimilate first found it.
pub const BACKUP_COPY: &str = ".ssh/authorized_keys.assimilate-backup";

/// How long to wait for a host before giving up on it.
const HOST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why append-only could not be set up, checked or removed.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// Connecting, authenticating or an SFTP operation failed.
    #[error(transparent)]
    Ssh(#[from] SshError),
    /// A line for the host could not be built.
    #[error(transparent)]
    Keys(#[from] AuthorizedKeysError),
    /// The host did not answer in time.
    #[error("the host did not answer within {} seconds", HOST_TIMEOUT.as_secs())]
    Timeout,
    /// The maintenance key was added but the host does not accept it. The
    /// file was put back as it was.
    #[error(
        "the host did not accept the maintenance key after it was added; authorized_keys was put \
         back as it was"
    )]
    MaintenanceKeyRejected,
    /// What was written is not what is on the host when read back.
    #[error("authorized_keys on the host does not hold what was written")]
    NotWritten,
    /// The agents' key stopped authenticating after the change, so it was
    /// undone.
    #[error("the key the agents use stopped working after the change, so it was undone")]
    BackupKeyRejected,
    /// Someone else changed the file after the change that was to be undone.
    #[error("authorized_keys was changed by someone else meanwhile, so it was left as it is")]
    ChangedMeanwhile,
    /// The server's own key is not on the host and no password was given.
    #[error(
        "the server's key is not accepted by the host, or gets no SFTP session there; the SSH \
         password is needed once"
    )]
    NeedsPassword,
    /// A certificate could not be signed.
    #[error(transparent)]
    Certificate(#[from] CertificateError),
    /// The host trusts the authority's line but refuses its certificate.
    #[error(
        "the host refuses the certificate: its SSH server does not support certificates, or does \
         not allow them for this login; stay with the restricted key there"
    )]
    CertificateRejected,
    /// The host refuses the certificate because its clock is off.
    #[error("{0}")]
    HostClock(ClockDifference),
    /// The host let a command through that the certificate does not allow.
    #[error(
        "the host does not enforce the command in the certificate, so a certificate would open a \
         shell there; stay with the restricted key"
    )]
    CommandNotForced,
    /// The agents' key still gets in without a certificate.
    #[error(
        "the host still accepts the key the agents use after its line was removed, so another \
         file or setting there lets it in; authorized_keys was put back as it was"
    )]
    BackupKeyStillAccepted,
}

impl SetupError {
    /// This error, unless the host key is why the connection failed: that
    /// refusal is returned instead, for the caller to answer 409 with.
    ///
    /// # Errors
    ///
    /// Returns the host's scan for a refused host key.
    pub fn unless_refused(self) -> Result<Self, Box<SshHostKeyScan>> {
        match self {
            Self::Ssh(SshError::HostKey(scan)) => Err(scan),
            other => Ok(other),
        }
    }
}

/// The SSH login a setting covers.
#[derive(Debug, Clone, Copy)]
pub struct Login<'a> {
    /// Hostname the repositories use.
    pub host: &'a str,
    /// SSH user the repositories log in as.
    pub user: &'a str,
    /// SSH port.
    pub port: u16,
    /// The pinned host key, if the host has one.
    pub host_key: Option<&'a str>,
    /// The borg binary the host's provider needs, or `None` for plain `borg`.
    pub remote_borg: Option<RemoteBorg>,
}

/// How to get in when the maintenance key is not on the host yet.
#[derive(Clone, Copy)]
pub enum Access<'a> {
    /// The server's own key, which most hosts already accept.
    ServerKey,
    /// The login's SSH password, used once and not stored.
    Password(&'a str),
}

impl std::fmt::Debug for Access<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServerKey => f.write_str("ServerKey"),
            // The password is a secret: never shown, even in a debug print.
            Self::Password(_) => f.write_str("Password([REDACTED])"),
        }
    }
}

/// A change made to a host's `authorized_keys`, for [`undo`].
#[derive(Debug)]
pub struct KeysEdit {
    before: String,
    after: String,
    editor: Editor,
}

/// Who can edit the file as the change left it.
enum Editor {
    /// The server, logging in anew with this key.
    Key(KeyRole),
    /// Only the session that made the change, which is still open: the file
    /// may no longer let any key of the server's in for SFTP.
    Session(Box<EditingSession>),
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(role) => f.debug_tuple("Key").field(role).finish(),
            Self::Session(_) => f.write_str("Session"),
        }
    }
}

/// An SFTP channel and the session it is on, which closes it when dropped.
struct EditingSession {
    sftp: SftpSession,
    _session: russh::client::Handle<SshClientHandler>,
}

impl KeysEdit {
    /// Whether the login took certificates before the change.
    #[must_use]
    pub fn had_certificates(&self) -> bool {
        authorized_keys::trusts_some_ca(&self.before)
    }
}

/// What a connection check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// Whether the key the agents use is accepted.
    pub backup_key_ok: bool,
    /// Whether the maintenance key is accepted.
    pub maintenance_key_ok: bool,
    /// Whether the host's `authorized_keys` carries the restriction for
    /// exactly the repositories asked about.
    pub restriction_in_place: bool,
    /// What went wrong, if something did.
    pub error: Option<String>,
}

pub(super) async fn timed<T, E>(fut: impl Future<Output = Result<T, E>>) -> Result<T, SetupError>
where
    SetupError: From<E>,
{
    tokio::time::timeout(HOST_TIMEOUT, fut)
        .await
        .map_err(|_| SetupError::Timeout)?
        .map_err(SetupError::from)
}

/// Gives a call to the host up after [`HOST_TIMEOUT`]. A read or write that
/// stalls instead of failing would otherwise hold the login's lock, and for
/// turning append-only off every sibling repository's, until the server
/// restarted.
pub(super) async fn bounded<T>(fut: impl Future<Output = T>) -> Result<T, SetupError> {
    tokio::time::timeout(HOST_TIMEOUT, fut)
        .await
        .map_err(|_| SetupError::Timeout)
}

pub(super) async fn connect_role(
    role: KeyRole,
    login: Login<'_>,
) -> Result<russh::client::Handle<SshClientHandler>, SetupError> {
    timed(connect_as(
        role,
        login.host,
        login.user,
        login.port,
        login.host_key.map(str::to_owned),
    ))
    .await
}

pub(super) async fn read_authorized_keys(sftp: &SftpSession) -> Result<String, SetupError> {
    bounded(read_authorized_keys_unbounded(sftp)).await?
}

async fn read_authorized_keys_unbounded(sftp: &SftpSession) -> Result<String, SetupError> {
    match sftp.try_exists(AUTHORIZED_KEYS).await {
        Ok(true) => {}
        Ok(false) => return Ok(String::new()),
        Err(e) => {
            return Err(SshError::Sftp(format!("failed to look for authorized_keys: {e}")).into());
        }
    }
    let bytes = sftp
        .read(AUTHORIZED_KEYS)
        .await
        .map_err(|e| SshError::Sftp(format!("failed to read authorized_keys: {e}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Replaces the file at `path` with `bytes`, creating it if need be.
///
/// `SftpSession::write` opens a file for writing only: it neither creates a
/// missing file nor truncates an existing one, so a shorter text would leave
/// the end of the old one behind. `create` does both.
pub(super) async fn put(sftp: &SftpSession, path: &str, bytes: &[u8]) -> Result<(), SetupError> {
    bounded(put_unbounded(sftp, path, bytes)).await??;
    Ok(())
}

async fn put_unbounded(sftp: &SftpSession, path: &str, bytes: &[u8]) -> Result<(), SshError> {
    let file = sftp
        .create(path)
        .await
        .map_err(|e| SshError::Sftp(format!("failed to open {path}: {e}")))?;
    write_and_close(file, bytes)
        .await
        .map_err(|e| SshError::Sftp(format!("failed to save {path}: {e}")))
}

pub(super) async fn write_authorized_keys(
    sftp: &SftpSession,
    text: &str,
) -> Result<(), SetupError> {
    if let Err(e) = bounded(sftp.create_dir(".ssh")).await?.as_ref() {
        tracing::debug!(error = %e, "sftp create_dir .ssh failed (may already exist)");
    }
    put(sftp, AUTHORIZED_KEYS, text.as_bytes()).await?;
    let written = read_authorized_keys(sftp).await?;
    if written == text {
        Ok(())
    } else {
        Err(SetupError::NotWritten)
    }
}

/// Writes `text` back after a write failed, which can leave the file empty:
/// SFTP truncates it before writing. A failure here is logged, since the
/// first state of the file is in [`BACKUP_COPY`].
pub(super) async fn put_back(sftp: &SftpSession, text: &str, why: &str) {
    if let Err(e) = write_authorized_keys(sftp, text).await {
        warn!(error = %e, "could not put authorized_keys back after {why}");
    }
}

/// Keeps the first state of the file Assimilate saw. A later change never
/// overwrites it, so it stays the way back to what the admin had.
async fn keep_first_copy(sftp: &SftpSession, original: &str) {
    let exists = bounded(sftp.try_exists(BACKUP_COPY))
        .await
        .and_then(|found| found.map_err(|e| SetupError::Ssh(SshError::Sftp(e.to_string()))));
    match exists {
        Ok(false) => {
            if let Err(e) = put(sftp, BACKUP_COPY, original.as_bytes()).await {
                warn!(error = %e, "could not keep a copy of authorized_keys");
            }
        }
        Ok(true) => {}
        Err(e) => warn!(error = %e, "could not look for the authorized_keys copy"),
    }
}

/// A refused key means the password is needed; any other failure is kept.
fn needs_password_if_refused(error: SetupError) -> SetupError {
    match error {
        SetupError::Ssh(SshError::Auth(_)) => SetupError::NeedsPassword,
        other => other,
    }
}

/// Why a key could not be used after the file was written: `rejected` when the
/// host refused it, the failure itself when the host could not be reached to
/// say. The file is put back either way, since access cannot be confirmed.
fn rejected_if_refused(error: SetupError, rejected: SetupError) -> SetupError {
    match error {
        SetupError::Ssh(SshError::Auth(_)) => rejected,
        other => other,
    }
}

/// The session and SFTP channel for editing the file: the maintenance key's
/// when the host already accepts it, otherwise `access`.
async fn editor(
    login: Login<'_>,
    access: Access<'_>,
) -> Result<(russh::client::Handle<SshClientHandler>, SftpSession, bool), SetupError> {
    match connect_role(KeyRole::Maintenance, login).await {
        Ok(session) => {
            let sftp = timed(open_sftp(&session)).await?;
            return Ok((session, sftp, true));
        }
        // Only a refused key means it is not set up yet; a host that does not
        // answer is reported as that, not as a missing password.
        Err(SetupError::Ssh(SshError::Auth(_))) => {}
        Err(other) => return Err(other),
    }
    let session = match access {
        // Only a refused key means the password is needed; a host that does
        // not answer is a different problem and is reported as such.
        Access::ServerKey => connect_role(KeyRole::Backup, login)
            .await
            .map_err(needs_password_if_refused)?,
        Access::Password(password) => {
            timed(connect_with_password_pinned(
                login.host,
                login.user,
                login.port,
                password,
                login.host_key.map(str::to_owned),
            ))
            .await?
        }
    };
    let sftp = timed(open_sftp(&session))
        .await
        .map_err(|e| match (access, e) {
            // A restricted server key authenticates but gets the forced command
            // instead of the SFTP subsystem.
            (Access::ServerKey, SetupError::Ssh(SshError::Sftp(_))) => SetupError::NeedsPassword,
            (_, e) => e,
        })?;
    Ok((session, sftp, false))
}

/// Makes the login append-only for the repositories at `repo_paths`.
///
/// Safe to run again: it brings the host's file in line with the current set
/// of repositories, which is how a newly added repository is let in.
///
/// Returns the change, so a caller that cannot record it can [`undo`] it.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed. A key the host turns
/// out to refuse is taken back out, so the host is not left unusable. So is a
/// write the host does not keep ([`SetupError::NotWritten`]) after the
/// maintenance key is proven. If putting the file back fails as well,
/// [`BACKUP_COPY`] holds it as it first was.
pub async fn enable(
    login: Login<'_>,
    repo_paths: &[String],
    access: Access<'_>,
) -> Result<KeysEdit, SetupError> {
    // The steps hold russh's connection state across many awaits, which makes
    // the future large; boxing it keeps every caller's future small.
    Box::pin(enable_steps(login, repo_paths, access)).await
}

async fn enable_steps(
    login: Login<'_>,
    repo_paths: &[String],
    access: Access<'_>,
) -> Result<KeysEdit, SetupError> {
    let maintenance = keys::ensure_maintenance_key().await?.public_key().clone();
    let backup = keys::read_backup_public_key().await?;
    // Refuse a path that cannot be put in a forced command before touching
    // the host.
    let restricted_line = authorized_keys::restricted_line(&backup, login.remote_borg, repo_paths)?;

    let original = install_maintenance_key(login, access, &maintenance).await?;

    // From here on the maintenance key does the editing.
    let (_session, sftp) = editing_session(login).await?;
    let current = read_authorized_keys(&sftp).await?;
    let restricted = authorized_keys::with_restricted_line(
        &authorized_keys::with_maintenance_key(&current, &maintenance),
        &backup,
        &restricted_line,
    );
    if let Err(e) = write_authorized_keys(&sftp, &restricted).await {
        put_back(&sftp, &current, "the restriction was not written").await;
        return Err(e);
    }

    if let Err(e) = connect_role(KeyRole::Backup, login).await {
        put_back(&sftp, &current, "the backup key was rejected").await;
        return Err(rejected_if_refused(e, SetupError::BackupKeyRejected));
    }
    info!(
        host = login.host,
        user = login.user,
        "append-only set up on the host"
    );
    Ok(KeysEdit {
        before: original,
        after: restricted,
        editor: Editor::Key(KeyRole::Maintenance),
    })
}

/// A session with the maintenance key and an SFTP channel on it, for editing
/// the file. The session is returned too, since dropping it closes the channel.
pub(super) async fn editing_session(
    login: Login<'_>,
) -> Result<(russh::client::Handle<SshClientHandler>, SftpSession), SetupError> {
    let session = connect_role(KeyRole::Maintenance, login).await?;
    let sftp = timed(open_sftp(&session)).await?;
    Ok((session, sftp))
}

/// Puts the maintenance key on the host and proves it, unless the host accepts
/// it already. Returns the file as it was before.
pub(super) async fn install_maintenance_key(
    login: Login<'_>,
    access: Access<'_>,
    maintenance: &PublicKey,
) -> Result<String, SetupError> {
    let (entry, entry_sftp, entered_with_maintenance_key) = editor(login, access).await?;

    let original = read_authorized_keys(&entry_sftp).await?;
    keep_first_copy(&entry_sftp, &original).await;

    if !entered_with_maintenance_key {
        if let Err(e) = write_authorized_keys(
            &entry_sftp,
            &authorized_keys::with_maintenance_key(&original, maintenance),
        )
        .await
        {
            put_back(
                &entry_sftp,
                &original,
                "the maintenance key was not written",
            )
            .await;
            return Err(e);
        }
        if let Err(e) = connect_role(KeyRole::Maintenance, login).await {
            put_back(&entry_sftp, &original, "the maintenance key was rejected").await;
            return Err(rejected_if_refused(e, SetupError::MaintenanceKeyRejected));
        }
    }
    drop(entry_sftp);
    drop(entry);
    Ok(original)
}

/// The file as Assimilate first found it, or an empty text if there is no copy.
async fn read_first_copy(sftp: &SftpSession) -> Result<String, SetupError> {
    match bounded(sftp.read(BACKUP_COPY)).await? {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Ok(String::new())
        }
        Err(e) => Err(SshError::Sftp(format!("failed to read {BACKUP_COPY}: {e}")).into()),
    }
}

/// Takes append-only away: the agents' key gets the line back it had before,
/// or one that limits it to the repositories at `repo_paths`, and the
/// maintenance key is removed from the host. See
/// [`authorized_keys::lines_without_append_only`].
///
/// Returns the change, so a caller that cannot record it can [`undo`] it.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed. A key the host
/// refuses, or a write it does not keep, is undone by putting the file back as
/// it was; if that fails as well, [`BACKUP_COPY`] holds its first state.
pub async fn disable(
    login: Login<'_>,
    repo_paths: &[String],
    access: Access<'_>,
) -> Result<KeysEdit, SetupError> {
    // The steps hold russh's connection state across many awaits, which makes
    // the future large; boxing it keeps every caller's future small.
    Box::pin(disable_steps(login, repo_paths, access)).await
}

async fn disable_steps(
    login: Login<'_>,
    repo_paths: &[String],
    access: Access<'_>,
) -> Result<KeysEdit, SetupError> {
    let maintenance = keys::ensure_maintenance_key().await?.public_key().clone();
    let backup = keys::read_backup_public_key().await?;

    let (session, sftp, _) = editor(login, access).await?;
    let current = read_authorized_keys(&sftp).await?;
    keep_first_copy(&sftp, &current).await;
    let backup_lines = authorized_keys::lines_without_append_only(
        &read_first_copy(&sftp).await?,
        &backup,
        login.remote_borg,
        repo_paths,
    )?;
    let restored =
        authorized_keys::without_append_only(&current, &backup, &maintenance, &backup_lines);
    if let Err(e) = write_authorized_keys(&sftp, &restored).await {
        put_back(&sftp, &current, "the change was not written").await;
        return Err(e);
    }

    // The session that did the editing is still open, so a key the host turns
    // out to refuse can be put back as it was: leaving it would drop the
    // restriction while the database still says it is in place.
    if !backup_lines.is_empty()
        && let Err(e) = connect_role(KeyRole::Backup, login).await
    {
        put_back(&sftp, &current, "the backup key was rejected").await;
        return Err(rejected_if_refused(e, SetupError::BackupKeyRejected));
    }
    info!(
        host = login.host,
        user = login.user,
        "append-only removed from the host"
    );
    Ok(KeysEdit {
        before: current,
        after: restored,
        editor: Editor::Session(Box::new(EditingSession {
            sftp,
            _session: session,
        })),
    })
}

/// Puts a host's `authorized_keys` back as it was before `edit`, and returns
/// how the agents' key is restricted again. A file that is no longer as `edit`
/// left it is not touched: someone else's change would be lost.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed. The file is then as
/// `edit` left it, unless the host did not keep that either.
pub async fn undo(login: Login<'_>, edit: &KeysEdit) -> Result<Restriction, SetupError> {
    // Boxed for the same reason as `enable`: the connection state makes it large.
    Box::pin(undo_steps(login, edit)).await
}

async fn undo_steps(login: Login<'_>, edit: &KeysEdit) -> Result<Restriction, SetupError> {
    let backup = keys::read_backup_public_key().await?;
    match &edit.editor {
        Editor::Session(open) => write_undone(&open.sftp, edit).await?,
        Editor::Key(role) => {
            let session = connect_role(*role, login).await?;
            let sftp = timed(open_sftp(&session)).await?;
            write_undone(&sftp, edit).await?;
        }
    }
    info!(
        host = login.host,
        user = login.user,
        "change to authorized_keys undone"
    );
    Ok(authorized_keys::restriction_of(&edit.before, &backup))
}

async fn write_undone(sftp: &SftpSession, edit: &KeysEdit) -> Result<(), SetupError> {
    if read_authorized_keys(sftp).await? != edit.after {
        return Err(SetupError::ChangedMeanwhile);
    }
    if let Err(e) = write_authorized_keys(sftp, &edit.before).await {
        put_back(sftp, &edit.after, "the change was not undone").await;
        return Err(e);
    }
    Ok(())
}

/// Tries both keys against the host and reads its `authorized_keys`.
///
/// This cannot prove that borg refuses deletions - borg offers no way to ask -
/// but the file shows whether the restriction is installed.
pub async fn check(login: Login<'_>, repo_paths: &[String]) -> CheckResult {
    // Boxed for the same reason as `enable`: the connection state makes it large.
    Box::pin(check_steps(login, repo_paths)).await
}

async fn check_steps(login: Login<'_>, repo_paths: &[String]) -> CheckResult {
    let backup_key_ok = connect_role(KeyRole::Backup, login).await.is_ok();

    let (maintenance_key_ok, restriction_in_place, error) = match inspect(login, repo_paths).await {
        Ok(found) => (
            true,
            found == Inspection::InPlace,
            (found == Inspection::UnrestrictedCopy).then(|| UNRESTRICTED_COPY.to_owned()),
        ),
        Err(e) => (false, false, Some(e.to_string())),
    };
    let error = error.or_else(|| {
        (!backup_key_ok).then(|| "the key the agents use is not accepted by the host".to_owned())
    });

    CheckResult {
        backup_key_ok,
        maintenance_key_ok,
        restriction_in_place,
        error,
    }
}

/// What the host's `authorized_keys` says about the restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inspection {
    /// The agents' key is restricted as it should be, and only that way.
    InPlace,
    /// The restriction is there, and so is the key without it.
    UnrestrictedCopy,
    /// The restriction is missing or not the one asked about.
    Missing,
}

const UNRESTRICTED_COPY: &str = "the key the agents use is restricted, but authorized_keys also \
                                 holds it without the restriction (as another line, or in RFC \
                                 4716 format), which gets around it; select Reapply to remove \
                                 that copy";

async fn inspect(login: Login<'_>, repo_paths: &[String]) -> Result<Inspection, SetupError> {
    let backup: PublicKey = keys::read_backup_public_key().await?;
    let session = connect_role(KeyRole::Maintenance, login).await?;
    let sftp = timed(open_sftp(&session)).await?;
    let text = read_authorized_keys(&sftp).await?;
    Ok(inspect_text(&text, &backup, login.remote_borg, repo_paths))
}

fn inspect_text(
    text: &str,
    backup: &PublicKey,
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> Inspection {
    let restricted = authorized_keys::restricted_line(backup, remote_borg, repo_paths)
        .is_ok_and(|line| text.lines().any(|l| l.trim() == line));
    if !restricted {
        Inspection::Missing
    } else if authorized_keys::has_unrestricted_copy(text, backup) {
        Inspection::UnrestrictedCopy
    } else {
        Inspection::InPlace
    }
}

/// Whether the file restricts the agents' key to append-only access to
/// exactly `repo_paths`, through the provider's borg, and holds it in no other
/// way.
#[must_use]
pub fn restriction_covers(
    text: &str,
    backup: &PublicKey,
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> bool {
    inspect_text(text, backup, remote_borg, repo_paths) == Inspection::InPlace
}

#[cfg(test)]
mod tests {
    use rand::{rand_core::UnwrapErr, rngs::SysRng};
    use ssh_key::{Algorithm, PrivateKey};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_call_to_the_host_that_never_answers_is_given_up_on() {
        let result = bounded(std::future::pending::<()>()).await;
        assert!(matches!(result, Err(SetupError::Timeout)), "{result:?}");

        let answered = bounded(std::future::ready(7)).await;
        assert!(matches!(answered, Ok(7)), "{answered:?}");
    }

    #[test]
    fn a_host_that_could_not_be_reached_is_not_reported_as_refusing_a_key() {
        assert!(matches!(
            rejected_if_refused(
                SetupError::Ssh(SshError::Auth("no".to_owned())),
                SetupError::BackupKeyRejected
            ),
            SetupError::BackupKeyRejected
        ));
        assert!(matches!(
            rejected_if_refused(SetupError::Timeout, SetupError::BackupKeyRejected),
            SetupError::Timeout
        ));
    }

    #[test]
    fn only_a_refused_key_turns_into_a_request_for_the_password() {
        assert!(matches!(
            needs_password_if_refused(SetupError::Ssh(SshError::Auth("no".to_owned()))),
            SetupError::NeedsPassword
        ));
        assert!(matches!(
            needs_password_if_refused(SetupError::Timeout),
            SetupError::Timeout
        ));
        assert!(matches!(
            needs_password_if_refused(SetupError::Ssh(SshError::Connection("down".to_owned()))),
            SetupError::Ssh(SshError::Connection(_))
        ));
    }

    fn key() -> PublicKey {
        let mut key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();
        key.set_comment("assimilate-server");
        key
    }

    #[test]
    fn the_password_is_not_in_a_debug_print() {
        let printed = format!("{:?}", Access::Password("hunter2"));
        assert!(!printed.contains("hunter2"), "{printed}");
        assert_eq!(format!("{:?}", Access::ServerKey), "ServerKey");
    }

    #[test]
    fn the_restriction_covers_the_repositories_it_was_written_for() {
        let backup = key();
        let paths = vec!["/srv/a".to_owned(), "/srv/b".to_owned()];
        let text = authorized_keys::with_restricted_backup_key("", &backup, None, &paths).unwrap();
        assert!(restriction_covers(&text, &backup, None, &paths));
    }

    #[test]
    fn a_restriction_for_other_repositories_does_not_count() {
        let backup = key();
        let text =
            authorized_keys::with_restricted_backup_key("", &backup, None, &["/srv/a".to_owned()])
                .unwrap();
        assert!(!restriction_covers(
            &text,
            &backup,
            None,
            &["/srv/a".to_owned(), "/srv/b".to_owned()]
        ));
    }

    #[test]
    fn a_plain_key_is_not_a_restriction() {
        let backup = key();
        let text = format!("{}\n", backup.to_openssh().unwrap());
        assert!(!restriction_covers(
            &text,
            &backup,
            None,
            &["/srv/a".to_owned()]
        ));
    }

    #[test]
    fn an_unusable_path_is_never_covered() {
        let backup = key();
        let text =
            authorized_keys::with_restricted_backup_key("", &backup, None, &["/srv/a".to_owned()])
                .unwrap();
        assert!(!restriction_covers(
            &text,
            &backup,
            None,
            &["/srv/\"a".to_owned()]
        ));
    }

    #[test]
    fn a_restriction_that_runs_another_borg_does_not_count() {
        let backup = key();
        let paths = vec!["./backups/a".to_owned()];
        let hetzner = Some(RemoteBorg::HetznerBorg14);
        let text =
            authorized_keys::with_restricted_backup_key("", &backup, hetzner, &paths).unwrap();
        assert!(restriction_covers(&text, &backup, hetzner, &paths));
        assert!(!restriction_covers(&text, &backup, None, &paths));
    }
}
