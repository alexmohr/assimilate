// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicU64},
};

use shared::{
    borg::rollback::BorgDirs,
    protocol::AgentToServer,
    task_registry::TaskRegistry,
    types::{AgentConfig, BorgEncryption, RepoId},
};
use tokio::sync::{Mutex, Semaphore, mpsc};
use tracing::{info, warn};

use crate::{
    ServerEndpoint,
    backup::{BackupEngine, BackupTarget},
    borg::Borg,
    host_policy::{HostLimits, Refusals},
};

mod archive_items;
mod archives;
mod backup_handlers;
mod backup_task;
#[cfg(test)]
pub(crate) use backup_task::make_failed_report;
mod borg_check;
mod command;
mod database_restore;
mod databases;
mod dry_run;
mod extract_tally;
mod live_files;
mod maintenance;
mod mounts;
mod original_places;
mod queue;
mod repo_handlers;
mod restore_test;
mod staged_restore;
mod transport;
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(crate) use transport::setup_ssh_forward;
mod vms;
#[cfg(target_os = "linux")]
#[cfg(test)]
mod vms_helper_tests;
#[cfg(windows)]
#[cfg(test)]
mod windows_relay_tests;

pub use self::{
    command::{
        ExecutorCommand, LiveFileRequest, RestoreDatabaseRequest, ScanDatabasesRequest,
        UpdateAgentRequest,
    },
    transport::RepoTransport,
};
use self::{
    maintenance::MaintenanceKind,
    queue::{ActiveBackupTask, RepoOperationKey},
};

pub struct Executor {
    server: ServerEndpoint,
    repo_operation_queues: Arc<Mutex<HashMap<RepoOperationKey, Arc<Semaphore>>>>,
    active_backup_tasks: Arc<Mutex<HashMap<RepoId, Vec<ActiveBackupTask>>>>,
    next_task_id: AtomicU64,
    current_config: Arc<Mutex<Option<AgentConfig>>>,
    /// The server's limit for a database dump that sends nothing, in seconds.
    dump_stall_timeout_secs: Mutex<Option<u64>>,
    /// What the host's policy took out of the current config, and why.
    refusals: Arc<Mutex<Refusals>>,
    engine: Arc<BackupEngine>,
    /// Where every queued-operation task (and, transitively via `Borg`, each borg child's
    /// SIGKILL-escalation reaper) registers its `JoinHandle` so shutdown can join them
    /// instead of silently dropping whatever is still in flight when the process exits.
    task_registry: TaskRegistry,
    /// What the host's policy lets the server make the agent do.
    limits: Arc<HostLimits>,
    /// Where borg on this host remembers the repositories it has seen.
    borg_dirs: BorgDirs,
    /// Whether the agent is connected to the server, which the backup
    /// engine waits for before retrying a step the SSH relay failed.
    server_link: Option<crate::link::ServerLink>,
    /// The runs this process holds, which every `Hello` names.
    running_backups: crate::running::RunningBackups,
    /// The operator's virtual machine requests, run one after another off
    /// the command loop.
    vm_queue: vms::VmQueue,
    /// Where restore tests put their files.
    restore_tests: restore_test::TestPlaces,
    /// How the host's virtual machines are reached.
    vm_access: crate::vm_access::VmAccess,
    /// The archives mounted on this host.
    #[cfg(target_os = "linux")]
    mounted: mounts::MountState,
}

impl Executor {
    pub fn new(server: ServerEndpoint, task_registry: TaskRegistry) -> Self {
        Self {
            server,
            repo_operation_queues: Arc::new(Mutex::new(HashMap::new())),
            active_backup_tasks: Arc::new(Mutex::new(HashMap::new())),
            next_task_id: AtomicU64::new(0),
            current_config: Arc::new(Mutex::new(None)),
            dump_stall_timeout_secs: Mutex::default(),
            refusals: Arc::default(),
            engine: Arc::new(BackupEngine::new(task_registry.clone())),
            task_registry,
            limits: Arc::new(HostLimits::default()),
            server_link: None,
            running_backups: crate::running::RunningBackups::default(),
            borg_dirs: BorgDirs::from_env(|name| std::env::var_os(name)),
            vm_queue: vms::VmQueue::default(),
            restore_tests: restore_test::TestPlaces::default(),
            vm_access: crate::vm_access::VmAccess::default(),
            #[cfg(target_os = "linux")]
            mounted: mounts::MountState::default(),
        }
    }

    /// The runs this executor holds, for the connection to name in its
    /// `Hello`.
    #[must_use]
    pub fn running_backups(&self) -> crate::running::RunningBackups {
        self.running_backups.clone()
    }

    /// Lets a backup step the server's SSH relay failed wait, through
    /// `link`, for the agent to reconnect before it is tried again.
    #[must_use]
    pub fn with_server_link(mut self, link: crate::link::ServerLink) -> Self {
        self.server_link = Some(link);
        self.rebuild_engine();
        self
    }

    /// This executor, held to the host's policy.
    #[must_use]
    pub fn with_host_limits(mut self, limits: Arc<HostLimits>) -> Self {
        self.limits = limits;
        self.rebuild_engine();
        self
    }

    /// This executor, reaching the host's virtual machines through `access`.
    #[must_use]
    pub fn with_vm_access(mut self, access: crate::vm_access::VmAccess) -> Self {
        self.vm_access = access;
        self.rebuild_engine();
        self
    }

    /// Builds the backup engine anew from everything the executor was given,
    /// so setting one never drops another.
    fn rebuild_engine(&mut self) {
        let mut engine = BackupEngine::new(self.task_registry.clone())
            .with_host_limits(Arc::clone(&self.limits))
            .with_vm_access(self.vm_access.clone());
        if let Some(link) = self.server_link.clone() {
            engine = engine.with_server_link(link);
        }
        self.engine = Arc::new(engine);
    }

    /// Hands the server's build to the host's updater on a task of its own:
    /// fetching it takes a while, and nothing else should wait for it.
    fn update_agent(&self, request: UpdateAgentRequest, outbound_tx: &mpsc::Sender<AgentToServer>) {
        let UpdateAgentRequest {
            request_id,
            version,
        } = request;
        let (server_url, policy) = (self.server.url.clone(), self.limits.policy.clone());
        let outbound_tx = outbound_tx.clone();
        self.task_registry.register(tokio::spawn(async move {
            let reply = crate::self_update::handle_update_request(
                &server_url,
                policy,
                request_id,
                &version,
            )
            .await;
            send_outbound(&outbound_tx, reply).await;
        }));
    }

    pub async fn run(
        self,
        mut cmd_rx: mpsc::Receiver<ExecutorCommand>,
        outbound_tx: mpsc::Sender<AgentToServer>,
    ) {
        // A snapshot an earlier run of the agent left behind would otherwise
        // stay until removed by hand. Removed in the background: each one
        // may take a tool up to its time limit, and the agent must answer
        // the server meanwhile. A new run's snapshots are named apart, so
        // the two never touch the same one.
        #[cfg(target_os = "linux")]
        self.task_registry.register(tokio::spawn(async {
            crate::snapshot::remove_leftovers(
                &crate::snapshot::record_dir(),
                &crate::snapshot::Tools::from_env(),
            )
            .await;
        }));
        // Likewise for the files of a restore test, which are copies of what
        // was backed up.
        let restore_tests = self.restore_tests.clone();
        self.task_registry.register(tokio::spawn(async move {
            restore_tests.remove_leftovers().await;
        }));
        #[cfg(windows)]
        self.task_registry
            .register(tokio::spawn(crate::snapshot::remove_vss_leftovers()));
        // Ends with this function: there is nobody left to tell then.
        #[cfg(target_os = "linux")]
        let mut tending = tokio::task::JoinSet::new();
        #[cfg(target_os = "linux")]
        tending.spawn(self.tend_mounts(&outbound_tx));
        while let Some(cmd) = cmd_rx.recv().await {
            self.dispatch(cmd, &outbound_tx).await;
        }
        #[cfg(target_os = "linux")]
        self.stop_mounts();
    }

    /// Takes the server's `config`, less what the host's policy refuses.
    async fn update_config(&self, mut config: AgentConfig) {
        let refusals = self.limits.screen(&mut config);
        info!("Config updated: {} repos configured", config.repos.len());
        self.accept_rollbacks(&config).await;
        // The refusals go first: a request that finds the new config must
        // not miss why something is gone from it.
        *self.refusals.lock().await = refusals;
        *self.current_config.lock().await = Some(config);
    }

    /// Lets borg on this host open the repositories the server rolled back to
    /// undo deletes. Comes before the config is taken, so that no backup
    /// starts on a repository borg would still refuse.
    async fn accept_rollbacks(&self, config: &AgentConfig) {
        for repo in &config.repos {
            let Some(rollback) = &repo.rollback else {
                continue;
            };
            match self.borg_dirs.accept(rollback).await {
                Ok(true) => info!(
                    repo_id = repo.repo_id.0,
                    "the server undid deletes in this repository; borg accepts the earlier state"
                ),
                Ok(false) => {}
                Err(e) => warn!(
                    repo_id = repo.repo_id.0,
                    error = %e,
                    "borg may refuse this repository, which the server rolled back to undo deletes"
                ),
            }
        }
    }

    async fn limit_dumps(&self, stall_timeout_secs: Option<u64>) {
        *self.dump_stall_timeout_secs.lock().await = stall_timeout_secs;
    }

    async fn dispatch(&self, cmd: ExecutorCommand, outbound_tx: &mpsc::Sender<AgentToServer>) {
        match cmd {
            ExecutorCommand::UpdateConfig(config) => self.update_config(*config).await,
            ExecutorCommand::SetDumpStallTimeout(secs) => self.limit_dumps(secs).await,
            ExecutorCommand::RunNow {
                repo_id,
                schedule_id,
                run_id,
            } => {
                self.handle_run_now(repo_id, schedule_id, run_id, outbound_tx)
                    .await;
            }
            ExecutorCommand::ScanVms { request_id: id } => self.handle_scan_vms(id, outbound_tx),
            ExecutorCommand::ReadLiveFile(r) => self.handle_read_live_file(r, outbound_tx).await,
            ExecutorCommand::ScanDatabases(request) => {
                self.handle_scan_databases(request, outbound_tx).await;
            }
            ExecutorCommand::BuildVm {
                request_id,
                request,
            } => self.handle_build_vm(request_id, &request, outbound_tx),
            ExecutorCommand::StageVm { request_id, domain } => {
                self.handle_stage_vm(request_id, domain, outbound_tx);
            }
            ExecutorCommand::RunCheckNow { repo_id } => {
                self.handle_maintenance(MaintenanceKind::Check, repo_id, outbound_tx)
                    .await;
            }
            ExecutorCommand::RunVerifyNow { repo_id } => {
                self.handle_maintenance(MaintenanceKind::Verify, repo_id, outbound_tx)
                    .await;
            }
            ExecutorCommand::InitRepo {
                repo_path,
                ssh_user,
                ssh_host,
                ssh_port,
                passphrase,
                encryption,
            } => {
                self.handle_init_repo(
                    InitRepoParams {
                        repo_path: &repo_path,
                        ssh_user: &ssh_user,
                        ssh_host: &ssh_host,
                        ssh_port,
                        passphrase: &passphrase,
                        encryption,
                    },
                    outbound_tx,
                )
                .await;
            }
            ExecutorCommand::DryRun {
                repo_id,
                schedule_id,
                request_id,
            } => {
                self.handle_dry_run(repo_id, schedule_id, request_id, outbound_tx)
                    .await;
            }
            ExecutorCommand::RestoreFiles {
                repo_id,
                archive_name,
                paths,
                target_path,
                request_id,
            } => {
                self.handle_restore_files(
                    RestoreFilesParams {
                        repo_id,
                        archive_name,
                        paths,
                        target_path,
                        request_id,
                    },
                    outbound_tx,
                )
                .await;
            }
            ExecutorCommand::RestoreDatabase(req) => self.restore_database(req, outbound_tx).await,
            ExecutorCommand::DeleteArchives {
                repo_id,
                archive_names,
                request_id,
            } => {
                self.handle_delete_archives(repo_id, archive_names, request_id, outbound_tx)
                    .await;
            }
            ExecutorCommand::RestoreTest(r) => self.handle_restore_test(r, outbound_tx).await,
            ExecutorCommand::MountArchive(r) => mounts::mount(self, r, outbound_tx).await,
            ExecutorCommand::UnmountArchive(id) => mounts::unmount(self, id, outbound_tx).await,
            ExecutorCommand::CancelBackup { repo_id } => {
                self.handle_cancel_backup(repo_id, outbound_tx).await;
            }
            ExecutorCommand::CheckBorg => self.handle_check_borg(outbound_tx),
            ExecutorCommand::UpdateAgent(r) => self.update_agent(r, outbound_tx),
        }
    }
}

struct BackupTaskContext {
    hostname: String,
    server: ServerEndpoint,
    run_id: Option<String>,
}

struct InitRepoParams<'a> {
    repo_path: &'a str,
    ssh_user: &'a str,
    ssh_host: &'a str,
    ssh_port: u16,
    passphrase: &'a str,
    encryption: BorgEncryption,
}

struct RestoreFilesParams {
    repo_id: RepoId,
    archive_name: String,
    paths: Vec<String>,
    target_path: String,
    request_id: String,
}

struct FreeTaskContext<'a> {
    hostname: &'a str,
    server: &'a ServerEndpoint,
    outbound_tx: &'a mpsc::Sender<AgentToServer>,
}

/// What a queued request task owns until it runs: the endpoint it reaches the
/// server through, the channel it reports on, and a borg runner registered
/// with the executor's task registry.
struct OwnedTaskContext {
    hostname: String,
    server: ServerEndpoint,
    outbound_tx: mpsc::Sender<AgentToServer>,
    borg: Borg,
}

impl OwnedTaskContext {
    fn borrowed(&self) -> FreeTaskContext<'_> {
        FreeTaskContext {
            hostname: &self.hostname,
            server: &self.server,
            outbound_tx: &self.outbound_tx,
        }
    }
}

struct DryRunTaskParams {
    repo_id: RepoId,
    target: BackupTarget,
    backup_sources: Vec<String>,
    exclude_patterns: Vec<String>,
    include_patterns: Vec<String>,
    request_id: String,
}

struct RestoreTaskParams {
    /// Where the host lets files be restored.
    rules: crate::host_policy::RestoreRules,
    repo_id: RepoId,
    target: BackupTarget,
    archive_name: String,
    paths: Vec<String>,
    target_path: String,
    request_id: String,
}

/// Sends `msg` to the server. A closed channel only means the connection is
/// going away, so a failed send is not worth more than a debug line.
async fn send_outbound(outbound_tx: &mpsc::Sender<AgentToServer>, msg: AgentToServer) {
    if let Err(e) = outbound_tx.send(msg).await {
        tracing::debug!(error = %e, "outbound send failed");
    }
}

/// Reports that the operation behind `request_id` failed with `error`.
async fn send_operation_failed(
    outbound_tx: &mpsc::Sender<AgentToServer>,
    request_id: String,
    error: String,
) {
    send_outbound(
        outbound_tx,
        AgentToServer::OperationFailed { request_id, error },
    )
    .await;
}

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    reason = "test-only assertions on known fixtures"
)]
#[allow(
    clippy::disallowed_methods,
    reason = "tests use std::fs for simple synchronous setup/assertions"
)]
mod tests;
