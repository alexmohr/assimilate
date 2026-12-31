// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Append-only repositories: the API types for the key setup, the maintenance
//! schedule and the deletions waiting for it.
//!
//! Append-only is enforced by the repository host, not by borg's repository
//! config: the key the agents use is restricted to
//! `borg serve --append-only` in the host's `authorized_keys`, and the server
//! keeps a second, full-access key that it alone can use.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{responses::RepoRef, time::Timestamp};

/// How a maintenance run ended.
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
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum MaintenanceOutcome {
    /// Everything ran.
    Ok,
    /// Archives vanished that Assimilate did not delete, so nothing was
    /// written.
    Stopped,
    /// `borg check` found a problem, so pruning was skipped.
    CheckFailed,
    /// A borg command or the connection failed.
    Failed,
}

/// What a maintenance run set out to do.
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
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum MaintenanceRunKind {
    /// Everything: the check, the queued deletions, the retention and a
    /// compact.
    Full,
    /// Only the deletions users asked for and a compact, started by a deletion
    /// rather than the schedule. Nothing was checked or pruned.
    Deletion,
}

/// Where a deletion that has not been carried out yet stands.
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
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum PendingDeletionState {
    /// Its waiting time is not over yet.
    Scheduled,
    /// Its waiting time is over, and the server is carrying it out.
    Deleting,
    /// It could not be carried out and waits for the next run.
    LeftWaiting,
}

/// How many days a deletion on an append-only repository waits unless an admin
/// set something else.
pub const DEFAULT_DELETION_DELAY_DAYS: i32 = 7;

/// The longest waiting time that can be set, in days.
pub const MAX_DELETION_DELAY_DAYS: i32 = 90;

/// Which key a deletion request came from.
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
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DeletionReason {
    /// A user deleted the archive in the UI.
    Manual,
}

/// An SSH public key Assimilate manages on the repository host.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct AppendOnlyKeyResponse {
    /// `SHA256:...` fingerprint of the key.
    pub fingerprint: String,
    /// The line Assimilate keeps in the host's `authorized_keys`, for a host
    /// managed by hand.
    pub authorized_keys_line: String,
}

/// The SSH login (host and user) an append-only setting covers. sshd runs one
/// forced command per key per login, so every repository on the login shares it.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct AppendOnlyLoginResponse {
    /// Repository host name.
    pub ssh_host: String,
    /// SSH user the repositories log in as.
    pub ssh_user: String,
    /// The other repositories that log in the same way, which switch together
    /// with this one.
    pub sibling_repos: Vec<RepoRef>,
}

/// The result of connecting to the repository host with each key.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct AppendOnlyCheckResponse {
    /// When the connections were tried.
    pub checked_at: Timestamp,
    /// Whether the key agents use reaches borg.
    pub backup_key_ok: bool,
    /// Whether the maintenance key reaches the host.
    pub maintenance_key_ok: bool,
    /// Whether the host's `authorized_keys` restricts the agents' key to
    /// append-only access to exactly this login's repositories. borg cannot be
    /// asked whether a connection is append-only, so this is read from the
    /// file.
    pub restriction_in_place: bool,
    /// What failed, if anything.
    pub error: Option<String>,
}

/// Why maintenance stopped and what it saw.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct MaintenanceStoppedResponse {
    /// When maintenance stopped.
    pub since: Timestamp,
    /// Archives that are gone from borg although Assimilate did not delete
    /// them.
    pub vanished_archives: Vec<String>,
    /// Archives a prune would take into account although no backup run wrote
    /// them, or not at the time they are dated.
    pub unreported_archives: Vec<String>,
    /// Data deleted from archives that are still listed, if any was.
    pub deleted_data: Option<DeletedDataResponse>,
}

/// Data that archives still listed are missing: it was deleted over the
/// append-only connection while their entries were kept.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct DeletedDataResponse {
    #[ts(type = "number")]
    /// How many objects were deleted or overwritten.
    pub objects: i64,
    /// When maintenance noticed.
    pub found_at: Timestamp,
}

/// Where undoing the deletes of an append-only repository stands.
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
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum UndoState {
    /// The repository is being rolled back.
    Running,
    /// The deletes were undone and the result was checked.
    Done,
    /// It did not work; the detail says what state the repository is in.
    Failed,
    /// The deletes were undone, and then the repository was put back as it
    /// had been before that.
    PutBack,
}

/// What undoing the deletes would do, before anything changes.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UndoPlanResponse {
    #[ts(type = "number")]
    /// The transaction the repository goes back to.
    pub target_transaction: u64,
    /// When that transaction was written, by the clock of whoever wrote it.
    pub target_time: Option<Timestamp>,
    #[ts(type = "number")]
    /// The repository's latest transaction, which the undo goes back from.
    pub last_transaction: u64,
    /// The archives that come back.
    pub restored_archives: Vec<String>,
    /// Archives written after that transaction, which are lost.
    pub lost_archives: Vec<String>,
    /// Archives that vanished and do not come back.
    pub missing_archives: Vec<String>,
}

/// Confirms an undo plan: the transactions it named. The undo is refused when
/// the repository has changed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UndoDeletesRequest {
    #[ts(type = "number")]
    /// The transaction to go back to.
    pub target_transaction: u64,
    #[ts(type = "number")]
    /// The latest transaction when the plan was made.
    pub last_transaction: u64,
}

/// The latest undo of a repository's deletes.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UndoRunResponse {
    #[ts(type = "number")]
    /// Undo ID.
    pub id: i64,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended, if it has.
    pub finished_at: Option<Timestamp>,
    /// Who started it.
    pub requested_by: String,
    /// Where it stands.
    pub state: UndoState,
    #[ts(type = "number")]
    /// The transaction the repository went back to.
    pub target_transaction: i64,
    /// The archives that came back.
    pub restored_archives: Vec<String>,
    /// The archives that were lost.
    pub lost_archives: Vec<String>,
    /// What went wrong, if something did.
    pub detail: Option<String>,
    /// Whether the newer files are still on the host, set aside.
    pub files_set_aside: bool,
}

/// One maintenance run.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct MaintenanceRunResponse {
    #[ts(type = "number")]
    /// Run ID.
    pub id: i64,
    /// Whether the run did everything or only carried out deletions.
    pub kind: MaintenanceRunKind,
    /// When the run started.
    pub started_at: Timestamp,
    /// When the run ended, if it has.
    pub finished_at: Option<Timestamp>,
    #[ts(type = "string")]
    /// How the run ended.
    pub outcome: MaintenanceOutcome,
    #[ts(type = "number")]
    /// Archives the run removed.
    pub archives_removed: i64,
    #[ts(type = "number")]
    /// Repository space the run freed, in bytes.
    pub bytes_freed: i64,
    /// What happened, when the outcome is not `ok`.
    pub detail: Option<String>,
}

/// The SSH login on the storage that maintenance asks for a snapshot before it
/// writes anything. The storage's `authorized_keys` decides what it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SnapshotLogin {
    /// Hostname or IP address of the storage.
    pub ssh_host: String,
    /// SSH port.
    pub ssh_port: u16,
    /// SSH user, which must not be the repository's own.
    pub ssh_user: String,
}

/// Sets or removes the login maintenance asks for a snapshot.
#[derive(Debug, Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SetMaintenanceSnapshotRequest {
    /// The login, or `None` to take no snapshots.
    pub login: Option<SnapshotLogin>,
}

/// A snapshot was taken.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SnapshotTakenResponse {
    /// What the storage's command printed, which may be nothing.
    pub output: String,
}

/// The repository's maintenance schedule and where it stands.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct MaintenanceSettingsResponse {
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether `borg check --repository-only` runs before anything is written.
    pub check_before_prune: bool,
    /// The login asked for a storage snapshot before anything is written, or
    /// `None` if none is taken.
    pub snapshot: Option<SnapshotLogin>,
    /// How many days an archive somebody deletes is kept before it is really
    /// deleted; `0` deletes it right away.
    pub deletion_delay_days: i32,
    /// When maintenance runs next, or `None` while it is stopped.
    pub next_run_at: Option<Timestamp>,
    /// When maintenance last ran.
    pub last_run_at: Option<Timestamp>,
    /// Set while maintenance is stopped, waiting for an admin.
    pub stopped: Option<MaintenanceStoppedResponse>,
}

/// An archive deletion that has not been carried out yet.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct PendingDeletionResponse {
    /// Archive name.
    pub archive_name: String,
    #[ts(type = "string")]
    /// Why it is queued.
    pub reason: DeletionReason,
    /// Who queued it.
    pub requested_by: Option<String>,
    /// When it was queued.
    pub requested_at: Timestamp,
    /// Whether the archive is deleted even if borg cannot read its metadata.
    pub forced: bool,
    /// When it is carried out at the earliest.
    pub due_at: Timestamp,
    /// Where it stands.
    pub state: PendingDeletionState,
    /// Why it was left waiting, in the state `left_waiting`.
    pub waiting_reason: Option<String>,
}

/// Why setting append-only up, or taking it away, did not work.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct AppendOnlySetupFailure {
    /// Whether the host's SSH password is needed once, because the server's
    /// own key cannot edit the host's `authorized_keys`.
    pub needs_password: bool,
    /// What went wrong.
    pub message: String,
}

/// What a repository list entry says about a repository whose login is
/// append-only.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RepoAppendOnlyResponse {
    /// Whether maintenance is stopped, waiting for an admin to look at
    /// archives that vanished.
    pub maintenance_stopped: bool,
    #[ts(type = "number")]
    /// Archive deletions that have not been carried out yet.
    pub pending_deletion_count: i64,
}

/// Everything the Append-only settings section shows.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct AppendOnlyStatusResponse {
    /// Whether the repository's login is append-only.
    pub enabled: bool,
    /// The login the setting covers.
    pub login: AppendOnlyLoginResponse,
    /// When the keys were last installed on the host.
    pub installed_at: Option<Timestamp>,
    /// The result of the last connection check.
    pub check: Option<AppendOnlyCheckResponse>,
    /// The certificate authority the host trusts. `None` while the host
    /// restricts the agents' key itself instead.
    pub certificate_authority: Option<AppendOnlyKeyResponse>,
    /// The key the agents use.
    pub backup_key: AppendOnlyKeyResponse,
    /// The key only the server uses. `None` until it has been generated.
    pub maintenance_key: Option<AppendOnlyKeyResponse>,
    /// The maintenance schedule. `None` while append-only is off.
    pub maintenance: Option<MaintenanceSettingsResponse>,
    /// Deletions that have not been carried out yet.
    pub pending_deletions: Vec<PendingDeletionResponse>,
    /// The most recent runs of each kind, newest first.
    pub recent_runs: Vec<MaintenanceRunResponse>,
    /// The latest undo of deletes, if there was one.
    pub undo: Option<UndoRunResponse>,
    /// Set when the request that returned this status did not work.
    pub setup_failure: Option<AppendOnlySetupFailure>,
}

/// Turns append-only on or off for a repository's login.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SetAppendOnlyRequest {
    /// The new state.
    pub enabled: bool,
    /// The SSH password of the login, used once and never stored, for a host
    /// the server key cannot edit.
    pub password: Option<String>,
}

/// Rewrites the host's `authorized_keys` to match the current repositories.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct ReapplyAppendOnlyRequest {
    /// The SSH password of the login, used once and never stored.
    pub password: Option<String>,
}

/// Switches an append-only login between a certificate for each job and the
/// restricted key.
#[derive(Debug, Clone, Copy, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SetCertificatesRequest {
    /// Whether agents log in with a certificate for each job.
    pub enabled: bool,
}

/// Changes the maintenance schedule.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpdateMaintenanceRequest {
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether to check the repository before anything is written.
    pub check_before_prune: bool,
    /// How many days an archive somebody deletes from now on is kept before it
    /// is really deleted, from 0 (right away) to 90. `None` leaves it as it is.
    pub deletion_delay_days: Option<i32>,
    /// The signed-in admin's own password. Only needed to shorten
    /// `deletion_delay_days`, so that a stolen session alone cannot.
    pub current_password: Option<String>,
}

crate::redacted_debug!(
    struct UpdateMaintenanceRequest {
        cron_expression,
        check_before_prune,
        deletion_delay_days,
        current_password: _,
    }
);

/// Ends the waiting time of an archive's deletion.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct DeleteArchiveNowRequest {
    /// The signed-in admin's own password, so that a stolen session alone
    /// cannot delete an archive for good. Not needed in the desktop app, which
    /// signs in with a password nobody knows.
    pub current_password: Option<String>,
}

crate::redacted_debug!(
    struct DeleteArchiveNowRequest {
        current_password: _,
    }
);

/// The one-time SSH password is a secret: it is never shown, not even in a
/// debug print of the request that carries it.
fn redacted(password: Option<&String>) -> &'static str {
    password.map_or("None", |_| "Some([REDACTED])")
}

impl std::fmt::Debug for SetAppendOnlyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetAppendOnlyRequest")
            .field("enabled", &self.enabled)
            .field(
                "password",
                &format_args!("{}", redacted(self.password.as_ref())),
            )
            .finish()
    }
}

impl std::fmt::Debug for ReapplyAppendOnlyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReapplyAppendOnlyRequest")
            .field(
                "password",
                &format_args!("{}", redacted(self.password.as_ref())),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_never_prints_the_password() {
        let set = SetAppendOnlyRequest {
            enabled: true,
            password: Some("hunter2".to_owned()),
        };
        let reapply = ReapplyAppendOnlyRequest {
            password: Some("hunter2".to_owned()),
        };
        let maintenance = UpdateMaintenanceRequest {
            cron_expression: "30 4 * * 0".to_owned(),
            check_before_prune: true,
            deletion_delay_days: Some(1),
            current_password: Some("hunter2".to_owned()),
        };
        let now = DeleteArchiveNowRequest {
            current_password: Some("hunter2".to_owned()),
        };
        for printed in [
            format!("{set:?}"),
            format!("{reapply:?}"),
            format!("{maintenance:?}"),
            format!("{now:?}"),
        ] {
            assert!(!printed.contains("hunter2"), "{printed}");
            assert!(printed.contains("[REDACTED]"), "{printed}");
        }
    }

    #[test]
    fn a_request_without_a_password_says_so() {
        let set = SetAppendOnlyRequest {
            enabled: false,
            password: None,
        };
        assert!(format!("{set:?}").contains("password: None"));
    }
}
