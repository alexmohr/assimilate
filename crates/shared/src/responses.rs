// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    hooks::HookCommand,
    protocol::{RepoOpKind, TunnelStatus},
    time::Timestamp,
    types::{
        BackupStatus, BorgEncryption, Compression, DeploymentMode, ExecutionMode, FindingKind,
        FindingSeverity, FindingStatus, IndexStatus, OnFailure, QuotaAction, ReportStatus,
        RunEventTarget, RunEventType, ScheduleType, ScheduleWakeOverride, SearchEntry, Visibility,
    },
    vm::{VmSelectionMode, VmSnapshotMode, VmState},
};

/// Default hook timeout for schedule exports predating the
/// `hook_timeout_seconds` field, matching the DB column's default.
fn default_hook_timeout_seconds() -> i32 {
    60
}

/// Default missed-backup threshold for schedule exports predating the
/// `missed_backup_threshold` field, matching the DB column's default.
fn default_missed_backup_threshold() -> i32 {
    3
}

/// Default LVM snapshot size for schedule exports predating the
/// `lvm_snapshot_percent` field, matching the DB column's default.
fn default_lvm_snapshot_percent() -> i16 {
    i16::from(crate::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT)
}

/// Default catch-up lead time for schedule exports predating the
/// `catch_up_min_lead_minutes` field, matching the DB column's default.
fn default_catch_up_min_lead_minutes() -> i32 {
    120
}

/// A target repository with no `required` flag in the export is required -
/// the only shape a single-target export could have had.
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response describing how this server instance is deployed.
pub struct SystemModeResponse {
    /// The deployment mode the server was started in.
    pub mode: DeploymentMode,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing health check.
pub struct HealthCheckResponse {
    /// Current status.
    pub status: String,
    /// Whether any background operation (repo sync, notification delivery) is
    /// currently in flight. Polled by e2e coverage teardown so it can wait for
    /// these to finish before stopping containers, rather than racing a fixed
    /// timeout against variable-duration background work.
    pub background_ops_in_flight: bool,
}

#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing login.
pub struct LoginResponse {
    /// User details.
    pub user: UserResponse,
    /// Timestamp of when the session expires occurred.
    pub session_expires_at: Timestamp,
    /// Whether the session should be remembered beyond the current browser session.
    pub remember_me: bool,
    #[serde(default)]
    /// Whether TOTP verification is required to complete login.
    pub totp_required: bool,
    #[serde(default)]
    /// Temporary session token used during two-step login.
    pub temp_token: Option<String>,
}

crate::redacted_debug!(struct LoginResponse {
    user,
    session_expires_at,
    remember_me,
    totp_required,
    temp_token: _,
});

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags mirroring the API/DB contract, not mutually-exclusive states; \
              splitting into enums or sub-structs would break the frontend TS bindings and RBAC \
              field names for no correctness benefit"
)]
/// Response containing me.
pub struct MeResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Username.
    pub username: String,
    /// Role assigned to the user.
    pub role: String,
    /// Whether the user must change their password on next login.
    pub must_change_password: bool,
    /// Timestamp of when the session expires occurred.
    pub session_expires_at: Option<Timestamp>,
    /// Whether the session should be remembered beyond the current browser session.
    pub remember_me: bool,
    /// Whether the user has permission to upgrade agents.
    pub can_upgrade_agent: bool,
    /// Whether the user may see a host's Wake-on-LAN MAC and broadcast
    /// address, which the agent and repo endpoints redact below
    /// operator. The UI needs the answer to tell "no MAC configured" apart
    /// from "not shown to you".
    pub can_view_wake_secrets: bool,
    /// Whether TOTP is enabled for the user.
    pub totp_enabled: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing refresh session.
pub struct RefreshSessionResponse {
    /// Timestamp of when the session expires occurred.
    pub session_expires_at: Timestamp,
}

#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing TOTP setup information.
pub struct TotpSetupResponse {
    /// TOTP secret for the authenticator app.
    pub secret: String,
    /// QR code URI for scanning with an authenticator app.
    pub qr_uri: String,
    /// Recovery codes for account access if TOTP device is lost.
    pub recovery_codes: Vec<String>,
}

crate::redacted_debug!(
    struct TotpSetupResponse {
        secret: _,
        qr_uri: _,
        recovery_codes: _,
    }
);

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing TOTP verification result.
pub struct TotpVerifyResponse {
    /// Whether the TOTP verification was successful.
    pub success: bool,
    /// Number of remaining backup codes.
    pub backup_codes_remaining: Option<i32>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing session information.
pub struct SessionResponse {
    /// Session identifier.
    pub id: String,
    #[ts(type = "number")]
    /// User identifier associated with this session.
    pub user_id: i64,
    /// Timestamp of when the session was created.
    pub created_at: Timestamp,
    /// Timestamp of when the session expires.
    pub expires_at: Timestamp,
    /// Timestamp of the last activity on this session.
    pub last_seen_at: Timestamp,
    /// Whether the session should persist beyond the browser session.
    pub remember_me: bool,
    /// Whether this is the current active session.
    pub current: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing list of user sessions.
pub struct SessionListResponse {
    /// List of sessions.
    pub sessions: Vec<SessionResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing user.
pub struct UserResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Username.
    pub username: String,
    /// Role assigned to the user.
    pub role: String,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
    /// Timestamp of when the last login occurred.
    pub last_login_at: Option<Timestamp>,
    /// Whether the user must change their password on next login.
    pub must_change_password: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing user list.
pub struct UserListResponse {
    /// List of users.
    pub users: Vec<UserResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags mirroring the API/DB contract, not mutually-exclusive states; \
              splitting into enums or sub-structs would break the frontend TS bindings and RBAC \
              field names for no correctness benefit"
)]
/// Response containing agent.
pub struct AgentResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Hostname of the machine.
    pub hostname: String,
    /// Human-readable display name.
    pub display_name: Option<String>,
    /// Version of the agent software.
    pub agent_version: Option<String>,
    /// agent git sha.
    pub agent_git_sha: Option<String>,
    /// agent build time.
    pub agent_build_time: Option<String>,
    /// agent commit count.
    pub agent_commit_count: Option<i32>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
    /// Timestamp of when the last seen occurred.
    pub last_seen_at: Option<Timestamp>,
    /// Default paths to include in backups.
    pub default_backup_paths: Vec<String>,
    /// Default exclude patterns.
    pub default_exclude_patterns: Vec<String>,
    /// Include patterns: exceptions to the excludes.
    #[serde(default)]
    pub default_include_patterns: Vec<String>,
    /// Default commands to run before backups.
    pub default_pre_backup_commands: Vec<HookCommand>,
    /// Default commands to run after backups.
    pub default_post_backup_commands: Vec<HookCommand>,
    /// Default file change patterns.
    pub default_file_change_patterns_raw: String,
    /// Whether the agent is currently connected.
    pub is_connected: bool,
    /// Whether this agent was imported from an external source.
    pub is_imported: bool,
    /// Whether this agent is hidden from the UI.
    pub is_hidden: bool,
    /// Whether the agent supports restarting.
    pub supports_restart: bool,
    /// The filesystem snapshots the agent's host can take, as it reported
    /// when it connected; empty while it is not connected.
    #[serde(default)]
    pub snapshot_tools: Vec<crate::snapshot::FsSnapshotKind>,
    /// Whether the agent's host can run borg, as it last reported; `None`
    /// while it is not connected or too old to say.
    #[serde(default)]
    pub borg: Option<crate::borg::BorgStatus>,
    /// The host's borg, if Assimilate is not tested with its release series.
    #[serde(default)]
    pub untested_borg: Option<crate::borg::UntestedBorg>,
    /// Whether the agent's host can run borg 2, which borg 2 repositories
    /// need; `None` while it is not connected, has none or is too old to say.
    #[serde(default)]
    pub borg_2: Option<crate::borg::BorgStatus>,
    #[ts(type = "number | null")]
    /// Identifier of the associated owner.
    pub owner_id: Option<i64>,
    #[ts(type = "string")]
    /// Visibility scope of this entity.
    pub visibility: Visibility,
    /// Reason why restart is unavailable, if applicable.
    pub restart_unavailable_reason: Option<String>,
    /// SSH username last used to deploy/upgrade this agent.
    pub last_ssh_user: Option<String>,
    /// Optional DNS domain, set by an admin to disambiguate agents that
    /// share an OS hostname across different networks.
    pub domain: Option<String>,
    #[ts(type = "number")]
    /// The machine this agent runs on, whose Power & dependencies pane holds
    /// its wake and availability settings.
    pub machine_id: i64,
    /// Power-management settings: waking this agent's host before a backup,
    /// and starting/stopping the agent process itself over SSH.
    pub power: AgentPowerSettingsResponse,
    /// The host's policy as its agent last reported it; `None` for an agent
    /// that never has, such as one too old to.
    #[serde(default)]
    pub host_policy: Option<crate::host_policy::HostPolicyReport>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// A host's database dump settings, and the database workloads its agent last
/// found.
pub struct AgentDatabasesResponse {
    /// The host's settings.
    pub settings: AgentDatabaseSettingsResponse,
    /// The sources of this host, by runtime, namespace and name.
    pub sources: Vec<AgentDatabaseSourceResponse>,
    /// Whether the host has no databases by configuration: its settings were
    /// saved with every runtime off. `false` for a host whose settings nobody
    /// saved yet, although it also starts with every runtime off.
    pub all_runtimes_off: bool,
    /// Why a runtime could not be searched, when a scan found sources in the
    /// others but not in every runtime. Only a scan sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scan_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// How a host dumps its databases into a backup.
pub struct AgentDatabaseSettingsResponse {
    /// Directory on the host that holds the dump pipes while a backup runs.
    pub dump_dir: String,
    /// Where the host looks for databases.
    pub runtimes: crate::database::DatabaseRuntimes,
    /// Which sources the per-source flags select.
    pub selection: crate::database::DatabaseSelectionMode,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One database workload of a host: what the last scan saw and whether it is
/// dumped.
pub struct AgentDatabaseSourceResponse {
    /// Where the source runs.
    pub runtime: crate::database::DatabaseRuntime,
    /// The Kubernetes namespace or Compose project, empty when there is none.
    pub namespace: String,
    /// The cluster, workload, container or Compose service, or `postgresql`
    /// for the host's own server.
    pub name: String,
    /// Whether backups dump this source, resolved against the host's selection.
    pub included: bool,
    /// How the last scan found it, `None` before any scan has.
    pub kind: Option<crate::database::DatabaseSourceKind>,
    /// Its engine, `None` before any scan has seen it.
    pub engine: Option<crate::database::DatabaseEngine>,
    /// Where a dump would run as of the last scan: the pod, the container,
    /// or the host's socket directory (empty for the default one).
    pub pod: Option<String>,
    /// The container inside that pod, or the OS user a host dump runs as.
    pub container: Option<String>,
    /// The databases a dump would include.
    pub databases: Vec<String>,
    /// Why the last scan could not list the databases, or that it did not
    /// find the source at all.
    pub last_error: Option<String>,
    /// When the agent last reported this source.
    pub last_scanned_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// A host's virtual-machine staging settings, and the domains its agent last
/// reported.
pub struct AgentVmSnapshotResponse {
    /// The host's settings.
    pub settings: AgentVmSnapshotSettingsResponse,
    /// The domains of this host, by name.
    pub vms: Vec<AgentVmResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// How a host stages its libvirt/QEMU domains before a backup. The settings
/// belong to the host because the staging directory is shared by every
/// schedule that targets it.
pub struct AgentVmSnapshotSettingsResponse {
    /// Absolute directory receiving one subdirectory per domain.
    pub staging_dir: String,
    /// Increments written before a new full image is taken.
    pub full_interval: u32,
    /// Seconds one domain's snapshot may take.
    pub timeout_seconds: u32,
    /// Bytes a domain may occupy unless it carries its own limit. Zero means
    /// no limit.
    #[ts(type = "number")]
    pub default_limit_bytes: u64,
    /// Which domains the per-domain flags select: every domain except the
    /// ones turned off, or only the ones turned on.
    pub selection: VmSelectionMode,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One domain of a host: what the last scan saw, what the last run staged, and
/// the settings the operator made.
pub struct AgentVmResponse {
    /// libvirt domain name, unique on its host.
    pub name: String,
    /// Whether the domain is staged at all.
    pub included: bool,
    /// The operator's own limit in bytes, or `None` when the domain inherits
    /// the host's default.
    #[ts(type = "number | null")]
    pub limit_bytes: Option<u64>,
    /// The limit that actually applies, in bytes. Zero means no limit.
    #[ts(type = "number")]
    pub effective_limit_bytes: u64,
    /// Run state at the last scan.
    pub state: VmState,
    /// How this domain is captured.
    pub mode: VmSnapshotMode,
    /// Writable disks that would be staged.
    pub disk_count: u32,
    /// Space the domain's disks occupy on the host.
    #[ts(type = "number")]
    pub disk_bytes: u64,
    /// Space the domain occupies below the staging directory.
    #[ts(type = "number")]
    pub staged_bytes: u64,
    /// Increments in the chain after the last run.
    pub chain_length: u32,
    /// Why the last run failed for this domain, when it did.
    pub last_error: Option<String>,
    /// When the host last reported this domain.
    pub last_scanned_at: Option<Timestamp>,
    /// When a run last staged this domain.
    pub last_staged_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// An agent's power-management settings: waking its host before a backup,
/// and starting/stopping the agent process itself over SSH.
pub struct AgentPowerSettingsResponse {
    /// Whether/how to wake this agent's host before a backup.
    pub wake: HostWakeSettingsResponse,
    /// Whether to start the agent process over SSH before a backup if it
    /// isn't already connected once the host is up.
    pub start_agent_enabled: bool,
    /// Whether to stop the agent process after the backup, but only if this
    /// run is what started it.
    pub stop_agent_after_backup: bool,
    /// SSH hostname used to start/stop the agent process and to shut the
    /// host down, required when `start_agent_enabled`.
    pub ssh_host: Option<String>,
    /// SSH port for `ssh_host`.
    pub ssh_port: i32,
    /// Name of the systemd unit managing the agent process.
    pub agent_service_name: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Whether/how to wake a host (an agent's, or a repository's) before a
/// backup, and shut it back down afterward. Shared shape -- a repository
/// host's `power` field *is* one of these directly, since it has no
/// agent-process settings to nest it under.
pub struct HostWakeSettingsResponse {
    /// Whether to send a Wake-on-LAN packet before a backup if the host
    /// isn't already reachable.
    pub wake_enabled: bool,
    /// MAC address to wake, required when `wake_enabled`.
    pub wake_mac_address: Option<String>,
    /// Broadcast address the magic packet is sent to (defaults to the
    /// global broadcast address when unset).
    pub wake_broadcast_address: Option<String>,
    /// How long to wait for the host to come online after waking it.
    pub wake_timeout_seconds: i32,
    /// Whether to shut the host down after the backup, but only if this run
    /// is what woke it.
    pub shutdown_after_backup: bool,
}

#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing create agent.
pub struct CreateAgentResponse {
    /// Agent details.
    pub agent: AgentResponse,
    /// Authentication token.
    pub token: String,
}

crate::redacted_debug!(struct CreateAgentResponse { agent, token: _ });

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing agent list.
pub struct AgentListResponse {
    /// agents.
    pub agents: Vec<AgentResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing merge agent.
pub struct MergeAgentResponse {
    /// Whether the merge was successful.
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing delete agent archives.
pub struct DeleteAgentArchivesResponse {
    /// Whether the operation was successful.
    pub success: bool,
    /// Total number of items deleted.
    pub total_deleted: u32,
    /// List of error messages.
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing delete failed reports.
pub struct DeleteFailedReportsResponse {
    #[ts(type = "number")]
    /// Number of failed backup reports that were deleted.
    pub deleted: u64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing a count of failed backup reports.
pub struct FailedReportCountResponse {
    #[ts(type = "number")]
    /// Total number of failed backup reports, unbounded by any report-list
    /// pagination window - the true count a "clean up failed backups"
    /// confirmation is about to delete.
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing hostname pattern.
pub struct HostnamePatternResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Pattern string.
    pub pattern: String,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo.
pub struct RepoResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Path to the repository on the remote host.
    pub repo_path: String,
    /// SSH user for connecting to the repository host.
    pub ssh_user: String,
    /// SSH host for connecting to the repository host.
    pub ssh_host: String,
    /// SSH port for connecting to the repository host.
    pub ssh_port: i32,
    #[ts(type = "string")]
    /// Compression algorithm used.
    pub compression: Compression,
    #[ts(type = "string")]
    /// Encryption method used.
    pub encryption: BorgEncryption,
    /// The borg version the repository was created with, which runs it.
    pub borg_version: crate::borg::CommandLine,
    /// Whether this entity is enabled.
    pub enabled: bool,
    #[ts(type = "number | null")]
    /// Identifier of the associated owner.
    pub owner_id: Option<i64>,
    #[ts(type = "string")]
    /// Visibility scope of this entity.
    pub visibility: Visibility,
    /// sync schedule.
    pub sync_schedule: Option<String>,
    #[ts(type = "number")]
    /// The repository host this repository lives on. `ssh_host`, `ssh_port`
    /// and `power` are that host's, read-only here.
    pub repo_host_id: i64,
    #[ts(type = "number")]
    /// The machine that host is.
    pub machine_id: i64,
    /// Power-management settings of the host this repository lives on:
    /// waking it before a backup writes to it. Read-only here - set on the
    /// repository host.
    pub power: HostWakeSettingsResponse,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo list.
pub struct RepoListResponse {
    /// List of repositories.
    pub repos: Vec<RepoResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo with stats.
pub struct RepoWithStatsResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Path to the repository on the remote host.
    pub repo_path: String,
    /// SSH user for connecting to the repository host.
    pub ssh_user: String,
    /// SSH host for connecting to the repository host.
    pub ssh_host: String,
    /// SSH port for connecting to the repository host.
    pub ssh_port: i32,
    /// SSH host key of the repository server.
    pub ssh_host_key: Option<String>,
    #[ts(type = "string")]
    /// Compression algorithm used.
    pub compression: Compression,
    #[ts(type = "string")]
    /// Encryption method used.
    pub encryption: BorgEncryption,
    /// The borg version the repository was created with, which runs it.
    pub borg_version: crate::borg::CommandLine,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Whether the repository is currently being imported.
    pub importing: bool,
    /// Error message from the import process, if any.
    pub import_error: Option<String>,
    /// Import progress count.
    pub import_progress: i32,
    /// Total items to import.
    pub import_total: i32,
    /// Status message from the import process.
    pub import_status_message: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated owner.
    pub owner_id: Option<i64>,
    #[ts(type = "string")]
    /// Visibility scope of this entity.
    pub visibility: Visibility,
    /// sync schedule.
    pub sync_schedule: Option<String>,
    /// Timestamp of when the last synced occurred.
    pub last_synced_at: Option<Timestamp>,
    #[ts(type = "number")]
    /// Number of archives in the repository.
    pub archive_count: i64,
    /// Timestamp of when the last backup occurred.
    pub last_backup_at: Option<Timestamp>,
    #[ts(type = "number")]
    /// Total original size across all archives.
    pub total_original_size: i64,
    #[ts(type = "number")]
    /// Total compressed size across all archives.
    pub total_compressed_size: i64,
    #[ts(type = "number")]
    /// Total deduplicated size across all archives.
    pub total_deduplicated_size: i64,
    #[ts(type = "number")]
    /// Number of associated agents.
    pub agent_count: i64,
    #[ts(type = "number")]
    /// Number of unmatched archives.
    pub unmatched_count: i64,
    /// Whether a repository relocation is pending.
    pub relocation_pending: bool,
    #[ts(type = "string | null")]
    /// Kind of the last operation performed.
    pub last_op_kind: Option<RepoOpKind>,
    /// Timestamp of when the last op occurred.
    pub last_op_at: Option<Timestamp>,
    /// User who performed the last operation.
    pub last_op_by: Option<String>,
    /// Currently active operation, if any.
    pub current_op: Option<crate::protocol::ActiveRepoOp>,
    /// Set when the repository's login is append-only.
    pub append_only: Option<crate::append_only::RepoAppendOnlyResponse>,
    /// This repository's own storage quota, if one is configured.
    pub quota: Option<RepoQuotaSummaryResponse>,
    /// The repository host this repository lives on. `ssh_host`,
    /// `ssh_port`, `ssh_host_key` and `power` are that host's, read-only here.
    pub repo_host: RepoHostRefResponse,
    /// Power-management settings of the host this repository lives on:
    /// waking it before a backup writes to it. Read-only here - set on the
    /// repository host.
    pub power: HostWakeSettingsResponse,
}

/// A repository named by its ID and name, as listed in another answer: the
/// append-only repositories a key regeneration affects, or the other
/// repositories on the same append-only SSH login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RepoRef {
    #[ts(type = "number")]
    /// Repository ID.
    pub id: i64,
    /// Repository name.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// The repository host a repository lives on, as embedded in a repository
/// list entry.
pub struct RepoHostRefResponse {
    #[ts(type = "number")]
    /// Repository host ID.
    pub id: i64,
    #[ts(type = "number")]
    /// The machine the host is.
    pub machine_id: i64,
    /// Whether the host is marked as not always online.
    pub intermittent: bool,
    /// Whether the host answered its last reachability check; `None` before
    /// it was ever checked.
    pub last_check_reachable: Option<bool>,
    /// When the host was last checked.
    pub last_checked_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Repo-level storage quota, as embedded in a repository list entry.
pub struct RepoQuotaSummaryResponse {
    #[ts(type = "number | null")]
    /// Threshold for warning in bytes.
    pub warn_bytes: Option<i64>,
    #[ts(type = "number | null")]
    /// Threshold for critical in bytes.
    pub critical_bytes: Option<i64>,
    /// Action to take when warning threshold is exceeded.
    pub warn_action: QuotaAction,
    /// Action to take when critical threshold is exceeded.
    pub critical_action: QuotaAction,
    /// Whether this quota is enforced.
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo with stats list.
pub struct RepoWithStatsListResponse {
    /// List of repositories.
    pub repos: Vec<RepoWithStatsResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One step of a run's power-management timeline (reachability check, wake,
/// agent start, shutdown).
pub struct RunEventResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Correlates to the run's `backup_reports.run_id`.
    pub run_id: String,
    /// Which host this event happened to.
    pub target: RunEventTarget,
    /// What happened.
    pub event_type: RunEventType,
    /// Human-readable description of the event.
    pub message: String,
    /// When the event occurred.
    pub occurred_at: Timestamp,
}

#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing passphrase.
pub struct PassphraseResponse {
    /// Repository passphrase.
    pub passphrase: String,
}

crate::redacted_debug!(
    struct PassphraseResponse {
        passphrase: _,
    }
);

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo host key.
pub struct RepoHostKeyResponse {
    /// SSH host key of the repository server.
    pub ssh_host_key: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One repository on a repository host.
pub struct RepoOnHostResponse {
    #[ts(type = "number")]
    /// Repository ID.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// SSH user the repository logs in as.
    pub ssh_user: String,
    /// Path to the repository on the host.
    pub repo_path: String,
    /// Whether the repository is enabled.
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// A repository host: the machine borg writes to, with its address, the SSH
/// host key every repository on it is verified against, and its power and
/// availability settings.
pub struct RepoHostResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Hostname or IP borg connects to.
    pub ssh_host: String,
    /// SSH port.
    pub ssh_port: i32,
    /// Pinned SSH host key, or `null` when none has been accepted yet.
    pub ssh_host_key: Option<String>,
    /// The hosting service, which fixes the host's port, path and remote
    /// borg binary.
    pub provider: crate::provider::HostProvider,
    #[ts(type = "number")]
    /// The machine the host is, whose Power & dependencies pane holds its
    /// power and availability settings.
    pub machine_id: i64,
    /// Whether the host is marked as not always online.
    pub intermittent: bool,
    /// Waking the host before a backup and shutting it down afterwards.
    pub power: HostWakeSettingsResponse,
    /// The repositories on this host, by name.
    pub repositories: Vec<RepoOnHostResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing init repo.
pub struct InitRepoResponse {
    /// repo.
    pub repo: RepoResponse,
    /// Output from the borg command.
    pub borg_output: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing confirm relocation.
pub struct ConfirmRelocationResponse {
    /// Response message.
    pub message: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing break lock.
pub struct BreakLockResponse {
    /// Response message.
    pub message: String,
    /// Output from the borg command.
    pub borg_output: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing exec borg.
pub struct ExecBorgResponse {
    /// Standard output from the command.
    pub stdout: String,
    /// Standard error from the command.
    pub stderr: String,
    /// Exit code of the command.
    pub exit_code: i32,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing migrate encryption.
pub struct MigrateEncryptionResponse {
    /// Whether the operation was successful.
    pub success: bool,
    /// Response message.
    pub message: String,
    /// Path of the migrated data, if applicable.
    pub migrated_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// How a schedule captures its sources before backing them up. Flattened into
/// [`ScheduleResponse`] and [`ScheduleExportResponse`], so its fields sit at
/// the top level of each on the wire.
pub struct ScheduleCaptureOptions {
    /// Whether this schedule stages the virtual machines each host includes
    /// before backing up.
    #[serde(default)]
    pub vm_snapshot_enabled: bool,
    /// Whether this schedule dumps the database sources each host includes
    /// into its archive.
    #[serde(default)]
    pub database_backup_enabled: bool,
    /// Whether this schedule's backups read from filesystem snapshots of
    /// their sources.
    #[serde(default)]
    pub fs_snapshot: crate::snapshot::FsSnapshotMode,
    /// Size of an LVM snapshot, in percent of the volume it snapshots.
    #[serde(default = "default_lvm_snapshot_percent")]
    pub lvm_snapshot_percent: i16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// What a schedule's runs skip, keep, compact and throttle, and the commands
/// they run around the backup. Flattened into [`ScheduleResponse`] and
/// [`ScheduleExportResponse`], so its fields sit at the top level of each on
/// the wire.
pub struct ScheduleBackupPolicy {
    /// Whether global exclude patterns are ignored.
    pub ignore_global_excludes: bool,
    /// Number of hourly backups to retain.
    pub keep_hourly: i32,
    /// Number of daily backups to retain.
    pub keep_daily: i32,
    /// Number of weekly backups to retain.
    pub keep_weekly: i32,
    /// Number of monthly backups to retain.
    pub keep_monthly: i32,
    /// Number of yearly backups to retain.
    pub keep_yearly: i32,
    /// Whether automatic compaction is enabled.
    pub compact_enabled: bool,
    /// Rate limit in kilobytes per second.
    // Explicit, though serde already reads a missing Option as None: an
    // export that omits it means no limit.
    #[serde(default)]
    pub rate_limit_kbps: Option<i32>,
    /// Commands to run before the backup.
    pub pre_backup_commands: Vec<HookCommand>,
    /// Commands to run after the backup.
    pub post_backup_commands: Vec<HookCommand>,
    /// Whether a schedule with its own files also runs the hosts' pre- and
    /// post-backup commands.
    #[serde(default)]
    pub run_host_commands_with_own_files: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags mirroring the API/DB contract, not mutually-exclusive states; \
              splitting into enums or sub-structs would break the frontend TS bindings and RBAC \
              field names for no correctness benefit"
)]
/// Response containing schedule.
pub struct ScheduleResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number | null")]
    /// Identifier of the associated repo.
    pub repo_id: Option<i64>,
    /// Display name.
    pub name: String,
    /// Type of schedule.
    pub schedule_type: ScheduleType,
    /// Cron expression defining the schedule.
    pub cron_expression: String,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Whether canary deployments are enabled.
    pub canary_enabled: bool,
    /// How this schedule captures its sources: staged virtual machines,
    /// database dumps and filesystem snapshots.
    #[serde(flatten)]
    pub capture: ScheduleCaptureOptions,
    /// Where this schedule's files come from: each host's own file set, the
    /// schedule's own set instead, or no files at all.
    #[serde(default)]
    pub files_mode: crate::types::ScheduleFilesMode,
    /// Whether a schedule taking each host's files also runs the hosts'
    /// pre- and post-backup commands.
    #[serde(default = "default_true")]
    pub run_host_commands: bool,
    /// Timestamp of when the last run occurred.
    pub last_run_at: Option<Timestamp>,
    /// Timestamp of when the next run occurred.
    pub next_run_at: Option<Timestamp>,
    /// Raw exclude patterns.
    pub exclude_patterns_raw: String,
    /// Raw include patterns, rescuing paths from a broader exclude.
    #[serde(default)]
    pub include_patterns_raw: String,
    /// Raw file change detection patterns.
    pub file_change_patterns_raw: String,
    /// Global excludes, retention, compaction, rate limit and hook commands.
    #[serde(flatten)]
    pub policy: ScheduleBackupPolicy,
    /// Timeout in seconds applied to each pre/post-backup hook command.
    pub hook_timeout_seconds: i32,
    /// How many consecutive missed backups (agent unreachable, target/config
    /// error at trigger time, ...) this schedule tolerates before it is marked
    /// failed and auto-disabled. Below this count, a miss only shows as a
    /// warning.
    pub missed_backup_threshold: i32,
    /// How much time must be left before the next scheduled run for a catch-up
    /// to still start. A host coming back closer than this to the next run has
    /// its pending miss dropped instead, so the catch-up never collides with
    /// the regular run. Whether a host is waited for at all is that host's own
    /// setting, not the schedule's.
    pub catch_up_min_lead_minutes: i32,
    /// Days between two tests that restore a sample of this schedule's newest
    /// archives; 0 when they are not tested.
    pub restore_test_interval_days: i32,
    #[ts(type = "string")]
    /// Execution mode for the schedule.
    pub execution_mode: ExecutionMode,
    /// Action to take on failure.
    pub on_failure: OnFailure,
    #[ts(type = "number | null")]
    /// Identifier of the associated owner.
    pub owner_id: Option<i64>,
    #[ts(type = "string")]
    /// Visibility scope of this entity.
    pub visibility: Visibility,
    /// Whether this schedule wakes the hosts it needs, overriding what those
    /// hosts default to.
    pub wake_override: ScheduleWakeOverride,
    /// Hostnames targeted by this schedule.
    pub target_hostnames: Vec<String>,
    /// How many of this schedule's targets have a run waiting to be caught up
    /// once their host reconnects. At most one per target - misses overwrite
    /// each other rather than accumulating.
    #[ts(type = "number")]
    pub catch_up_pending_count: i64,
    /// How many consecutive attempts have failed to reach the schedule's target
    /// agent(s) since the last success or reconnect.
    pub consecutive_failures: i32,
    /// Whether the scheduler auto-disabled this schedule because its target agent
    /// stayed unreachable, as opposed to a local/data failure, a human, or quota
    /// enforcement. Only ever true while `enabled` is false.
    pub auto_disabled_agent_unreachable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Whether every schedule is paused.
pub struct SchedulePauseResponse {
    /// When the pause ends by itself, or `null` when schedules aren't paused.
    pub paused_until: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Pauses every schedule.
pub struct PauseSchedulesRequest {
    /// When the pause ends by itself: in the future, at most 90 days away.
    pub until: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule list.
pub struct ScheduleListResponse {
    /// List of schedules.
    pub schedules: Vec<ScheduleResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule target.
pub struct ScheduleTargetResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Order in which agents execute the schedule.
    pub execution_order: i32,
    /// The occurrence this target missed while its host was unreachable, waiting
    /// to be caught up when that host reconnects. `None` when nothing is pending.
    pub catch_up_pending_for: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One repository a schedule writes into.
pub struct ScheduleRepoResponse {
    #[ts(type = "number")]
    /// Identifier of the target repository.
    pub repo_id: i64,
    /// Order in which the schedule writes to its repositories.
    pub execution_order: i32,
    /// Whether a failure on this repository fails the whole run. A best-effort
    /// target is reported as a warning and never stops the remaining targets.
    pub required: bool,
    /// The occurrence this repository missed while its host was not answering,
    /// waiting to be caught up when it does. `None` when nothing is pending.
    pub catch_up_pending_for: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One schedule waiting on a host that was not there when it came due.
pub struct CatchUpWaitResponse {
    #[ts(type = "number")]
    /// The schedule that missed the occurrence.
    pub schedule_id: i64,
    /// Its display name.
    pub schedule_name: String,
    #[ts(type = "number | null")]
    /// The repository that was not there, for a repository host - a host
    /// holds several, and each one's wait is listed on its own. Always `null`
    /// for an agent.
    pub repo_id: Option<i64>,
    /// That repository's display name.
    pub repo_name: Option<String>,
    /// The occurrence that was missed.
    pub pending_for: Timestamp,
    /// When the host was last asked whether it is back. For an agent it is
    /// always `null`, since an agent announces its own return; for a repository
    /// it is `null` until the host is first asked after the miss was recorded.
    pub last_probe_at: Option<Timestamp>,
    /// When a repository is next due to be asked. Always `null` for an agent.
    pub next_probe_at: Option<Timestamp>,
    /// When the wait is abandoned and the run reported as failed, or `null`
    /// when the host is waited for indefinitely.
    pub give_up_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One host a schedule uses that is marked as not always online.
pub struct CatchUpSourceResponse {
    #[ts(type = "number")]
    /// Agent or repository host id.
    pub id: i64,
    /// Hostname.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Which of a schedule's hosts and repositories are marked as not always
/// online - the things its catch-up floor actually applies to.
pub struct ScheduleCatchUpSourcesResponse {
    /// Target agents marked as not always online.
    pub hosts: Vec<CatchUpSourceResponse>,
    /// Hosts of the target repositories marked as not always online.
    pub repository_hosts: Vec<CatchUpSourceResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule backup sources.
pub struct ScheduleBackupSourcesResponse {
    /// Backup source paths.
    pub backup_sources: Vec<String>,
    /// Backup sources per agent.
    pub backup_sources_per_agent: Vec<PerAgentBackupSourcesResponse>,
    /// Exclude patterns per agent.
    pub exclude_patterns_per_agent: Vec<PerAgentExcludePatternsResponse>,
    /// Include patterns per agent.
    pub include_patterns_per_agent: Vec<PerAgentIncludePatternsResponse>,
    /// Commands per agent.
    pub commands_per_agent: Vec<PerAgentCommandsResponse>,
    /// File change patterns per agent.
    pub file_change_patterns_per_agent: Vec<PerAgentFileChangePatternsResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing per agent backup sources.
pub struct PerAgentBackupSourcesResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// List of paths.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing per agent exclude patterns.
pub struct PerAgentExcludePatternsResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Raw text content.
    pub raw_text: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing per agent include patterns.
pub struct PerAgentIncludePatternsResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Raw text content.
    pub raw_text: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing per agent commands.
pub struct PerAgentCommandsResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Commands to run before the backup.
    pub pre_backup_commands: Vec<HookCommand>,
    /// Commands to run after the backup.
    pub post_backup_commands: Vec<HookCommand>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing per agent file change patterns.
pub struct PerAgentFileChangePatternsResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Raw text content.
    pub raw_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Sizes, file count and duration of a finished run. Flattened into
/// [`ReportResponse`] and [`ActivityEntryResponse`], so its fields sit at the
/// top level of each on the wire.
pub struct RunStats {
    #[ts(type = "number")]
    /// Original size of the data before compression.
    pub original_size: i64,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    #[ts(type = "number")]
    /// Number of files processed.
    pub files_processed: i64,
    #[ts(type = "number")]
    /// Duration of the operation in seconds.
    pub duration_secs: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing report.
pub struct ReportResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    #[ts(type = "number | null")]
    /// Identifier of the associated schedule.
    pub schedule_id: Option<i64>,
    /// Timestamp of when the started occurred.
    pub started_at: Timestamp,
    /// Timestamp of when the finished occurred.
    pub finished_at: Timestamp,
    #[ts(type = "string")]
    /// Current status. `ReportStatus`, not `BackupStatus`: unlike an activity
    /// entry or a schedule's health summary, a report row can still be
    /// `pending`/`started`/`cancelled` - states `BackupStatus` doesn't have
    /// variants for, since it exists to describe a *finished* run's outcome.
    pub status: ReportStatus,
    /// Sizes, file count and duration of the run.
    #[serde(flatten)]
    pub stats: RunStats,
    /// Error message, if any.
    pub error_message: Option<String>,
    /// Warning messages.
    pub warnings: Vec<String>,
    /// Version of borg used.
    pub borg_version: Option<String>,
    /// Name of the archive.
    pub archive_name: Option<String>,
    /// The borg command that was executed.
    pub borg_command: Option<String>,
    /// Hostname of the machine.
    pub hostname: Option<String>,
    /// Name of the repository.
    pub repo_name: Option<String>,
    /// Name of the schedule.
    pub schedule_name: Option<String>,
    /// Correlates to this run's power-management timeline, fetched via
    /// `GET /api/runs/{run_id}/events`, when one was recorded.
    pub run_id: Option<String>,
    /// Whether the canary check of the run's archive passed; absent when no
    /// canary was checked. A failed one is explained in `warnings`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub canary_passed: Option<bool>,
    /// Where the pre- or post-backup command that failed the run is defined;
    /// absent when no command did.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub failed_command_source: Option<crate::hooks::HookSource>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing report list.
pub struct ReportListResponse {
    /// reports.
    pub reports: Vec<ReportResponse>,
    #[ts(type = "number")]
    /// Total number of matching reports, ignoring `limit`/`offset`.
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing archive entry.
pub struct ArchiveEntryResponse {
    /// Display name.
    pub name: String,
    /// Start timestamp.
    pub start: String,
    /// Hostname of the machine.
    pub hostname: String,
    /// Comment associated with the archive.
    pub comment: String,
    #[ts(type = "number")]
    /// Original size of the data before compression.
    pub original_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    /// Whether a matching host was found.
    pub matched: Option<bool>,
    /// Hostname of the agent.
    pub agent_hostname: Option<String>,
    /// Domain of the agent, disambiguating `agent_hostname` when it is
    /// shared by more than one agent.
    pub agent_domain: Option<String>,
    /// The schedule whose run created the archive, when the server recorded
    /// one. Archives from different schedules of one machine back up
    /// different folders, so they are not compared with each other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub schedule_id: Option<i64>,
    /// `true` for an archive whose run lost a backup source, so it lacks
    /// files the source holds. Left out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub incomplete: Option<bool>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing archive info.
pub struct ArchiveInfoResponse {
    #[ts(type = "number")]
    /// Original size of the data before compression.
    pub original_size: i64,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    #[ts(type = "number")]
    /// Number of files in the archive.
    pub nfiles: i64,
    /// Duration in seconds.
    pub duration: f64,
    /// Start timestamp.
    pub start: String,
    /// End timestamp.
    pub end: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing content entry.
pub struct ContentEntryResponse {
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    /// Type of the entry (file or directory).
    pub entry_type: String,
    /// File path.
    pub path: String,
    #[ts(type = "number")]
    /// Size in bytes.
    pub size: i64,
    /// Modification timestamp.
    pub mtime: String,
    /// File mode/permissions.
    pub mode: String,
    /// Where the entry points, when it is a symbolic link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub link: Option<SymlinkTarget>,
}

/// Where a symbolic link in an archive points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SymlinkTarget {
    /// The target exactly as the link stores it, relative or absolute.
    /// Absent for a link in an archive indexed before targets were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub target: Option<String>,
    /// What the target is in the archive holding the link.
    pub resolved: LinkResolution,
}

/// What a symbolic link's target is in the archive holding the link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LinkResolution {
    /// The target is an entry of the archive.
    InArchive {
        /// Its path in the archive.
        path: String,
        /// Whether it is a directory.
        directory: bool,
    },
    /// Nothing in the archive is at the target's path: it lies outside what
    /// was backed up, or it was missing when the backup ran.
    NotInArchive,
    /// The target was not looked up: the listing came from borg rather than
    /// from the archive's index, or the index does not record the target.
    Unknown,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing contents.
pub struct ContentsResponse {
    #[ts(type = "string")]
    /// Status of the archive index.
    pub index_status: IndexStatus,
    /// List of entries.
    pub entries: Vec<ContentEntryResponse>,
    /// Whether the directory holds more entries after these. Absent from a
    /// server that does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub truncated: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// A database dump an archive holds, as its manifest lists it.
pub struct ArchiveDatabaseDump {
    /// The manifest's path in the archive.
    pub manifest_path: String,
    /// The dump's path in the archive.
    pub archive_path: String,
    /// The manifest's entry for the dump.
    #[serde(flatten)]
    #[ts(flatten)]
    pub entry: crate::database::DatabaseManifestEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// The database dumps an archive holds.
pub struct ArchiveDatabasesResponse {
    /// Every dump of every manifest in the archive, in manifest order.
    pub dumps: Vec<ArchiveDatabaseDump>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Entries of an archive's content index matching a search, anywhere in
/// the archive.
pub struct ArchiveTreeSearchResponse {
    #[ts(type = "string")]
    /// Status of the archive index. Only an archive whose index is `done`
    /// can be searched; for any other status `entries` is empty.
    pub index_status: IndexStatus,
    /// Matching entries, in archive path order.
    pub entries: Vec<ContentEntryResponse>,
    /// Whether more entries matched than were returned.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// How much a path of an archive holds: the file itself, or everything
/// under a directory.
pub struct PathTotals {
    /// The archive path, as it was asked for.
    pub path: String,
    #[ts(type = "number")]
    /// Number of non-directory entries at or under the path.
    pub files: i64,
    #[ts(type = "number")]
    /// Their combined size in bytes.
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Totals for several paths of an archive, read from its content index.
pub struct ArchiveTreeTotalsResponse {
    #[ts(type = "string")]
    /// Status of the archive index. Totals come from the index, so for any
    /// status but `done` `totals` is empty.
    pub index_status: IndexStatus,
    /// One entry per requested path, in request order.
    pub totals: Vec<PathTotals>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing archive index status.
pub struct ArchiveIndexStatusResponse {
    #[ts(type = "string")]
    /// Current status.
    pub status: IndexStatus,
    #[ts(type = "number | null")]
    /// Number of files in the index.
    pub file_count: Option<i64>,
    /// Error message, if any.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing delete archive.
pub struct DeleteArchiveResponse {
    /// Whether the operation was successful.
    pub success: bool,
    /// Name of the archive.
    pub archive_name: String,
    /// Whether the archive is kept for now, rather than being deleted right
    /// away: the repository is append-only, and either the waiting time of the
    /// deletion is not over or maintenance is stopped.
    pub queued: bool,
    /// When the archive is deleted, while the deletion's waiting time is not
    /// over.
    pub due_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing diff.
pub struct DiffResponse {
    /// Files that were added.
    pub added: Vec<String>,
    /// Files that were removed.
    pub removed: Vec<String>,
    /// Files that were modified.
    pub modified: Vec<String>,
    #[ts(type = "number")]
    /// Total number of changes.
    pub total_changes: usize,
    #[ts(type = "number")]
    /// Maximum number of items to return.
    pub limit: usize,
    #[ts(type = "number")]
    /// Number of items to skip.
    pub offset: usize,
}

/// One side of a file compared between two archives: the base is the older
/// version the diff removes lines from, the target the version it adds them to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FileDiffSide {
    /// The archive named by `against`.
    Base,
    /// The archive the request path names.
    Target,
}

/// How a line differs between the two versions of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FileDiffLineKind {
    /// The line is the same in both versions.
    Context,
    /// The line is only in the base version.
    Removed,
    /// The line is only in the target version.
    Added,
}

/// A run of a line's text, emphasized when it is the part of a changed line
/// that actually differs from its counterpart on the other side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileDiffSegment {
    /// The text, without the line ending.
    pub text: String,
    /// Whether this run is what changed within the line.
    pub emphasized: bool,
}

/// One line of a file comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileDiffLine {
    /// How the line differs between the versions.
    pub kind: FileDiffLineKind,
    #[ts(type = "number | null")]
    /// 1-based line number in the base version, absent for an added line.
    pub base_line: Option<usize>,
    #[ts(type = "number | null")]
    /// 1-based line number in the target version, absent for a removed line.
    pub target_line: Option<usize>,
    /// The line's text in runs; only a changed line has emphasized runs.
    pub segments: Vec<FileDiffSegment>,
}

/// A contiguous stretch of changed lines plus the unchanged lines around it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileDiffHunk {
    #[ts(type = "number")]
    /// 1-based line of the base version the hunk starts at.
    pub base_start: usize,
    #[ts(type = "number")]
    /// Number of base lines the hunk covers.
    pub base_count: usize,
    #[ts(type = "number")]
    /// 1-based line of the target version the hunk starts at.
    pub target_start: usize,
    #[ts(type = "number")]
    /// Number of target lines the hunk covers.
    pub target_count: usize,
    /// The hunk's lines, in file order.
    pub lines: Vec<FileDiffLine>,
}

/// One file compared between two archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileDiffResponse {
    /// Both versions are text; no hunks means they are identical.
    Text {
        #[ts(type = "number")]
        /// Lines only in the target version.
        added: usize,
        #[ts(type = "number")]
        /// Lines only in the base version.
        removed: usize,
        /// The changed stretches, or the whole file when it was asked for.
        hunks: Vec<FileDiffHunk>,
    },
    /// A version is not UTF-8 text, so there are no lines to compare.
    Binary {
        /// The side that is not text.
        side: FileDiffSide,
    },
    /// A version is larger than the server compares.
    TooLarge {
        /// The side that is too large.
        side: FileDiffSide,
        #[ts(type = "number")]
        /// The largest version, in bytes, the server compares.
        limit_bytes: usize,
    },
    /// The file as it is on the host now could not be read.
    LiveUnavailable {
        /// Why not.
        reason: crate::live_file::LiveReadRefusal,
    },
}

/// One archive in a file's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileHistoryArchive {
    /// The archive's name.
    pub name: String,
    /// When its backup started, RFC 3339.
    pub start: String,
}

/// A run of consecutive archives, newest first, in which a file looked the
/// same: one version of it, its absence, or archives not indexed yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileHistoryEntry {
    /// The file with one size and modification time.
    Version {
        /// The archives holding this version, newest first.
        archives: Vec<FileHistoryArchive>,
        #[ts(type = "number")]
        /// Its size in bytes.
        size: i64,
        /// Its modification time, as borg reported it.
        mtime: String,
    },
    /// Archives that do not hold the file, or hold something else at its
    /// path (a directory, a link).
    Absent {
        /// The archives, newest first.
        archives: Vec<FileHistoryArchive>,
    },
    /// Archives whose contents are not indexed, so whether they hold the
    /// file is not known without indexing them.
    NotIndexed {
        /// The archives, newest first.
        archives: Vec<FileHistoryArchive>,
    },
}

/// Every version of one file across one host's archives in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileHistoryResponse {
    /// The file's path within the archives.
    pub path: String,
    /// The host whose archives were searched.
    pub hostname: String,
    /// Whether the file can be read as it is now: the host's agent is
    /// connected.
    pub agent_online: bool,
    /// The file's history, newest first.
    pub entries: Vec<FileHistoryEntry>,
}

/// Indexing started for a file history's unindexed archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct FileHistoryIndexResponse {
    #[ts(type = "number")]
    /// How many archives were queued for indexing.
    pub queued: usize,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing tag.
pub struct TagResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Color associated with the tag.
    pub color: String,
    /// Scope of the notification channel.
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing tag list.
pub struct TagListResponse {
    /// List of tags.
    pub tags: Vec<TagResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing archive tag.
pub struct ArchiveTagResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the archive.
    pub archive_name: String,
    /// Tag string.
    pub tag: String,
    #[ts(type = "number | null")]
    /// Identifier of the user who created this.
    pub created_by: Option<i64>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing api token.
pub struct ApiTokenResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated user.
    pub user_id: i64,
    /// Display name.
    pub name: String,
    /// What the token may be used for: every endpoint, only `/metrics`, or
    /// only what its `permissions` allow.
    pub scope: crate::types::ApiTokenScope,
    /// What a restricted token may do; `None` for any other token.
    pub permissions: Option<crate::types::ApiTokenPermissions>,
    /// Timestamp of when the last used occurred.
    pub last_used_at: Option<Timestamp>,
    /// When the token stops working; `None` for one that never expires.
    pub expires_at: Option<Timestamp>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing create api token.
pub struct CreateApiTokenResponse {
    /// Authentication token.
    pub token: ApiTokenResponse,
    /// Plaintext token value.
    pub plaintext: String,
}

crate::redacted_debug!(struct CreateApiTokenResponse { token, plaintext: _ });

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing list api tokens.
pub struct ListApiTokensResponse {
    /// List of API tokens.
    pub tokens: Vec<ApiTokenResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing delete api token.
pub struct DeleteApiTokenResponse {
    /// Whether the deletion was successful.
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// The Prometheus `/metrics` endpoint's settings.
pub struct MetricsSettingsResponse {
    /// Whether `/metrics` is served. Off by default; while off it answers 404.
    pub enabled: bool,
    /// Networks (CIDR ranges, a bare address being a single host) whose
    /// clients may scrape without a monitoring token.
    pub allowed_networks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing tunnel.
pub struct TunnelResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// SSH host for connecting to the repository host.
    pub ssh_host: String,
    /// SSH user for connecting to the repository host.
    pub ssh_user: String,
    /// SSH port for connecting to the repository host.
    pub ssh_port: i32,
    /// Port number for the tunnel.
    pub tunnel_port: i32,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
    /// Current status.
    pub status: TunnelStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// The permissions a group holds on one repository. Every member of the
/// group holds them, on top of their own grants.
pub struct GroupRepoPermissionResponse {
    #[ts(type = "number")]
    /// The group holding them.
    pub group_id: i64,
    #[ts(type = "number")]
    /// The repository they apply to.
    pub repo_id: i64,
    /// What the group's members may do on the repository.
    pub permissions: Vec<crate::audit::RepoPermission>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing group.
pub struct GroupResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Description of the entity.
    pub description: Option<String>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing group list.
pub struct GroupListResponse {
    /// List of groups.
    pub groups: Vec<GroupResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing group members.
pub struct GroupMembersResponse {
    #[ts(type = "number[]")]
    /// List of user identifiers.
    pub user_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags mirroring the API/DB contract, not mutually-exclusive states; \
              splitting into enums or sub-structs would break the frontend TS bindings and RBAC \
              field names for no correctness benefit"
)]
/// Response containing role.
pub struct RoleResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
    /// Whether the role can create agents.
    pub can_create_agent: bool,
    /// Whether the role can delete any agent.
    pub can_delete_agent: bool,
    /// Whether the role can delete their own agents.
    pub can_delete_own_agent: bool,
    /// Whether the role can create repositories.
    pub can_create_repo: bool,
    /// Whether the role can delete any repository.
    pub can_delete_repo: bool,
    /// Whether the role can delete their own repositories.
    pub can_delete_own_repo: bool,
    /// Whether the role can create schedules.
    pub can_create_schedule: bool,
    /// Whether the role can delete any schedule.
    pub can_delete_schedule: bool,
    /// Whether the role can delete their own schedules.
    pub can_delete_own_schedule: bool,
    /// Whether the role can manage tags.
    pub can_manage_tags: bool,
    /// Whether the role can view all repositories.
    pub can_view_all_repos: bool,
    /// Whether the role can manage tunnels.
    pub can_manage_tunnels: bool,
    /// Whether the role can upgrade agents.
    pub can_upgrade_agent: bool,
    /// Whether the role sees every agent, including one no schedule backs up
    /// yet.
    pub can_view_all_agents: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing role list.
pub struct RoleListResponse {
    /// List of roles.
    pub roles: Vec<RoleResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags mirroring the API/DB contract, not mutually-exclusive states; \
              splitting into enums or sub-structs would break the frontend TS bindings and RBAC \
              field names for no correctness benefit"
)]
/// Response containing repo permission.
pub struct RepoPermissionResponse {
    #[ts(type = "number")]
    /// Identifier of the associated user.
    pub user_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Whether the user can view this.
    pub can_view: bool,
    /// Whether backups are allowed.
    pub can_backup: bool,
    /// Whether schedules can be modified.
    pub can_modify_schedules: bool,
    /// Whether extraction is allowed.
    pub can_extract: bool,
    /// Whether deletion is allowed.
    pub can_delete: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing ssh public key.
pub struct SshPublicKeyResponse {
    /// Public key.
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// The key agents pin to authenticate the server's end of their encrypted
/// channel, given to each agent as `BORG_SERVER_KEY`.
pub struct AgentChannelKeyResponse {
    /// The X25519 public key, 44 characters of base64.
    pub public_key: String,
    /// A short fingerprint of the key (`SHA256:...`), as agents log it.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing settings.
pub struct SettingsResponse {
    #[ts(type = "number")]
    /// Number of days to retain backup data.
    pub retention_days: i64,
    #[ts(type = "number")]
    /// Number of days to retain backup reports.
    pub report_retention_days: i64,
    #[ts(type = "number")]
    /// Number of days to retain failed backup reports.
    pub failed_report_retention_days: i64,
    #[ts(type = "number")]
    /// Number of days to retain system events.
    pub system_event_retention_days: i64,
    #[ts(type = "number")]
    /// Number of days to retain notification delivery-attempt history.
    pub notification_delivery_retention_days: i64,
    #[ts(type = "number")]
    /// Number of days to retain a run's power-management event timeline.
    pub run_event_retention_days: i64,
    #[ts(type = "number")]
    /// Number of days an archive's content index is kept after it was last
    /// indexed or browsed. `0` keeps every index forever.
    pub archive_index_retention_days: i64,
    /// Timezone setting.
    pub timezone: String,
    #[ts(type = "number")]
    /// Timeout for borg queries in seconds.
    pub borg_query_timeout_secs: u64,
    #[ts(type = "number")]
    /// How long an agent's `borg create` may go without progress before
    /// the agent stops it, in seconds.
    pub backup_stall_timeout_secs: u64,
    #[ts(type = "number")]
    /// How long a database dump may go without sending data before the agent
    /// stops the backup, in seconds.
    pub dump_stall_timeout_secs: u64,
    #[ts(type = "number")]
    /// How long a backup run may stay running before the server stops it
    /// and marks it failed, in hours.
    pub started_run_limit_hours: u64,
    /// How many jobs run at the same time on the whole server; `0` is no limit.
    #[ts(type = "number")]
    pub max_concurrent_jobs: u64,
    /// How many jobs run at the same time per host that holds repositories;
    /// `0` is no limit.
    #[ts(type = "number")]
    pub max_concurrent_jobs_per_repo_host: u64,
    /// How many jobs run at the same time per agent; `0` is no limit.
    #[ts(type = "number")]
    pub max_concurrent_jobs_per_agent: u64,
    /// Whether session cookies carry the `Secure` flag (and HSTS is sent).
    /// Read-only: set by `ASSIMILATE_SECURE_COOKIES` at server startup.
    pub secure_cookies: bool,
    #[ts(type = "number | null")]
    /// Session idle timeout duration in minutes.
    pub session_idle_timeout_minutes: Option<i64>,
    /// Base URL used to build absolute deep links in email and webhook notifications.
    pub public_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing database storage.
pub struct DatabaseStorageResponse {
    #[ts(type = "number")]
    /// Size of the database in bytes.
    pub database_bytes: i64,
    #[ts(type = "number")]
    /// Size of non-database storage in bytes.
    pub other_bytes: i64,
    /// Per-relation size breakdown.
    pub relations: Vec<DatabaseRelationSizeResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing database relation size.
pub struct DatabaseRelationSizeResponse {
    /// Name of the database relation.
    pub relation_name: String,
    #[ts(type = "number")]
    /// Total bytes used by the relation.
    pub total_bytes: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing version.
pub struct VersionResponse {
    /// Version of the server software.
    pub server_version: String,
    /// Git SHA of the server build.
    pub server_git_sha: String,
    /// Timestamp of the build.
    pub build_timestamp: String,
    /// Number of commits in the server build.
    pub server_commit_count: Option<u32>,
    /// Version of the agent software.
    pub agent_version: Option<String>,
    /// Whether the server carries a signature beside the agent build it
    /// offers, which agents need to update themselves.
    pub signed_agent_available: bool,
    /// Whether the server carries the signed Windows package, which Windows
    /// agents need to update themselves.
    pub signed_windows_agent_available: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing system reset.
pub struct SystemResetResponse {
    #[ts(type = "number")]
    /// Number of backups that were cancelled.
    pub cancelled_backups: u64,
    #[ts(type = "number")]
    /// Number of agents that were notified.
    pub notified_agents: usize,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing audit entry.
pub struct AuditEntryResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number | null")]
    /// Identifier of the associated user.
    pub user_id: Option<i64>,
    /// Username.
    pub username: String,
    /// The action that was performed and its details.
    #[serde(flatten)]
    pub event: crate::audit::AuditEvent,
    /// Type of the target entity.
    pub target_type: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated target.
    pub target_id: Option<i64>,
    /// IP address of the user who performed the action.
    pub ip_address: Option<String>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing audit log.
pub struct AuditLogResponse {
    /// List of items.
    pub items: Vec<AuditEntryResponse>,
    #[ts(type = "number")]
    /// Total number of items.
    pub total: i64,
    #[ts(type = "number")]
    /// Current page number.
    pub page: i64,
    #[ts(type = "number")]
    /// Number of items per page.
    pub per_page: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing vapid key.
pub struct VapidKeyResponse {
    /// Public key.
    pub public_key: String,
    /// Whether the key is configured.
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing push subscription.
pub struct PushSubscriptionResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated user.
    pub user_id: i64,
    /// Endpoint URL.
    pub endpoint: String,
    /// User agent string.
    pub user_agent: Option<String>,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo quota.
pub struct RepoQuotaResponse {
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    #[ts(type = "number | null")]
    /// Threshold for warning in bytes.
    pub warn_bytes: Option<i64>,
    #[ts(type = "number | null")]
    /// Threshold for critical in bytes.
    pub critical_bytes: Option<i64>,
    /// Action to take when warning threshold is exceeded.
    pub warn_action: QuotaAction,
    /// Action to take when critical threshold is exceeded.
    pub critical_action: QuotaAction,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Timestamp of when the updated occurred.
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing server quota.
pub struct ServerQuotaResponse {
    /// SSH host for connecting to the repository host.
    pub ssh_host: String,
    #[ts(type = "number")]
    /// Number of repositories on this server.
    pub repo_count: i64,
    #[ts(type = "number")]
    /// Total deduplicated size across all archives.
    pub total_deduplicated_size: i64,
    /// Whether the key is configured.
    pub configured: bool,
    #[ts(type = "number | null")]
    /// Threshold for warning in bytes.
    pub warn_bytes: Option<i64>,
    #[ts(type = "number | null")]
    /// Threshold for critical in bytes.
    pub critical_bytes: Option<i64>,
    /// Action to take when warning threshold is exceeded.
    pub warn_action: QuotaAction,
    /// Action to take when critical threshold is exceeded.
    pub critical_action: QuotaAction,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Timestamp of when the updated occurred.
    pub updated_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing global excludes.
pub struct GlobalExcludesResponse {
    /// Raw text content.
    pub raw_text: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard summary.
pub struct DashboardSummaryResponse {
    #[ts(type = "number")]
    /// Number of currently connected agents.
    pub online_agents: usize,
    #[ts(type = "number")]
    /// Total number of registered agents.
    pub total_agents: i64,
    #[ts(type = "number")]
    /// Total number of repositories.
    pub total_repos: i64,
    /// Timestamp of when the last backup occurred.
    pub last_backup_at: Option<Timestamp>,
    /// Timestamp of when the next backup occurred.
    pub next_backup_at: Option<Timestamp>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last backup schedule.
    pub last_backup_schedule_id: Option<i64>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last backup repo.
    pub last_backup_repo_id: Option<i64>,
    /// Archive name of the last backup.
    pub last_backup_archive_name: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated next backup schedule.
    pub next_backup_schedule_id: Option<i64>,
    #[ts(type = "number")]
    /// Number of active schedules.
    pub active_schedules: i64,
    #[ts(type = "number")]
    /// Total number of schedules.
    pub total_schedules: i64,
    #[ts(type = "number")]
    /// Total storage used in bytes.
    pub total_storage_bytes: i64,
    #[ts(type = "number")]
    /// Number of successful backups in the last 30 days.
    pub success_30d: i64,
    #[ts(type = "number")]
    /// Number of failed backups in the last 30 days.
    pub failed_30d: i64,
    #[ts(type = "number")]
    /// Total number of backups in the last 30 days.
    pub total_30d: i64,
    /// Storage usage broken down by repository.
    pub storage_by_repo: Vec<StorageRepoEntryResponse>,
    /// Timestamp of when the last failure occurred.
    pub last_failure_at: Option<Timestamp>,
    /// Timestamp of when the last warning occurred.
    pub last_warning_at: Option<Timestamp>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last failure schedule.
    pub last_failure_schedule_id: Option<i64>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last warning schedule.
    pub last_warning_schedule_id: Option<i64>,
    /// Error message of the last failure.
    pub last_failure_message: Option<String>,
    /// Warning message of the last warning.
    pub last_warning_message: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last failure repo.
    pub last_failure_repo_id: Option<i64>,
    #[ts(type = "number | null")]
    /// Identifier of the associated last warning repo.
    pub last_warning_repo_id: Option<i64>,
    /// Repository name of the last failure.
    pub last_failure_repo_name: Option<String>,
    /// Repository name of the last warning.
    pub last_warning_repo_name: Option<String>,
    /// Schedule name of the last failure.
    pub last_failure_schedule_name: Option<String>,
    /// Schedule name of the last warning.
    pub last_warning_schedule_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing storage repo entry.
pub struct StorageRepoEntryResponse {
    /// Display name.
    pub name: String,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    /// Percentage value.
    pub percentage: f64,
}

// Deserialize: the desktop app reads this for its tray icon's backup status.
#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing health summary.
pub struct HealthSummaryResponse {
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated schedule.
    pub schedule_id: i64,
    /// Hostname of the machine.
    pub hostname: String,
    /// target name.
    pub target_name: String,
    #[ts(type = "string | null")]
    /// Status of the most recent run of any kind, including one still in
    /// progress. A run that hasn't settled yet (queued or running) has no
    /// `BackupStatus` of its own, so this is `None` while one is in flight -
    /// use `last_backup_status` for the outcome of the last *completed* run.
    pub last_status: Option<BackupStatus>,
    /// Timestamp of the last *completed* backup - never an in-flight run's
    /// placeholder timestamp, even when one is currently running.
    pub last_backup_at: Option<Timestamp>,
    #[ts(type = "string | null")]
    /// Outcome of the last *completed* backup (`last_backup_at`'s run),
    /// regardless of whether a newer run is currently in flight. Coverage/
    /// staleness displays should gate on this instead of `last_status`, so a
    /// running backup doesn't hide a prior success's freshness.
    pub last_backup_status: Option<BackupStatus>,
    /// Timestamp of the most recent backup that produced an archive (success
    /// or warning). Unlike `last_backup_at`, a newer failed run does not
    /// displace it, so this is what "last backup" displays should show.
    pub last_success_at: Option<Timestamp>,
    /// Whether the schedule is overdue.
    pub is_overdue: bool,
    /// Last error message.
    pub last_error_message: Option<String>,
    /// Cron expression defining the schedule.
    pub cron_expression: Option<String>,
    /// Whether the schedule is enabled.
    pub schedule_enabled: Option<bool>,
    /// How many consecutive scheduled runs this schedule has missed (agent
    /// unreachable, target/config error at trigger time, ...) since its last
    /// success.
    pub consecutive_missed_backups: i32,
    /// The schedule's configured threshold: at or above this many consecutive
    /// missed backups, the schedule is failed rather than merely warned.
    pub missed_backup_threshold: i32,
}

/// Alias so that API handlers can use `HealthResponse` while sharing
/// the same definition as `HealthSummaryResponse`.
pub type HealthResponse = HealthSummaryResponse;

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing activity entry.
pub struct ActivityEntryResponse {
    #[ts(type = "number")]
    /// Unique identifier.
    pub id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    #[ts(type = "number | null")]
    /// Identifier of the associated schedule.
    pub schedule_id: Option<i64>,
    /// Hostname of the machine.
    pub hostname: String,
    #[ts(type = "string")]
    /// Current status.
    pub status: BackupStatus,
    /// Name of the archive.
    pub archive_name: Option<String>,
    /// Sizes, file count and duration of the run.
    #[serde(flatten)]
    pub stats: RunStats,
    /// Error message, if any.
    pub error_message: Option<String>,
    /// Timestamp of when the started occurred.
    pub started_at: Timestamp,
    /// Timestamp of when the finished occurred.
    pub finished_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing calendar day.
pub struct CalendarDayResponse {
    /// Date string.
    pub date: String,
    /// List of events for this day.
    pub events: Vec<CalendarEventResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing calendar event.
pub struct CalendarEventResponse {
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    /// Type of event that triggers this rule.
    pub event_type: String,
    /// Current status.
    pub status: String,
    /// Name of the repository.
    pub repo_name: String,
    /// Hostname of the machine.
    pub hostname: String,
    /// Time of the event.
    pub time: String,
    #[ts(type = "number | null")]
    /// Identifier of the associated report.
    pub report_id: Option<i64>,
    #[ts(type = "number | null")]
    /// Identifier of the associated repo.
    pub repo_id: Option<i64>,
    #[ts(type = "number | null")]
    /// Identifier of the associated schedule.
    pub schedule_id: Option<i64>,
    /// Name of the archive.
    pub archive_name: Option<String>,
    /// Error message, if any.
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing trend entry.
pub struct TrendEntryResponse {
    /// Date string.
    pub date: String,
    #[ts(type = "number")]
    /// Original size of the data before compression.
    pub original_size: i64,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    /// Deduplication ratio.
    pub dedup_ratio: f64,
    #[ts(type = "number")]
    /// Number of files in the index.
    pub file_count: i64,
    #[ts(type = "number")]
    /// Duration in seconds.
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing storage trend entry.
pub struct StorageTrendEntryResponse {
    /// Date string.
    pub date: String,
    #[ts(type = "number")]
    /// Original size of the data before compression.
    pub original_size: i64,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number | null")]
    /// Deduplicated size of the data.
    pub deduplicated_size: Option<i64>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing storage trend by repo entry.
pub struct StorageTrendByRepoEntryResponse {
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the repository.
    pub repo_name: String,
    /// The repository's date and sizes.
    #[serde(flatten)]
    pub entry: StorageTrendEntryResponse,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing storage stat.
pub struct StorageStatResponse {
    /// Display name.
    pub name: String,
    #[ts(type = "number")]
    /// Compressed size of the data.
    pub compressed_size: i64,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule count by agent.
pub struct ScheduleCountByAgentResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    #[ts(type = "number")]
    /// Count of items.
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard overview.
pub struct DashboardOverviewResponse {
    /// Summary counters for the dashboard overview.
    pub summary: DashboardSummaryCountersResponse,
    /// Dashboard findings.
    pub findings: Vec<DashboardFindingResponse>,
    /// Protection coverage data.
    pub protection: DashboardProtectionCoverageResponse,
    /// Currently running operations.
    pub running_operations: Vec<DashboardOperationResponse>,
    /// Upcoming scheduled backups.
    pub upcoming_schedules: Vec<DashboardUpcomingScheduleResponse>,
    /// Repository capacity information.
    pub repository_capacity: Vec<DashboardRepositoryCapacityResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard summary counters.
pub struct DashboardSummaryCountersResponse {
    #[ts(type = "number")]
    /// Number of protected hosts.
    pub protected_hosts: i64,
    #[ts(type = "number")]
    /// Number of eligible hosts.
    pub eligible_hosts: i64,
    #[ts(type = "number")]
    /// Number of items needing attention.
    pub needs_attention: usize,
    #[ts(type = "number")]
    /// Currently running operations.
    pub running_operations: usize,
    #[ts(type = "number")]
    /// Total storage used in bytes.
    pub total_storage_bytes: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard finding.
pub struct DashboardFindingResponse {
    /// Unique identifier.
    pub id: String,
    /// Kind of the finding.
    pub kind: FindingKind,
    /// Severity level.
    pub severity: FindingSeverity,
    /// Current status.
    pub status: FindingStatus,
    /// Hostname of the machine.
    pub hostname: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated schedule.
    pub schedule_id: Option<i64>,
    /// Name of the schedule.
    pub schedule_name: Option<String>,
    #[ts(type = "number | null")]
    /// Identifier of the associated repo.
    pub repo_id: Option<i64>,
    /// Name of the repository.
    pub repo_name: Option<String>,
    /// Reason for the finding.
    pub reason: String,
    /// Timestamp of when the occurred occurred.
    pub occurred_at: Option<Timestamp>,
    /// Deadline for addressing the finding.
    pub deadline: Option<Timestamp>,
    /// Destination details for navigation.
    pub destination: DashboardDestinationResponse,
}

/// Whether a cron expression is valid and, if so, when it would next run.
///
/// Computed by the scheduler's own validator and next-run calculation in the
/// server's configured timezone, so the schedule form previews exactly what
/// saving the schedule will do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CronPreviewResponse {
    /// The expression is valid.
    Valid {
        /// The next runs, earliest first, as the scheduler will fire them.
        #[ts(type = "Array<string>")]
        next_runs: Vec<Timestamp>,
    },
    /// The expression would be rejected when saving the schedule.
    Invalid {
        /// The validator's message, as saving the schedule would report it.
        error: String,
    },
}

/// Dashboard destination response.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(tag = "kind")]
pub enum DashboardDestinationResponse {
    /// Navigation to a specific host.
    #[serde(rename = "host")]
    Host {
        /// Hostname of the agent.
        hostname: String,
    },
    /// Navigation to a specific schedule.
    #[serde(rename = "schedule")]
    Schedule {
        /// Identifier of the schedule.
        #[ts(type = "number")]
        schedule_id: i64,
    },
    /// Navigation to a specific repository.
    #[serde(rename = "repository")]
    Repository {
        /// Identifier of the repository.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// Navigation to a specific activity/report.
    #[serde(rename = "activity")]
    Activity {
        /// Identifier of the report.
        #[ts(type = "number")]
        report_id: i64,
    },
    /// Navigation to the server backup page.
    #[serde(rename = "server_backup")]
    ServerBackup,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard protection coverage.
pub struct DashboardProtectionCoverageResponse {
    #[ts(type = "number")]
    /// Number of protected hosts.
    pub protected_hosts: i64,
    #[ts(type = "number")]
    /// Number of eligible hosts.
    pub eligible_hosts: i64,
    /// Links to protected agents.
    pub protected_agent_links: Vec<DashboardAgentLinkResponse>,
    /// Links to unassigned agents.
    pub unassigned_agents: Vec<DashboardAgentLinkResponse>,
    #[ts(type = "number")]
    /// Number of targets that have never successfully backed up.
    pub never_succeeded_targets: i64,
    /// Links to agents that have never successfully backed up.
    pub never_succeeded_agents: Vec<DashboardAgentLinkResponse>,
    /// Links to agents with only disabled schedules.
    pub disabled_only_agents: Vec<DashboardAgentLinkResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard agent link.
pub struct DashboardAgentLinkResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Hostname of the machine.
    pub hostname: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard operation.
pub struct DashboardOperationResponse {
    #[ts(type = "number")]
    /// Identifier of the associated report.
    pub report_id: i64,
    /// Current status.
    pub status: FindingStatus,
    /// Hostname of the machine.
    pub hostname: String,
    #[ts(type = "number")]
    /// Identifier of the agent running the operation. A hostname is unique
    /// only per domain, so this is what matches the agent's live events.
    pub agent_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated schedule.
    pub schedule_id: i64,
    /// Name of the schedule.
    pub schedule_name: String,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the repository.
    pub repo_name: String,
    /// Timestamp of when the started occurred.
    pub started_at: Timestamp,
    /// Destination details for navigation.
    pub destination: DashboardDestinationResponse,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard upcoming schedule.
pub struct DashboardUpcomingScheduleResponse {
    #[ts(type = "number")]
    /// Identifier of the associated schedule.
    pub schedule_id: i64,
    /// Name of the schedule.
    pub schedule_name: String,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the repository.
    pub repo_name: String,
    /// Timestamp of when the next run occurred.
    pub next_run_at: Timestamp,
    #[ts(type = "number")]
    /// Number of targets.
    pub target_count: i64,
    #[ts(type = "number")]
    /// Number of offline targets.
    pub offline_target_count: usize,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dashboard repository capacity.
pub struct DashboardRepositoryCapacityResponse {
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the repository.
    pub repo_name: String,
    #[ts(type = "number")]
    /// Deduplicated size of the data.
    pub deduplicated_size: i64,
    #[ts(type = "number | null")]
    /// Quota limit in bytes.
    pub quota_bytes: Option<i64>,
    /// Quota utilization as a percentage.
    pub quota_utilization_percent: Option<f64>,
    /// Status of the quota.
    pub quota_status: String,
    #[ts(type = "number | null")]
    /// Storage change in bytes.
    pub storage_change_bytes: Option<i64>,
    /// Estimated time when the quota threshold will be reached.
    pub threshold_estimate: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing log entry.
pub struct LogEntryResponse {
    /// Timestamp of the log entry.
    pub timestamp: Timestamp,
    /// Log level.
    pub level: String,
    /// Log target/module.
    pub target: String,
    /// Response message.
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo export.
///
/// Passphrases are never exported - they are encrypted at rest with a
/// server-specific key and must be set manually on the target server
/// after import.
pub struct RepoExportResponse {
    /// Name of the repository.
    pub name: String,
    /// Path to the repository on the remote host.
    pub repo_path: String,
    /// SSH user for connecting to the repository host.
    pub ssh_user: String,
    /// SSH host for connecting to the repository host.
    pub ssh_host: String,
    /// SSH port for connecting to the repository host.
    pub ssh_port: i32,
    /// Compression algorithm.
    pub compression: String,
    /// Encryption algorithm.
    pub encryption: String,
    /// Whether the repository is enabled.
    pub enabled: bool,
    /// Sync schedule for the repository.
    pub sync_schedule: Option<String>,
    /// SSH host key fingerprint.
    pub ssh_host_key: Option<String>,
    /// The hosting service of the repository's host, so an imported host
    /// keeps its port, path and remote borg. Absent in older exports, which
    /// import as generic.
    #[serde(default)]
    pub provider: crate::provider::HostProvider,
    /// Warning quota threshold in bytes.
    #[serde(default)]
    pub quota_warn_bytes: Option<i64>,
    /// Critical quota threshold in bytes.
    #[serde(default)]
    pub quota_critical_bytes: Option<i64>,
    /// Action when warning threshold is exceeded.
    #[serde(default)]
    pub quota_warn_action: String,
    /// Action when critical threshold is exceeded.
    #[serde(default)]
    pub quota_critical_action: String,
    /// Whether the quota is enforced. Absent in older exports and for a
    /// repository without a quota: importing one then keeps whether an
    /// existing quota is enabled, and enables a new one.
    #[serde(default)]
    pub quota_enabled: Option<bool>,
    /// Tags associated with the repository.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing config export.
pub struct ConfigExportResponse {
    /// Version number.
    pub version: u32,
    /// Timestamp of when the exported occurred.
    pub exported_at: Timestamp,
    /// Exported hosts.
    pub hosts: Vec<HostExportResponse>,
    /// List of schedules.
    pub schedules: Vec<ScheduleExportResponse>,
    /// Exported repositories.
    #[serde(default)]
    pub repos: Vec<RepoExportResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing host export.
pub struct HostExportResponse {
    /// Hostname of the machine.
    pub hostname: String,
    /// Human-readable display name.
    pub display_name: Option<String>,
    /// Optional DNS domain, set by an admin to disambiguate agents that
    /// share an OS hostname across different networks.
    #[serde(default)]
    pub domain: Option<String>,
    /// Default paths to include in backups.
    pub default_backup_paths: Vec<String>,
    /// Default exclude patterns.
    pub default_exclude_patterns: Vec<String>,
    /// Include patterns: exceptions to the excludes.
    #[serde(default)]
    pub default_include_patterns: Vec<String>,
    /// Default commands to run before backups.
    pub default_pre_backup_commands: Vec<HookCommand>,
    /// Default commands to run after backups.
    pub default_post_backup_commands: Vec<HookCommand>,
    /// Default file change detection patterns.
    #[serde(default)]
    pub default_file_change_patterns_raw: String,
    /// Hostname pattern aliases.
    pub hostname_patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// One repository a schedule writes into, named rather than keyed by id so
/// an export survives being imported into a different server.
pub struct ScheduleRepoExportResponse {
    /// Name of the target repository.
    pub repo_name: String,
    /// Whether a failure on this repository fails the whole run.
    #[serde(default = "default_true")]
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule target export.
pub struct ScheduleTargetExportResponse {
    /// Hostname of the target machine.
    pub hostname: String,
    /// Optional DNS domain, present when the target's hostname is shared by
    /// more than one agent and must be disambiguated on import.
    #[serde(default)]
    pub domain: Option<String>,
    /// Execution order for the target.
    pub execution_order: i32,
    /// Backup source paths for the target.
    pub backup_sources: Vec<String>,
    /// Exclude patterns for the target.
    pub exclude_patterns: String,
    /// Include patterns for the target.
    #[serde(default)]
    pub include_patterns: String,
    /// File change detection patterns.
    #[serde(default)]
    pub file_change_patterns: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule export.
pub struct ScheduleExportResponse {
    /// Display name.
    pub name: String,
    #[ts(type = "string")]
    /// Type of schedule.
    pub schedule_type: ScheduleType,
    /// Cron expression defining the schedule.
    pub cron_expression: String,
    /// Whether this entity is enabled.
    pub enabled: bool,
    /// Whether canary deployments are enabled.
    pub canary_enabled: bool,
    /// How this schedule captures its sources: staged virtual machines,
    /// database dumps and filesystem snapshots.
    #[serde(flatten)]
    pub capture: ScheduleCaptureOptions,
    /// Where this schedule's files come from. Absent from an export written
    /// before schedules had the choice; the import then works it out from
    /// whether the schedule set any file field of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_mode: Option<crate::types::ScheduleFilesMode>,
    /// Whether a schedule taking each host's files runs the hosts' commands.
    #[serde(default = "default_true")]
    pub run_host_commands: bool,
    #[ts(type = "string")]
    /// Execution mode for the schedule.
    pub execution_mode: ExecutionMode,
    #[ts(type = "string")]
    /// Action to take on failure.
    pub on_failure: OnFailure,
    /// Raw exclude patterns.
    pub exclude_patterns_raw: String,
    /// Raw include patterns, rescuing paths from a broader exclude.
    #[serde(default)]
    pub include_patterns_raw: String,
    /// Raw file change detection patterns.
    #[serde(default)]
    pub file_change_patterns_raw: String,
    /// Global excludes, retention, compaction, rate limit and hook commands.
    #[serde(flatten)]
    pub policy: ScheduleBackupPolicy,
    /// Timeout in seconds applied to each pre/post-backup hook command.
    #[serde(default = "default_hook_timeout_seconds")]
    pub hook_timeout_seconds: i32,
    /// How many consecutive missed backups this schedule tolerates before it
    /// is marked failed and auto-disabled.
    #[serde(default = "default_missed_backup_threshold")]
    pub missed_backup_threshold: i32,
    /// Days between two restore tests; 0, as for exports predating the field,
    /// for none.
    #[serde(default)]
    pub restore_test_interval_days: i32,
    /// Whether this schedule wakes the hosts it needs, overriding what those
    /// hosts default to. Defaulted for exports predating the field.
    #[ts(type = "string")]
    #[serde(default)]
    pub wake_override: ScheduleWakeOverride,
    /// How much time must be left before the next scheduled run for a catch-up
    /// to still start. An export that still carries the retired
    /// `catch_up_missed_runs` flag imports fine: unknown fields are ignored,
    /// and whether a host is waited for is now set on the host.
    #[serde(default = "default_catch_up_min_lead_minutes")]
    pub catch_up_min_lead_minutes: i32,
    /// Backup source paths.
    pub backup_sources: Vec<String>,
    /// Per-target overrides.
    pub targets: Vec<ScheduleTargetExportResponse>,
    /// Name of the schedule's primary repository. Kept for exports written
    /// before a schedule could have more than one.
    pub repo_name: Option<String>,
    /// Every repository the schedule writes into, in write order. Empty in an
    /// export predating multiple targets, where `repo_name` is the only one.
    #[serde(default)]
    pub repo_targets: Vec<ScheduleRepoExportResponse>,
}

#[derive(Debug, Clone, Default, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing import result.
pub struct ImportResultResponse {
    /// Number of hosts created during import.
    pub hosts_created: u32,
    /// Number of hosts updated during import.
    pub hosts_updated: u32,
    /// Number of schedules created during import.
    pub schedules_created: u32,
    /// Number of repositories created during import.
    pub repos_created: u32,
    /// Number of repositories updated during import.
    pub repos_updated: u32,
    /// Warning messages.
    pub warnings: Vec<String>,
}

/// One stage of deploying the agent to a host, in the order they run.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    strum_macros::EnumIter,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum DeployStep {
    /// Opening the SSH connection and finding out the host's architecture.
    Connect,
    /// Uploading the agent binary.
    Upload,
    /// Installing the binary, the agent token and the service unit.
    Install,
    /// Restarting the agent's service.
    Restart,
    /// Waiting for the restarted agent to connect back to the server.
    Reconnect,
}

/// Where one [`DeployStep`] stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum DeployStepStatus {
    /// Not reached yet.
    Pending,
    /// In progress.
    Running,
    /// Finished.
    Done,
    /// Stopped the deploy.
    Failed,
}

/// How a deploy as a whole stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum DeployJobState {
    /// Still working through its steps.
    Running,
    /// Every step finished, or the agent was already current.
    Succeeded,
    /// A step failed.
    Failed,
}

/// One step of a deploy and how it went.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct DeployStepResponse {
    /// Which step this is.
    pub step: DeployStep,
    /// Where it stands.
    pub status: DeployStepStatus,
    /// How long it took, once it has finished or failed.
    pub duration_ms: Option<u32>,
}

/// The state of an agent deploy running on the server, or the last one that ran.
#[derive(Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct DeployStatusResponse {
    /// How the deploy as a whole stands.
    pub state: DeployJobState,
    /// Every step, in the order they run.
    pub steps: Vec<DeployStepResponse>,
    /// Whether nothing was done because the agent already runs the latest
    /// version.
    pub skipped: bool,
    /// The new agent token, shown once the deploy has finished. Only the user
    /// who started the deploy receives it.
    pub token: Option<String>,
    /// Latest available agent version.
    pub available_version: Option<String>,
    /// Why the deploy failed.
    pub error: Option<String>,
}

crate::redacted_debug!(struct DeployStatusResponse {
    state,
    steps,
    skipped,
    token: _,
    available_version,
    error,
});

/// How a host in an upgrade rollout is upgraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeMethod {
    /// The agent fetches the signed build and the host's updater installs it.
    SelfUpdate,
    /// The server installs the build over SSH, as **Deploy agent** does.
    Ssh,
}

/// Where one host of an upgrade rollout stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeHostState {
    /// Waiting for a free slot.
    Queued,
    /// Waiting for a backup on the host to finish.
    WaitingForBackup,
    /// The agent is offline; it is upgraded once it connects.
    WaitingForConnection,
    /// The agent is fetching and checking the build, or the server is
    /// connecting and uploading over SSH.
    Fetching,
    /// The host's updater is installing the build and restarting the agent.
    Installing,
    /// Waiting for the restarted agent to connect back.
    Reconnecting,
    /// Running the new version.
    Done,
    /// Failed; the rollout went on with the other hosts.
    Failed,
    /// Not started, because the rollout was stopped.
    Stopped,
}

impl UpgradeHostState {
    /// Whether the host is finished with, for good or bad.
    #[must_use]
    pub fn is_settled(self) -> bool {
        match self {
            Self::Done | Self::Failed | Self::Stopped => true,
            Self::Queued
            | Self::WaitingForBackup
            | Self::WaitingForConnection
            | Self::Fetching
            | Self::Installing
            | Self::Reconnecting => false,
        }
    }
}

/// One host of an upgrade rollout.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpgradeHostStatus {
    #[ts(type = "number")]
    /// The agent's id.
    pub agent_id: i64,
    /// The agent's hostname.
    pub hostname: String,
    /// The agent's domain, when it has one.
    pub domain: Option<String>,
    /// How it is upgraded.
    pub method: UpgradeMethod,
    /// Where it stands.
    pub state: UpgradeHostState,
    /// The version it ran when the rollout started.
    pub from_version: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
}

/// How an upgrade rollout as a whole stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeRolloutState {
    /// Hosts are still being upgraded or waited for.
    Running,
    /// Asked to stop: the hosts being upgraded finish, no others start.
    Stopping,
    /// Every host is settled.
    Finished,
}

/// The upgrade rollout running on the server, or the last one that ran.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpgradeRolloutResponse {
    /// How the rollout as a whole stands.
    pub state: UpgradeRolloutState,
    /// The version the hosts are upgraded to.
    pub target_version: String,
    /// How many hosts are upgraded at once.
    pub concurrency: u8,
    /// Every host, in the order they were asked for.
    pub hosts: Vec<UpgradeHostStatus>,
    /// When the rollout started.
    pub started_at: Timestamp,
}

/// SSH details for a host upgraded over SSH. The password is used for this
/// rollout only and never stored or logged.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpgradeSshCredentials {
    /// SSH host to connect to, for a host reached under another name than
    /// its hostname (a fully qualified name, an IP address); defaults to the
    /// host in the agent's power settings, else its hostname.
    #[serde(default)]
    #[ts(optional)]
    pub host: Option<String>,
    /// SSH user; defaults to the one last used to deploy the agent.
    #[serde(default)]
    pub user: Option<String>,
    /// SSH port; defaults to 22.
    #[serde(default)]
    pub port: Option<u16>,
    /// SSH password, also used for sudo. Empty uses the server's admin key.
    #[serde(default)]
    pub password: Option<String>,
}

impl std::fmt::Debug for UpgradeSshCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpgradeSshCredentials")
            .field("host", &self.host)
            .field("user", &self.user)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// One host to put in an upgrade rollout.
#[derive(Debug, Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpgradeHostRequest {
    #[ts(type = "number")]
    /// The agent's id.
    pub agent_id: i64,
    /// How to upgrade it.
    pub method: UpgradeMethod,
    /// SSH details, for [`UpgradeMethod::Ssh`].
    #[serde(default)]
    pub ssh: Option<UpgradeSshCredentials>,
}

/// Starts an upgrade rollout.
#[derive(Debug, Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct StartUpgradeRolloutRequest {
    /// The hosts, in the order to upgrade them.
    pub hosts: Vec<UpgradeHostRequest>,
    /// How many hosts to upgrade at once, at least 1.
    pub concurrency: u8,
}

/// Retries one failed host of the rollout.
#[derive(Debug, Clone, Default, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RetryUpgradeHostRequest {
    /// New SSH details, for a host upgraded over SSH.
    #[serde(default)]
    pub ssh: Option<UpgradeSshCredentials>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dry run.
pub struct DryRunResponse {
    /// List of files.
    pub files: Vec<DryRunFileEntryResponse>,
    #[ts(type = "number")]
    /// Total size in bytes.
    pub total_size: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing dry run file entry.
pub struct DryRunFileEntryResponse {
    /// File path.
    pub path: String,
    #[ts(type = "number")]
    /// Size in bytes.
    pub size: i64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing search.
pub struct SearchResponse {
    /// List of items.
    pub items: Vec<SearchEntry>,
    #[ts(type = "number")]
    /// Total number of matching entries.
    pub total_matched: usize,
    #[ts(type = "number")]
    /// Maximum number of items to return.
    pub limit: usize,
    #[ts(type = "number")]
    /// Number of items to skip.
    pub offset: usize,
    /// borg had more matches than the search reads from one archive, so
    /// `total_matched` counts only the ones read.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing cross search.
pub struct CrossSearchResponse {
    /// List of items.
    pub items: Vec<CrossSearchEntryResponse>,
    #[ts(type = "number")]
    /// Total number of archives searched.
    pub total_archives_searched: usize,
    #[ts(type = "number")]
    /// Maximum number of items to return.
    pub limit: usize,
    #[ts(type = "number")]
    /// Number of items to skip.
    pub offset: usize,
    /// More paths match than `items` holds: the search stopped at its cap or
    /// its time limit, or `limit` left some out.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing cross search entry.
pub struct CrossSearchEntryResponse {
    /// File path.
    pub path: String,
    #[ts(type = "number")]
    /// Size in bytes.
    pub size: i64,
    /// Modification timestamp.
    pub mtime: Timestamp,
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    /// Type of the entry (file or directory).
    pub entry_type: String,
    /// Name of the archive.
    pub archive_name: String,
}

/// A user's own UI preferences, sent and stored as a whole.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UserPreferences {
    /// The colour theme the UI uses for this user, when they chose one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub theme: Option<Theme>,
}

/// A UI colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// Always light.
    Light,
    /// Always dark.
    Dark,
    /// Dark with lighter, neutral grey surfaces.
    Charcoal,
    /// Dark with lighter, warm brown-grey surfaces.
    Warm,
    /// Dark with green-tinted surfaces and a green accent.
    BorgDark,
    /// Light with green-tinted surfaces and a green accent.
    BorgLight,
    /// Follow the operating system's setting.
    Auto,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing refresh.
pub struct RefreshResponse {
    /// Timestamp of when the session expires occurred.
    pub session_expires_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing hostname pattern list.
pub struct HostnamePatternListResponse {
    /// List of patterns.
    pub patterns: Vec<HostnamePatternResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule target list.
pub struct ScheduleTargetListResponse {
    /// List of targets.
    pub targets: Vec<ScheduleTargetResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo permission list.
pub struct RepoPermissionListResponse {
    /// List of permissions.
    pub permissions: Vec<RepoPermissionResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing activity list.
pub struct ActivityListResponse {
    /// List of items.
    pub items: Vec<ActivityEntryResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing storage stat list.
pub struct StorageStatListResponse {
    /// List of statistics entries.
    pub stats: Vec<StorageStatResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing schedule count by agent list.
pub struct ScheduleCountByAgentListResponse {
    /// List of count entries.
    pub counts: Vec<ScheduleCountByAgentResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing archive tag list.
pub struct ArchiveTagListResponse {
    /// List of tags.
    pub tags: Vec<ArchiveTagResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing agent tag association.
pub struct AgentTagAssociationResponse {
    #[ts(type = "number")]
    /// Identifier of the associated tag.
    pub tag_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo tag association.
pub struct RepoTagAssociationResponse {
    #[ts(type = "number")]
    /// Identifier of the associated tag.
    pub tag_id: i64,
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Timestamp of when the created occurred.
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing agent tag association list.
pub struct AgentTagAssociationListResponse {
    /// List of associations.
    pub associations: Vec<AgentTagAssociationResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo tag association list.
pub struct RepoTagAssociationListResponse {
    /// List of associations.
    pub associations: Vec<RepoTagAssociationResponse>,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing agent tag entry.
pub struct AgentTagEntryResponse {
    #[ts(type = "number")]
    /// Identifier of the associated agent.
    pub agent_id: i64,
    /// Name of the tag.
    pub tag_name: String,
    /// Color of the tag.
    pub tag_color: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing repo tag entry.
pub struct RepoTagEntryResponse {
    #[ts(type = "number")]
    /// Identifier of the associated repo.
    pub repo_id: i64,
    /// Name of the tag.
    pub tag_name: String,
    /// Color of the tag.
    pub tag_color: String,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing rescan.
pub struct RescanResponse {
    #[ts(type = "number")]
    /// Whether a matching host was found.
    pub matched: u64,
    #[ts(type = "number")]
    /// Number of items still unmatched.
    pub remaining_unmatched: u64,
}

#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
/// Response containing sync.
pub struct SyncResponse {
    #[ts(type = "number")]
    /// Number of items imported.
    pub imported: u64,
    #[ts(type = "number")]
    /// Files that were removed.
    pub removed: u64,
    #[ts(type = "number")]
    /// Duration of the operation in seconds.
    pub duration_secs: u64,
}

#[cfg(test)]
mod tests {
    use super::{
        RunStats, ScheduleBackupPolicy, ScheduleCaptureOptions, ScheduleExportResponse,
        StorageTrendByRepoEntryResponse, StorageTrendEntryResponse, Theme, UserPreferences,
    };
    use crate::snapshot::FsSnapshotMode;

    /// A schedule export carrying only its required fields, the way an export
    /// written before the optional ones existed looks.
    fn minimal_schedule_export() -> serde_json::Value {
        serde_json::json!({
            "name": "nightly",
            "schedule_type": "backup",
            "cron_expression": "0 2 * * *",
            "enabled": true,
            "canary_enabled": false,
            "execution_mode": "sequential",
            "on_failure": "stop",
            "exclude_patterns_raw": "*.tmp",
            "ignore_global_excludes": true,
            "keep_hourly": 1,
            "keep_daily": 2,
            "keep_weekly": 3,
            "keep_monthly": 4,
            "keep_yearly": 5,
            "compact_enabled": true,
            "pre_backup_commands": [],
            "post_backup_commands": [],
            "backup_sources": ["/srv"],
            "targets": [],
            "repo_name": "primary",
        })
    }

    #[test]
    fn schedule_export_without_optional_fields_takes_their_defaults() {
        let export: ScheduleExportResponse =
            serde_json::from_value(minimal_schedule_export()).unwrap();

        assert_eq!(
            export.capture,
            ScheduleCaptureOptions {
                vm_snapshot_enabled: false,
                database_backup_enabled: false,
                fs_snapshot: FsSnapshotMode::Off,
                lvm_snapshot_percent: 10,
            }
        );
        assert_eq!(
            export.policy,
            ScheduleBackupPolicy {
                ignore_global_excludes: true,
                keep_hourly: 1,
                keep_daily: 2,
                keep_weekly: 3,
                keep_monthly: 4,
                keep_yearly: 5,
                compact_enabled: true,
                rate_limit_kbps: None,
                pre_backup_commands: Vec::new(),
                post_backup_commands: Vec::new(),
                run_host_commands_with_own_files: false,
            }
        );
        assert_eq!(export.files_mode, None);
        assert!(export.run_host_commands);
        assert_eq!(export.include_patterns_raw, "");
        assert_eq!(export.file_change_patterns_raw, "");
        assert_eq!(export.hook_timeout_seconds, 60);
        assert_eq!(export.missed_backup_threshold, 3);
        assert_eq!(export.catch_up_min_lead_minutes, 120);
        assert!(export.repo_targets.is_empty());
    }

    #[test]
    fn schedule_export_still_requires_the_grouped_fields_it_required() {
        for field in [
            "keep_daily",
            "ignore_global_excludes",
            "pre_backup_commands",
        ] {
            let mut json = minimal_schedule_export();
            json.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<ScheduleExportResponse>(json).is_err(),
                "an export without {field} must be rejected"
            );
        }
    }

    #[test]
    fn schedule_export_serializes_grouped_fields_at_the_top_level() {
        let export: ScheduleExportResponse =
            serde_json::from_value(minimal_schedule_export()).unwrap();
        let json = serde_json::to_value(&export).unwrap();
        let object = json.as_object().unwrap();

        assert!(!object.contains_key("capture"));
        assert!(!object.contains_key("policy"));
        let expected = [
            ("vm_snapshot_enabled", serde_json::json!(false)),
            ("database_backup_enabled", serde_json::json!(false)),
            ("fs_snapshot", serde_json::json!("off")),
            ("lvm_snapshot_percent", serde_json::json!(10)),
            ("ignore_global_excludes", serde_json::json!(true)),
            ("keep_yearly", serde_json::json!(5)),
            ("compact_enabled", serde_json::json!(true)),
            ("rate_limit_kbps", serde_json::Value::Null),
            ("pre_backup_commands", serde_json::json!([])),
        ];
        for (key, value) in expected {
            assert_eq!(object.get(key), Some(&value), "{key}");
        }
        assert!(!object.contains_key("files_mode"));

        let reparsed: ScheduleExportResponse = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&reparsed).unwrap(), json);
    }

    #[test]
    fn run_stats_and_storage_trend_entries_serialize_flat() {
        let stats = serde_json::to_value(RunStats {
            original_size: 1,
            compressed_size: 2,
            deduplicated_size: 3,
            files_processed: 4,
            duration_secs: 5,
        })
        .unwrap();
        assert_eq!(
            stats,
            serde_json::json!({
                "original_size": 1,
                "compressed_size": 2,
                "deduplicated_size": 3,
                "files_processed": 4,
                "duration_secs": 5,
            })
        );

        let entry = serde_json::to_value(StorageTrendByRepoEntryResponse {
            repo_id: 7,
            repo_name: "primary".to_owned(),
            entry: StorageTrendEntryResponse {
                date: "2026-01-02".to_owned(),
                original_size: 10,
                compressed_size: 6,
                deduplicated_size: None,
            },
        })
        .unwrap();
        assert_eq!(
            entry,
            serde_json::json!({
                "repo_id": 7,
                "repo_name": "primary",
                "date": "2026-01-02",
                "original_size": 10,
                "compressed_size": 6,
                "deduplicated_size": null,
            })
        );
    }

    #[test]
    fn theme_uses_lowercase_wire_names() {
        let cases = [
            (Theme::Light, "light"),
            (Theme::Dark, "dark"),
            (Theme::Charcoal, "charcoal"),
            (Theme::Warm, "warm"),
            (Theme::BorgDark, "borg-dark"),
            (Theme::BorgLight, "borg-light"),
            (Theme::Auto, "auto"),
        ];
        for (theme, name) in cases {
            assert_eq!(
                serde_json::to_value(theme).unwrap(),
                serde_json::json!(name)
            );
            assert_eq!(
                serde_json::from_value::<Theme>(serde_json::json!(name)).unwrap(),
                theme
            );
        }
    }

    #[test]
    fn preferences_with_a_new_theme_round_trip() {
        let prefs = UserPreferences {
            theme: Some(Theme::Charcoal),
        };
        let json = serde_json::to_string(&prefs).unwrap();
        assert_eq!(json, r#"{"theme":"charcoal"}"#);
        assert_eq!(
            serde_json::from_str::<UserPreferences>(&json).unwrap(),
            prefs
        );
    }

    #[test]
    fn unknown_theme_is_rejected() {
        assert!(serde_json::from_value::<Theme>(serde_json::json!("neon")).is_err());
    }

    #[test]
    fn upgrade_ssh_credentials_never_show_the_password_in_debug_output() {
        let credentials = super::UpgradeSshCredentials {
            host: None,
            user: Some("root".to_owned()),
            port: Some(2222),
            password: Some("hunter2".to_owned()),
        };

        let debug = format!("{credentials:?}");

        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
        assert!(debug.contains("root"), "{debug}");
        assert!(debug.contains("2222"), "{debug}");
    }
}
