// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Switching an append-only login from the restricted key to certificates.
//!
//! The host then holds one line that trusts the server's certificate
//! authority and none for the key the agents use. That line is added and
//! proven with a real certificate login first ([`offer`]); only once the
//! caller has recorded the switch, so that the agents are offered
//! certificates, is the key taken out ([`retire_backup_key`]). Both ways in
//! work in between, so a job that logs in meanwhile is not refused.

use std::sync::Arc;

use russh_sftp::client::SftpSession;
use shared::time::{SignedDuration, Timestamp, seconds};
use tracing::info;

use super::{
    KeyRole, SshClientHandler, SshError,
    append_only::{
        Access, CheckResult, Login, SetupError, bounded, connect_role, editing_session,
        install_maintenance_key, put, put_back, read_authorized_keys, timed, write_authorized_keys,
    },
    authorized_keys,
    certificates::{Authority, CLOCK_TOLERANCE, Holder, Scope},
    exec_command_with_input, keys, load_private_key, open_session,
};

/// What the certificate login asks the host to run. A host that enforces the
/// certificate's command runs borg instead and never prints it.
const MARKER: &str = "assimilate-command-not-forced";

/// A file written only to read the host's clock off it.
const CLOCK_FILE: &str = ".ssh/assimilate-clock";

/// How exactly a file's time tells the host's clock.
const CLOCK_PRECISION: SignedDuration = seconds(10);

/// How far a host's clock is from the server's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockDifference {
    ahead: SignedDuration,
}

impl ClockDifference {
    /// The difference, if it is why a certificate signed just now is refused.
    fn that_refuses(host: Timestamp, server: Timestamp) -> Option<Self> {
        let ahead = host.since(server);
        (ahead.abs().saturating_add(CLOCK_PRECISION) >= CLOCK_TOLERANCE).then_some(Self { ahead })
    }
}

impl std::fmt::Display for ClockDifference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let minutes = self
            .ahead
            .abs()
            .as_secs()
            .saturating_add(30)
            .saturating_div(60);
        let direction = if self.ahead.is_negative() {
            "behind"
        } else {
            "ahead of"
        };
        write!(
            f,
            "the host refuses the certificate because the clocks differ: its clock is {minutes} \
             minutes {direction} the server's, and a certificate allows less than {}; set the \
             clock on the host or the server",
            CLOCK_TOLERANCE.as_mins()
        )
    }
}

/// Logs in with a certificate for `repo_paths` as an agent's job does, and
/// makes sure the host runs the certificate's command and no other.
async fn prove(login: Login<'_>, repo_paths: &[String], ca: &Authority) -> Result<(), SetupError> {
    let certificate = ca.sign(
        &keys::read_backup_public_key().await?,
        Holder::Check,
        Scope {
            user: login.user,
            remote_borg: login.remote_borg,
            repo_paths,
        },
    )?;
    let session = timed(connect_with(login, certificate)).await?;
    let asked = format!("echo {MARKER}");
    let (_, stdout, _) = timed(exec_command_with_input(&session, &asked, Some(b""))).await?;
    if stdout.contains(MARKER) {
        return Err(SetupError::CommandNotForced);
    }
    Ok(())
}

async fn connect_with(
    login: Login<'_>,
    certificate: ssh_key::Certificate,
) -> Result<russh::client::Handle<SshClientHandler>, SshError> {
    let host_key = login.host_key.map(str::to_owned);
    let mut session = open_session(login.host, login.port, host_key).await?;
    let key = Arc::new(load_private_key(KeyRole::Backup).await?);
    let result = session
        .authenticate_openssh_cert(login.user, key, certificate)
        .await
        .map_err(|e| SshError::Auth(e.to_string()))?;
    if result.success() {
        Ok(session)
    } else {
        Err(SshError::Auth("the certificate was refused".to_owned()))
    }
}

/// Why the host refused the certificate, when that is what `error` says.
async fn explain(error: SetupError, sftp: &SftpSession) -> SetupError {
    let SetupError::Ssh(SshError::Auth(_)) = error else {
        return error;
    };
    match host_clock(sftp).await {
        Ok(Some(host)) => ClockDifference::that_refuses(host, Timestamp::now())
            .map_or(SetupError::CertificateRejected, SetupError::HostClock),
        Ok(None) => SetupError::CertificateRejected,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the host's clock");
            SetupError::CertificateRejected
        }
    }
}

/// The host's clock, by the time it gives a file written now.
async fn host_clock(sftp: &SftpSession) -> Result<Option<Timestamp>, SetupError> {
    put(sftp, CLOCK_FILE, b"").await?;
    let written = bounded(sftp.metadata(CLOCK_FILE)).await?;
    if let Err(e) = bounded(sftp.remove_file(CLOCK_FILE)).await? {
        tracing::warn!(error = %e, "could not remove {CLOCK_FILE} from the host");
    }
    let modified = written
        .map_err(|e| SshError::Sftp(format!("failed to look at {CLOCK_FILE}: {e}")))?
        .mtime;
    Ok(modified.and_then(|at| Timestamp::from_unix_secs(i64::from(at))))
}

/// Has the host trust `ca` and proves that a certificate gets in. The
/// restricted key keeps working next to it, and so do the certificates of an
/// older authority.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed, among them that the
/// host does not support certificates or that its clock is off. The file is
/// then put back as it was.
pub async fn offer(
    login: Login<'_>,
    repo_paths: &[String],
    ca: &Authority,
    access: Access<'_>,
) -> Result<(), SetupError> {
    // Boxed as in `append_only::enable`: the connection state makes it large.
    Box::pin(offer_steps(login, repo_paths, ca, access)).await
}

async fn offer_steps(
    login: Login<'_>,
    repo_paths: &[String],
    ca: &Authority,
    access: Access<'_>,
) -> Result<(), SetupError> {
    // Refuse a path that cannot be put in a certificate before touching the
    // host.
    authorized_keys::forced_command(login.remote_borg, repo_paths)?;
    let maintenance = keys::ensure_maintenance_key().await?.public_key().clone();
    install_maintenance_key(login, access, &maintenance).await?;

    let (_session, sftp) = editing_session(login).await?;
    let current = read_authorized_keys(&sftp).await?;
    let trusting = authorized_keys::with_ca(
        &authorized_keys::with_maintenance_key(&current, &maintenance),
        ca.public_key(),
    );
    if let Err(e) = write_authorized_keys(&sftp, &trusting).await {
        put_back(&sftp, &current, "the certificate authority was not written").await;
        return Err(e);
    }
    if let Err(e) = prove(login, repo_paths, ca).await {
        let e = explain(e, &sftp).await;
        put_back(&sftp, &current, "the certificate was not proven").await;
        return Err(e);
    }
    info!(
        host = login.host,
        user = login.user,
        "the host accepts certificates"
    );
    Ok(())
}

/// Takes the key the agents use out of the file, and any older authority, and
/// makes sure the host refuses the key from then on.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed, among them that the
/// host accepts the key all the same. The file is then put back as it was.
pub async fn retire_backup_key(login: Login<'_>, ca: &Authority) -> Result<(), SetupError> {
    Box::pin(retire_backup_key_steps(login, ca)).await
}

async fn retire_backup_key_steps(login: Login<'_>, ca: &Authority) -> Result<(), SetupError> {
    let backup = keys::read_backup_public_key().await?;
    let (_session, sftp) = editing_session(login).await?;
    let current = read_authorized_keys(&sftp).await?;
    let only = authorized_keys::only_certificates(
        &authorized_keys::with_ca(&current, ca.public_key()),
        &backup,
        ca.public_key(),
    );
    if let Err(e) = write_authorized_keys(&sftp, &only).await {
        put_back(&sftp, &current, "the agents' key was not taken out").await;
        return Err(e);
    }
    if let Err(e) = backup_key_refused(login).await {
        put_back(&sftp, &current, "the agents' key was not refused").await;
        return Err(e);
    }
    info!(
        host = login.host,
        user = login.user,
        "the host accepts the agents' key only with a certificate"
    );
    Ok(())
}

/// Makes sure the host refuses the agents' key without a certificate.
async fn backup_key_refused(login: Login<'_>) -> Result<(), SetupError> {
    match connect_role(KeyRole::Backup, login).await {
        Ok(_) => Err(SetupError::BackupKeyStillAccepted),
        Err(SetupError::Ssh(SshError::Auth(_))) => Ok(()),
        Err(other) => Err(other),
    }
}

/// Has the host stop trusting Assimilate's certificate authority. For a login
/// whose restricted key is back in place.
///
/// # Errors
///
/// Returns a [`SetupError`] naming the step that failed. The file is then put
/// back as it was.
pub async fn retire_ca(login: Login<'_>) -> Result<(), SetupError> {
    Box::pin(retire_ca_steps(login)).await
}

async fn retire_ca_steps(login: Login<'_>) -> Result<(), SetupError> {
    let (_session, sftp) = editing_session(login).await?;
    let current = read_authorized_keys(&sftp).await?;
    if let Err(e) = write_authorized_keys(&sftp, &authorized_keys::without_ca(&current)).await {
        put_back(&sftp, &current, "the certificate authority was not removed").await;
        return Err(e);
    }
    Ok(())
}

const KEY_IS_BACK: &str = "the host accepts the key the agents use without a certificate again, \
                           which gets around the certificates; select Reapply to remove its line";
const KEY_LINE_IS_BACK: &str = "authorized_keys holds the key the agents use again, which can get \
                                around the certificates; select Reapply to remove its line";
const CA_MISSING: &str = "authorized_keys does not trust the server's certificate authority; \
                          select Reapply to add its line";

/// Checks a login that takes certificates: that one gets in, that the
/// maintenance key does, and that the agents' key alone does not.
pub async fn check(login: Login<'_>, repo_paths: &[String], ca: &Authority) -> CheckResult {
    Box::pin(check_steps(login, repo_paths, ca)).await
}

async fn check_steps(login: Login<'_>, repo_paths: &[String], ca: &Authority) -> CheckResult {
    let proven = prove(login, repo_paths, ca).await;
    let backup_key_ok = proven.is_ok();
    let (_session, sftp) = match editing_session(login).await {
        Ok(session) => session,
        Err(e) => {
            return CheckResult {
                backup_key_ok,
                maintenance_key_ok: false,
                restriction_in_place: false,
                error: Some(e.to_string()),
            };
        }
    };
    let weakness = weakness(login, &sftp, ca).await;
    let restriction_in_place = matches!(weakness, Ok(None));
    let error = match (weakness, proven) {
        (Ok(None), Ok(())) => None,
        (Ok(None), Err(e)) => Some(explain(e, &sftp).await.to_string()),
        (Ok(Some(weakness)), _) => Some(weakness.to_owned()),
        (Err(e), _) => Some(e.to_string()),
    };
    CheckResult {
        backup_key_ok,
        maintenance_key_ok: true,
        restriction_in_place,
        error,
    }
}

/// What the host lets in, or does not, that it should not or should.
async fn weakness(
    login: Login<'_>,
    sftp: &SftpSession,
    ca: &Authority,
) -> Result<Option<&'static str>, SetupError> {
    match backup_key_refused(login).await {
        Ok(()) => {}
        Err(SetupError::BackupKeyStillAccepted) => return Ok(Some(KEY_IS_BACK)),
        Err(other) => return Err(other),
    }
    let backup = keys::read_backup_public_key().await?;
    let text = read_authorized_keys(sftp).await?;
    Ok(if authorized_keys::holds_backup_key(&text, &backup) {
        Some(KEY_LINE_IS_BACK)
    } else if authorized_keys::trusts_ca(&text, ca.public_key()) {
        None
    } else {
        Some(CA_MISSING)
    })
}

#[cfg(test)]
mod tests {
    use shared::time::minutes;

    use super::*;

    #[test]
    fn a_clock_that_is_off_is_told_from_one_that_is_not() {
        let now = Timestamp::now();
        let differs = |by| ClockDifference::that_refuses(now.saturating_add(by), now);
        assert_eq!(differs(minutes(4)), None);
        assert_eq!(differs(minutes(-4)), None);
        let ahead = differs(minutes(7)).unwrap().to_string();
        assert!(ahead.contains("7 minutes ahead of the server's"), "{ahead}");
        let behind = differs(minutes(-65)).unwrap().to_string();
        assert!(
            behind.contains("65 minutes behind the server's"),
            "{behind}"
        );
    }
}
