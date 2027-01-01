// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Server crate for the assimilate backup system.

/// REST API handlers, grouped by domain.
pub mod api;
/// The self-hosted API reference page at `/api/docs`.
pub mod api_docs;
/// Where an archive's deduplicated size sits, worked out in the background.
pub mod archive_growth;
/// Borg archive content indexing and querying.
pub mod archive_index;
/// Limits how many archive reads run at once.
pub mod archive_reads;
/// Tracks fire-and-forget background tasks not covered by other trackers.
pub mod background_tasks;
/// Borg subprocess management.
pub mod borg;
/// What borg 2 repositories need of agents and hosts.
pub mod borg_2;
/// What a failed borg command may tell a user.
pub mod borg_failure;
/// The BorgBase GraphQL API client.
pub mod borgbase;
/// Catching up runs missed while a host was unreachable.
pub mod catch_up;
/// The server's command line.
pub mod cli;
/// Client IP resolution from request headers.
pub mod client_ip;
/// Assembles per-agent configuration from the database.
pub mod config_assembler;
/// Session cookie parsing and construction helpers.
pub mod cookies;
/// Database query helpers.
pub mod db;
/// Checking, waking and waiting for dependency hosts around a backup.
pub mod dependencies;
/// Agent deploys running on the server, tracked while they run.
pub mod deploy_jobs;
/// Error types for the API.
pub mod error;
/// Creating the built-in admin on a server that has no users yet.
pub mod first_admin;
/// Backups whose source was missing or went away while borg was reading it.
pub mod incomplete;
/// How many jobs run at once, and the queue the others wait in.
pub mod job_queue;
/// Binding the server's address and announcing it to whoever started it.
pub mod listen;
/// In-memory ring buffer for log entries.
pub mod log_buffer;
/// Server-side prune and compact of append-only repositories.
pub mod maintenance;
/// What the Prometheus `/metrics` endpoint collects and renders.
pub mod metrics;
/// Axum middleware (CSP headers).
pub mod middleware;
/// Database migrations, and taking over a database from before they were squashed.
pub mod migrations;
/// Archives mounted on agents.
pub mod mounts;
/// Giving enabled schedules without a next run one, at startup.
pub mod next_run_repair;
/// Notification channels (webhook, email, push).
pub mod notifications;
/// Copying repositories to S3-compatible storage.
pub mod offsite;
/// Signing in with an `OpenID` Connect provider.
pub mod oidc;
/// The record of checks and verifies the server waits on.
pub(crate) mod open_checks;
/// `OpenAPI` (utoipa) documentation struct.
pub mod openapi;
/// Requests sent to one agent that the server is waiting on.
pub mod pending;
/// Waking, starting, stopping, and shutting down power-managed hosts around
/// a backup.
pub mod power;
/// Whether sign-in providers and S3 storage may be on a private network.
pub mod private_endpoints;
/// Scoring how well each host is protected.
pub mod protection;
/// Quota enforcement logic run after each backup.
pub mod quota_enforcement;
/// IP-based rate limiter middleware.
pub mod rate_limit;
#[cfg(test)]
#[cfg(unix)]
mod real_borg_tests;
#[cfg(test)]
mod redaction_tests;
/// Catching up a run that failed because the repository host was away.
pub mod repo_catch_up;
/// SSH certificates for the server's own borg.
mod repo_certificates;
/// Where a repository's directory is on its host, and what is there.
pub mod repo_dir;
/// The jobs agents have outstanding, which decide what the SSH relay signs.
pub mod repo_jobs;
/// Per-repository mutex that serialises borg operations on the same repo.
pub mod repo_lock;
/// Tracks active/queued repository operations for the UI.
pub mod repo_op_tracker;
/// Waiting for a repository host a schedule never wakes: checked before the
/// agent is, written last, and caught up when it answers.
pub mod repo_wait;
/// Handing restores to agents and recording how they end.
pub mod restore_runs;
/// Extracting samples of archives to prove that they restore.
pub mod restore_tests;
/// Dispatching a schedule's targets outside the scheduler's tick (Run now,
/// catch-up runs).
pub mod run_dispatch;
/// Pausing every schedule until a chosen time.
pub mod schedule_pause;
/// Scheduler that ticks schedules, syncs, retention, and session cleanup.
pub mod scheduler;
/// Reading `ASSIMILATE_SECRET_KEY` and refusing one that is too weak.
pub mod secret_key;
/// Re-encrypting stored secrets when `ASSIMILATE_SECRET_KEY` is rotated.
pub mod secret_rotation;
/// The server's backup of itself and recovering from one.
pub mod server_backup;
/// Typed accessors for runtime-tunable `system_settings` values.
pub mod settings;
/// The frontend build and the documentation, served beside the API under the
/// same security headers.
pub mod site;
/// SSH key management, host key scanning, and key deployment.
pub mod ssh;
/// Ends backup runs that stay `started` although nothing will finish them.
pub mod stale_runs;
/// Test-only helpers shared across this crate's unit test modules.
#[cfg(test)]
pub(crate) mod test_support;
/// SSH reverse-tunnel management for agent connectivity.
pub mod tunnel;
/// Upgrading many agents to the version the server carries.
pub mod upgrade_rollout;
/// WebSocket handlers (agent, UI, SSH relay).
pub mod ws;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
};

pub use repo_lock::RepoLock;
use shared::types::DryRunFile;
use sqlx::PgPool;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    background_tasks::BackgroundTaskTracker,
    client_ip::ClientIpResolver,
    log_buffer::LogBuffer,
    notifications::NotificationService,
    pending::PendingRequests,
    rate_limit::{IpFailureLimiter, UserRateLimiter},
    repo_op_tracker::RepoOpTracker,
    tunnel::TunnelManager,
    ws::{completion_bus::CompletionBus, registry::AgentRegistry, ui_broadcast::UiBroadcast},
};

/// (`files`, `total_size`, `error_message`)
pub type PendingDryRuns = PendingRequests<(Vec<DryRunFile>, i64, Option<String>)>;

/// (`vms`, `error_message`): the domains an agent reported for a scan
/// request, or why the scan failed.
pub type PendingVmScans = PendingRequests<(Vec<shared::vm::DiscoveredVm>, Option<String>)>;

/// (`sources`, `error_message`, `failed_runtimes`): the database workloads an
/// agent found for a scan request, why the scan failed, and which runtimes it
/// could not search, empty when the failure names none.
pub type PendingDatabaseScans = PendingRequests<(
    Vec<shared::database::DiscoveredDatabaseSource>,
    Option<String>,
    Vec<shared::database::DatabaseRuntime>,
)>;

/// (`outcome`, `error_message`): what building a restored domain produced, or
/// why it could not be built.
pub type PendingVmBuilds = PendingRequests<(Option<shared::vm::VmBuildOutcome>, Option<String>)>;

/// What staging one domain right now did to it, sent back for a manual
/// snapshot request.
pub type PendingVmStages = PendingRequests<shared::vm::VmSnapshotOutcome>;

/// (`success`, `error_message`)
pub type PendingMigrations = PendingRequests<(bool, Option<String>)>;

/// (`success`, `deleted_count`, `error_message`)
pub type PendingDeletes = PendingRequests<(bool, u32, Option<String>)>;

/// One-shot channels for files read live on an agent, keyed by request ID.
pub type PendingLiveReads = PendingRequests<shared::live_file::LiveFile>;

/// Pending restore tests on an agent: what the test found, or why it could
/// not be carried out.
pub type PendingRestoreTests =
    PendingRequests<Result<shared::restore_test::RestoreTestReport, String>>;

/// What agents answered to the server's requests that they update themselves.
pub type PendingAgentUpdates = PendingRequests<upgrade_rollout::SelfUpdateReply>;

/// Empty `Pending*` one-shot-channel registry (`PendingDryRuns`,
/// `PendingMigrations`, `PendingDeletes`, ...).
#[must_use]
pub fn new_pending_map<T>() -> PendingRequests<T> {
    PendingRequests::default()
}

/// An in-flight repository import task with cancellation support.
#[derive(Clone)]
struct ImportTaskEntry {
    id: u64,
    cancel: CancellationToken,
}

/// Tracks running repository import tasks so they can be cancelled or checked
/// for staleness.
#[derive(Clone, Default)]
pub struct ImportTaskRegistry {
    tasks: Arc<Mutex<HashMap<i64, ImportTaskEntry>>>,
    next_id: Arc<AtomicU64>,
}

impl ImportTaskRegistry {
    /// Register a new import task for the given repo and return its ID and cancellation token.
    pub async fn start(&self, repo_id: i64) -> (u64, CancellationToken) {
        let id = self
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let cancel = CancellationToken::new();
        self.tasks.lock().await.insert(
            repo_id,
            ImportTaskEntry {
                id,
                cancel: cancel.clone(),
            },
        );
        (id, cancel)
    }

    /// Cancel the running import for `repo_id`, if any, and remove it.
    pub async fn cancel(&self, repo_id: i64) -> bool {
        let entry = self.tasks.lock().await.remove(&repo_id);
        if let Some(entry) = entry {
            entry.cancel.cancel();
            true
        } else {
            false
        }
    }

    /// Check whether the given `task_id` is still the current task for `repo_id`.
    pub async fn is_current(&self, repo_id: i64, task_id: u64) -> bool {
        self.tasks
            .lock()
            .await
            .get(&repo_id)
            .is_some_and(|entry| entry.id == task_id)
    }

    /// Whether an import or sync task is registered for `repo_id`.
    pub async fn is_running(&self, repo_id: i64) -> bool {
        self.tasks.lock().await.contains_key(&repo_id)
    }

    /// Remove the task if it is still the current one for this repo.
    pub async fn finish(&self, repo_id: i64, task_id: u64) {
        let mut tasks = self.tasks.lock().await;
        if tasks.get(&repo_id).is_some_and(|entry| entry.id == task_id) {
            tasks.remove(&repo_id);
        }
    }
}

/// Shared application state accessible from every handler.
#[derive(Clone)]
pub struct AppState {
    /// Database connection pool.
    pub pool: PgPool,
    /// Derived AES-256-GCM encryption key for passphrases.
    pub encryption_key: [u8; 32],
    /// The secret [`Self::encryption_key`] is derived from. Kept only for the
    /// recovery kit, which has to hold it.
    pub secret_key: secret_key::SecretKey,
    /// The backup of the server itself that may be running.
    pub server_backup: server_backup::RunSlot,
    /// The static keys agents' encrypted channel is pinned to, derived from
    /// the same secret as [`Self::encryption_key`] under its own label: the
    /// current one, and while the secret is being rotated, the previous one.
    pub channel_keys: Arc<shared::agent_channel::ChannelKeys>,
    /// Registry of connected WebSocket agents.
    pub registry: AgentRegistry,
    /// Broadcast channel for UI-facing WebSocket messages.
    pub ui_broadcast: UiBroadcast,
    /// Manages SSH reverse tunnels to agents.
    pub tunnel_manager: TunnelManager,
    /// In-memory ring buffer of recent log entries.
    pub log_buffer: LogBuffer,
    /// Notification dispatch service.
    pub notification_service: NotificationService,
    /// Broadcast channel for backup completion events.
    pub completion_bus: CompletionBus,
    /// Tracks active/queued repository operations.
    pub repo_op_tracker: RepoOpTracker,
    /// Tracks fire-and-forget background tasks not covered by other trackers
    /// (e.g. archive stat enrichment, post-backup sync/indexing).
    pub background_task_tracker: BackgroundTaskTracker,
    /// Per-repository mutex for serialising borg operations.
    pub repo_lock: RepoLock,
    /// Limits how many borg processes requests may have reading archives.
    pub archive_reads: archive_reads::ArchiveReads,
    /// Schedules whose current run has not yet attempted its first target, so
    /// the scheduler does not start them again in the meantime.
    pub in_flight_schedules: scheduler::InFlightSchedules,
    /// Tracks running repository import tasks.
    pub import_tasks: ImportTaskRegistry,
    /// One-shot channels for pending dry-run operations.
    pub pending_dryruns: PendingDryRuns,
    /// One-shot channels for pending virtual-machine scans.
    pub pending_vm_scans: PendingVmScans,
    /// One-shot channels for pending database scans.
    pub pending_database_scans: PendingDatabaseScans,
    /// One-shot channels for pending virtual-machine builds.
    pub pending_vm_builds: PendingVmBuilds,
    /// One-shot channels for pending virtual-machine stage requests.
    pub pending_vm_stages: PendingVmStages,
    /// One-shot channels for pending migration operations.
    pub pending_migrations: PendingMigrations,
    /// One-shot channels for pending delete operations.
    pub pending_deletes: PendingDeletes,
    /// One-shot channels for files being read live on an agent.
    pub pending_live_reads: PendingLiveReads,
    /// One-shot channels for restore tests under way on an agent.
    pub pending_restore_tests: PendingRestoreTests,
    /// Token that signals server shutdown.
    pub shutdown_token: CancellationToken,
    /// Resolves the real client IP behind proxies.
    pub client_ip_resolver: ClientIpResolver,
    /// The origins besides the server's own that may open the UI WebSocket,
    /// read once from `ASSIMILATE_ALLOWED_ORIGINS` at startup.
    pub ui_origins: ws::ui_origin::UiOriginPolicy,
    /// Collects fire-and-forget work spawned outside the request/response cycle -
    /// every `Borg` invocation's `GracefulChild` reaper (SIGKILL-escalation +
    /// break-lock), a `RepoOpGuard`'s deferred clear, and the server's long-lived
    /// background loops (scheduler, tunnel manager, interrupted-import resume) -
    /// so `main`'s shutdown can join them instead of abandoning them mid-work when
    /// the process exits.
    pub task_registry: shared::task_registry::TaskRegistry,

    /// Per-user rate limiter state.
    pub user_rate_limiter: UserRateLimiter,
    /// Failed agent authentications per client address, on both agent
    /// endpoints.
    pub agent_auth_failures: IpFailureLimiter,
    /// When each agent's refused SSH logins were last reported to the admin.
    pub refusal_reports: ws::ssh_relay::RefusalReports,
    /// Cached session idle timeout in minutes (default 480/8h).
    /// Read from `system_settings` on startup and refreshed when the admin updates it.
    pub session_idle_timeout_minutes: Arc<AtomicI64>,
    /// Reference-counts how many concurrently running targets rely on each
    /// power-managed host being up, so a host woken for one schedule isn't
    /// shut down out from under another schedule still using it.
    pub power_sessions: power::PowerSessionTracker,
    /// How this instance is deployed, parsed once at startup. Only changes
    /// what the UI offers; it never relaxes authentication.
    pub deployment_mode: shared::types::DeploymentMode,
    /// Whether session cookies carry `Secure` and responses send HSTS, read
    /// once from `ASSIMILATE_SECURE_COOKIES` at startup.
    pub cookie_security: cookies::CookieSecurity,
    /// Whether an offsite copy may go to a private address, read once from
    /// `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS` at startup.
    pub private_endpoints: private_endpoints::PrivateEndpoints,
    /// The `/metrics` endpoint's rendering cache and the scheduler heartbeat
    /// it reports.
    pub metrics: metrics::MetricsState,
    /// Agent deploys running on the server, and the last one of each agent.
    pub deploy_jobs: deploy_jobs::DeployJobs,
    /// One-shot channels for agents' answers to update requests.
    pub pending_agent_updates: PendingAgentUpdates,
    /// The agent upgrade rollout running on the server, or the last one.
    pub upgrade_rollouts: upgrade_rollout::UpgradeRollouts,
}

impl AppState {
    /// Reload the session idle timeout from the database.
    ///
    /// Called at startup and whenever the admin setting is updated.
    pub async fn reload_session_idle_timeout(&self) {
        match db::get_setting(&self.pool, "session_idle_timeout_minutes").await {
            Ok(Some(value)) => {
                if let Ok(minutes) = value.parse::<i64>() {
                    self.session_idle_timeout_minutes
                        .store(minutes, Ordering::Relaxed);
                }
            }
            Ok(None) => {
                // Setting not in DB yet - keep the default.
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to load session_idle_timeout_minutes");
            }
        }
    }
}
