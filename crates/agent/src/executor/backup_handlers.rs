// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::sync::Arc;

use shared::{borg::RepoHold, protocol::AgentToServer, types::RepoId};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use super::{
    ActiveBackupTask, BackupTaskContext, Executor, FreeTaskContext, RepoOperationKey,
    backup_task::{report_unknown_schedule, run_backup_task},
    maintenance::{MaintenanceKind, run_maintenance_task},
    queue::ConfigLookupError,
    send_outbound,
    transport::backup_target_from_repo,
};
use crate::backup::BackupTarget;

impl Executor {
    /// Adds what the server's repository config does not say to `target`.
    pub(super) async fn complete_target(&self, mut target: BackupTarget) -> BackupTarget {
        target.dump_stall_timeout_secs = *self.dump_stall_timeout_secs.lock().await;
        target
            .exclude_patterns
            .extend(crate::backup::never_backed_up(cfg!(windows)));
        #[cfg(target_os = "linux")]
        {
            target = self.leave_out_mounts(target);
        }
        target
    }

    pub(super) async fn handle_run_now(
        &self,
        repo_id: RepoId,
        schedule_id: Option<i64>,
        run_id: Option<String>,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let refusal = self
            .refusals
            .lock()
            .await
            .run(repo_id, schedule_id)
            .map(str::to_owned);
        if let Some(reason) = refusal {
            warn!(repo_id = ?repo_id, %reason, "the host's policy refuses a backup");
            let msg = AgentToServer::BackupRejected { repo_id, reason };
            send_outbound(outbound_tx, msg).await;
            return;
        }
        let config_guard = self.current_config.lock().await;
        let Some(config) = config_guard.as_ref() else {
            warn!(repo_id = ?repo_id, "no config available, rejecting backup");
            let msg = AgentToServer::BackupRejected {
                repo_id,
                reason: "agent has no config yet".to_owned(),
            };
            send_outbound(outbound_tx, msg).await;
            return;
        };

        let Some(repo) = config.repos.iter().find(|r| r.repo_id == repo_id) else {
            warn!(repo_id = ?repo_id, "repo not found in config, rejecting");
            let msg = AgentToServer::BackupRejected {
                repo_id,
                reason: "repo not found in agent config".to_owned(),
            };
            send_outbound(outbound_tx, msg).await;
            return;
        };

        if let Some(schedule_id) = schedule_id
            && !repo.schedules.iter().any(|s| s.id == schedule_id)
        {
            report_unknown_schedule(repo, schedule_id, run_id, outbound_tx).await;
            return;
        }

        let target = backup_target_from_repo(
            repo,
            &config.agent_hostname,
            schedule_id,
            &config.vm_snapshot,
            &config.database_backup,
        );
        let target = self.complete_target(target).await;
        let target = self.leave_out_restore_tests(target).await;
        let repo_key = RepoOperationKey::from_backup_target(&target);
        let hostname = config.agent_hostname.clone();
        drop(config_guard);

        let repo_queue = self.repo_operation_queue(&repo_key).await;
        let task_id = self.next_task_id();
        let engine = Arc::clone(&self.engine);
        let outbound = outbound_tx.clone();
        let server = self.server.clone();
        let active_backup_tasks = Arc::clone(&self.active_backup_tasks);
        let active_backup_tasks_for_spawn = Arc::clone(&active_backup_tasks);

        info!(repo_id = ?repo_id, repo = %repo_key.repo_url(), "queued borg backup");

        // Held while queued too: the server shows the run as pending then,
        // and as started once it runs.
        let hold = run_id
            .clone()
            .map(|run_id| self.running_backups.hold(run_id));
        let handle = tokio::spawn(async move {
            let Ok(permit) = repo_queue.acquire_owned().await else {
                error!(
                    repo_id = ?repo_id,
                    repo = %repo_key.repo_url(),
                    "failed to acquire repo queue"
                );
                return;
            };

            // A cancel aborts this task while borg may still be stopping: the borg keeps
            // the queue closed until it has exited, so the next operation never races
            // it for the repository lock.
            RepoHold::new(permit)
                .scope(Box::pin(run_backup_task(
                    repo_id,
                    target,
                    BackupTaskContext {
                        hostname,
                        server,
                        run_id,
                    },
                    &engine,
                    &outbound,
                )))
                .await;
            // Its result is queued; the run stays held until it is sent.
            if let Some(hold) = hold {
                hold.await_delivery();
            }
            Self::remove_backup_task(&active_backup_tasks_for_spawn, repo_id, task_id).await;
        });
        let abort_handle = handle.abort_handle();
        self.task_registry.register(handle);

        Self::push_backup_task(
            &active_backup_tasks,
            repo_id,
            ActiveBackupTask {
                task_id,
                abort_handle,
            },
        )
        .await;
    }

    pub(super) async fn handle_cancel_backup(
        &self,
        repo_id: RepoId,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let tasks = Self::take_backup_tasks(&self.active_backup_tasks, repo_id).await;
        let Some(tasks) = tasks else {
            // Nothing to abort: this process never got the run, or it was
            // handed to an instance that has since stopped. Saying so lets the
            // server settle the run, which otherwise waits on a cancellation
            // that can never arrive.
            warn!(repo_id = ?repo_id, "cancel requested but no active backup task found");
            send_outbound(outbound_tx, AgentToServer::BackupNotRunning { repo_id }).await;
            return;
        };

        let task_count = tasks.len();
        for task in tasks {
            task.abort_handle.abort();
        }

        info!(repo_id = ?repo_id, task_count, "backup cancelled");
        let msg = AgentToServer::BackupCancelled { repo_id };
        send_outbound(outbound_tx, msg).await;
    }

    pub(super) async fn handle_maintenance(
        &self,
        kind: MaintenanceKind,
        repo_id: RepoId,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let (target, hostname) = match self.configured_target(repo_id).await {
            Ok(found) => found,
            Err(ConfigLookupError::NoConfig) => {
                warn!(repo_id = ?repo_id, "no config available, rejecting {kind}");
                return;
            }
            Err(ConfigLookupError::UnknownRepo) => {
                warn!(repo_id = ?repo_id, "repo not found in config, rejecting {kind}");
                return;
            }
            Err(ConfigLookupError::Refused(refusal)) => {
                warn!(repo_id = ?repo_id, %refusal, "the host's policy refuses {kind}");
                return;
            }
        };
        let repo_key = RepoOperationKey::from_backup_target(&target);
        let engine = Arc::clone(&self.engine);
        let outbound = outbound_tx.clone();
        let server = self.server.clone();

        info!(repo_id = ?repo_id, repo = %repo_key.repo_url(), "queued borg {kind}");

        self.spawn_queued(repo_id, repo_key, async move {
            run_maintenance_task(
                kind,
                repo_id,
                &target,
                &engine,
                FreeTaskContext {
                    hostname: &hostname,
                    server: &server,
                    outbound_tx: &outbound,
                },
            )
            .await;
        })
        .await;
    }
}
