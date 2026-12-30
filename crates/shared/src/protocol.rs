// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

/// The most characters of free text, such as why borg is broken or why the
/// agent cannot restart itself, an agent puts in one field of its `Hello`.
/// It keeps an honest `Hello` far below the size the server accepts from a
/// connection that has not authenticated yet.
pub const MAX_HELLO_DETAIL_CHARS: usize = 1024;

/// The most bytes the list of held run ids takes in a `Hello`, as JSON: a
/// hundred server-made run ids fit. Like [`MAX_HELLO_DETAIL_CHARS`], it keeps
/// an honest `Hello` far below the size the server accepts before the agent
/// authenticated, however many runs the agent holds.
pub const MAX_HELLO_RUNNING_BACKUPS_BYTES: usize = 4096;

/// The held run ids a `Hello` names: all of them, or `None` when they do not
/// fit in [`MAX_HELLO_RUNNING_BACKUPS_BYTES`]. A partial list would make the
/// server fail the runs left out; without one it fails none on reconnect and
/// leaves a stuck run to the longest-run limit.
#[must_use]
pub fn running_backups_for_hello(run_ids: Vec<String>) -> Option<Vec<String>> {
    let bytes = serde_json::to_vec(&run_ids).map_or(usize::MAX, |json| json.len());
    (bytes <= MAX_HELLO_RUNNING_BACKUPS_BYTES).then_some(run_ids)
}

use crate::{
    time::Timestamp,
    types::{
        AgentStatus, BackupReport, BackupWarningKind, BorgEncryption, ConfigUpdate, DryRunFile,
        RepoId, RestoreRunStatus, RunEventTarget, RunEventType, SearchEntry,
    },
    vm::{DiscoveredVm, VmBuildOutcome, VmBuildRequest, VmSnapshotOutcome},
};

/// The kind of repository operation being performed.
#[derive(
    Debug,
    Clone,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    TS,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum RepoOpKind {
    /// Backup operation initiated by the agent.
    AgentBackup,
    /// Check operation initiated by the agent.
    AgentCheck,
    /// Verify operation initiated by the agent.
    AgentVerify,
    /// Sync operation initiated by the server.
    ServerSync,
    /// Break a lock on the repository.
    BreakLock,
    /// Delete one or more archives from the repository.
    DeleteArchive,
    /// Compact the repository, reclaiming space freed by a prior operation
    /// (e.g. an archive deletion).
    CompactRepo,
    /// Server-side maintenance of an append-only repository: check, prune and
    /// compact with the maintenance key.
    Maintenance,
    /// An archive mounted on an agent, which holds the repository's lock.
    Mount,
    /// A sample of an archive's files being extracted on an agent, to prove
    /// that the archive restores.
    RestoreTest,
    /// The server backing itself up into the repository.
    ServerBackup,
    /// Copying the repository's directory to S3-compatible storage.
    OffsiteCopy,
    /// Rolling an append-only repository back to before archives vanished.
    UndoDeletes,
    /// Copying archives between two repositories. Both of them report it.
    RepoCopy,
}

/// An active operation on a repository, including its queued depth.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema, TS)]
#[ts(export)]
pub struct ActiveRepoOp {
    /// The kind of operation being performed.
    pub kind: RepoOpKind,
    /// The name of the actor (agent hostname) performing the operation.
    pub actor: String,
    /// Timestamp when the operation started.
    pub started_at: Timestamp,
    /// Number of further operations waiting behind this one for the repository.
    #[serde(default)]
    pub queued: u32,
}

/// Messages sent from the server to an agent.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum ServerToAgent {
    /// Update the agent's configuration.
    ConfigUpdate(Box<ConfigUpdate>),
    /// Instruct the agent to run a backup immediately.
    RunBackupNow {
        /// The repository to back up.
        repo_id: RepoId,
        /// The schedule that triggered this backup, if any.
        #[serde(default)]
        schedule_id: Option<i64>,
        /// Optional opaque request identifier for correlating responses.
        #[serde(default)]
        request_id: Option<String>,
        /// The run identifier for this backup execution.
        #[serde(default)]
        run_id: Option<String>,
    },
    /// Instruct the agent to run a repository check immediately.
    RunCheckNow {
        /// The repository to check.
        repo_id: RepoId,
        /// Optional opaque request identifier for correlating responses.
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Instruct the agent to verify repository data immediately.
    RunVerifyNow {
        /// The repository to verify.
        repo_id: RepoId,
        /// Optional opaque request identifier for correlating responses.
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Instruct the agent to initialize a new borg repository.
    InitRepo {
        /// Remote path for the repository.
        repo_path: String,
        /// SSH username for the repository host.
        ssh_user: String,
        /// SSH hostname for the repository host.
        ssh_host: String,
        /// SSH port for the repository host.
        ssh_port: u16,
        /// Passphrase for repository encryption.
        passphrase: String,
        /// Encryption mode to use for the new repository.
        encryption: BorgEncryption,
        /// Optional opaque request identifier for correlating responses.
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Instruct the agent to search archives on a repository.
    SearchArchive {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository to search.
        repo_id: RepoId,
        /// Optional archive name filter.
        #[serde(default)]
        archive_name: Option<String>,
        /// Glob pattern to match files against.
        pattern: String,
        /// Maximum number of archives to search.
        #[serde(default)]
        max_archives: Option<u32>,
    },
    /// Instruct the agent to restore files from an archive.
    RestoreFiles {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository containing the archive.
        repo_id: RepoId,
        /// Name of the archive to restore from.
        archive_name: String,
        /// Paths within the archive to restore.
        paths: Vec<String>,
        /// Local target path for restored files.
        target_path: String,
    },
    /// Mount an archive read-only on the agent's host. Answered with
    /// [`AgentToServer::ArchiveMounted`] or [`AgentToServer::OperationFailed`];
    /// an agent too old to know it answers with
    /// [`AgentToServer::UnsupportedMessage`].
    MountArchive(crate::mounts::MountRequest),
    /// Extract a sample of an archive's files into a private directory,
    /// compare them with the archive and delete them again. Answered with
    /// [`AgentToServer::RestoreTestCompleted`], or
    /// [`AgentToServer::OperationFailed`] when the test could not be carried
    /// out.
    RestoreTest(crate::restore_test::RestoreTestRequest),
    /// Unmount an archive again. Answered with
    /// [`AgentToServer::ArchiveUnmounted`], also when there is no such mount.
    UnmountArchive {
        /// The [`crate::mounts::MountRequest::request_id`] it was mounted with.
        request_id: String,
    },
    /// Instruct the agent to restore a database dump from an archive into
    /// the database server its source runs now.
    RestoreDatabase {
        /// Request identifier for correlating results; the restore run's id.
        request_id: String,
        /// The repository containing the archive.
        repo_id: RepoId,
        /// Name of the archive to restore from.
        archive_name: String,
        /// What to restore, and where to.
        restore: crate::database::DatabaseRestore,
    },
    /// Instruct the agent to perform a dry-run of a backup schedule.
    DryRun {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository for the dry run.
        repo_id: RepoId,
        /// The schedule to simulate.
        schedule_id: i64,
    },
    /// Instruct the agent to export an archive from a repository.
    ExportArchive {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository containing the archive.
        repo_id: RepoId,
        /// Name of the archive to export.
        archive_name: String,
    },
    /// Instruct the agent to export a repository's encryption key.
    KeyExport {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository to export the key from.
        repo_id: RepoId,
    },
    /// Instruct the agent to import a repository's encryption key.
    KeyImport {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository to import the key for.
        repo_id: RepoId,
        /// The key data to import.
        key_data: String,
    },
    /// Instruct the agent to change a repository's passphrase.
    ChangePassphrase {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository to change the passphrase for.
        repo_id: RepoId,
        /// The new passphrase.
        new_passphrase: String,
    },
    /// Instruct the agent to restart (reconnect with updated config).
    RestartAgent,
    /// Instruct the agent to delete archives from a repository.
    DeleteArchives {
        /// Request identifier for correlating results.
        request_id: String,
        /// The repository containing the archives.
        repo_id: RepoId,
        /// Names of the archives to delete.
        archive_names: Vec<String>,
    },
    /// Instruct the agent to cancel a running backup.
    CancelBackup {
        /// The repository whose backup should be cancelled.
        repo_id: RepoId,
    },
    /// Ask the agent which libvirt/QEMU domains its host has. Answered with
    /// [`AgentToServer::VmScanResult`].
    ScanVms {
        /// Optional opaque request identifier for correlating the response.
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Ask the agent which database workloads its host runs, in every runtime
    /// it is set to search. Answered with
    /// [`AgentToServer::DatabaseScanResult`]. An agent too old to know it
    /// answers with [`AgentToServer::UnsupportedMessage`].
    ScanDatabases {
        /// Opaque request identifier for correlating the response.
        request_id: String,
        /// Runtimes to search for this scan, so settings can be tried before
        /// they are saved. `None` uses the host's saved settings.
        #[serde(default)]
        runtimes: Option<Box<crate::database::DatabaseRuntimes>>,
    },
    /// Build a domain out of files a restore put back on disk. Answered with
    /// [`AgentToServer::VmBuildResult`].
    BuildVm {
        /// Opaque request identifier for correlating the response.
        request_id: String,
        /// What to build, from where, and what to do with it.
        request: VmBuildRequest,
    },
    /// Stage one domain right now, outside its schedule. Answered with
    /// [`AgentToServer::VmStageResult`].
    StageVm {
        /// Optional opaque request identifier for correlating the response.
        #[serde(default)]
        request_id: Option<String>,
        /// The domain to stage.
        domain: String,
    },
    /// Read one file as it is on the host now, to compare it with a backup.
    /// The agent reads only regular files inside its configured backup
    /// sources, up to [`crate::live_file::LIVE_FILE_MAX_BYTES`].
    ReadLiveFile {
        /// Request identifier for correlating the answer.
        request_id: String,
        /// The file's path as an archive holds it: relative, with `/`
        /// separators (`etc/nginx/nginx.conf`).
        path: String,
    },
    /// Heartbeat ping to check agent connectivity.
    Ping,
    /// Ask the agent to look for borg again and answer with
    /// [`AgentToServer::BorgStatus`].
    CheckBorg,
    /// Notification that the server is shutting down.
    ShuttingDown,
    /// Fetch a newer agent build from the server, check its signature
    /// against the release key the host pins and hand it to the host's
    /// updater, which checks it again, installs it and restarts the agent.
    /// Answered with [`AgentToServer::UpdateStaged`] once the build is
    /// handed over, or [`AgentToServer::OperationFailed`]. An agent too old
    /// to know it answers with [`AgentToServer::UnsupportedMessage`].
    UpdateAgent {
        /// Request identifier for correlating the answer.
        request_id: String,
        /// The version the server offers, so the agent can refuse a build
        /// that is not the one it was asked to install.
        version: String,
    },
    /// The answer to an [`AgentToServer::Enroll`] the server accepted.
    Enrolled {
        /// The agent's long-lived token. The server keeps only its hash.
        token: String,
    },
    /// The answer to an [`AgentToServer::Enroll`] the server refused.
    EnrollRefused {
        /// Why, without saying which part of the token was wrong.
        reason: String,
    },
}

crate::redacted_debug!(enum ServerToAgent {
    ConfigUpdate(inner),
    RunBackupNow { repo_id, schedule_id, request_id, run_id },
    RunCheckNow { repo_id, request_id },
    RunVerifyNow { repo_id, request_id },
    InitRepo { repo_path, ssh_user, ssh_host, ssh_port, passphrase: _, encryption, request_id },
    SearchArchive { request_id, repo_id, archive_name, pattern, max_archives },
    RestoreFiles { request_id, repo_id, archive_name, paths, target_path },
    MountArchive(request),
    RestoreTest(request),
    UnmountArchive { request_id },
    RestoreDatabase { request_id, repo_id, archive_name, restore },
    DryRun { request_id, repo_id, schedule_id },
    ExportArchive { request_id, repo_id, archive_name },
    KeyExport { request_id, repo_id },
    KeyImport { request_id, repo_id, key_data: _ },
    ChangePassphrase { request_id, repo_id, new_passphrase: _ },
    RestartAgent,
    DeleteArchives { request_id, repo_id, archive_names },
    CancelBackup { repo_id },
    ScanVms { request_id },
    ScanDatabases { request_id, runtimes },
    BuildVm { request_id, request },
    StageVm { request_id, domain },
    ReadLiveFile { request_id, path },
    Ping,
    CheckBorg,
    ShuttingDown,
    UpdateAgent { request_id, version },
    Enrolled { token: _ },
    EnrollRefused { reason },
});

/// Messages sent from an agent to the server.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum AgentToServer {
    /// Sent instead of [`AgentToServer::Hello`] by a host that has no agent
    /// token yet: it trades a single-use enrollment token for one.
    Enroll {
        /// Hostname of the agent machine.
        hostname: String,
        /// The machine's DNS domain, if it has one.
        #[serde(default)]
        domain: Option<String>,
        /// The single-use enrollment token.
        enrollment_token: String,
    },
    /// Initial handshake sent by the agent upon connecting.
    Hello {
        /// Hostname of the agent machine.
        hostname: String,
        /// Authentication token for the agent.
        token: String,
        /// Version string of the agent binary.
        agent_version: String,
        /// Git SHA of the agent build, if available.
        #[serde(default)]
        agent_git_sha: Option<String>,
        /// Build timestamp, if available.
        #[serde(default)]
        agent_build_time: Option<String>,
        /// Number of commits at build time, if available.
        #[serde(default)]
        agent_commit_count: Option<u32>,
        /// Whether this agent version supports graceful restart.
        #[serde(default)]
        supports_restart: bool,
        /// Reason restart is unavailable, if applicable.
        #[serde(default)]
        restart_unavailable_reason: Option<String>,
        /// Identifies this run of the agent process; it changes when the
        /// agent restarts. An operation handed to an earlier instance was
        /// lost with it, along with the answer it would have sent.
        #[serde(default)]
        instance_id: Option<String>,
        /// The filesystem snapshots this host can take: the kinds whose
        /// tools the agent found. Empty for an agent too old to say.
        #[serde(default)]
        snapshot_tools: Vec<crate::snapshot::FsSnapshotKind>,
        /// Whether the agent can take volume shadow copies. Not a kind in
        /// `snapshot_tools`: a server too old to know it would refuse the
        /// whole message.
        #[serde(default)]
        vss_snapshots: bool,
        /// Whether the agent can run borg. `None` for an agent too old to say.
        #[serde(default)]
        borg: Option<crate::borg::BorgStatus>,
        /// The run ids of the backups this process still holds: running,
        /// queued, or finished with a result not yet sent. A `started` run
        /// of this agent missing from the list is over and will never
        /// report, so the server fails it. `None` for an agent too old to
        /// say.
        #[serde(default)]
        running_backups: Option<Vec<String>>,
    },
    /// The host's policy, sent once right after the `Hello` was accepted,
    /// so it never counts against the size the server accepts before a
    /// connection has logged in.
    HostPolicy {
        /// The policy and what the agent found on its host.
        report: crate::host_policy::HostPolicyReport,
    },
    /// The answer to [`ServerToAgent::UpdateAgent`]: the build passed the
    /// agent's checks and the host's updater has it. The agent restarts on
    /// the new build shortly after.
    UpdateStaged {
        /// Request identifier from the update request.
        request_id: String,
        /// The version the signed build says it is.
        version: String,
    },
    /// The answer to [`ServerToAgent::CheckBorg`].
    BorgStatus {
        /// Whether the agent can run borg now.
        status: crate::borg::BorgStatus,
    },
    /// Whether the agent can run the borg 2 next to its borg 1.x. Sent after
    /// every [`AgentToServer::Hello`] by an agent that has one, and with every answer to
    /// [`ServerToAgent::CheckBorg`]. An agent that never sends it is too old
    /// for borg 2 repositories.
    Borg2Status {
        /// Whether the agent can run borg 2 now.
        status: crate::borg::BorgStatus,
    },
    /// Notification that a backup has started.
    BackupStarted {
        /// The repository being backed up.
        repo_id: RepoId,
        /// The schedule that triggered this backup, if any.
        #[serde(default)]
        schedule_id: Option<i64>,
        /// Timestamp when the backup started.
        started_at: Timestamp,
        /// The borg command being executed.
        #[serde(default)]
        borg_command: Option<String>,
        /// The run identifier for this backup.
        #[serde(default)]
        run_id: Option<String>,
    },
    /// Report that a backup completed.
    BackupCompleted {
        /// The backup result report.
        report: BackupReport,
        /// What a warning-status report warned about. Absent from older
        /// agents, which reads as [`BackupWarningKind::General`].
        #[serde(default)]
        warning_kind: BackupWarningKind,
        /// Whether a failed canary check is all this run warns about. The
        /// `CanaryVerified` that follows then sends the notification, and no
        /// warning goes out for the report itself. Absent from older agents.
        #[serde(default)]
        only_canary_failed: bool,
        /// Whether a backup source went away while borg was reading it, so
        /// the archive lacks files the source holds. A field of its own, as
        /// an older server ignores a field it does not know but refuses a
        /// `warning_kind` it does not know, and the report with it.
        #[serde(default)]
        incomplete: bool,
    },
    /// Report that a backup was rejected (e.g., repo locked).
    BackupRejected {
        /// The repository that rejected the backup.
        repo_id: RepoId,
        /// Human-readable reason for rejection.
        reason: String,
    },
    /// Report that a repository check completed.
    CheckCompleted {
        /// The repository that was checked.
        repo_id: RepoId,
        /// Whether the check succeeded.
        success: bool,
        /// Duration of the check in seconds.
        duration_secs: i64,
        /// Error message if the check failed.
        error_message: Option<String>,
    },
    /// Report that a repository verification completed.
    VerifyCompleted {
        /// The repository that was verified.
        repo_id: RepoId,
        /// Whether the verification succeeded.
        success: bool,
        /// Duration of the verification in seconds.
        duration_secs: i64,
        /// Error message if verification failed.
        error_message: Option<String>,
        /// Number of files verified.
        files_verified: i64,
    },
    /// Report that a canary archive was verified.
    CanaryVerified {
        /// The repository where the canary was verified.
        repo_id: RepoId,
        /// Whether the canary verification succeeded.
        success: bool,
        /// The canary nonce that was verified.
        nonce: String,
        /// Name of the archive containing the canary.
        archive_name: String,
        /// Error message if verification failed.
        error_message: Option<String>,
        /// The run whose archive was checked. Absent from older agents,
        /// whose run is found by the archive's name instead.
        #[serde(default)]
        run_id: Option<String>,
    },
    /// Report that a repository initialization completed.
    InitRepoCompleted {
        /// Path of the initialized repository.
        repo_path: String,
        /// Whether initialization succeeded.
        success: bool,
        /// Error message if initialization failed.
        error_message: Option<String>,
    },
    /// Status update for a repository.
    StatusUpdate {
        /// The repository whose status changed.
        repo_id: RepoId,
        /// The new agent status.
        status: AgentStatus,
    },
    /// Report that the agent failed to restart.
    RestartFailed {
        /// Error message describing the failure.
        error_message: String,
    },
    /// Results of an archive search.
    SearchResult {
        /// Request identifier from the original search request.
        request_id: String,
        /// Matching entries found.
        entries: Vec<SearchEntry>,
        /// Whether this is the final batch of results.
        done: bool,
    },
    /// Report that a file restore operation completed.
    RestoreCompleted {
        /// Request identifier from the original restore request.
        request_id: String,
        /// Whether the restore succeeded.
        success: bool,
        /// Number of files restored, not counting one borg could not
        /// restore. An empty directory counts as one. Agents that do not
        /// count send the number of requested paths.
        files_restored: u64,
        /// Error message if the restore failed.
        error_message: Option<String>,
    },
    /// Results of a dry-run backup simulation.
    DryRunResult {
        /// Request identifier from the original dry-run request.
        request_id: String,
        /// Files that would be included in the backup.
        files: Vec<DryRunFile>,
        /// Total size of files in bytes.
        total_size: i64,
        /// Error message if the dry run failed.
        error_message: Option<String>,
    },
    /// Notification that an archive export is ready for download.
    ExportReady {
        /// Request identifier from the original export request.
        request_id: String,
        /// Whether the export succeeded.
        success: bool,
        /// Error message if the export failed.
        error_message: Option<String>,
    },
    /// Results of a key export operation.
    KeyExportResult {
        /// Request identifier from the original key export request.
        request_id: String,
        /// The exported key data.
        key_data: String,
        /// Error message if the export failed.
        error_message: Option<String>,
    },
    /// Results of a key import operation.
    KeyImportResult {
        /// Request identifier from the original key import request.
        request_id: String,
        /// Whether the import succeeded.
        success: bool,
        /// Error message if the import failed.
        error_message: Option<String>,
    },
    /// Confirmation that a passphrase was changed.
    PassphraseChanged {
        /// Request identifier from the original change passphrase request.
        request_id: String,
        /// Whether the change succeeded.
        success: bool,
        /// Error message if the change failed.
        error_message: Option<String>,
    },
    /// Progress update for a long-running operation.
    OperationProgress {
        /// Request identifier for the operation.
        request_id: String,
        /// Progress percentage (0-100).
        percent: u8,
        /// Human-readable progress message.
        message: String,
    },
    /// Notification that a long-running operation failed.
    OperationFailed {
        /// Request identifier for the operation.
        request_id: String,
        /// Error message describing the failure.
        error: String,
    },
    /// Report that an encryption migration completed.
    MigrateEncryptionCompleted {
        /// Request identifier from the original migration request.
        request_id: String,
        /// Whether the migration succeeded.
        success: bool,
        /// Error message if the migration failed.
        error_message: Option<String>,
    },
    /// Results of an archive deletion operation.
    DeleteArchivesResult {
        /// Request identifier from the original deletion request.
        request_id: String,
        /// Whether the deletion succeeded.
        success: bool,
        /// Number of archives deleted.
        deleted_count: u32,
        /// Error message if the deletion failed.
        error_message: Option<String>,
    },
    /// Notification that a backup was cancelled.
    BackupCancelled {
        /// The repository whose backup was cancelled.
        repo_id: RepoId,
    },
    /// Answer to [`ServerToAgent::CancelBackup`] when this agent process has
    /// no backup running for the repository - typically because it was
    /// stopped or restarted after the server handed it the run. There is
    /// nothing left to abort, so the server can settle the run's report
    /// instead of waiting for a [`Self::BackupCancelled`] that never comes.
    BackupNotRunning {
        /// The repository the cancel request named.
        repo_id: RepoId,
    },
    /// Log line emitted during a backup operation.
    BackupLog {
        /// The repository the log line relates to.
        repo_id: RepoId,
        /// The schedule that triggered the backup, if any.
        #[serde(default)]
        schedule_id: Option<i64>,
        /// The log line content.
        line: String,
    },
    /// Where a database dump of a running backup is. Sent only to a server
    /// whose [`ServerToAgent::ConfigUpdate`] carries a dump stall limit,
    /// since an older one does not know this message.
    DatabaseDump {
        /// The repository being backed up.
        repo_id: RepoId,
        /// The schedule that triggered the backup, if any.
        #[serde(default)]
        schedule_id: Option<i64>,
        /// The dump, and how far it is.
        dump: crate::database::DumpProgress,
    },
    /// The domains found on the agent's host, in response to
    /// [`ServerToAgent::ScanVms`].
    VmScanResult {
        /// The request identifier from the scan request, when it carried one.
        #[serde(default)]
        request_id: Option<String>,
        /// The domains the host has. Empty when the scan failed.
        vms: Vec<DiscoveredVm>,
        /// Why the scan failed, when it did.
        #[serde(default)]
        error: Option<String>,
    },
    /// The database workloads the agent found, in response to
    /// [`ServerToAgent::ScanDatabases`].
    DatabaseScanResult {
        /// The request identifier from the scan request.
        request_id: String,
        /// The sources found in every runtime the agent could search.
        sources: Vec<crate::database::DiscoveredDatabaseSource>,
        /// Why a runtime could not be searched, when one could not. Its
        /// sources are then missing from `sources`.
        #[serde(default)]
        error: Option<String>,
        /// The runtimes that could not be searched, so the server keeps the
        /// sources it already had in them instead of reading them as gone.
        /// An agent too old to send this leaves it empty; an `error` with no
        /// runtime named here then means nothing in `sources` can be trusted
        /// to be complete.
        #[serde(default)]
        failed_runtimes: Vec<crate::database::DatabaseRuntime>,
    },
    /// A step of a backup the agent took on the source host, for the run's
    /// timeline: a filesystem snapshot created, removed, or failing.
    RunEvent {
        /// The run this step belongs to.
        run_id: String,
        /// The repository being backed up.
        repo_id: RepoId,
        /// What happened.
        event_type: crate::types::RunEventType,
        /// What it happened to, in words.
        message: String,
    },
    /// What a backup's snapshot phase did to each domain. Sent before the
    /// backup result so the figures shown per domain come from a real run.
    VmSnapshotReport {
        /// The schedule whose backup staged these domains, if any.
        #[serde(default)]
        schedule_id: Option<i64>,
        /// One entry per domain the agent tried to stage.
        outcomes: Vec<VmSnapshotOutcome>,
    },
    /// The result of building a domain, in response to
    /// [`ServerToAgent::BuildVm`].
    VmBuildResult {
        /// The request identifier from the build request.
        request_id: String,
        /// What was built, when it worked.
        #[serde(default)]
        outcome: Option<VmBuildOutcome>,
        /// Why the build failed, when it did.
        #[serde(default)]
        error: Option<String>,
    },
    /// The result of staging one domain right now, in response to
    /// [`ServerToAgent::StageVm`].
    VmStageResult {
        /// The request identifier from the stage request, when it carried one.
        #[serde(default)]
        request_id: Option<String>,
        /// What the run did to the domain.
        outcome: VmSnapshotOutcome,
    },
    /// An archive was mounted, and its files can be read.
    ArchiveMounted {
        /// Request identifier from the mount request.
        request_id: String,
        /// The directory its files are in.
        mount_point: String,
    },
    /// A mount ended, asked for or not.
    ArchiveUnmounted {
        /// Request identifier from the mount request.
        request_id: String,
        /// Why it ended.
        reason: crate::mounts::UnmountReason,
    },
    /// Every mount the agent holds, sent each time it connects, so the
    /// server can tell which ones survived a lost connection or a restart.
    ActiveMounts {
        /// The mounts.
        mounts: Vec<crate::mounts::AgentMount>,
    },
    /// The agent could not handle a request it was sent, usually because a
    /// newer server sent a message type this agent does not know. Lets the
    /// server fail the pending request right away instead of waiting for it
    /// to time out.
    UnsupportedMessage {
        /// Request identifier from the message the agent could not handle.
        request_id: String,
        /// The `type` tag of that message.
        message_type: String,
    },
    /// What a [`ServerToAgent::RestoreTest`] found.
    RestoreTestCompleted {
        /// Request identifier from the original request.
        request_id: String,
        /// Which files came back, and what did not.
        report: crate::restore_test::RestoreTestReport,
    },
    /// What reading a file for [`ServerToAgent::ReadLiveFile`] found.
    LiveFileRead {
        /// Request identifier from the original request.
        request_id: String,
        /// The file's text, or why there is none.
        file: crate::live_file::LiveFile,
    },
    /// Response to a server ping.
    Pong,
}

crate::redacted_debug!(enum AgentToServer {
    Enroll { hostname, domain, enrollment_token: _ },
    Hello {
        hostname,
        token: _,
        agent_version,
        agent_git_sha,
        agent_build_time,
        agent_commit_count,
        supports_restart,
        restart_unavailable_reason,
        instance_id,
        snapshot_tools,
        vss_snapshots,
        borg,
        running_backups,
    },
    HostPolicy { report },
    UpdateStaged { request_id, version },
    BorgStatus { status },
    Borg2Status { status },
    BackupStarted { repo_id, schedule_id, started_at, borg_command, run_id },
    BackupCompleted { report, warning_kind, only_canary_failed, incomplete },
    BackupRejected { repo_id, reason },
    CheckCompleted { repo_id, success, duration_secs, error_message },
    VerifyCompleted { repo_id, success, duration_secs, error_message, files_verified },
    CanaryVerified { repo_id, success, nonce, archive_name, error_message, run_id },
    InitRepoCompleted { repo_path, success, error_message },
    StatusUpdate { repo_id, status },
    RestartFailed { error_message },
    SearchResult { request_id, entries, done },
    RestoreCompleted { request_id, success, files_restored, error_message },
    DryRunResult { request_id, files, total_size, error_message },
    ExportReady { request_id, success, error_message },
    KeyExportResult { request_id, key_data: _, error_message },
    KeyImportResult { request_id, success, error_message },
    PassphraseChanged { request_id, success, error_message },
    OperationProgress { request_id, percent, message },
    OperationFailed { request_id, error },
    MigrateEncryptionCompleted { request_id, success, error_message },
    DeleteArchivesResult { request_id, success, deleted_count, error_message },
    BackupCancelled { repo_id },
    BackupNotRunning { repo_id },
    BackupLog { repo_id, schedule_id, line },
    DatabaseDump { repo_id, schedule_id, dump },
    VmScanResult { request_id, vms, error },
    DatabaseScanResult { request_id, sources, error, failed_runtimes },
    RunEvent { run_id, repo_id, event_type, message },
    VmSnapshotReport { schedule_id, outcomes },
    VmBuildResult { request_id, outcome, error },
    VmStageResult { request_id, outcome },
    ArchiveMounted { request_id, mount_point },
    ArchiveUnmounted { request_id, reason },
    ActiveMounts { mounts },
    UnsupportedMessage { request_id, message_type },
    RestoreTestCompleted { request_id, report },
    LiveFileRead { request_id, file },
    Pong,
});

/// The connection status of a reverse SSH tunnel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TunnelStatus {
    /// The tunnel is connected and operational.
    Connected,
    /// The tunnel is disconnected.
    Disconnected,
    /// The tunnel is attempting to reconnect.
    Reconnecting,
    /// The tunnel encountered an error.
    Error {
        /// Description of the error.
        message: String,
    },
}

/// Messages sent from the server to the UI (web client) via WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "payload")]
#[ts(export)]
pub enum ServerToUi {
    /// Notification that an agent has connected.
    AgentConnected {
        /// The hostname of the agent that connected.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
    },
    /// Notification that an agent has disconnected.
    AgentDisconnected {
        /// The hostname of the agent that disconnected.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
    },
    /// Notification that a backup has started on an agent.
    BackupStarted {
        /// The hostname of the agent running the backup.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the backup target (repository).
        target_name: String,
        /// The archive name being created, if known.
        #[serde(default)]
        archive_name: Option<String>,
        /// The schedule that triggered this backup, if any.
        #[serde(default)]
        #[ts(type = "number | null")]
        schedule_id: Option<i64>,
        /// When the backup actually started - carried so a UI reconnecting
        /// mid-backup (e.g. a page reload) can resume the elapsed-time
        /// display from the real start rather than the moment it reconnected.
        started_at: Timestamp,
    },
    /// Notification that a backup has completed.
    BackupCompleted {
        /// The hostname of the agent that ran the backup.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the backup target (repository).
        target_name: String,
        /// The backup result report.
        report: Box<BackupReport>,
    },
    /// Notification that a backup ended without a report of its own: it was
    /// cancelled, or abandoned because the agent running it restarted. A
    /// backup that finishes sends [`Self::BackupCompleted`] instead.
    BackupStopped {
        /// The hostname of the agent the backup was on.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the backup target (repository).
        target_name: String,
        /// The repository the backup wrote to.
        #[ts(type = "number")]
        repo_id: i64,
        /// The schedule that triggered this backup, if any.
        #[serde(default)]
        #[ts(type = "number | null")]
        schedule_id: Option<i64>,
    },
    /// Notification that a repository check has completed.
    CheckCompleted {
        /// The hostname of the agent that ran the check.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the target that was checked.
        target_name: String,
        /// Whether the check succeeded.
        success: bool,
        /// Error message if the check failed.
        error_message: Option<String>,
    },
    /// Notification that a repository verification has completed.
    VerifyCompleted {
        /// The hostname of the agent that ran the verification.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the target that was verified.
        target_name: String,
        /// Whether the verification succeeded.
        success: bool,
        /// Error message if verification failed.
        error_message: Option<String>,
    },
    /// Notification that a canary archive has been verified.
    CanaryVerified {
        /// The hostname of the agent that verified the canary.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The name of the target where the canary resides.
        target_name: String,
        /// Whether the canary verification succeeded.
        success: bool,
        /// Error message if verification failed.
        error_message: Option<String>,
    },
    /// Notification that an agent's configuration has been updated.
    ConfigUpdated {
        /// The hostname of the agent whose config was updated.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
    },
    /// Generic signal that data has changed and the UI should refresh.
    DataChanged,
    /// Progress update for an import operation.
    ImportProgress {
        /// The repository being imported.
        #[ts(type = "number")]
        repo_id: i64,
        /// Current progress count.
        progress: i32,
        /// Total items to import.
        total: i32,
        /// Optional human-readable progress message.
        message: Option<String>,
    },
    /// Notification that an SSH tunnel's status changed.
    TunnelStatusChanged {
        /// The agent ID whose tunnel status changed.
        #[ts(type = "number")]
        agent_id: i64,
        /// The hostname of the agent.
        hostname: String,
        /// The new tunnel status.
        status: TunnelStatus,
    },
    /// Notification that a repository operation has changed.
    RepoOpChanged {
        /// The repository whose operation changed.
        #[ts(type = "number")]
        repo_id: i64,
        /// The current operation, or `None` if no operation is active.
        op: Option<ActiveRepoOp>,
    },
    /// Notification that an archive of a repository was mounted, unmounted or
    /// could not be. The mounts themselves are read from the API.
    MountsChanged {
        /// The repository whose mounts changed.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// Notification that a specific archive was deleted (the delete itself
    /// succeeded - the automatic compact that follows it is best-effort and
    /// does not gate this event; a compact failure is logged/recorded as a
    /// system event on its own and never undoes the delete). Fired
    /// alongside the generic `DataChanged` refresh signal so a client
    /// tracking this exact archive can react immediately, without waiting on
    /// a full list refetch to notice it's gone.
    ArchiveDeleted {
        /// The repository the archive was deleted from.
        #[ts(type = "number")]
        repo_id: i64,
        /// The name of the deleted archive.
        archive_name: String,
    },
    /// Log line emitted during a backup.
    BackupLog {
        /// The hostname of the agent generating the log.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The schedule that triggered the backup, if any.
        #[serde(default)]
        #[ts(type = "number | null")]
        schedule_id: Option<i64>,
        /// The repository the log line relates to.
        #[ts(type = "number")]
        repo_id: i64,
        /// The log line content.
        line: String,
    },
    /// Where a database dump of a running backup is.
    DatabaseDump {
        /// The hostname of the agent running the backup.
        hostname: String,
        /// The agent's id. A hostname is unique only per domain, so this,
        /// not the hostname, is what identifies the agent.
        #[ts(type = "number")]
        agent_id: i64,
        /// The schedule that triggered the backup, if any.
        #[serde(default)]
        #[ts(type = "number | null")]
        schedule_id: Option<i64>,
        /// The repository being backed up.
        #[ts(type = "number")]
        repo_id: i64,
        /// The dump, and how far it is.
        dump: crate::database::DumpProgress,
    },
    /// One step of a run's power-management timeline (reachability check,
    /// wake, agent start, shutdown), pushed live so an open run detail view
    /// updates without polling.
    RunEvent {
        /// Correlates to the run's `backup_reports.run_id`.
        run_id: String,
        /// Which host this event happened to.
        target: RunEventTarget,
        /// What happened.
        event_type: RunEventType,
        /// Human-readable description of the event.
        message: String,
        /// When the event occurred.
        occurred_at: Timestamp,
        /// The hostname of the agent this run's schedule targets, so a
        /// listener can tell whether an event -- including a `target:
        /// repository` one, still part of the same run -- belongs to the
        /// agent it's currently showing.
        hostname: String,
        /// The agent side of this run's target pairing. `run_id` alone is
        /// shared across every target of a multi-target schedule, so a
        /// listener showing one specific (agent, repo) pairing needs this
        /// -- and `repo_id` below -- to tell its own events apart from a
        /// sibling target's that happens to share the same `run_id`.
        #[ts(type = "number")]
        agent_id: i64,
        /// The repo side of this run's target pairing -- see `agent_id`.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// A restore onto an agent was requested, handed to the agent, finished
    /// or cancelled. Every signed-in browser receives UI events, while a
    /// restore's paths, target and errors are for admins only, so this
    /// carries just the restore's id and status; an admin view that shows
    /// the restore reads the rest from `GET /api/restores/{id}`.
    RestoreRunChanged {
        /// The restore's id.
        id: String,
        /// Its status as it now stands.
        status: RestoreRunStatus,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AgentConfig, DryRunFile, SearchEntry};

    fn agent_config() -> AgentConfig {
        AgentConfig {
            agent_hostname: "web-01".to_owned(),
            vm_snapshot: crate::vm::VmSnapshotConfig::default(),
            database_backup: crate::database::DatabaseBackupConfig::default(),
            skip_targets: Vec::new(),
            repos: Vec::new(),
        }
    }

    /// The dump limit rides next to the config, so either side may be older
    /// than the setting: an old agent reads the config and skips the limit, a
    /// new agent finds no limit in an old server's config.
    #[test]
    fn a_config_update_reads_the_same_with_and_without_the_dump_limit() {
        let update = serde_json::to_value(ConfigUpdate {
            config: agent_config(),
            dump_stall_timeout_secs: Some(1800),
        })
        .unwrap();
        assert_eq!(update.get("dump_stall_timeout_secs").unwrap(), 1800);
        let read_by_old_agent: AgentConfig = serde_json::from_value(update.clone()).unwrap();
        assert_eq!(read_by_old_agent.agent_hostname, "web-01");
        let read_back: ConfigUpdate = serde_json::from_value(update).unwrap();
        assert_eq!(read_back.dump_stall_timeout_secs, Some(1800));
        assert!(format!("{read_back:?}").ends_with("}, dump_stall_timeout_secs: Some(1800)"));

        let from_old_server = serde_json::to_value(agent_config()).unwrap();
        let read: ConfigUpdate = serde_json::from_value(from_old_server).unwrap();
        assert_eq!(read.dump_stall_timeout_secs, None);
        assert_eq!(read.agent_hostname, "web-01");
    }

    #[test]
    fn a_dump_report_round_trips_to_the_server_and_the_ui() {
        let dump = crate::database::DumpProgress {
            source: crate::database::DatabaseSourceId {
                runtime: crate::database::DatabaseRuntime::Kubernetes,
                namespace: "shop".to_owned(),
                name: "orders-db".to_owned(),
            },
            database: "orders".to_owned(),
            phase: crate::database::DumpPhase::Sending,
            elapsed_secs: 90,
            bytes: 1 << 30,
        };
        assert_round_trips(&AgentToServer::DatabaseDump {
            repo_id: RepoId(7),
            schedule_id: Some(3),
            dump: dump.clone(),
        });
        assert_round_trips(&ServerToUi::DatabaseDump {
            hostname: "web-01".to_owned(),
            agent_id: 5,
            schedule_id: Some(3),
            repo_id: 7,
            dump,
        });
    }

    /// An incomplete backup reaches a server that does not know the kind as a
    /// general warning, and one that does as what it is.
    #[test]
    fn an_incomplete_backup_is_sent_without_a_kind_older_servers_refuse() {
        for kind in [
            BackupWarningKind::General,
            BackupWarningKind::FileChanged,
            BackupWarningKind::SourceUnreadable,
        ] {
            let (sent, incomplete) = kind.to_wire();
            assert_ne!(sent, BackupWarningKind::SourceUnreadable);
            assert_eq!(BackupWarningKind::from_wire(sent, incomplete), kind);
        }
    }

    /// Serializes `msg`, deserializes it back, re-serializes the result, and
    /// asserts the two JSON strings match - the round-trip check every
    /// protocol message variant test below needs.
    fn assert_round_trips<T>(msg: &T)
    where
        T: Serialize + serde::de::DeserializeOwned,
    {
        let json = serde_json::to_string(msg).unwrap();
        let msg2: T = serde_json::from_str(&json).unwrap();
        let json2 = serde_json::to_string(&msg2).unwrap();
        assert_eq!(json, json2);
    }

    #[test]
    fn tunnel_status_connected_round_trips_json() {
        let status = TunnelStatus::Connected;
        let json = serde_json::to_string(&status).unwrap();
        let status2: TunnelStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(status, status2);
    }

    #[test]
    fn tunnel_status_error_round_trips_json() {
        let status = TunnelStatus::Error {
            message: String::from("AllowTcpForwarding disabled"),
        };
        let json = serde_json::to_string(&status).unwrap();
        let status2: TunnelStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(status, status2);
    }

    /// Agents older than the canary's run id and `only_canary_failed` leave
    /// both out.
    #[test]
    fn canary_messages_of_older_agents_still_parse() {
        let canary: AgentToServer = serde_json::from_value(serde_json::json!({
            "type": "CanaryVerified",
            "payload": {
                "repo_id": 1,
                "success": false,
                "nonce": "n",
                "archive_name": "a",
                "error_message": "exit 2",
            },
        }))
        .unwrap();
        assert!(matches!(
            canary,
            AgentToServer::CanaryVerified { run_id: None, .. }
        ));
    }

    #[test]
    fn server_to_agent_search_archive_round_trips() {
        let msg = ServerToAgent::SearchArchive {
            request_id: "req-1".into(),
            repo_id: RepoId(1),
            archive_name: Some("archive-2024".into()),
            pattern: "*.log".into(),
            max_archives: Some(5),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_restore_files_round_trips() {
        let msg = ServerToAgent::RestoreFiles {
            request_id: "req-2".into(),
            repo_id: RepoId(3),
            archive_name: "backup-2024-01-01".into(),
            paths: vec!["/etc/hosts".into(), "/var/log".into()],
            target_path: "/tmp/restore".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_dry_run_round_trips() {
        let msg = ServerToAgent::DryRun {
            request_id: "req-3".into(),
            repo_id: RepoId(2),
            schedule_id: 42,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_export_archive_round_trips() {
        let msg = ServerToAgent::ExportArchive {
            request_id: "req-4".into(),
            repo_id: RepoId(1),
            archive_name: "daily-2024-01-01".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_key_export_round_trips() {
        let msg = ServerToAgent::KeyExport {
            request_id: "req-5".into(),
            repo_id: RepoId(7),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_key_import_round_trips() {
        let msg = ServerToAgent::KeyImport {
            request_id: "req-6".into(),
            repo_id: RepoId(7),
            key_data: "BORG_KEY abc123".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_change_passphrase_round_trips() {
        let msg = ServerToAgent::ChangePassphrase {
            request_id: "req-7".into(),
            repo_id: RepoId(2),
            new_passphrase: "new-secret".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_run_backup_now_with_request_id_round_trips() {
        let msg = ServerToAgent::RunBackupNow {
            repo_id: RepoId(1),
            schedule_id: Some(42),
            request_id: Some("req-8".into()),
            run_id: Some("run-abc".into()),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_run_backup_now_without_request_id_backward_compat() {
        let json = r#"{"type":"RunBackupNow","payload":{"repo_id":1}}"#;
        let msg: ServerToAgent = serde_json::from_str(json).unwrap();
        let json2 = serde_json::to_string(&msg).unwrap();
        let msg2: ServerToAgent = serde_json::from_str(&json2).unwrap();
        let json3 = serde_json::to_string(&msg2).unwrap();
        assert_eq!(json2, json3);
    }

    #[test]
    fn server_to_agent_run_backup_now_with_schedule_id_round_trips() {
        let msg = ServerToAgent::RunBackupNow {
            repo_id: RepoId(1),
            schedule_id: Some(7),
            request_id: None,
            run_id: None,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_run_backup_now_without_schedule_id_backward_compat() {
        let json = r#"{"type":"RunBackupNow","payload":{"repo_id":5}}"#;
        let msg: ServerToAgent = serde_json::from_str(json).unwrap();
        match msg {
            ServerToAgent::RunBackupNow {
                repo_id,
                schedule_id,
                ..
            } => {
                assert_eq!(repo_id.0, 5);
                assert!(schedule_id.is_none());
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn agent_to_server_search_result_round_trips() {
        let msg = AgentToServer::SearchResult {
            request_id: "req-1".into(),
            entries: vec![SearchEntry {
                path: "/etc/hosts".into(),
                size: 1024,
                mtime: Timestamp::now(),
                entry_type: "file".into(),
                archive_name: Some("archive-1".into()),
            }],
            done: true,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_restore_completed_round_trips() {
        let msg = AgentToServer::RestoreCompleted {
            request_id: "req-2".into(),
            success: true,
            files_restored: 42,
            error_message: None,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_dry_run_result_round_trips() {
        let msg = AgentToServer::DryRunResult {
            request_id: "req-3".into(),
            files: vec![DryRunFile {
                path: "/var/log/syslog".into(),
                size: 2048,
            }],
            total_size: 2048,
            error_message: None,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_export_ready_round_trips() {
        assert_round_trips(&AgentToServer::ExportReady {
            request_id: "req-4".into(),
            success: true,
            error_message: None,
        });
    }

    #[test]
    fn agent_to_server_key_export_result_round_trips() {
        let msg = AgentToServer::KeyExportResult {
            request_id: "req-5".into(),
            key_data: "BORG_KEY abc".into(),
            error_message: None,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_key_import_result_round_trips() {
        assert_round_trips(&AgentToServer::KeyImportResult {
            request_id: "req-6".into(),
            success: true,
            error_message: None,
        });
    }

    #[test]
    fn agent_to_server_passphrase_changed_round_trips() {
        assert_round_trips(&AgentToServer::PassphraseChanged {
            request_id: "req-7".into(),
            success: true,
            error_message: None,
        });
    }

    #[test]
    fn agent_to_server_operation_progress_round_trips() {
        let msg = AgentToServer::OperationProgress {
            request_id: "req-8".into(),
            percent: 50,
            message: "Extracting files...".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_operation_failed_round_trips() {
        let msg = AgentToServer::OperationFailed {
            request_id: "req-9".into(),
            error: "Repository locked".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_unsupported_message_round_trips() {
        let msg = AgentToServer::UnsupportedMessage {
            request_id: "req-10".into(),
            message_type: "SomeFutureRequest".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_delete_archives_round_trips() {
        let msg = ServerToAgent::DeleteArchives {
            request_id: "req-del-1".into(),
            repo_id: RepoId(5),
            archive_names: vec!["daily-2026-01-01".into(), "daily-2026-01-02".into()],
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_delete_archives_result_round_trips() {
        let msg = AgentToServer::DeleteArchivesResult {
            request_id: "req-del-1".into(),
            success: true,
            deleted_count: 2,
            error_message: None,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_migrate_encryption_completed_round_trips() {
        let msg = AgentToServer::MigrateEncryptionCompleted {
            request_id: "req-mig-1".into(),
            success: false,
            error_message: Some("key mismatch".into()),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_hello_with_new_fields_round_trips() {
        let msg = AgentToServer::Hello {
            hostname: "web-01".into(),
            token: "abc".into(),
            agent_version: "1.0.0".into(),
            agent_git_sha: Some("deadbeef".into()),
            agent_build_time: Some("2026-01-01".into()),
            agent_commit_count: Some(42),
            supports_restart: true,
            restart_unavailable_reason: None,
            instance_id: Some("4e0b5d6c-9a3f-4f0e-8a51-0c1d2e3f4a5b".into()),
            snapshot_tools: vec![
                crate::snapshot::FsSnapshotKind::Zfs,
                crate::snapshot::FsSnapshotKind::Lvm,
            ],
            vss_snapshots: true,
            borg: Some(crate::borg::BorgStatus::Available {
                version: "1.4.1".into(),
            }),
            running_backups: Some(vec!["run-1".into()]),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn a_hello_from_an_agent_that_predates_the_borg_check_has_no_borg_status() {
        let json = r#"{"type":"Hello","payload":{"hostname":"h","token":"t","agent_version":"1"}}"#;
        let hello: AgentToServer = serde_json::from_str(json).unwrap();
        assert!(
            matches!(hello, AgentToServer::Hello { borg: None, .. }),
            "{hello:?}"
        );
    }

    /// An agent older than volume shadow copies says nothing about them, and
    /// one that has them names no kind an older server does not know.
    #[test]
    fn a_hello_says_apart_from_the_snapshot_tools_whether_it_has_shadow_copies() {
        let json = r#"{"type":"Hello","payload":{"hostname":"h","token":"t","agent_version":"1"}}"#;
        let hello: AgentToServer = serde_json::from_str(json).unwrap();
        assert!(
            matches!(hello, AgentToServer::Hello { vss_snapshots, .. } if !vss_snapshots),
            "{hello:?}"
        );
    }

    /// A hundred server-made run ids are named; a list too long to fit is
    /// left out whole rather than cut, so no held run goes unnamed.
    #[test]
    fn a_hello_names_the_held_runs_only_while_they_all_fit() {
        let uuids = || vec!["4e0b5d6c-9a3f-4f0e-8a51-0c1d2e3f4a5b".to_owned(); 100];
        assert_eq!(running_backups_for_hello(uuids()), Some(uuids()));
        assert_eq!(running_backups_for_hello(Vec::new()), Some(Vec::new()));

        let too_many = vec!["4e0b5d6c-9a3f-4f0e-8a51-0c1d2e3f4a5b".to_owned(); 200];
        assert_eq!(running_backups_for_hello(too_many), None);
    }

    /// An agent too old to list the runs it holds sends none, which the
    /// server must not read as "holds none".
    #[test]
    fn a_hello_from_an_agent_that_predates_the_run_list_names_no_runs() {
        let json = r#"{"type":"Hello","payload":{"hostname":"h","token":"t","agent_version":"1"}}"#;
        let hello: AgentToServer = serde_json::from_str(json).unwrap();
        let sent_back = serde_json::to_value(&hello).unwrap();
        assert_eq!(
            sent_back.pointer("/payload/running_backups"),
            Some(&serde_json::Value::Null),
            "{hello:?}"
        );
    }

    #[test]
    fn the_borg_check_and_its_answer_round_trip() {
        assert_round_trips(&ServerToAgent::CheckBorg);
        assert_round_trips(&AgentToServer::BorgStatus {
            status: crate::borg::BorgStatus::Missing {
                binary: "borg".into(),
            },
        });
    }

    #[test]
    fn the_borg_2_status_of_an_agent_round_trips() {
        assert_round_trips(&AgentToServer::Borg2Status {
            status: crate::borg::BorgStatus::available("2.0.0b25".to_owned()),
        });
    }

    #[test]
    fn server_to_agent_cancel_backup_round_trips() {
        let msg = ServerToAgent::CancelBackup {
            repo_id: RepoId(42),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_backup_cancelled_round_trips() {
        let msg = AgentToServer::BackupCancelled {
            repo_id: RepoId(42),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_backup_not_running_round_trips() {
        let msg = AgentToServer::BackupNotRunning {
            repo_id: RepoId(42),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn agent_to_server_backup_log_round_trips() {
        let msg = AgentToServer::BackupLog {
            repo_id: RepoId(7),
            schedule_id: Some(3),
            line: r#"{"type":"log_message","levelname":"INFO","message":"Creating archive"}"#
                .to_owned(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_ui_backup_log_round_trips() {
        let msg = ServerToUi::BackupLog {
            hostname: "web-01".to_owned(),
            agent_id: 5,
            schedule_id: Some(3),
            repo_id: 7,
            line: r#"{"type":"log_message","levelname":"WARNING","message":"File changed"}"#
                .to_owned(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_ui_backup_started_round_trips() {
        let msg = ServerToUi::BackupStarted {
            hostname: "web-01".to_owned(),
            agent_id: 5,
            target_name: "server-daily".to_owned(),
            archive_name: Some("server-daily-2026-06-27T00:00:00".to_owned()),
            schedule_id: Some(3),
            started_at: Timestamp::now(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_ui_backup_stopped_round_trips() {
        let msg = ServerToUi::BackupStopped {
            hostname: "web-01".to_owned(),
            agent_id: 5,
            target_name: "server-daily".to_owned(),
            repo_id: 7,
            schedule_id: Some(3),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_ui_archive_deleted_round_trips() {
        let msg = ServerToUi::ArchiveDeleted {
            repo_id: 7,
            archive_name: "server-daily-2024-01-01T02:00:00".to_owned(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_ui_run_event_round_trips() {
        let msg = ServerToUi::RunEvent {
            run_id: "run-123".to_owned(),
            target: RunEventTarget::Source,
            event_type: RunEventType::WakeSent,
            message: "Sent Wake-on-LAN packet".to_owned(),
            occurred_at: Timestamp::now(),
            hostname: "web-01".to_owned(),
            agent_id: 5,
            repo_id: 10,
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_stage_vm_round_trips() {
        let msg = ServerToAgent::StageVm {
            request_id: Some("req-stage-1".into()),
            domain: "web01".into(),
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn server_to_agent_stage_vm_without_request_id_backward_compat() {
        let json = r#"{"type":"StageVm","payload":{"domain":"web01"}}"#;
        let msg: ServerToAgent = serde_json::from_str(json).unwrap();
        match msg {
            ServerToAgent::StageVm { request_id, domain } => {
                assert!(request_id.is_none());
                assert_eq!(domain, "web01");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn agent_to_server_vm_stage_result_round_trips() {
        let msg = AgentToServer::VmStageResult {
            request_id: Some("req-stage-1".into()),
            outcome: crate::vm::VmSnapshotOutcome {
                name: "web01".into(),
                action: crate::vm::VmRunAction::Increment,
                mode: crate::vm::VmSnapshotMode::Incremental,
                staged_bytes: 1024,
                chain_length: 3,
                error: None,
            },
        };
        assert_round_trips(&msg);
    }

    #[test]
    fn the_restore_test_messages_round_trip() {
        let request = crate::restore_test::RestoreTestRequest {
            request_id: "req-1".to_owned(),
            repo_id: RepoId(4),
            archive_name: "web-01".to_owned(),
            files: vec![crate::restore_test::RestoreTestFile {
                path: "etc/hosts".to_owned(),
                size: 12,
            }],
        };
        assert_round_trips(&ServerToAgent::RestoreTest(request));
        let report = crate::restore_test::RestoreTestReport {
            files_verified: 1,
            bytes_verified: 12,
            failure: Some("etc/hosts differs".to_owned()),
        };
        assert_round_trips(&AgentToServer::RestoreTestCompleted {
            request_id: "req-1".to_owned(),
            report,
        });
    }

    #[test]
    fn repo_op_kind_from_str_round_trips() {
        use std::str::FromStr;

        let variants = [
            (RepoOpKind::AgentBackup, "agent_backup"),
            (RepoOpKind::AgentCheck, "agent_check"),
            (RepoOpKind::AgentVerify, "agent_verify"),
            (RepoOpKind::ServerSync, "server_sync"),
            (RepoOpKind::BreakLock, "break_lock"),
            (RepoOpKind::DeleteArchive, "delete_archive"),
        ];
        for (variant, expected) in variants {
            assert_eq!(RepoOpKind::from_str(expected).unwrap(), variant);
        }
        assert!(RepoOpKind::from_str("invalid").is_err());
    }

    /// The server stores a repo's last operation by this name and parses it
    /// back with `FromStr`, so the two must agree - and match the wire name.
    #[test]
    fn repo_op_kind_display_matches_its_parsed_and_serialized_name() {
        use std::str::FromStr;

        let variants = [
            RepoOpKind::AgentBackup,
            RepoOpKind::AgentCheck,
            RepoOpKind::AgentVerify,
            RepoOpKind::ServerSync,
            RepoOpKind::BreakLock,
            RepoOpKind::DeleteArchive,
            RepoOpKind::CompactRepo,
            RepoOpKind::Maintenance,
            RepoOpKind::RestoreTest,
            RepoOpKind::ServerBackup,
            RepoOpKind::OffsiteCopy,
            RepoOpKind::UndoDeletes,
            RepoOpKind::RepoCopy,
        ];
        for variant in variants {
            let name = variant.to_string();
            assert_eq!(RepoOpKind::from_str(&name).unwrap(), variant);
            assert_eq!(
                serde_json::to_value(&variant).unwrap(),
                serde_json::json!(name)
            );
        }
    }
}
