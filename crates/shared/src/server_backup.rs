// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's backup of itself: the API types for its schedule, its
//! destinations, its runs and the recovery kit.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{archive_names::is_set_aside, time::Timestamp, types::BorgEncryption};

/// The shortest recovery passphrase a kit can be sealed with, in characters.
pub const MIN_RECOVERY_PASSPHRASE_CHARS: usize = 16;

/// What every server backup archive's name starts with. A hostname cannot hold
/// a colon, so no agent's archive can start with it and no agent's prune
/// pattern can match one.
pub const ARCHIVE_PREFIX: &str = "assimilate-server:";

/// Whether `name` is a server backup, not an agent's archive.
#[must_use]
pub fn is_server_backup(name: &str) -> bool {
    name.starts_with(ARCHIVE_PREFIX)
}

/// Whether the archive `name` holds what a server backup holds: one itself, or
/// one under the name it has while it is not complete, such as a copy that
/// was cut off (`incomplete:copy:assimilate-server:...`).
#[must_use]
pub fn holds_server_backup(name: &str) -> bool {
    is_server_backup(name) || (is_set_aside(name) && name.contains(ARCHIVE_PREFIX))
}

/// How a server backup into one repository ended.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum ServerBackupOutcome {
    /// The archive was written.
    Ok,
    /// The archive was written, but old ones could not be pruned.
    Warning,
    /// No archive was written.
    Failed,
    /// An admin stopped it, or the server shut down.
    Cancelled,
}

/// Whether the server's own backups can be relied on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ServerBackupHealth {
    /// No repository holds a backup of the server.
    NeverBackedUp,
    /// The last backup is older than the schedule promises, or the schedule is
    /// off.
    Stale,
    /// Every chosen repository holds a recent backup.
    Current,
}

/// Whether the recovery kit an admin holds still fits this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RecoveryKitState {
    /// No kit was ever exported.
    Missing,
    /// The secret key, the destinations or one of their passphrases changed
    /// since the last export.
    Outdated,
    /// The last exported kit opens the backups made now.
    Current,
}

/// The recovery kit as the server knows it. The kit itself is never kept.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RecoveryKitStatusResponse {
    /// Whether the last exported kit still fits.
    pub state: RecoveryKitState,
    /// When a kit was last exported.
    pub exported_at: Option<Timestamp>,
}

/// A repository and what it means as a destination of the server backup.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct ServerBackupRepoResponse {
    /// Repository ID.
    #[ts(type = "number")]
    pub repo_id: i64,
    /// Repository name.
    pub name: String,
    /// The repository's encryption mode.
    #[ts(type = "string")]
    pub encryption: BorgEncryption,
    /// Whether the server backs itself up into it.
    pub selected: bool,
    /// Why it cannot be chosen, if it cannot.
    pub refused: Option<ServerBackupRefusal>,
    /// The hosts that back up into it too, and so know its passphrase.
    pub shared_with: Vec<String>,
    /// Whether it is append-only, so the server never prunes its own archives
    /// there.
    pub append_only: bool,
    /// When a server backup last succeeded there.
    pub last_success_at: Option<Timestamp>,
    /// Which storage quota keeps server backups out of it now, if it is chosen
    /// and one does.
    pub over_quota: Option<ServerBackupQuotaBlock>,
}

/// A breached storage quota whose action stops server backups into a
/// repository.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    thiserror::Error,
)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ServerBackupQuotaBlock {
    /// The repository's own.
    #[error("the repository is over its storage quota, whose action stops backups")]
    Repository,
    /// The one its host's repositories share.
    #[error("the repository's host is over its storage quota, whose action stops backups")]
    Host,
}

/// Why a repository cannot hold a server backup.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    thiserror::Error,
)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ServerBackupRefusal {
    /// borg does not encrypt it, and the backup holds the server's SSH keys.
    #[error("the repository is not encrypted, and a server backup holds the server's SSH keys")]
    NotEncrypted,
    /// Its key file lies on the server, so it is lost along with the server.
    #[error(
        "the repository's key file is kept on this server, so the backup could not be opened \
         without the server it is meant to replace"
    )]
    KeyfileOnServer,
    /// It is a borg 2 repository.
    #[error(
        "it is a borg 2 repository, which is experimental: the server is backed up to borg 1.x \
         repositories only"
    )]
    Borg2,
}

impl ServerBackupRefusal {
    /// Why a repository in `encryption` mode cannot hold a server backup, or
    /// `None` if it can.
    #[must_use]
    pub const fn of(encryption: BorgEncryption) -> Option<Self> {
        match encryption {
            BorgEncryption::Repokey | BorgEncryption::RepokeyBlake2 => None,
            BorgEncryption::Aes256Ocb | BorgEncryption::ChaCha20Poly1305 => Some(Self::Borg2),
            BorgEncryption::Keyfile | BorgEncryption::KeyfileBlake2 => Some(Self::KeyfileOnServer),
            BorgEncryption::None
            | BorgEncryption::Authenticated
            | BorgEncryption::AuthenticatedBlake2
            | BorgEncryption::AuthenticatedSha256
            | BorgEncryption::AuthenticatedBlake3 => Some(Self::NotEncrypted),
        }
    }
}

/// One server backup into one repository.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct ServerBackupRunResponse {
    /// Run ID.
    #[ts(type = "number")]
    pub id: i64,
    /// The repository's ID.
    #[ts(type = "number")]
    pub repo_id: i64,
    /// The repository's name.
    pub repo_name: String,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended; absent while it runs.
    pub finished_at: Option<Timestamp>,
    /// How it ended; absent while it runs.
    pub outcome: Option<ServerBackupOutcome>,
    /// The archive it wrote.
    pub archive_name: Option<String>,
    /// The archive's size before compression and deduplication.
    #[ts(type = "number | null")]
    pub size_bytes: Option<i64>,
    /// What went wrong, if anything.
    pub error: Option<String>,
}

/// The server backup's settings and state.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct ServerBackupResponse {
    /// Whether it runs on its schedule.
    pub enabled: bool,
    /// When it runs, in the server's schedule timezone.
    pub cron_expression: String,
    /// Daily archives to keep.
    pub keep_daily: i32,
    /// Weekly archives to keep.
    pub keep_weekly: i32,
    /// Monthly archives to keep.
    pub keep_monthly: i32,
    /// When it next runs.
    pub next_run_at: Option<Timestamp>,
    /// Whether one is running now.
    pub running: bool,
    /// Whether the backups can be relied on.
    pub health: ServerBackupHealth,
    /// The recovery kit.
    pub recovery_kit: RecoveryKitStatusResponse,
    /// Every repository, chosen or not.
    pub repos: Vec<ServerBackupRepoResponse>,
    /// The latest runs, newest first.
    pub runs: Vec<ServerBackupRunResponse>,
}

/// Changes the server backup's settings.
#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpdateServerBackupRequest {
    /// Whether it runs on its schedule.
    pub enabled: bool,
    /// When it runs.
    pub cron_expression: String,
    /// Daily archives to keep.
    pub keep_daily: i32,
    /// Weekly archives to keep.
    pub keep_weekly: i32,
    /// Monthly archives to keep.
    pub keep_monthly: i32,
    /// The repositories to back up into.
    #[ts(type = "number[]")]
    pub repo_ids: Vec<i64>,
}

/// Asks for a recovery kit sealed with `passphrase`.
#[derive(Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct ExportRecoveryKitRequest {
    /// The passphrase that will open the kit. The server does not keep it.
    pub passphrase: String,
}

crate::redacted_debug!(
    struct ExportRecoveryKitRequest {
        passphrase: _,
    }
);

/// A freshly exported recovery kit, to be saved outside the server.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RecoveryKitResponse {
    /// The name to save the file under.
    pub file_name: String,
    /// The file's content. Its secrets are encrypted under the recovery
    /// passphrase.
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_repositories_whose_key_travels_with_them_encrypted_are_accepted() {
        for (encryption, refused) in [
            (BorgEncryption::Repokey, None),
            (BorgEncryption::RepokeyBlake2, None),
            (
                BorgEncryption::Keyfile,
                Some(ServerBackupRefusal::KeyfileOnServer),
            ),
            (
                BorgEncryption::KeyfileBlake2,
                Some(ServerBackupRefusal::KeyfileOnServer),
            ),
            (
                BorgEncryption::None,
                Some(ServerBackupRefusal::NotEncrypted),
            ),
            (
                BorgEncryption::Authenticated,
                Some(ServerBackupRefusal::NotEncrypted),
            ),
            (
                BorgEncryption::AuthenticatedBlake2,
                Some(ServerBackupRefusal::NotEncrypted),
            ),
        ] {
            assert_eq!(ServerBackupRefusal::of(encryption), refused, "{encryption}");
        }
    }

    #[test]
    fn a_server_backup_is_told_from_an_agents_archive_by_its_name() {
        assert!(is_server_backup("assimilate-server:2026-12-26T03:00:00"));
        assert!(!is_server_backup(
            "assimilate-server-s3-2026-12-26T03:00:00"
        ));
    }

    #[test]
    fn an_incomplete_copy_of_a_server_backup_still_holds_one() {
        for name in [
            "assimilate-server:2026-12-26T03:00:00",
            "incomplete:assimilate-server:2026-12-26T03:00:00",
            "incomplete:copy:assimilate-server:2026-12-26T03:00:00",
            "incomplete:copy:2:assimilate-server:2026-12-26T03:00:00",
        ] {
            assert!(holds_server_backup(name), "{name}");
        }
        for name in [
            "web-s3-2026-12-26T03:00:00",
            "incomplete:web-s3-2026-12-26T03:00:00",
            "incomplete:copy:web",
        ] {
            assert!(!holds_server_backup(name), "{name}");
        }
    }

    #[test]
    fn the_recovery_passphrase_is_not_shown_in_debug_output() {
        let request = ExportRecoveryKitRequest {
            passphrase: "correct horse battery".to_owned(),
        };
        assert_eq!(
            format!("{request:?}"),
            r#"ExportRecoveryKitRequest { passphrase: "[REDACTED]" }"#
        );
    }
}
