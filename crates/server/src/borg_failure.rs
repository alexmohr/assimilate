// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a failed borg command may tell a user.
//!
//! borg's and ssh's own output names repository addresses, host paths and key
//! files. It belongs in the server log. A user gets one of the known causes
//! below, worded by this server, or a text that says nothing about the cause.

use shared::types::SystemEventType;

use crate::error::ApiError;

/// Shown for a stored failure whose cause is not one of [`BorgFailure`]'s.
const UNKNOWN_CAUSE: &str = "the operation failed; an administrator can see the details";

/// How the stored text of a failure whose detail is not for every user
/// begins: the `Display` prefixes of [`ApiError`], and the text servers
/// before this rule put in front of borg's stderr.
const DETAIL_MARKERS: [&str; 6] = [
    "internal error: ",
    "bad gateway: ",
    "database error: ",
    "conflict: ",
    "not found: ",
    "could not run borg: ",
];

/// Why a borg command failed, as far as its stderr says.
///
/// The `Display` text is safe to show to anyone who may use the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BorgFailure {
    /// The archive is not in the repository.
    #[error("Archive does not exist in the repository")]
    ArchiveMissing,
    /// The archive holds nothing at the requested path.
    #[error("path not found in archive")]
    PathMissing,
    /// Another borg process holds the repository's lock.
    #[error("repository is locked by another operation")]
    Locked,
    /// The stored passphrase does not open the repository.
    #[error("the stored passphrase does not open the repository")]
    WrongPassphrase,
    /// The repository host presents another key than the pinned one.
    #[error("SSH connection failed: the repository host's key could not be verified")]
    HostKeyRejected,
    /// The repository host refused the server's SSH key.
    #[error("SSH connection failed: the repository host refused the server's key")]
    LoginRefused,
    /// The repository host did not answer.
    #[error("SSH connection failed: the repository host could not be reached")]
    HostUnreachable,
    /// There is no borg repository at the configured path.
    #[error("no borg repository was found at the configured path")]
    RepositoryMissing,
}

impl BorgFailure {
    const ALL: [Self; 8] = [
        Self::ArchiveMissing,
        Self::PathMissing,
        Self::Locked,
        Self::WrongPassphrase,
        Self::HostKeyRejected,
        Self::LoginRefused,
        Self::HostUnreachable,
        Self::RepositoryMissing,
    ];

    /// The cause `stderr` names, or `None` when it is none of the known ones.
    /// Also recognises its own texts, which is what a stored failure holds.
    #[must_use]
    pub fn from_stderr(stderr: &str) -> Option<Self> {
        let own = Self::ALL
            .into_iter()
            .find(|cause| stderr.contains(&cause.to_string()));
        if own.is_some() {
            return own;
        }
        let lower = stderr.to_lowercase();
        let has = |text: &str| lower.contains(text);
        if stderr.contains("Archive") && has("does not exist")
            // Borg 2's words for it.
            || has("needed to match precisely one archive, but matched 0")
        {
            Some(Self::ArchiveMissing)
        } else if has("never matched") {
            // `borg extract` of a path the archive does not hold extracts
            // nothing and exits with a warning instead of an error.
            Some(Self::PathMissing)
        } else if is_lock_error(stderr) {
            Some(Self::Locked)
        } else if has("passphrase") && has("incorrect") {
            Some(Self::WrongPassphrase)
        } else if has("host key verification failed") {
            Some(Self::HostKeyRejected)
        } else if has("permission denied (") && !has("(os error") {
            Some(Self::LoginRefused)
        } else if has("connection refused")
            || has("connection timed out")
            || has("ssh: connect to host")
            || has("could not resolve hostname")
        {
            Some(Self::HostUnreachable)
        } else if has("is not a valid repository")
            || stderr.contains("Repository") && has("does not exist")
        {
            Some(Self::RepositoryMissing)
        } else {
            None
        }
    }

    /// The API error for a borg run that failed for this reason, with
    /// `stderr` left in the server log only.
    #[must_use]
    pub fn into_error(self, stderr: &str) -> ApiError {
        let message = self.to_string();
        let detail = stderr.trim();
        tracing::warn!(detail, "borg failed: {message}");
        match self {
            Self::ArchiveMissing | Self::PathMissing => ApiError::NotFound(message),
            Self::Locked => ApiError::Conflict(message),
            Self::WrongPassphrase
            | Self::HostKeyRejected
            | Self::LoginRefused
            | Self::HostUnreachable
            | Self::RepositoryMissing => ApiError::BadGateway(message),
        }
    }
}

/// Whether borg gave up waiting for a repository or cache lock.
#[must_use]
pub fn is_lock_error(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("failed to create/acquire the lock")
        || lower.contains("lock.exclusive")
        || lower.contains("lockroster")
}

/// The stored failure `text` for a user who does not administer the
/// repository: the known cause it names, else a text without one.
#[must_use]
pub fn without_detail(text: &str) -> String {
    BorgFailure::from_stderr(text).map_or_else(|| UNKNOWN_CAUSE.to_owned(), |f| f.to_string())
}

/// The stored failure `text` for a reader: as it is when they see the
/// detail, else [`without_detail`].
#[must_use]
pub fn for_reader(text: String, sees_detail: bool) -> String {
    if sees_detail {
        text
    } else {
        without_detail(&text)
    }
}

/// Like [`without_detail`], for a `message` that says what failed before it
/// says why: only the part from the error on is replaced. A message without
/// an error in it is returned as it is.
#[must_use]
pub fn message_without_detail(message: String) -> String {
    let error_at = DETAIL_MARKERS
        .iter()
        .filter_map(|marker| message.find(marker))
        .min();
    match error_at.and_then(|at| message.split_at_checked(at)) {
        Some((what, error)) => format!("{what}{}", without_detail(error)),
        None => message,
    }
}

/// Whether an event of this type records a failed borg run, so that its
/// message ends in what borg said. Lists every type: a new one has to say
/// which it is.
fn records_a_borg_failure(event: SystemEventType) -> bool {
    match event {
        SystemEventType::RepoSyncFailed
        | SystemEventType::ArchiveDeleteFailed
        | SystemEventType::ArchiveCompactFailed
        | SystemEventType::RestoreTestFailed
        | SystemEventType::RestoreTestNotRun => true,
        SystemEventType::AuthFailed
        | SystemEventType::RepoSync
        | SystemEventType::RepoSyncCancelled
        | SystemEventType::RepoSyncSlow
        | SystemEventType::SecurityViolation
        | SystemEventType::AccountLocked
        | SystemEventType::ScheduleAutoDisabled
        | SystemEventType::ScheduleReenabled
        | SystemEventType::ScheduleCatchUp
        | SystemEventType::BackupSkippedAgentOffline
        | SystemEventType::BackupSkippedRepoOffline
        | SystemEventType::ScheduleCatchUpAbandoned
        | SystemEventType::BackupFailedAgentOffline
        | SystemEventType::RepoHostMigrated
        | SystemEventType::BackupSkippedDependencyOffline
        | SystemEventType::BackupFailedDependencyOffline
        | SystemEventType::BackupWaitingForHost
        | SystemEventType::MachineMigrated
        | SystemEventType::PowerReleaseAbandoned
        | SystemEventType::SshHostKeyRefused
        | SystemEventType::SshHostKeyUnpinned
        | SystemEventType::RestoreTestPassed => false,
    }
}

/// The `message` of a system event for a user who does not administer the
/// repositories. One that records a failed borg run loses everything after
/// its first `": "`, whatever that looks like, and is replaced as a whole when
/// it has none. The others go through [`message_without_detail`].
#[must_use]
pub fn event_without_detail(event: SystemEventType, message: String) -> String {
    if !records_a_borg_failure(event) {
        return message_without_detail(message);
    }
    message.split_once(": ").map_or_else(
        || without_detail(&message),
        |(what, reason)| format!("{what}: {}", without_detail(reason)),
    )
}

#[cfg(test)]
mod reader_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const LEAKS: [&str; 4] = ["backup.lan", "/srv/borg", "id_ed25519", "ssh://"];

    fn assert_no_leak(text: &str) {
        assert!(!LEAKS.iter().any(|leak| text.contains(leak)), "{text}");
    }

    #[test]
    fn each_known_cause_is_told_from_borgs_stderr() {
        let cases = [
            (
                "Archive ssh://b@backup.lan/srv/borg::a does not exist",
                BorgFailure::ArchiveMissing,
            ),
            (
                "Command error: ['a'] needed to match precisely one archive, but matched 0.",
                BorgFailure::ArchiveMissing,
            ),
            (
                "Include pattern 'etc/lock' never matched.",
                BorgFailure::PathMissing,
            ),
            (
                "Failed to create/acquire the lock /srv/borg/lock.exclusive (timeout).",
                BorgFailure::Locked,
            ),
            (
                "passphrase supplied in BORG_PASSPHRASE, by BORG_PASSCOMMAND or via \
                 BORG_PASSPHRASE_FD is incorrect.",
                BorgFailure::WrongPassphrase,
            ),
            (
                "Remote: Host key verification failed.",
                BorgFailure::HostKeyRejected,
            ),
            (
                "Remote: borg@backup.lan: Permission denied (publickey).",
                BorgFailure::LoginRefused,
            ),
            (
                "Remote: ssh: connect to host backup.lan port 22: No route to host",
                BorgFailure::HostUnreachable,
            ),
            (
                "ssh: Could not resolve hostname backup.lan: Name or service not known",
                BorgFailure::HostUnreachable,
            ),
            ("Connection refused", BorgFailure::HostUnreachable),
            ("Connection timed out", BorgFailure::HostUnreachable),
            (
                "Repository /srv/borg does not exist.",
                BorgFailure::RepositoryMissing,
            ),
            (
                "/srv/borg is not a valid repository. Check repo config.",
                BorgFailure::RepositoryMissing,
            ),
        ];
        for (stderr, expected) in cases {
            assert_eq!(BorgFailure::from_stderr(stderr), Some(expected), "{stderr}");
            assert_no_leak(&expected.to_string());
            assert_eq!(without_detail(stderr), expected.to_string());
            let stored = expected.into_error(stderr).to_string();
            assert_eq!(without_detail(&stored), expected.to_string());
        }
        for unknown in [
            "Data integrity error: /srv/borg",
            "/srv/borg: Permission denied (os error 13)",
        ] {
            assert_eq!(BorgFailure::from_stderr(unknown), None);
        }
    }

    #[test]
    fn the_cause_decides_the_kind_of_error() {
        let stderr = "ssh://b@backup.lan/srv/borg";
        for missing in [BorgFailure::ArchiveMissing, BorgFailure::PathMissing] {
            let error = missing.into_error(stderr);
            assert!(matches!(&error, ApiError::NotFound(m) if *m == missing.to_string()));
        }
        let locked = BorgFailure::Locked.into_error(stderr);
        assert!(matches!(&locked, ApiError::Conflict(m) if *m == BorgFailure::Locked.to_string()));
        for unusable in [
            BorgFailure::WrongPassphrase,
            BorgFailure::HostKeyRejected,
            BorgFailure::LoginRefused,
            BorgFailure::HostUnreachable,
            BorgFailure::RepositoryMissing,
        ] {
            let error = unusable.into_error(stderr);
            assert!(matches!(&error, ApiError::BadGateway(m) if *m == unusable.to_string()));
        }
    }

    #[test]
    fn a_stored_failure_of_unknown_cause_says_nothing_about_it() {
        assert_eq!(
            without_detail("internal error: borg command failed (exit 2): /srv/borg"),
            UNKNOWN_CAUSE
        );
    }

    #[test]
    fn only_a_reader_who_sees_the_detail_gets_the_stored_text() {
        let stored = "internal error: /srv/borg broke".to_owned();
        assert_eq!(for_reader(stored.clone(), true), stored);
        assert_eq!(for_reader(stored, false), UNKNOWN_CAUSE);
    }

    #[test]
    fn a_failure_event_hides_a_reason_it_does_not_recognise() {
        let failed = SystemEventType::RepoSyncFailed;
        assert_eq!(
            event_without_detail(failed, "sync failed for 'web': /srv/borg broke".to_owned()),
            format!("sync failed for 'web': {UNKNOWN_CAUSE}")
        );
        assert_eq!(
            event_without_detail(failed, "/srv/borg broke".to_owned()),
            UNKNOWN_CAUSE
        );
        let started = "Repository sync completed: 3 archives";
        assert_eq!(
            event_without_detail(SystemEventType::RepoSync, started.to_owned()),
            started
        );
    }

    #[test]
    fn a_message_keeps_what_failed_and_loses_the_raw_reason() {
        assert_eq!(
            message_without_detail(
                "repo sync failed for 'offsite' after 1.2s: internal error: borg list failed: \
                 Repository /srv/borg does not exist."
                    .to_owned()
            ),
            format!(
                "repo sync failed for 'offsite' after 1.2s: {}",
                BorgFailure::RepositoryMissing
            )
        );
        assert_eq!(
            message_without_detail("agent 'web' connected".to_owned()),
            "agent 'web' connected"
        );
    }
}
