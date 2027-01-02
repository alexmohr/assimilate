// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Agent WebSocket endpoint: the upgrade handler and the routing of every
//! [`AgentToServer`] message to its handler.
//!
//! The handlers live in submodules by concern: [`connection`] (handshake,
//! reconnect catch-up), [`session`] (the socket loop and its write and
//! liveness timeouts), [`backup`] and [`completion`] (a backup
//! run from start to finished report), [`failure`] (classifying a failed run
//! and its catch-up), [`quota`] and [`notify`] (what a finished run triggers),
//! [`maintenance`] (check, verify and canary results), [`replies`] (answers
//! to the server's own requests) and [`run_event`] (timeline steps the agent
//! reports, such as filesystem snapshots).

use axum::{
    extract::{State, ws::WebSocketUpgrade},
    response::IntoResponse,
};
use shared::{protocol::AgentToServer, types::SystemEventType};
use sqlx::PgPool;

use self::{
    backup::{
        BackupStartedArgs, handle_backup_cancelled, handle_backup_not_running,
        handle_backup_rejected, handle_backup_started,
    },
    completion::handle_backup_completed,
    completion_budget::{Admission, CompletionBudget, CompletionKind},
    connection::handle_socket,
    host_policy::handle_host_policy,
    maintenance::{
        CanaryVerifiedArgs, CheckCompletedArgs, VerifyCompletedArgs, handle_canary_verified,
        handle_check_completed, handle_verify_completed,
    },
    replies::{
        answer_pending, handle_backup_log, handle_database_dump, handle_database_scan_result,
        handle_delete_archives_result, handle_dry_run_result, handle_live_file_read,
        handle_migrate_encryption_completed, handle_operation_failed, handle_restore_completed,
        handle_restore_test_completed, handle_unsupported_message, handle_update_staged,
        handle_vm_scan_result, handle_vm_stage_result,
    },
    run_event::{AgentRunEvent, record_agent_run_event},
};
use crate::{AppState, api::audit_trail::ClientIp, db};

mod agent_text;
mod backup;
mod close;
mod completion;
mod completion_budget;
mod connection;
mod enroll;
mod failure;
mod first_message;
mod host_policy;
#[cfg(test)]
mod incomplete_tests;
#[cfg(test)]
mod login_refused_tests;
mod maintenance;
mod notify;
pub(crate) use self::notify::spawn_notification_dispatch;
pub(crate) mod quota;
mod replies;
mod run_event;
mod session;

pub(in crate::ws) use backup::spawn_post_backup_indexing;
pub(crate) use connection::{AuthenticatedAgent, verify_agent_token};

/// WebSocket upgrade handler for agent connections.
///
/// Expects the encrypted channel's handshake, then a `Hello` message inside
/// it; authenticates the agent,
/// registers it in the agent registry, and starts the bidirectional message loop.
pub fn ws_handler(
    ws: WebSocketUpgrade,
    client: ClientIp,
    State(state): State<AppState>,
) -> impl std::future::Future<Output = impl IntoResponse> {
    let ws = crate::ws::channel::limit_frames(ws);
    std::future::ready(ws.on_upgrade(move |socket| handle_socket(socket, client, state)))
}

pub(crate) async fn validate_agent_repo(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    hostname: &str,
    msg_type: &str,
) -> bool {
    let Ok(has_access) = db::check_agent_repo_access(pool, agent_id, repo_id).await else {
        tracing::error!(
            hostname = %hostname,
            agent_id = agent_id,
            repo_id = repo_id,
            msg_type = %msg_type,
            "validate_agent_repo: DB error checking agent repo access"
        );
        return false;
    };
    if has_access {
        return true;
    }
    tracing::warn!(
        security = true,
        hostname = %hostname,
        agent_id = agent_id,
        repo_id = repo_id,
        msg_type = %msg_type,
        "agent tried to report on a repo it is not assigned to"
    );
    if let Err(e) = db::insert_system_event(
        pool,
        SystemEventType::SecurityViolation,
        Some(hostname),
        &format!(
            "Agent '{hostname}' (id={agent_id}) tried to report on repo {repo_id} without \
             assignment (msg={msg_type})"
        ),
    )
    .await
    {
        tracing::error!(error = %e, "failed to insert security_violation system event");
    }
    false
}

/// Handles one message from an agent outside a session, with a budget of
/// completions of its own.
#[cfg(test)]
async fn handle_agent_message(text: &str, hostname: &str, agent_id: i64, state: &AppState) {
    let mut completions = CompletionBudget::new();
    handle_session_message(text, hostname, agent_id, state, &mut completions).await;
}

/// Handles one message from an agent's session, charging any run completion
/// to the session's `completions` budget.
async fn handle_session_message(
    text: &str,
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    completions: &mut CompletionBudget,
) {
    // The dispatch future is large; boxing it keeps every caller's future small.
    Box::pin(handle_agent_message_impl(
        text,
        hostname,
        agent_id,
        state,
        completions,
    ))
    .await;
}

/// Dispatches a decoded [`AgentToServer`] message to its handler.
///
/// Every variant carrying real logic is delegated to its own `handle_*`
/// function below (each independently under the line-count limit); what
/// remains here is a flat, one-arm-per-variant routing table over the full
/// protocol enum. Splitting that table across multiple functions would not
/// remove any logic -- it would just force a reader chasing "what happens
/// for message X" to jump between several partial matches instead of
/// reading one.
#[allow(
    clippy::too_many_lines,
    reason = "flat 19-variant protocol dispatch table; every arm with real logic already \
              delegates to its own handle_* function, so splitting this further would fragment \
              routing logic across multiple partial matches without removing any code"
)]
async fn handle_agent_message_impl(
    text: &str,
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    completions: &mut CompletionBudget,
) {
    let msg = match serde_json::from_str::<AgentToServer>(text) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(hostname = %hostname, error = %e, "invalid message from agent");
            return;
        }
    };

    crate::repo_jobs::observe(&state.pool, agent_id, &msg).await;

    match msg {
        AgentToServer::Pong => {
            if let Err(e) = db::update_last_seen(&state.pool, agent_id).await {
                tracing::error!(
                    hostname = %hostname,
                    error = %e,
                    "failed to update last_seen_at"
                );
            }
        }
        AgentToServer::BackupStarted {
            repo_id,
            schedule_id,
            started_at,
            borg_command,
            run_id,
        } => {
            handle_backup_started(BackupStartedArgs {
                hostname,
                agent_id,
                state,
                repo_id,
                schedule_id,
                started_at,
                borg_command,
                run_id,
            })
            .await;
        }
        AgentToServer::BackupCompleted {
            report,
            warning_kind,
            only_canary_failed,
            incomplete,
        } => {
            if completions.admit(CompletionKind::Backup, agent_id, hostname) == Admission::Admitted
            {
                Box::pin(handle_backup_completed(
                    hostname,
                    agent_id,
                    state,
                    report,
                    shared::types::BackupWarningKind::from_wire(warning_kind, incomplete),
                    only_canary_failed,
                ))
                .await;
            }
        }
        AgentToServer::StatusUpdate { repo_id, status } => {
            tracing::info!(
                hostname = %hostname,
                repo_id = ?repo_id,
                status = ?status,
                "status update"
            );
            // Guard is applied for future-proofing even though StatusUpdate
            // is currently a no-op.
            let _ = validate_agent_repo(&state.pool, agent_id, repo_id.0, hostname, "StatusUpdate")
                .await;
        }
        AgentToServer::BackupRejected { repo_id, reason } => {
            if completions.admit(CompletionKind::Rejection, agent_id, hostname)
                == Admission::Admitted
            {
                handle_backup_rejected(hostname, agent_id, state, repo_id, &reason).await;
            }
        }
        AgentToServer::CheckCompleted {
            repo_id,
            success,
            duration_secs,
            error_message,
        } => {
            if completions.admit(CompletionKind::Check, agent_id, hostname) == Admission::Admitted {
                handle_check_completed(CheckCompletedArgs {
                    hostname,
                    agent_id,
                    state,
                    repo_id,
                    success,
                    duration_secs,
                    error_message,
                })
                .await;
            }
        }
        AgentToServer::VerifyCompleted {
            repo_id,
            success,
            duration_secs,
            error_message,
            files_verified,
        } => {
            if completions.admit(CompletionKind::Verify, agent_id, hostname) == Admission::Admitted
            {
                handle_verify_completed(VerifyCompletedArgs {
                    hostname,
                    agent_id,
                    state,
                    repo_id,
                    success,
                    duration_secs,
                    error_message,
                    files_verified,
                })
                .await;
            }
        }
        AgentToServer::CanaryVerified {
            repo_id,
            success,
            nonce,
            archive_name,
            error_message,
            run_id,
        } => {
            if completions.admit(CompletionKind::Canary, agent_id, hostname) == Admission::Admitted
            {
                handle_canary_verified(CanaryVerifiedArgs {
                    hostname,
                    agent_id,
                    state,
                    repo_id,
                    success,
                    nonce,
                    archive_name,
                    error_message,
                    run_id,
                })
                .await;
            }
        }
        AgentToServer::BackupLog {
            repo_id,
            schedule_id,
            line,
        } => {
            handle_backup_log(hostname, agent_id, state, repo_id, schedule_id, line).await;
        }
        AgentToServer::DatabaseDump {
            repo_id,
            schedule_id,
            dump,
        } => {
            handle_database_dump(hostname, agent_id, state, repo_id, schedule_id, dump).await;
        }
        AgentToServer::DatabaseScanResult {
            request_id,
            sources,
            error,
            failed_runtimes,
        } => {
            handle_database_scan_result(
                hostname,
                agent_id,
                state,
                request_id,
                (sources, error),
                &failed_runtimes,
            )
            .await;
        }
        AgentToServer::VmScanResult {
            request_id,
            vms,
            error,
        } => {
            handle_vm_scan_result(hostname, agent_id, state, request_id, vms, error).await;
        }
        AgentToServer::RunEvent {
            run_id,
            repo_id,
            event_type,
            message,
        } => {
            record_agent_run_event(
                state,
                agent_id,
                hostname,
                AgentRunEvent {
                    run_id,
                    repo_id: repo_id.0,
                    event_type,
                    message,
                },
            )
            .await;
        }
        AgentToServer::VmSnapshotReport {
            schedule_id,
            outcomes,
        } => {
            let domains = outcomes.len();
            tracing::info!(
                hostname = %hostname,
                schedule_id = ?schedule_id,
                domains,
                "agent staged virtual machines"
            );
            if let Err(e) = db::vms::record_outcomes(&state.pool, agent_id, &outcomes).await {
                tracing::error!(
                    hostname = %hostname,
                    error = %e,
                    "failed to record virtual machine snapshot outcomes"
                );
            }
        }
        AgentToServer::VmBuildResult {
            request_id,
            outcome,
            error,
        } => {
            if let Some(reason) = error.as_deref() {
                let logged_error = agent_text::Logged(reason);
                tracing::warn!(
                    hostname = %hostname,
                    error = %logged_error,
                    "virtual machine build failed on the agent"
                );
            }
            answer_pending(
                &state.pending_vm_builds,
                &request_id,
                agent_id,
                hostname,
                (outcome, error),
            )
            .await;
        }
        AgentToServer::VmStageResult {
            request_id,
            outcome,
        } => {
            handle_vm_stage_result(hostname, agent_id, state, request_id, outcome).await;
        }
        AgentToServer::BorgStatus { status } => {
            state.registry.set_borg(agent_id, Some(status)).await;
            state
                .ui_broadcast
                .send(shared::protocol::ServerToUi::DataChanged);
        }
        AgentToServer::Borg2Status { status } => {
            state.registry.set_borg_2(agent_id, status).await;
            state
                .ui_broadcast
                .send(shared::protocol::ServerToUi::DataChanged);
            // It may have been sent its config without the repositories that
            // need borg 2.
            crate::config_assembler::push_config_to_agent(state, agent_id).await;
        }
        AgentToServer::HostPolicy { report } => {
            handle_host_policy(hostname, agent_id, state, report).await;
        }
        AgentToServer::UpdateStaged {
            request_id,
            version,
        } => {
            handle_update_staged(hostname, agent_id, state, request_id, version).await;
        }
        AgentToServer::Hello { .. } => {
            tracing::warn!(hostname = %hostname, "unexpected Hello after handshake");
        }
        AgentToServer::Enroll { .. } => {
            tracing::warn!(hostname = %hostname, "unexpected Enroll after handshake");
        }
        AgentToServer::RestartFailed { error_message } => {
            let logged_error = agent_text::Logged(&error_message);
            tracing::error!(
                hostname = %hostname,
                error = %logged_error,
                "agent restart failed"
            );
        }
        AgentToServer::InitRepoCompleted {
            repo_path,
            success,
            error_message,
        } => {
            // The agent reports the path; Debug escapes any control
            // characters in it so it cannot forge log lines.
            tracing::info!(
                hostname = %hostname,
                repo_path = ?repo_path,
                success,
                error_message = ?error_message,
                "init repo completed"
            );
        }
        AgentToServer::SearchResult { .. }
        | AgentToServer::ExportReady { .. }
        | AgentToServer::KeyExportResult { .. }
        | AgentToServer::KeyImportResult { .. }
        | AgentToServer::PassphraseChanged { .. }
        | AgentToServer::OperationProgress { .. } => {
            tracing::warn!(hostname = %hostname, "unexpected agent response");
        }
        AgentToServer::RestoreCompleted {
            request_id,
            success,
            files_restored,
            error_message,
        } => {
            handle_restore_completed(
                hostname,
                agent_id,
                state,
                request_id,
                success,
                files_restored,
                error_message,
            )
            .await;
        }
        AgentToServer::MigrateEncryptionCompleted {
            request_id,
            success,
            error_message,
        } => {
            handle_migrate_encryption_completed(
                hostname,
                agent_id,
                state,
                request_id,
                success,
                error_message,
            )
            .await;
        }
        AgentToServer::DryRunResult {
            request_id,
            files,
            total_size,
            error_message,
        } => {
            handle_dry_run_result(
                hostname,
                agent_id,
                state,
                request_id,
                files,
                total_size,
                error_message,
            )
            .await;
        }
        AgentToServer::OperationFailed { request_id, error } => {
            handle_operation_failed(hostname, agent_id, state, request_id, error).await;
        }
        AgentToServer::RestoreTestCompleted { request_id, report } => {
            handle_restore_test_completed(hostname, agent_id, state, request_id, report).await;
        }
        AgentToServer::LiveFileRead { request_id, file } => {
            handle_live_file_read(hostname, agent_id, state, request_id, file).await;
        }
        AgentToServer::ArchiveMounted {
            request_id,
            mount_point,
        } => crate::mounts::mounted(state, agent_id, request_id, mount_point).await,
        AgentToServer::ArchiveUnmounted { request_id, reason } => {
            crate::mounts::unmounted(state, agent_id, &request_id, reason).await;
        }
        AgentToServer::ActiveMounts { mounts } => {
            crate::mounts::reconcile(state, agent_id, hostname, mounts).await;
        }
        AgentToServer::UnsupportedMessage {
            request_id,
            message_type,
        } => {
            handle_unsupported_message(hostname, agent_id, state, request_id, message_type).await;
        }
        AgentToServer::DeleteArchivesResult {
            request_id,
            success,
            deleted_count,
            error_message,
        } => {
            handle_delete_archives_result(
                hostname,
                agent_id,
                state,
                request_id,
                success,
                deleted_count,
                error_message,
            )
            .await;
        }
        AgentToServer::BackupCancelled { repo_id } => {
            if completions.admit(CompletionKind::Cancellation, agent_id, hostname)
                == Admission::Admitted
            {
                handle_backup_cancelled(hostname, agent_id, state, repo_id).await;
            }
        }
        AgentToServer::BackupNotRunning { repo_id } => {
            handle_backup_not_running(hostname, agent_id, state, repo_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use axum::extract::ws::{CloseFrame, Message};
    use futures_util::{Sink, SinkExt, Stream, StreamExt};
    use shared::{
        crypto::{derive_key, encrypt_passphrase},
        protocol::{AgentToServer, ServerToAgent, ServerToUi},
        time::Timestamp,
        types::{
            AcknowledgedFilter, AgentId, BackupReport, BackupStatus, QuotaAction, RepoId, ReportId,
            RunEventTarget, RunEventType, ScheduleType,
        },
    };
    use sqlx::PgPool;
    use tokio::{sync::mpsc, time::timeout};
    use tokio_util::sync::CancellationToken;

    use super::{
        ClientIp,
        backup::spawn_post_backup_indexing,
        close::send_close,
        connection::{
            ping_loop, record_agent_seen, reenable_system_disabled_schedules_on_reconnect,
            send_reconnect_catchup, send_ws_message, serve_agent, spawn_restore_catchup,
        },
        failure::{
            classify_failed_backup, clear_repo_catch_up_on_success, mark_repo_catch_up_pending,
            settle_dependency_catch_up,
        },
        first_message::HelloFields,
        notify::warning_event_type,
        quota::{
            check_repo_quota_after_backup, check_server_quota_after_backup, quota_event_type,
            quota_status_label,
        },
        replies::{FailedRequest, fail_restore},
        run_event::MAX_AGENT_RUN_EVENT_MESSAGE,
        *,
    };
    mod abandoned_runs;
    mod awaited_results;
    mod mounts;
    mod open_checks;
    mod queued_runs;
    mod shared_repo;

    use queued_runs::{connect, has_backup, is_backup, next_backup, run_to_its_end};

    use crate::{
        catch_up,
        notifications::EventType,
        ws::{post_backup_sync, pre_auth::AUTH_FAILURES_PER_WINDOW, registry::AwaitedResult},
    };

    #[tokio::test]
    async fn ping_loop_exits_promptly_when_shutdown_token_cancelled() {
        let (tx, mut rx) = mpsc::channel::<ServerToAgent>(4);
        let token = CancellationToken::new();

        let handle = tokio::spawn(ping_loop(tx, token.clone()));
        token.cancel();

        let result = timeout(Duration::from_secs(5), handle).await;
        assert!(
            result.is_ok(),
            "ping_loop did not exit within 5s after shutdown_token cancellation"
        );
        assert!(rx.try_recv().is_err(), "no ping should have been sent");
    }

    /// The other way out: the connection's writer is gone. e2e only reaches it
    /// when an agent disconnects between two pings, which made the line's
    /// coverage depend on teardown timing (#353).
    #[tokio::test]
    async fn ping_loop_exits_once_the_connection_is_gone() {
        let (tx, rx) = mpsc::channel::<ServerToAgent>(4);
        drop(rx);

        let result = timeout(
            Duration::from_secs(5),
            ping_loop(tx, CancellationToken::new()),
        )
        .await;

        assert!(
            result.is_ok(),
            "ping_loop kept running after its receiver was dropped"
        );
    }

    #[test]
    fn quota_status_label_covers_every_status() {
        assert_eq!(quota_status_label(db::quota::QuotaStatus::Ok), "ok");
        assert_eq!(
            quota_status_label(db::quota::QuotaStatus::Warning),
            "warning"
        );
        assert_eq!(
            quota_status_label(db::quota::QuotaStatus::Critical),
            "critical"
        );
    }

    #[test]
    fn warning_event_type_sets_file_changes_apart() {
        assert!(matches!(
            warning_event_type(shared::types::BackupWarningKind::General),
            EventType::BackupWarning
        ));
        assert!(matches!(
            warning_event_type(shared::types::BackupWarningKind::FileChanged),
            EventType::BackupFileChanged
        ));
        assert!(matches!(
            warning_event_type(shared::types::BackupWarningKind::SourceUnreadable),
            EventType::BackupIncomplete
        ));
    }

    #[test]
    fn quota_event_type_covers_every_status() {
        assert!(matches!(
            quota_event_type(db::quota::QuotaStatus::Ok),
            EventType::BackupSuccess
        ));
        assert!(matches!(
            quota_event_type(db::quota::QuotaStatus::Warning),
            EventType::BackupWarning
        ));
        assert!(matches!(
            quota_event_type(db::quota::QuotaStatus::Critical),
            EventType::BackupFailed
        ));
    }

    static TEST_BORG_BINARY_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(super) fn build_test_state(pool: PgPool) -> AppState {
        crate::test_support::build_test_state(pool, b"handler-test-secret-key")
    }

    async fn write_fake_borg_binary() -> PathBuf {
        let counter = TEST_BORG_BINARY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "borg-fake-handler-{pid}-{counter}",
            pid = std::process::id()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create fake borg dir");

        let binary = dir.join("borg");
        let script = r#"#!/usr/bin/env bash
set -eu

for arg in "$@"; do
  case "$arg" in
    --json-lines)
      cat <<'JSON'
{
  "type": "file",
  "path": "dir/file.txt",
  "size": 123,
  "mtime": "2026-06-05T12:00:00",
  "mode": "100644"
}
JSON
      exit 0
      ;;
    --glob-archives)
      cat <<'JSON'
{
  "archives": [
    {
      "name": "archive-1",
      "hostname": "agent-1",
      "start": "2026-06-05T12:00:00+00:00",
      "end": "2026-06-05T12:05:00+00:00",
      "duration": 5.0,
      "stats": {
        "original_size": 1000,
        "compressed_size": 500,
        "deduplicated_size": 250,
        "nfiles": 3
      }
    }
  ]
}
JSON
      exit 0
      ;;
  esac
done

if [ "${1:-}" = "info" ]; then
  cat <<'JSON'
{
  "cache": {
    "stats": {
      "total_size": 1000,
      "total_csize": 500,
      "unique_csize": 250,
      "total_chunks": 10,
      "total_unique_chunks": 5
    }
  },
  "encryption": {
    "mode": "repokey"
  }
}
JSON
  exit 0
fi

if [ "${1:-}" = "list" ]; then
  cat <<'JSON'
{
  "archives": [
    {
      "name": "archive-1",
      "hostname": "agent-1",
      "start": "2026-06-05T12:00:00+00:00",
      "end": "2026-06-05T12:05:00+00:00"
    }
  ]
}
JSON
  exit 0
fi

exit 0
"#;

        tokio::fs::write(&binary, script)
            .await
            .expect("write fake borg binary");
        let mut permissions = tokio::fs::metadata(&binary)
            .await
            .expect("read fake borg metadata")
            .permissions();
        permissions.set_mode(0o755);
        tokio::fs::set_permissions(&binary, permissions)
            .await
            .expect("mark fake borg executable");
        binary
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_completed_queues_archive_indexing(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "agent-1", None, "token-hash", None, None)
            .await
            .expect("insert agent");
        let repo = insert_test_repo(
            &pool,
            "handler-repo",
            "/backups/handler",
            "backup",
            "storage.local",
        )
        .await;

        // Link agent to repo via a schedule so the validate_agent_repo guard passes
        let _schedule = add_schedule(
            &pool,
            repo.id,
            agent.id,
            ScheduleType::Backup,
            "test-schedule",
        )
        .await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let borg_binary = write_fake_borg_binary().await;
        let _borg_guard = crate::borg::override_binary_for_tests(borg_binary);
        let state = build_test_state(pool.clone());

        let started_at = Timestamp::utc(2026, 6, 5, 12, 0, 0).expect("valid timestamp");
        let report = BackupReport {
            id: ReportId(1),
            agent_id: AgentId(agent.id),
            repo_id: RepoId(repo.id),
            schedule_id: None,
            started_at,
            finished_at: started_at.checked_add(shared::time::minutes(5)).unwrap(),
            status: BackupStatus::Success,
            original_size: 1_000,
            compressed_size: 500,
            deduplicated_size: 250,
            repo_unique_csize: 250,
            files_processed: 3,
            duration_secs: 300,
            error_message: None,
            warnings: vec![],
            borg_version: Some("1.0.0".to_string()),
            archive_name: Some("archive-2".to_string()),
            borg_command: Some("borg create".to_string()),
            run_id: None,
            failed_command_source: None,
        };
        expect_backup(&pool, agent.id, repo.id).await;
        let msg = serde_json::to_string(&AgentToServer::BackupCompleted {
            report,
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        })
        .expect("serialize message");

        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;

        // Indexing runs as a tracked background task: the post-backup task
        // claims its guard before `handle_agent_message` returns, and the
        // indexing job it spawns claims its own before that task ends. Once
        // the tracker is idle the job has therefore finished, so one read of
        // the status is enough. Polling instead made whether the loop's sleep
        // ran depend on timing, which the coverage-diff check reports as lost
        // coverage on unrelated PRs.
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
        let archive_2 = crate::archive_index::get_index_status(&pool, repo.id, "archive-2")
            .await
            .expect("archive-2 status query");
        assert_eq!(archive_2, Some(shared::types::IndexStatus::Done));
    }

    /// Create a test agent+repo+schedule triple linked via `schedule_targets`.
    /// Returns (agent, repo, schedule).
    async fn create_agent_repo_schedule(
        pool: &PgPool,
    ) -> (
        crate::db::AgentRow,
        crate::db::RepoRow,
        crate::db::ScheduleRow,
    ) {
        let agent = crate::db::insert_agent(pool, "test-handler-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let repo = insert_test_repo(
            pool,
            "handler-test-repo",
            "/backups/handler-test",
            "user",
            "host.local",
        )
        .await;
        let schedule = add_schedule(
            pool,
            repo.id,
            agent.id,
            ScheduleType::Backup,
            "test-schedule",
        )
        .await;
        (agent, repo, schedule)
    }

    /// A schedule named `name` on `repo_id` that keeps going past a failed
    /// target (`OnFailure::Continue`), targeting `flaky_id` then `broken_id`.
    async fn add_two_target_schedule(
        pool: &PgPool,
        repo_id: i64,
        name: &str,
        flaky_id: i64,
        broken_id: i64,
    ) -> crate::db::ScheduleRow {
        let schedule = crate::db::insert_schedule(
            pool,
            repo_id,
            &crate::db::ScheduleParams {
                on_failure: shared::types::OnFailure::Continue,
                ..crate::db::ScheduleParams::for_test(name, "0 3 * * *")
            },
            None,
        )
        .await
        .expect("insert schedule");
        crate::db::insert_schedule_targets(pool, schedule.id, &[(flaky_id, 0), (broken_id, 1)])
            .await
            .expect("insert schedule targets");
        schedule
    }

    /// An agent backing up to a repository whose own quota blocks backups past
    /// 100 bytes (warning at 50), through one schedule.
    async fn repo_quota_fixture(
        pool: &PgPool,
    ) -> (
        crate::db::AgentRow,
        crate::db::RepoRow,
        crate::db::ScheduleRow,
    ) {
        let agent = crate::db::insert_agent(pool, "agent-1", None, "token-hash", None, None)
            .await
            .expect("insert agent");
        let repo = insert_test_repo(
            pool,
            "quota-repo",
            "/backups/quota",
            "backup",
            "storage.local",
        )
        .await;
        let schedule = add_schedule(
            pool,
            repo.id,
            agent.id,
            ScheduleType::Backup,
            "quota-schedule",
        )
        .await;
        db::quota::upsert_quota(
            pool,
            repo.id,
            Some(50),
            Some(100),
            QuotaAction::NotifyOnly,
            QuotaAction::BlockBackups,
            true,
        )
        .await
        .expect("upsert quota");
        (agent, repo, schedule)
    }

    /// An agent and two repositories on the same storage host, `shared.local`.
    async fn shared_host_fixture(
        pool: &PgPool,
    ) -> (crate::db::AgentRow, crate::db::RepoRow, crate::db::RepoRow) {
        let agent = crate::db::insert_agent(pool, "agent-1", None, "token-hash", None, None)
            .await
            .expect("insert agent");
        let repo_a = insert_test_repo(
            pool,
            "shared-repo-a",
            "/backups/shared-a",
            "backup",
            "shared.local",
        )
        .await;
        let repo_b = insert_test_repo(
            pool,
            "shared-repo-b",
            "/backups/shared-b",
            "backup",
            "shared.local",
        )
        .await;
        (agent, repo_a, repo_b)
    }

    /// A quota on `shared.local` as a whole that blocks backups past 100 bytes
    /// (warning at 50).
    async fn upsert_shared_host_quota(pool: &PgPool) {
        db::server_quota::upsert_server_quota(
            pool,
            "shared.local",
            Some(50),
            Some(100),
            QuotaAction::NotifyOnly,
            QuotaAction::BlockBackups,
            true,
        )
        .await
        .expect("upsert server quota");
    }

    /// Hands `agent`'s completion message `msg` to the handler and checks it
    /// disabled the schedule `schedule_id`.
    async fn assert_completion_disables_schedule(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
        msg: &str,
        schedule_id: i64,
    ) {
        let state = build_test_state(pool.clone());
        handle_agent_message(msg, &agent.hostname, agent.id, &state).await;

        let updated = crate::db::get_schedule_by_id(pool, schedule_id)
            .await
            .expect("get schedule");
        assert!(!updated.enabled);

        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
    }

    /// Waits for the sync a finished run started, then checks it went both
    /// ways (the archive borg lists imported, the pruned one dropped) and was
    /// recorded. Returns the repository as the sync left it.
    async fn assert_synced_both_ways(
        pool: &PgPool,
        state: &AppState,
        repo_id: i64,
    ) -> crate::db::RepoWithStatsRow {
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
        assert_eq!(
            known_archives(pool, repo_id).await,
            vec!["archive-1".to_owned()],
            "the sync must import the archive borg lists and drop the one it no longer does"
        );
        let repo_after = crate::db::get_repo_with_stats(pool, repo_id)
            .await
            .expect("load repo");
        assert!(
            repo_after.last_synced_at.is_some(),
            "the sync must be recorded"
        );
        assert!(
            !repo_after.importing,
            "importing must be cleared afterwards"
        );
        repo_after
    }

    /// The security-violation events logged so far (out of the latest ten
    /// system events).
    async fn security_violations(pool: &PgPool) -> Vec<crate::db::SystemEventRow> {
        crate::db::get_system_events(
            pool,
            10,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .expect("get system events")
        .into_iter()
        .filter(|e| e.event_type == SystemEventType::SecurityViolation)
        .collect()
    }

    /// Inserts a repository named `name` at `repo_path` on `ssh_user@ssh_host`,
    /// with the passphrase every handler test encrypts the same way.
    async fn insert_test_repo(
        pool: &PgPool,
        name: &str,
        repo_path: &str,
        ssh_user: &str,
        ssh_host: &str,
    ) -> crate::db::RepoRow {
        let passphrase_encrypted = encrypt_passphrase(
            "test-passphrase",
            &derive_key(b"handler-test-secret-key").unwrap(),
        )
        .expect("encrypt passphrase");
        crate::db::insert_repo(
            pool,
            &crate::db::InsertRepoParams {
                name,
                repo_path,
                ssh_user,
                ssh_host,
                ssh_port: 22,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .expect("insert repo")
    }

    /// Adds a schedule of `schedule_type` named `name` for `repo_id`, with
    /// `agent_id` as its only target.
    async fn add_schedule(
        pool: &PgPool,
        repo_id: i64,
        agent_id: i64,
        schedule_type: shared::types::ScheduleType,
        name: &str,
    ) -> crate::db::ScheduleRow {
        let schedule = crate::db::insert_schedule(
            pool,
            repo_id,
            &crate::db::ScheduleParams {
                schedule_type,
                ..crate::db::ScheduleParams::for_test(name, "0 3 * * *")
            },
            None,
        )
        .await
        .expect("insert schedule");
        crate::db::insert_schedule_targets(pool, schedule.id, &[(agent_id, 0)])
            .await
            .expect("insert schedule target");
        schedule
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn validate_agent_repo_rejects_rogue_agent(pool: PgPool) {
        let (assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-agent", None, "rogue-hash", None, None)
                .await
                .expect("insert rogue agent");

        // Assigned agent passes
        assert!(
            validate_agent_repo(
                &pool,
                assigned_agent.id,
                assigned_repo.id,
                &assigned_agent.hostname,
                "Test",
            )
            .await
        );

        // Rogue agent is rejected
        assert!(
            !validate_agent_repo(
                &pool,
                rogue_agent.id,
                assigned_repo.id,
                &rogue_agent.hostname,
                "BackupStarted",
            )
            .await
        );

        // A security_violation event was logged
        let security_events = security_violations(&pool).await;
        assert_eq!(security_events.len(), 1);
        assert!(
            security_events
                .first()
                .unwrap()
                .message
                .contains("rogue-agent")
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_backup_started_rejects_rogue_agent(pool: PgPool) {
        let (_assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-backup-agent", None, "hash", None, None)
                .await
                .expect("insert rogue agent");

        let state = build_test_state(pool.clone());

        let msg = serde_json::to_string(&AgentToServer::BackupStarted {
            repo_id: RepoId(assigned_repo.id),
            schedule_id: None,
            started_at: Timestamp::now(),
            borg_command: Some("borg create --compression lz4 ::archive-name".into()),
            run_id: None,
        })
        .expect("serialize");

        handle_agent_message(&msg, &rogue_agent.hostname, rogue_agent.id, &state).await;

        // Verify no backup_report was created for the rogue agent
        let reports = sqlx::query_scalar!(
            "SELECT COUNT(*) FROM backup_reports WHERE agent_id = $1",
            rogue_agent.id,
        )
        .fetch_one(&pool)
        .await
        .expect("query reports");
        assert_eq!(reports.unwrap_or(0), 0);
    }

    /// A manual snapshot's result is recorded into `agent_vms` and handed to
    /// whoever is waiting on the request, the same way a scheduled backup's
    /// `VmSnapshotReport` is recorded - but resolving the one-shot besides,
    /// since a manual snapshot has a caller actually waiting on the answer.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_vm_stage_result_records_and_resolves(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-stage-test-host", None, "hash", None, None)
            .await
            .expect("insert agent");

        let state = build_test_state(pool.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_stages
            .insert("req-stage-test".to_owned(), agent.id, tx)
            .await;

        let msg = serde_json::to_string(&AgentToServer::VmStageResult {
            request_id: Some("req-stage-test".into()),
            outcome: shared::vm::VmSnapshotOutcome {
                name: "web01".into(),
                action: shared::vm::VmRunAction::Increment,
                mode: shared::vm::VmSnapshotMode::Incremental,
                staged_bytes: 4096,
                chain_length: 2,
                error: None,
            },
        })
        .expect("serialize");

        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;

        let outcome = rx.await.expect("the waiter is resolved");
        assert_eq!(outcome.name, "web01");
        assert_eq!(outcome.staged_bytes, 4096);

        let row = sqlx::query!(
            "SELECT staged_bytes, chain_length FROM agent_vms WHERE agent_id = $1 AND name = $2",
            agent.id,
            "web01",
        )
        .fetch_one(&pool)
        .await
        .expect("outcome recorded");
        assert_eq!(row.staged_bytes, 4096);
        assert_eq!(row.chain_length, 2);
    }

    /// An answer carrying another agent's request id - a result or an
    /// `OperationFailed` - must not resolve that agent's pending request,
    /// and must leave it pending for the agent it was sent to.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_ignores_answers_from_another_agent(pool: PgPool) {
        let target = crate::db::insert_agent(&pool, "answer-target-host", None, "hash", None, None)
            .await
            .expect("insert target agent");
        let other = crate::db::insert_agent(&pool, "answer-other-host", None, "hash", None, None)
            .await
            .expect("insert other agent");

        let state = build_test_state(pool);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        state
            .pending_dryruns
            .insert("req-dry-run".to_owned(), target.id, tx)
            .await;

        let forged_result = serde_json::to_string(&AgentToServer::DryRunResult {
            request_id: "req-dry-run".into(),
            files: Vec::new(),
            total_size: 1,
            error_message: None,
        })
        .expect("serialize");
        handle_agent_message(&forged_result, &other.hostname, other.id, &state).await;
        let forged_failure = serde_json::to_string(&AgentToServer::OperationFailed {
            request_id: "req-dry-run".into(),
            error: "forged".into(),
        })
        .expect("serialize");
        handle_agent_message(&forged_failure, &other.hostname, other.id, &state).await;
        assert!(
            rx.try_recv().is_err(),
            "another agent's answers must not resolve the request"
        );

        let genuine = serde_json::to_string(&AgentToServer::DryRunResult {
            request_id: "req-dry-run".into(),
            files: Vec::new(),
            total_size: 42,
            error_message: None,
        })
        .expect("serialize");
        handle_agent_message(&genuine, &target.hostname, target.id, &state).await;
        let (_, total_size, error) = rx.await.expect("the target agent resolves the request");
        assert_eq!(total_size, 42);
        assert_eq!(error, None);
    }

    /// A database scan result is recorded and handed to whoever asked; an
    /// agent too old to scan fails the request at once instead of letting it
    /// time out; and a failed scan records nothing.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_answers_database_scans(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "db-scan-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let source = shared::database::DiscoveredDatabaseSource {
            id: shared::database::DatabaseSourceId {
                runtime: shared::database::DatabaseRuntime::Kubernetes,
                namespace: "apps".to_owned(),
                name: "pg".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::CnpgCluster,
            engine: shared::database::DatabaseEngine::Postgresql,
            pod: "pg-2".to_owned(),
            container: "postgres".to_owned(),
            databases: vec!["app".to_owned()],
            error: None,
        };

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_database_scans
            .insert("req-db-scan".to_owned(), agent.id, tx)
            .await;
        let result = serde_json::to_string(&AgentToServer::DatabaseScanResult {
            request_id: "req-db-scan".into(),
            sources: vec![source.clone()],
            error: None,
            failed_runtimes: Vec::new(),
        })
        .expect("serialize");
        handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
        let (sources, error, _) = rx.await.expect("the scan is answered");
        assert_eq!(sources, vec![source.clone()]);
        assert_eq!(error, None);
        let rows = crate::db::databases::list_agent_database_sources(&pool, agent.id)
            .await
            .expect("list sources");
        assert_eq!(rows.len(), 1);

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_database_scans
            .insert("req-db-failed".to_owned(), agent.id, tx)
            .await;
        let failed = serde_json::to_string(&AgentToServer::DatabaseScanResult {
            request_id: "req-db-failed".into(),
            sources: Vec::new(),
            error: Some("forbidden".into()),
            failed_runtimes: Vec::new(),
        })
        .expect("serialize");
        handle_agent_message(&failed, &agent.hostname, agent.id, &state).await;
        let (_, error, _) = rx.await.expect("the failed scan is answered");
        assert_eq!(error.as_deref(), Some("forbidden"));
        let rows = crate::db::databases::list_agent_database_sources(&pool, agent.id)
            .await
            .expect("list sources");
        assert_eq!(rows.len(), 1, "a failed scan must not wipe the sources");

        // One runtime failed while another answered: what the healthy runtime
        // found is recorded, and the failed runtime's source is kept.
        let docker_source = shared::database::DiscoveredDatabaseSource {
            id: shared::database::DatabaseSourceId {
                runtime: shared::database::DatabaseRuntime::Docker,
                namespace: String::new(),
                name: "shop-db".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::Container,
            pod: "shop-db-1".to_owned(),
            ..source.clone()
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_database_scans
            .insert("req-db-partial".to_owned(), agent.id, tx)
            .await;
        let partial = serde_json::to_string(&AgentToServer::DatabaseScanResult {
            request_id: "req-db-partial".into(),
            sources: vec![docker_source.clone()],
            error: Some("the cluster is unreachable".into()),
            failed_runtimes: vec![shared::database::DatabaseRuntime::Kubernetes],
        })
        .expect("serialize");
        handle_agent_message(&partial, &agent.hostname, agent.id, &state).await;
        let (sources, error, failed) = rx.await.expect("the partial scan is answered");
        assert_eq!(failed, [shared::database::DatabaseRuntime::Kubernetes]);
        assert_eq!(sources, vec![docker_source]);
        assert!(error.is_some());
        let rows = crate::db::databases::list_agent_database_sources(&pool, agent.id)
            .await
            .expect("list sources");
        let mut runtimes: Vec<String> = rows.iter().map(|row| row.runtime.to_string()).collect();
        runtimes.sort();
        assert_eq!(
            runtimes,
            ["docker", "kubernetes"],
            "a partial scan records the healthy runtime and keeps the failed one's sources"
        );

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_database_scans
            .insert("req-db-old".to_owned(), agent.id, tx)
            .await;
        let unsupported = serde_json::to_string(&AgentToServer::UnsupportedMessage {
            request_id: "req-db-old".into(),
            message_type: "ScanDatabases".into(),
        })
        .expect("serialize");
        handle_agent_message(&unsupported, &agent.hostname, agent.id, &state).await;
        let (_, error, _) = rx.await.expect("the scan is failed at once");
        assert!(error.is_some_and(|e| e.contains("ScanDatabases")));
    }

    /// Both ways a scan result can go wrong on the server are logged: an
    /// agent that could not scan, and a result the database will not take.
    /// The second is still answered, so the operator sees the sources even
    /// though they could not be kept.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_logs_database_scans_it_cannot_use(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "db-log-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let result = |request_id: &str, error: Option<&str>| {
            serde_json::to_string(&AgentToServer::DatabaseScanResult {
                request_id: request_id.into(),
                sources: Vec::new(),
                error: error.map(str::to_owned),
                failed_runtimes: Vec::new(),
            })
            .expect("serialize")
        };

        let failed = result("req-failed", Some("pods is forbidden"));
        let logs = crate::test_support::warnings_while(Box::pin(handle_agent_message(
            &failed,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;
        assert!(crate::test_support::logged(
            &logs,
            "database scan failed on the agent"
        ));

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_database_scans
            .insert("req-unrecorded".to_owned(), agent.id, tx)
            .await;
        pool.close().await;
        let unrecorded = result("req-unrecorded", None);
        let logs = crate::test_support::warnings_while(Box::pin(handle_agent_message(
            &unrecorded,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;
        assert!(crate::test_support::logged(
            &logs,
            "failed to record the database sources an agent reported"
        ));
        let (_, error, _) = rx.await.expect("the scan is still answered");
        assert_eq!(error, None);
    }

    /// An agent that cannot handle a request answers `UnsupportedMessage`;
    /// that must fail the pending request at once with an error naming the
    /// message type, and only for the agent the request was sent to.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_unsupported_message_fails_the_pending_request(pool: PgPool) {
        let target =
            crate::db::insert_agent(&pool, "unsupported-target-host", None, "hash", None, None)
                .await
                .expect("insert target agent");
        let other =
            crate::db::insert_agent(&pool, "unsupported-other-host", None, "hash", None, None)
                .await
                .expect("insert other agent");

        let state = build_test_state(pool);
        let (dry_run_tx, mut dry_run_rx) = tokio::sync::oneshot::channel();
        state
            .pending_dryruns
            .insert("req-dry-run".to_owned(), target.id, dry_run_tx)
            .await;
        let (scan_tx, scan_rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_scans
            .insert("req-scan".to_owned(), target.id, scan_tx)
            .await;

        let unsupported = |request_id: &str| {
            serde_json::to_string(&AgentToServer::UnsupportedMessage {
                request_id: request_id.into(),
                message_type: "SomeFutureRequest".into(),
            })
            .expect("serialize")
        };

        handle_agent_message(
            &unsupported("req-dry-run"),
            &other.hostname,
            other.id,
            &state,
        )
        .await;
        assert!(
            dry_run_rx.try_recv().is_err(),
            "another agent must not fail the request"
        );

        handle_agent_message(
            &unsupported("req-dry-run"),
            &target.hostname,
            target.id,
            &state,
        )
        .await;
        let (files, total_size, error) = dry_run_rx.await.expect("the dry run is failed");
        assert_eq!(files.len(), 0);
        assert_eq!(total_size, 0);
        assert!(
            error.is_some_and(|e| e.contains("SomeFutureRequest")),
            "the error names the unsupported message type"
        );

        handle_agent_message(
            &unsupported("req-scan"),
            &target.hostname,
            target.id,
            &state,
        )
        .await;
        let (vms, error) = scan_rx.await.expect("the scan is failed");
        assert_eq!(vms.len(), 0);
        assert!(error.is_some_and(|e| e.contains("SomeFutureRequest")));

        let (build_tx, build_rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_builds
            .insert("req-build".to_owned(), target.id, build_tx)
            .await;
        handle_agent_message(
            &unsupported("req-build"),
            &target.hostname,
            target.id,
            &state,
        )
        .await;
        let (outcome, error) = build_rx.await.expect("the build is failed");
        assert_eq!(outcome, None);
        assert!(error.is_some_and(|e| e.contains("SomeFutureRequest")));

        // Nothing waits on this id, so the answer is dropped without effect.
        handle_agent_message(
            &unsupported("req-gone"),
            &target.hostname,
            target.id,
            &state,
        )
        .await;
    }

    /// An agent's report that it staged an update reaches the rollout
    /// waiting on it; an agent too old to know the request says so, which
    /// fails the update at once; a report nobody waits for is dropped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_answers_a_pending_self_update(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "self-update-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let (staged_tx, staged_rx) = tokio::sync::oneshot::channel();
        state
            .pending_agent_updates
            .insert("req-update".to_owned(), agent.id, staged_tx)
            .await;
        let staged = |request_id: &str| {
            serde_json::to_string(&AgentToServer::UpdateStaged {
                request_id: request_id.into(),
                version: "2.0.0".into(),
            })
            .expect("serialize")
        };

        handle_agent_message(&staged("req-update"), &agent.hostname, agent.id, &state).await;
        assert_eq!(
            staged_rx.await.expect("the update is answered"),
            crate::upgrade_rollout::SelfUpdateReply::Staged {
                version: "2.0.0".to_owned()
            }
        );
        handle_agent_message(&staged("req-gone"), &agent.hostname, agent.id, &state).await;

        let (old_tx, old_rx) = tokio::sync::oneshot::channel();
        state
            .pending_agent_updates
            .insert("req-old".to_owned(), agent.id, old_tx)
            .await;
        let unsupported = serde_json::to_string(&AgentToServer::UnsupportedMessage {
            request_id: "req-old".into(),
            message_type: "UpdateAgent".into(),
        })
        .expect("serialize");
        handle_agent_message(&unsupported, &agent.hostname, agent.id, &state).await;
        assert_eq!(
            old_rx.await.expect("the update is answered"),
            crate::upgrade_rollout::SelfUpdateReply::Unsupported
        );
    }

    /// `OperationFailed` fails any pending request whose answer can carry an
    /// error, not only dry runs, restores and deletes.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_operation_failed_fails_a_pending_migration(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "op-failed-host", None, "hash", None, None)
            .await
            .expect("insert agent");

        let state = build_test_state(pool);
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_migrations
            .insert("req-migrate".to_owned(), agent.id, tx)
            .await;

        let failure = serde_json::to_string(&AgentToServer::OperationFailed {
            request_id: "req-migrate".into(),
            error: "repository locked".into(),
        })
        .expect("serialize");
        handle_agent_message(&failure, &agent.hostname, agent.id, &state).await;

        let (success, error) = rx.await.expect("the migration is failed");
        assert!(!success);
        assert_eq!(error.as_deref(), Some("repository locked"));

        // Nothing waits on this id any more, so a repeat is dropped without effect.
        handle_agent_message(&failure, &agent.hostname, agent.id, &state).await;
    }

    async fn insert_restore_repo(pool: &PgPool) -> i64 {
        crate::db::insert_repo(
            pool,
            &crate::db::InsertRepoParams {
                name: "restore-repo",
                repo_path: "/backups/restore",
                ssh_user: "backup",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: b"encrypted",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .expect("insert repo")
        .id
    }

    /// Records a restore onto `agent_id` and hands it to that agent, as the
    /// restore API does for a connected agent.
    async fn running_restore(state: &AppState, agent_id: i64) -> uuid::Uuid {
        let repo_id = insert_restore_repo(&state.pool).await;
        let id = crate::db::restore_runs::insert_restore_run(
            &state.pool,
            &crate::db::restore_runs::NewRestoreRun {
                agent_id,
                repo_id,
                archive_name: "nightly",
                paths: &[],
                target_path: "/restore",
                requested_by: "admin",
            },
        )
        .await
        .expect("insert restore");
        crate::db::restore_runs::claim_restore_run(&state.pool, id, None)
            .await
            .expect("claim restore");
        id
    }

    async fn restore_run(state: &AppState, id: uuid::Uuid) -> shared::types::RestoreRun {
        crate::db::restore_runs::get_restore_run(&state.pool, id)
            .await
            .expect("get restore")
            .expect("the restore exists")
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn restore_completed_settles_the_restore(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "restore-done-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let id = running_restore(&state, agent.id).await;

        let completed = serde_json::to_string(&AgentToServer::RestoreCompleted {
            request_id: id.to_string(),
            success: true,
            files_restored: 3,
            error_message: None,
        })
        .expect("serialize");
        handle_agent_message(&completed, &agent.hostname, agent.id, &state).await;

        let run = restore_run(&state, id).await;
        assert_eq!(run.status, shared::types::RestoreRunStatus::Success);
        assert_eq!(run.files_restored, Some(3));

        // The restore is over, so a repeat changes nothing.
        let repeat = serde_json::to_string(&AgentToServer::RestoreCompleted {
            request_id: id.to_string(),
            success: false,
            files_restored: 0,
            error_message: Some("late".into()),
        })
        .expect("serialize");
        handle_agent_message(&repeat, &agent.hostname, agent.id, &state).await;
        assert_eq!(
            restore_run(&state, id).await.status,
            shared::types::RestoreRunStatus::Success
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn operation_failed_fails_a_running_restore(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "restore-failed-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let id = running_restore(&state, agent.id).await;

        let failure = serde_json::to_string(&AgentToServer::OperationFailed {
            request_id: id.to_string(),
            error: "borg extract timed out".into(),
        })
        .expect("serialize");
        handle_agent_message(&failure, &agent.hostname, agent.id, &state).await;

        let run = restore_run(&state, id).await;
        assert_eq!(run.status, shared::types::RestoreRunStatus::Failed);
        assert_eq!(run.error_message.as_deref(), Some("borg extract timed out"));
    }

    /// A restore whose outcome cannot be recorded is logged, not panicked
    /// over, and an `OperationFailed` for it is told apart from one for no
    /// request: it is still being recorded, in the background, until the
    /// server shuts down.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_restore_outcome_the_database_rejects_is_logged(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "restore-db-down", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let id = running_restore(&state, agent.id).await;
        pool.close().await;

        handle_restore_completed(
            &agent.hostname,
            agent.id,
            &state,
            id.to_string(),
            true,
            1,
            None,
        )
        .await;
        let failed = fail_restore(agent.id, &state, &id.to_string(), "failed".to_owned()).await;
        let unknown = fail_restore(agent.id, &state, "dry-run-17", "failed".to_owned()).await;

        assert_eq!(failed, FailedRequest::Unrecorded);
        assert_eq!(unknown, FailedRequest::Unknown);
        assert!(state.background_task_tracker.any_active());
        state.shutdown_token.cancel();
        assert!(
            state
                .background_task_tracker
                .wait_until_idle(Duration::from_secs(10))
                .await
        );
    }

    /// An `OperationFailed` the database rejected at first fails the restore
    /// once the database takes it, instead of leaving it running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_rejected_restore_failure_is_recorded_once_the_database_takes_it(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "restore-db-flaky", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let id = running_restore(&state, agent.id).await;
        crate::restore_runs::test_support::reject_restore_outcomes(&pool).await;

        let failure = serde_json::to_string(&AgentToServer::OperationFailed {
            request_id: id.to_string(),
            error: "borg extract timed out".into(),
        })
        .expect("serialize");
        handle_agent_message(&failure, &agent.hostname, agent.id, &state).await;
        assert_eq!(
            restore_run(&state, id).await.status,
            shared::types::RestoreRunStatus::Running
        );
        crate::restore_runs::test_support::accept_restore_outcomes(&pool).await;

        assert!(
            state
                .background_task_tracker
                .wait_until_idle(Duration::from_secs(10))
                .await
        );
        let run = restore_run(&state, id).await;
        assert_eq!(run.status, shared::types::RestoreRunStatus::Failed);
        assert_eq!(run.error_message.as_deref(), Some("borg extract timed out"));
    }

    /// A failure catching an agent up on its restores is logged, and the
    /// background task still ends.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_restore_catchup_the_database_rejects_ends(pool: PgPool) {
        let state = build_test_state(pool.clone());
        pool.close().await;

        spawn_restore_catchup(&state, 1, "catchup-host", None);

        assert!(
            state
                .background_task_tracker
                .wait_until_idle(Duration::from_secs(10))
                .await
        );
    }

    /// Recording a connection the database rejects is logged; the agent
    /// stays connected all the same.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_connection_the_database_cannot_record_is_logged(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "seen-db-down", None, "hash", None, None)
            .await
            .expect("insert agent");
        pool.close().await;
        let hello = HelloFields {
            hostname: agent.hostname,
            token: String::new(),
            agent_version: "1.0.0".into(),
            agent_git_sha: None,
            agent_build_time: None,
            agent_commit_count: Some(u32::MAX),
            supports_restart: false,
            restart_unavailable_reason: None,
            instance_id: None,
            snapshot_tools: Vec::new(),
            borg: None,
            running_backups: None,
        };

        record_agent_seen(&pool, agent.id, &hello).await;
    }

    /// An agent from before the encrypted channel reaches the real route,
    /// sends its Hello in plain text, and is told to update.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_plain_text_agent_on_the_real_route_is_refused(pool: PgPool) {
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let app = axum::Router::new()
            .route("/ws/agent", axum::routing::get(ws_handler))
            .with_state(build_test_state(pool));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/agent"))
            .await
            .expect("connect");
        ws.send(WsMessage::Text(r#"{"type":"Hello"}"#.into()))
            .await
            .expect("send Hello");
        let frames: Vec<WsMessage> = timeout(
            Duration::from_secs(10),
            ws.filter_map(|m| async { m.ok() }).collect(),
        )
        .await
        .expect("the server ends the connection");

        assert!(
            frames.iter().any(|frame| matches!(
                frame,
                WsMessage::Close(Some(close))
                    if close.reason.as_str() == crate::ws::channel::UNENCRYPTED_REASON
            )),
            "{frames:?}"
        );
    }

    /// A message larger than any the encrypted channel sends ends the
    /// connection before it is read, on the real route.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_oversized_message_on_the_real_route_is_never_read(pool: PgPool) {
        let app = axum::Router::new()
            .route("/ws/agent", axum::routing::get(ws_handler))
            .with_state(build_test_state(pool));
        let addr = crate::test_support::serve_on_loopback(app).await;

        crate::ws::channel::tests::assert_frames_are_limited(&format!("ws://{addr}/ws/agent"))
            .await;
    }

    /// End to end over a real agent WebSocket: the Hello's instance id is
    /// recorded with the connection, a restore that waited for the agent is
    /// handed over once it has connected, and its answer settles it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_connecting_agent_runs_the_restore_that_waited_for_it(pool: PgPool) {
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let token = "restore-agent-token";
        let hash = bcrypt::hash(token, 4).expect("hash token");
        let agent = crate::db::insert_agent(&pool, "restore-ws-host", None, &hash, None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let repo_id = insert_restore_repo(&state.pool).await;
        let id = crate::db::restore_runs::insert_restore_run(
            &state.pool,
            &crate::db::restore_runs::NewRestoreRun {
                agent_id: agent.id,
                repo_id,
                archive_name: "nightly",
                paths: &["etc/hosts".to_owned()],
                target_path: "/restore",
                requested_by: "admin",
            },
        )
        .await
        .expect("insert restore");

        let app = axum::Router::new()
            .route("/ws/agent", axum::routing::get(ws_handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/agent"))
            .await
            .expect("connect");
        let (mut sink, mut stream) = ws.split();
        let key = crate::test_support::test_channel_key()
            .public_key()
            .expect("public key");
        let (sealer, opener) = shared::agent_channel::ws::initiate::<
            shared::agent_channel::ws::TungsteniteCodec,
            _,
            _,
            _,
        >(&mut sink, &mut stream, &key)
        .await
        .expect("handshake");
        let mut sink = shared::agent_channel::ws::EncryptedSink::<
            shared::agent_channel::ws::TungsteniteCodec,
            _,
        >::new(sink, sealer);
        let mut stream = shared::agent_channel::ws::DecryptedStream::<
            shared::agent_channel::ws::TungsteniteCodec,
            _,
        >::new(stream, opener);
        let hello = AgentToServer::Hello {
            hostname: "restore-ws-host".into(),
            token: token.into(),
            agent_version: "1.0.0".into(),
            agent_git_sha: None,
            agent_build_time: None,
            agent_commit_count: None,
            supports_restart: false,
            restart_unavailable_reason: None,
            instance_id: Some("instance-a".into()),
            snapshot_tools: Vec::new(),
            vss_snapshots: false,
            borg: None,
            running_backups: None,
        };
        sink.send(WsMessage::Text(
            serde_json::to_string(&hello).expect("serialize").into(),
        ))
        .await
        .expect("send Hello");

        let request_id = timeout(Duration::from_secs(10), async {
            loop {
                let message = stream
                    .next()
                    .await
                    .expect("the connection is open")
                    .expect("a frame");
                let text = message.into_text().expect("a text frame");
                if let Ok(ServerToAgent::RestoreFiles { request_id, .. }) =
                    serde_json::from_str(&text)
                {
                    return request_id;
                }
            }
        })
        .await
        .expect("the restore is handed over");
        assert_eq!(request_id, id.to_string());
        assert_eq!(
            state.registry.instance_id(agent.id).await,
            Some(Some("instance-a".to_owned()))
        );

        let completed = AgentToServer::RestoreCompleted {
            request_id,
            success: true,
            files_restored: 1,
            error_message: None,
        };
        let mut ui = state.ui_broadcast.subscribe();
        sink.send(WsMessage::Text(
            serde_json::to_string(&completed).expect("serialize").into(),
        ))
        .await
        .expect("send RestoreCompleted");

        // Handing the restore over and settling it each push a change. The
        // hand-over's can arrive either side of the answer, so the pushes
        // are read until the settled one.
        let success = serde_json::json!("success");
        let mut pushed = Vec::new();
        while !pushed.contains(&success) {
            let change = timeout(Duration::from_secs(10), ui.recv())
                .await
                .expect("the restore settles")
                .expect("the UI channel is open");
            let change = serde_json::to_value(change).expect("serialize");
            pushed.push(
                change
                    .pointer("/payload/status")
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        assert_eq!(
            restore_run(&state, id).await.status,
            shared::types::RestoreRunStatus::Success
        );
    }

    /// `post_backup_sync::spawn` must mark the task in flight before it returns.
    /// Claiming the guard as the first statement of the sync task's own
    /// body looked equivalent but wasn't: calling an async fn runs none of it, so
    /// `any_active()` only turned true once the runtime first polled the spawned
    /// task - and whether that happens before a caller (or a test's runtime
    /// teardown) looks is a scheduling race, not a guarantee.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn spawn_post_backup_sync_is_tracked_before_the_task_is_first_polled(pool: PgPool) {
        let state = build_test_state(pool.clone());

        // No repo with this id exists, so the task fails out immediately without
        // running borg - what it does is irrelevant here, only when it starts
        // counting is.
        post_backup_sync::spawn(
            &state,
            post_backup_sync::FinishedRun {
                repo_id: 987_654,
                agent_id: 987_654,
                hostname: "no-such-host".to_owned(),
                archive_name: None,
                host_hold: None,
            },
        );

        // Deliberately no await between the spawn and this assertion.
        assert!(
            state.background_task_tracker.any_active(),
            "post-backup sync must be tracked the moment it is spawned"
        );

        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
    }

    /// Records an archive the fake borg's listing does not contain, as one
    /// the run's own `borg prune` has just removed would be.
    #[cfg(test)]
    async fn record_pruned_archive(pool: &PgPool, agent_id: i64, repo_id: i64) {
        let at = Timestamp::utc(2026, 6, 1, 12, 0, 0).expect("valid timestamp");
        crate::db::insert_backup_report(
            pool,
            &crate::db::InsertReportParams {
                agent_id,
                repo_id,
                schedule_id: None,
                started_at: at,
                finished_at: at,
                status: BackupStatus::Success,
                original_size: 0,
                compressed_size: 0,
                deduplicated_size: 0,
                repo_unique_csize: 0,
                files_processed: 0,
                duration_secs: 0,
                error_message: None,
                warnings: Vec::new(),
                borg_version: None,
                matched: true,
                archive_name: Some("pruned-archive".to_owned()),
                borg_command: None,
                run_id: None,
                failed_command_source: None,
            },
        )
        .await
        .expect("insert pruned archive's report");
    }

    #[cfg(test)]
    async fn known_archives(pool: &PgPool, repo_id: i64) -> Vec<String> {
        let mut names: Vec<String> = crate::db::list_archive_names_for_repo(pool, repo_id)
            .await
            .expect("list archive names")
            .into_iter()
            .collect();
        names.sort();
        names
    }

    /// A failed run still changed the repository (its create may have landed
    /// before prune, compact or a hook failed it, and prune itself removes
    /// archives), so the sync that follows it runs anyway, and reconciles
    /// both ways: the new archive is imported, the pruned one dropped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_backup_still_syncs_the_repository_both_ways(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        record_pruned_archive(&pool, agent.id, repo.id).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());

        expect_backup(&pool, agent.id, repo.id).await;
        let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), None);
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        let repo_after = assert_synced_both_ways(&pool, &state, repo.id).await;
        assert_eq!(repo_after.import_error, None);
    }

    /// The archive the run reported writing is never treated as stale by the
    /// sync that follows it, even when the listing does not show it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_post_backup_sync_keeps_the_archive_the_run_wrote(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());

        let mut msg: serde_json::Value = serde_json::from_str(&backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            None,
            BackupStatus::Success,
        ))
        .unwrap();
        *msg.pointer_mut("/payload/report/archive_name").unwrap() =
            serde_json::json!("just-written");
        expect_backup(&pool, agent.id, repo.id).await;
        handle_agent_message(&msg.to_string(), &agent.hostname, agent.id, &state).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert_eq!(
            known_archives(&pool, repo.id).await,
            vec!["archive-1".to_owned(), "just-written".to_owned()],
        );
    }

    /// The sync queues behind whatever holds the repository lock (the run
    /// itself, until its completion is handled) rather than racing it for
    /// borg's own lock, and the completion is never held up waiting for it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_post_backup_sync_waits_for_the_repository_lock(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let mut completions = state.completion_bus.subscribe();

        let held = state.repo_lock.acquire(repo.id).await;
        expect_backup(&pool, agent.id, repo.id).await;
        let msg = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            None,
            BackupStatus::Success,
        );
        timeout(
            Duration::from_secs(10),
            handle_agent_message(&msg, &agent.hostname, agent.id, &state),
        )
        .await
        .expect("handling the completion must not wait for the sync");
        let outcome = completions.try_recv().expect("the completion is published");
        assert_eq!(outcome.repo_id, repo.id);

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            known_archives(&pool, repo.id).await.is_empty(),
            "nothing may be synced while another operation holds the repository"
        );
        assert!(state.background_task_tracker.any_active());

        drop(held);
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
        assert_eq!(
            known_archives(&pool, repo.id).await,
            vec!["archive-1".to_owned()]
        );
    }

    /// A dispatched run's teardown, which may shut a host it woke down, runs as
    /// soon as the completion is published - before the sync, queued behind it
    /// on the repository lock, has listed the repository. The sync holds the
    /// host's power session open until it is done, and then lets it go.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_post_backup_sync_holds_the_repository_host_up_until_it_is_done(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let host = crate::power::PowerHostKey::RepoHost(repo.repo_host_id);
        // The dispatcher's own reservation for the run.
        state
            .power_sessions
            .reserve(host, crate::power::TEST_HOLD)
            .await;

        let held = state.repo_lock.acquire(repo.id).await;
        expect_backup_run(&pool, agent.id, repo.id, "run-holds-host").await;
        let msg = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-holds-host"),
            BackupStatus::Success,
        );
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;

        assert_eq!(
            state
                .power_sessions
                .end(host, crate::power::TEST_HOLD)
                .await,
            None,
            "the run's teardown must not be the last one out while the sync is pending"
        );

        drop(held);
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
        assert_eq!(
            state
                .power_sessions
                .end(host, crate::power::TEST_HOLD)
                .await,
            None,
            "the sync must have ended the session once it was done"
        );
        assert_eq!(
            known_archives(&pool, repo.id).await,
            vec!["archive-1".to_owned()]
        );
    }

    /// An agent may claim a cancellation as often as it likes; without a
    /// backup in flight there is nothing to sync, so none is queued.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_cancellation_of_nothing_queues_no_sync(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool);

        handle_agent_message(
            &wire(&AgentToServer::BackupCancelled {
                repo_id: RepoId(repo.id),
            }),
            &agent.hostname,
            agent.id,
            &state,
        )
        .await;

        assert!(!state.background_task_tracker.any_active());
    }

    /// A run the agent aborted may still have written an archive before the
    /// abort, and its prune may have removed others, so the cancellation is
    /// followed by the same sync - queued on the repository lock, and without
    /// holding the repository host, since a cancellation carries no `run_id`.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_cancelled_backup_still_syncs_the_repository(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        record_pruned_archive(&pool, agent.id, repo.id).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let host = crate::power::PowerHostKey::RepoHost(repo.repo_host_id);
        state
            .power_sessions
            .reserve(host, crate::power::TEST_HOLD)
            .await;
        crate::db::insert_backup_started(
            &pool,
            agent.id,
            repo.id,
            None,
            Timestamp::now(),
            None,
            None,
        )
        .await
        .expect("insert the running backup");

        let held = state.repo_lock.acquire(repo.id).await;
        let msg = serde_json::to_string(&AgentToServer::BackupCancelled {
            repo_id: RepoId(repo.id),
        })
        .expect("serialize");
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;

        assert!(
            state.background_task_tracker.any_active(),
            "the cancellation must spawn the sync"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            known_archives(&pool, repo.id).await,
            vec!["pruned-archive".to_owned()],
            "nothing may be synced while another operation holds the repository"
        );

        drop(held);
        assert_synced_both_ways(&pool, &state, repo.id).await;
        assert_eq!(
            state
                .power_sessions
                .end(host, crate::power::TEST_HOLD)
                .await,
            Some((false, false)),
            "a cancelled run's sync must not take a hold on the repository host"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_backup_log_rejects_rogue_agent(pool: PgPool) {
        let (_assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-log-agent", None, "hash", None, None)
                .await
                .expect("insert rogue agent");

        let state = build_test_state(pool.clone());

        let msg = serde_json::to_string(&AgentToServer::BackupLog {
            repo_id: RepoId(assigned_repo.id),
            schedule_id: None,
            line: "some log line".into(),
        })
        .expect("serialize");

        handle_agent_message(&msg, &rogue_agent.hostname, rogue_agent.id, &state).await;

        // Verify a security_violation was logged (BackupLog is guarded)
        let security_events = security_violations(&pool).await;
        assert_eq!(security_events.len(), 1);
    }

    /// A dump report reaches the browsers and is kept for later ones, unless
    /// it names a repository the agent does not back up into.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_dump_report_is_shown_unless_it_names_another_agents_repo(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "rogue-dump-agent", None, "hash", None, None)
            .await
            .expect("insert rogue agent");
        let state = build_test_state(pool.clone());
        let mut events = state.ui_broadcast.subscribe();
        let dump = crate::test_support::running_dump("influxdb");
        let msg = serde_json::to_string(&AgentToServer::DatabaseDump {
            repo_id: RepoId(repo.id),
            schedule_id: Some(schedule.id),
            dump: dump.clone(),
        })
        .expect("serialize");

        handle_agent_message(&msg, &rogue.hostname, rogue.id, &state).await;
        assert_eq!(security_violations(&pool).await.len(), 1);
        assert_eq!(state.ui_broadcast.running_dump(repo.id, rogue.id), None);

        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        let shown: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| {
                matches!(event, ServerToUi::DatabaseDump { agent_id, repo_id, dump: shown, .. }
                    if (*agent_id, *repo_id) == (agent.id, repo.id) && *shown == dump)
            })
            .collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(
            state.ui_broadcast.running_dump(repo.id, agent.id),
            Some(dump)
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_backup_cancelled_rejects_rogue_agent(pool: PgPool) {
        let (_assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-cancel-agent", None, "hash", None, None)
                .await
                .expect("insert rogue agent");

        let state = build_test_state(pool.clone());

        let msg = serde_json::to_string(&AgentToServer::BackupCancelled {
            repo_id: RepoId(assigned_repo.id),
        })
        .expect("serialize");

        handle_agent_message(&msg, &rogue_agent.hostname, rogue_agent.id, &state).await;

        let security_events = security_violations(&pool).await;
        assert_eq!(security_events.len(), 1);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_backup_rejected_rejects_rogue_agent(pool: PgPool) {
        let (_assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-reject-agent", None, "hash", None, None)
                .await
                .expect("insert rogue agent");

        let state = build_test_state(pool.clone());

        let msg = serde_json::to_string(&AgentToServer::BackupRejected {
            repo_id: RepoId(assigned_repo.id),
            reason: "security test".into(),
        })
        .expect("serialize");

        handle_agent_message(&msg, &rogue_agent.hostname, rogue_agent.id, &state).await;

        let security_events = security_violations(&pool).await;
        assert_eq!(security_events.len(), 1);
    }

    /// A filesystem snapshot step lands on the run's timeline as the source
    /// host's, cut to its longest message; a power-management step an agent
    /// claims is the server's own and is ignored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_run_event_records_only_an_agents_own_steps(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool.clone());
        let event = |event_type, message: String| {
            serde_json::to_string(&AgentToServer::RunEvent {
                run_id: "run-snap".into(),
                repo_id: RepoId(repo.id),
                event_type,
                message,
            })
            .expect("serialize")
        };
        handle_agent_message(
            &event(RunEventType::SnapshotCreated, "x".repeat(1500)),
            &agent.hostname,
            agent.id,
            &state,
        )
        .await;
        handle_agent_message(
            &event(RunEventType::AgentConnected, "forged".into()),
            &agent.hostname,
            agent.id,
            &state,
        )
        .await;

        let events = crate::db::run_events::list_run_events(&pool, "run-snap", agent.id, repo.id)
            .await
            .expect("list run events");
        assert_eq!(events.len(), 1);
        let recorded = events.first().unwrap();
        assert_eq!(recorded.event_type, RunEventType::SnapshotCreated);
        assert_eq!(recorded.target, RunEventTarget::Source);
        assert_eq!(
            recorded.message.chars().count(),
            MAX_AGENT_RUN_EVENT_MESSAGE
        );
    }

    /// An agent that reports a step for a repo it is not scheduled against
    /// records nothing, the same as its other reports.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn handle_agent_message_run_event_rejects_rogue_agent(pool: PgPool) {
        let (_assigned_agent, assigned_repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue_agent =
            crate::db::insert_agent(&pool, "rogue-snapshot-agent", None, "hash", None, None)
                .await
                .expect("insert rogue agent");
        let state = build_test_state(pool.clone());

        let msg = serde_json::to_string(&AgentToServer::RunEvent {
            run_id: "run-rogue".into(),
            repo_id: RepoId(assigned_repo.id),
            event_type: RunEventType::SnapshotCreated,
            message: "forged".into(),
        })
        .expect("serialize");
        handle_agent_message(&msg, &rogue_agent.hostname, rogue_agent.id, &state).await;

        let events = crate::db::run_events::list_run_events(
            &pool,
            "run-rogue",
            rogue_agent.id,
            assigned_repo.id,
        )
        .await
        .expect("list run events");
        assert!(events.is_empty());

        // The forged step is logged as a security violation, like any other
        // report on a repo the agent is not assigned to.
        let system_events = crate::db::get_system_events(
            &pool,
            10,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .expect("get system events");
        let security_events: Vec<_> = system_events
            .iter()
            .filter(|e| e.event_type == SystemEventType::SecurityViolation)
            .collect();
        assert_eq!(security_events.len(), 1);
        assert!(
            security_events
                .first()
                .unwrap()
                .message
                .contains("msg=RunEvent"),
            "{security_events:?}"
        );
    }

    fn backup_completed_message(agent_id: i64, repo_id: i64, deduplicated_size: i64) -> String {
        backup_completed_message_with_repo_size(
            agent_id,
            repo_id,
            deduplicated_size,
            deduplicated_size,
        )
    }

    /// Like [`backup_completed_message`], but lets the archive-level `deduplicated_size`
    /// (this backup's own new unique data) and the repo-wide `repo_unique_csize` (the
    /// repo's total current usage) diverge, matching what a real backup with prior
    /// archives reports.
    fn backup_completed_message_with_repo_size(
        agent_id: i64,
        repo_id: i64,
        deduplicated_size: i64,
        repo_unique_csize: i64,
    ) -> String {
        let started_at = Timestamp::utc(2026, 6, 5, 12, 0, 0).expect("valid timestamp");
        let report = BackupReport {
            id: ReportId(1),
            agent_id: AgentId(agent_id),
            repo_id: RepoId(repo_id),
            schedule_id: None,
            started_at,
            finished_at: started_at.checked_add(shared::time::minutes(5)).unwrap(),
            status: BackupStatus::Success,
            original_size: deduplicated_size,
            compressed_size: deduplicated_size,
            deduplicated_size,
            repo_unique_csize,
            files_processed: 3,
            duration_secs: 300,
            error_message: None,
            warnings: vec![],
            borg_version: Some("1.0.0".to_string()),
            archive_name: None,
            borg_command: None,
            run_id: None,
            failed_command_source: None,
        };
        serde_json::to_string(&AgentToServer::BackupCompleted {
            report,
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        })
        .expect("serialize message")
    }

    /// A failed backup report, the shape a run against a host that is not
    /// there actually produces.
    fn backup_failed_message(
        agent_id: i64,
        repo_id: i64,
        schedule_id: Option<i64>,
        run_id: Option<&str>,
    ) -> String {
        backup_report_message(agent_id, repo_id, schedule_id, run_id, BackupStatus::Failed)
    }

    /// A completed backup report with the given outcome; a failed one carries
    /// the connection error a run against an absent host produces.
    #[cfg(test)]
    fn backup_report_message(
        agent_id: i64,
        repo_id: i64,
        schedule_id: Option<i64>,
        run_id: Option<&str>,
        status: BackupStatus,
    ) -> String {
        let started_at = Timestamp::utc(2026, 6, 5, 12, 0, 0).expect("valid timestamp");
        let report = BackupReport {
            id: ReportId(1),
            agent_id: AgentId(agent_id),
            repo_id: RepoId(repo_id),
            schedule_id,
            started_at,
            finished_at: started_at.checked_add(shared::time::minutes(1)).unwrap(),
            status,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 60,
            error_message: matches!(status, BackupStatus::Failed)
                .then(|| "Connection closed by remote host".to_owned()),
            warnings: vec![],
            borg_version: Some("1.0.0".to_string()),
            archive_name: None,
            borg_command: None,
            run_id: run_id.map(str::to_owned),
            failed_command_source: None,
        };
        serde_json::to_string(&AgentToServer::BackupCompleted {
            report,
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        })
        .expect("serialize message")
    }

    /// Has `agent_id` running the backup of `repo_id` that the report
    /// messages above finish without a run id, so the server accepts their
    /// completion.
    #[cfg(test)]
    async fn expect_backup(pool: &PgPool, agent_id: i64, repo_id: i64) {
        let started_at = Timestamp::utc(2026, 6, 5, 12, 0, 0).expect("valid timestamp");
        crate::test_support::expect_backup_completion(pool, agent_id, repo_id, started_at).await;
    }

    /// Has `agent_id` waiting to run `run_id` on `repo_id`, as dispatching a
    /// run leaves it, so the server accepts that run's completion.
    #[cfg(test)]
    async fn expect_backup_run(pool: &PgPool, agent_id: i64, repo_id: i64, run_id: &str) {
        crate::db::insert_backup_pending(pool, agent_id, repo_id, None, run_id, Timestamp::now())
            .await
            .expect("record the pending run");
    }

    /// An agent owning one repository whose host never answers, through one
    /// schedule. `intermittent` is the repository's own "host is not always
    /// online" switch, which is the only thing the tests below differ on - and
    /// far too much setup to write out for each.
    #[cfg(test)]
    async fn absent_repo_fixture(
        pool: &PgPool,
        intermittent: bool,
    ) -> (
        crate::db::AgentRow,
        crate::db::RepoRow,
        crate::db::ScheduleRow,
    ) {
        let agent = crate::db::insert_agent(pool, "agent-1", None, "token-hash", None, None)
            .await
            .expect("insert agent");
        // `storage.local` never answers from a test, which is exactly the
        // state this reports on.
        let repo = insert_test_repo(
            pool,
            "absent-repo",
            "/backups/absent",
            "backup",
            "storage.local",
        )
        .await;
        if intermittent {
            sqlx::query!(
                "UPDATE machines SET intermittent = true WHERE id = (SELECT machine_id FROM \
                 repo_hosts WHERE id = $1)",
                repo.repo_host_id
            )
            .execute(pool)
            .await
            .expect("mark the repository as not always online");
        }
        // The agent has to own this repository through a schedule, or the
        // report is rejected before any of this is reached.
        let schedule = add_schedule(
            pool,
            repo.id,
            agent.id,
            ScheduleType::Backup,
            "absent-repo-schedule",
        )
        .await;
        (agent, repo, schedule)
    }

    /// Reports a failed backup of `repo` from `agent` - through `schedule_id`, or
    /// as a manual run when it is `None` - with a webhook subscribed to both a
    /// plain failure and the repo-offline skip, and returns the channel and the
    /// event types delivered to it once every background task has finished.
    ///
    /// Subscribed to both so a double-fire shows up as two rows rather than
    /// being masked by only one of them having a rule.
    #[cfg(test)]
    async fn report_failed_backup(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
        repo_id: i64,
        schedule_id: Option<i64>,
    ) -> (i64, Vec<String>) {
        report_failed_run(pool, agent, repo_id, schedule_id, None).await
    }

    /// [`report_failed_backup`] for a run that carries its own `run_id`, as a
    /// scheduled one does.
    #[cfg(test)]
    async fn report_failed_run(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
        repo_id: i64,
        schedule_id: Option<i64>,
        run_id: Option<&str>,
    ) -> (i64, Vec<String>) {
        if run_id.is_none() {
            expect_backup(pool, agent.id, repo_id).await;
        }
        let msg = backup_failed_message(agent.id, repo_id, schedule_id, run_id);
        deliver_agent_message(
            pool,
            agent,
            &msg,
            &["backup_failed", "backup_skipped_repo_offline"],
        )
        .await
    }

    /// Handles `msg` from `agent` with a webhook subscribed to `event_types`,
    /// and returns the channel and the event types delivered to it once every
    /// background task has finished.
    #[cfg(test)]
    async fn deliver_agent_message(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
        msg: &str,
        event_types: &[&str],
    ) -> (i64, Vec<String>) {
        deliver_agent_message_with_state(&build_test_state(pool.clone()), agent, msg, event_types)
            .await
    }

    /// [`deliver_agent_message`] on a caller-built `state`, so the caller can
    /// also watch that state's UI and completion channels.
    async fn deliver_agent_message_with_state(
        state: &AppState,
        agent: &crate::db::AgentRow,
        msg: &str,
        event_types: &[&str],
    ) -> (i64, Vec<String>) {
        let pool = &state.pool;
        let channel_id: i64 = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES ($1, \
             'webhook', $2, true) RETURNING id",
            "test-webhook",
            serde_json::json!({ "url": "http://127.0.0.1:1/unreachable" }),
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for event_type in event_types {
            sqlx::query!(
                "INSERT INTO notification_rules (channel_id, event_type, enabled) VALUES ($1, $2, \
                 true)",
                channel_id,
                event_type,
            )
            .execute(pool)
            .await
            .unwrap();
        }

        handle_agent_message(msg, &agent.hostname, agent.id, state).await;

        // The notification is spawned on the background tracker, and only the
        // delivery attempt itself lands on the task registry, so both have to
        // be drained before the rows exist.
        assert!(
            state
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_mins(1))
                .await,
            "the backup-completed background work must finish"
        );
        let outstanding = state
            .task_registry
            .shutdown(std::time::Duration::from_secs(30))
            .await;
        assert_eq!(
            outstanding, 0,
            "notification delivery must have been joined"
        );

        let deliveries: Vec<String> = sqlx::query_scalar!(
            "SELECT event_type FROM notification_deliveries WHERE channel_id = $1",
            channel_id,
        )
        .fetch_all(pool)
        .await
        .unwrap();
        (channel_id, deliveries)
    }

    /// A warning-status report whose warnings were all files changing goes out
    /// as `backup_file_changed` alone, and any other warning still goes out as
    /// `backup_warning` alone - so a channel subscribed to both hears about a
    /// run once, and one subscribed to only one of them can tell them apart.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_file_changed_warning_is_delivered_as_its_own_event(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, false).await;
        for (kind, expected) in [
            ("file_changed", "backup_file_changed"),
            ("general", "backup_warning"),
        ] {
            let mut msg: serde_json::Value = serde_json::from_str(&backup_report_message(
                agent.id,
                repo.id,
                Some(schedule.id),
                None,
                BackupStatus::Warning,
            ))
            .unwrap();
            msg.pointer_mut("/payload")
                .and_then(serde_json::Value::as_object_mut)
                .unwrap()
                .insert("warning_kind".to_owned(), serde_json::json!(kind));

            expect_backup(&pool, agent.id, repo.id).await;
            let (_, deliveries) = deliver_agent_message(
                &pool,
                &agent,
                &msg.to_string(),
                &["backup_warning", "backup_file_changed"],
            )
            .await;

            assert_eq!(deliveries, vec![expected.to_owned()], "warning_kind {kind}");
        }
    }

    #[cfg(test)]
    async fn skipped_repo_offline_events(pool: &PgPool) -> usize {
        sqlx::query_scalar!(
            "SELECT event_type FROM system_events WHERE event_type = 'backup_skipped_repo_offline'",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .len()
    }

    #[cfg(test)]
    async fn pending_repo_catch_ups(
        pool: &PgPool,
    ) -> Vec<crate::db::catch_up::RepoCatchUpCandidate> {
        crate::db::catch_up::list_repo_catch_up_candidates(
            pool,
            crate::db::catch_up::RepoCatchUpFilter::All,
        )
        .await
        .unwrap()
    }

    /// A backup that failed against a repository marked as not always online,
    /// whose host is not answering, must be reported as a repo-offline skip -
    /// and as *only* that. The failure notification has to become the skip
    /// rather than fire alongside it, or one backup leaves two alerts and two
    /// activity rows.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_backup_against_an_absent_repository_host_is_reported_as_skipped_once(
        pool: PgPool,
    ) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, true).await;
        let (channel_id, deliveries) =
            report_failed_backup(&pool, &agent, repo.id, Some(schedule.id)).await;

        assert_eq!(
            deliveries,
            vec!["backup_skipped_repo_offline".to_owned()],
            "exactly one notification may describe the run, and it must be the skip rather than a \
             bare failure"
        );

        // Asserted on the delivered payload, not on a hand-built one: the
        // point of collapsing to a single event is that the alert itself says
        // why, so it must carry the reason rather than repeat the raw borg
        // error a plain failure would have shown.
        let payload: serde_json::Value = sqlx::query_scalar!(
            r#"SELECT payload AS "payload!" FROM notification_deliveries WHERE channel_id = $1"#,
            channel_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            payload
                .get("error_message")
                .and_then(serde_json::Value::as_str),
            Some("the host for repository 'absent-repo' did not answer SSH"),
            "the outbound notification must explain the absent host, not echo borg's own \
             connection error"
        );
        assert_eq!(
            skipped_repo_offline_events(&pool).await,
            1,
            "the Activity Log must carry the reason the backup had nowhere to write"
        );
    }

    /// A failure against a host the machine expects to be online, but that this
    /// schedule is set to wait for, is a skip too - reported with the event of
    /// its own that no existing rule follows, and caught up.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_backup_against_a_host_the_schedule_waits_for_is_reported_as_waiting(
        pool: PgPool,
    ) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, false).await;
        crate::db::machines::replace_schedule_machine_wake(
            &pool,
            schedule.id,
            &[crate::db::machines::ScheduleMachineWake {
                machine_id: repo.machine_id,
                mode: shared::types::MachineWakeMode::Wait,
            }],
        )
        .await
        .unwrap();
        expect_backup(&pool, agent.id, repo.id).await;
        let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), None);
        let (_, deliveries) = deliver_agent_message(
            &pool,
            &agent,
            &msg,
            &["backup_failed", "backup_waiting_for_host"],
        )
        .await;

        assert_eq!(deliveries, vec!["backup_waiting_for_host".to_owned()]);
        let events: Vec<String> = sqlx::query_scalar!(
            "SELECT event_type FROM system_events WHERE event_type LIKE 'backup_%'"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(events, vec!["backup_waiting_for_host".to_owned()]);
        assert_eq!(
            pending_repo_catch_ups(&pool).await.len(),
            1,
            "the schedule waits for the host to come back"
        );
    }

    /// The same failure against a repository that is *not* marked as not always
    /// online: a server that should have been there, so an unreachable host is
    /// exactly the failure borg reported. No skip, no probe-driven relabelling,
    /// and nothing waiting for it to come back.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_backup_against_an_always_online_repository_stays_a_failure(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, false).await;
        let (_, deliveries) = report_failed_backup(&pool, &agent, repo.id, Some(schedule.id)).await;

        assert_eq!(
            deliveries,
            vec!["backup_failed".to_owned()],
            "an always-online repository's unreachable host is a failed backup, never a skip"
        );
        assert_eq!(skipped_repo_offline_events(&pool).await, 0);
        assert!(
            pending_repo_catch_ups(&pool).await.is_empty(),
            "nothing waits for a repository that is expected to always be there"
        );
    }

    /// The other half of the skip: the repository is also waited for, so the
    /// run happens once its host answers again instead of at the schedule's
    /// next occurrence.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_backup_against_an_absent_repository_leaves_a_catch_up_pending(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, true).await;
        // The occurrence the run stood in for, which is what the marker names
        // and what the give-up window is measured from. Truncated to what
        // Postgres itself stores, so the round-trip below is exact whichever
        // way the server version handles the sub-microsecond tail.
        let missed = Timestamp::now()
            .trunc_subsecs(6)
            .checked_sub(shared::time::hours(2))
            .unwrap();
        sqlx::query!(
            "UPDATE schedules SET last_run_at = $2 WHERE id = $1",
            schedule.id,
            missed,
        )
        .execute(&pool)
        .await
        .unwrap();

        report_failed_backup(&pool, &agent, repo.id, Some(schedule.id)).await;

        let pending = pending_repo_catch_ups(&pool).await;
        assert_eq!(pending.len(), 1, "the absent repository must be waited on");
        let candidate = pending.first().unwrap();
        assert_eq!(candidate.repo_id, repo.id);
        assert_eq!(candidate.schedule_id, schedule.id);
        assert_eq!(
            candidate.pending_for, missed,
            "the marker names the occurrence the run stood in for, not the moment it gave up"
        );
        assert_eq!(candidate.last_probe_at, None);
    }

    /// An ordinary run that writes the repository successfully settles its
    /// pending catch-up, so the poller does not re-run a covered occurrence the
    /// next time it finds the host answering.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_successful_backup_settles_the_repositorys_pending_catch_up(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, true).await;
        crate::db::catch_up::mark_repo_catch_up_pending(
            &pool,
            schedule.id,
            repo.id,
            Timestamp::now(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(pending_repo_catch_ups(&pool).await.len(), 1);

        let state = build_test_state(pool.clone());
        expect_backup(&pool, agent.id, repo.id).await;
        let msg = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            None,
            BackupStatus::Success,
        );
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        assert!(
            state
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_mins(1))
                .await
        );

        assert!(
            pending_repo_catch_ups(&pool).await.is_empty(),
            "a run that reached the repository leaves nothing to catch up"
        );
    }

    /// A failure that comes back slowly, after the same schedule has already
    /// run again, must still name the occurrence it stood for - its own run's
    /// start - rather than whatever `last_run_at` says by then.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_slow_failure_names_its_own_run_not_the_schedules_latest(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, true).await;
        // The run that failed, as the scheduler recorded it when it dispatched.
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, run_id) VALUES ($1, $2, $3, NOW() - interval '2 hours', NOW() - interval '2 \
             hours', 'pending', 'slow-run')",
            agent.id,
            repo.id,
            schedule.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        // ...and the schedule has moved on to a later run since.
        sqlx::query!(
            "UPDATE schedules SET last_run_at = NOW() WHERE id = $1",
            schedule.id,
        )
        .execute(&pool)
        .await
        .unwrap();

        report_failed_run(&pool, &agent, repo.id, Some(schedule.id), Some("slow-run")).await;

        let run_started = crate::db::catch_up::run_started_at(&pool, "slow-run", repo.id)
            .await
            .unwrap()
            .expect("the run keeps its report");
        let pending = pending_repo_catch_ups(&pool).await;
        let candidate = pending
            .first()
            .expect("the absent repository must be waited on");
        assert_eq!(
            candidate.pending_for, run_started,
            "the marker must name the run that failed, not the schedule's latest one"
        );
        let last_run_at = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .unwrap()
            .last_run_at;
        assert_ne!(Some(candidate.pending_for), last_run_at);
    }

    /// A manual Run now has no occurrence behind it, so there is nothing to
    /// catch up to - only a schedule that was due leaves a marker.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_manual_run_against_an_absent_repository_leaves_nothing_pending(pool: PgPool) {
        let (agent, repo, _) = absent_repo_fixture(&pool, true).await;

        report_failed_backup(&pool, &agent, repo.id, None).await;

        assert!(
            pending_repo_catch_ups(&pool).await.is_empty(),
            "a run with no schedule behind it has no occurrence to catch up"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_completed_disables_schedule_on_repo_quota_breach(pool: PgPool) {
        let (agent, repo, schedule) = repo_quota_fixture(&pool).await;

        let msg = backup_completed_message(agent.id, repo.id, 200);
        expect_backup(&pool, agent.id, repo.id).await;
        assert_completion_disables_schedule(&pool, &agent, &msg, schedule.id).await;
    }

    /// Regression test for the archive-level-vs-repo-wide size mixup: a backup that adds
    /// almost no new unique data (`deduplicated_size`) to an already-large repo must still
    /// breach the repo's quota, because enforcement is decided by `repo_unique_csize` (the
    /// repo's actual current total), not by how much this one archive contributed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_completed_uses_repo_unique_csize_not_archive_delta_for_repo_quota(
        pool: PgPool,
    ) {
        let (agent, repo, schedule) = repo_quota_fixture(&pool).await;

        // This archive itself only added 5 bytes of new unique data (well under the
        // warn/critical thresholds), but the repo's actual current total is 150 bytes,
        // over the critical threshold of 100.
        let msg = backup_completed_message_with_repo_size(agent.id, repo.id, 5, 150);
        expect_backup(&pool, agent.id, repo.id).await;
        assert_completion_disables_schedule(&pool, &agent, &msg, schedule.id).await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_completed_disables_schedule_on_server_quota_breach(pool: PgPool) {
        let (agent, repo_a, repo_b) = shared_host_fixture(&pool).await;
        let _schedule_a = add_schedule(
            &pool,
            repo_a.id,
            agent.id,
            ScheduleType::Backup,
            "shared-schedule-a",
        )
        .await;
        let schedule_b = add_schedule(
            &pool,
            repo_b.id,
            agent.id,
            ScheduleType::Backup,
            "shared-schedule-b",
        )
        .await;
        upsert_shared_host_quota(&pool).await;

        let msg = backup_completed_message(agent.id, repo_a.id, 200);
        expect_backup(&pool, agent.id, repo_a.id).await;
        assert_completion_disables_schedule(&pool, &agent, &msg, schedule_b.id).await;
    }

    /// Regression test for the archive-level-vs-repo-wide size mixup in the *server* quota
    /// path: repo A's own backup only added 5 bytes of new unique data (its archive-level
    /// `deduplicated_size`), well under what's needed to breach the shared host quota when
    /// combined with sibling repo B's 60-byte snapshot. But repo A's actual current total
    /// (`repo_unique_csize`) is 45 bytes, which combined with B's 60 bytes breaches the
    /// critical threshold of 100. Enforcement must use `repo_unique_csize`, not
    /// `deduplicated_size`, for the just-completed repo's contribution.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_completed_uses_repo_unique_csize_not_archive_delta_for_server_quota(
        pool: PgPool,
    ) {
        let (agent, repo_a, repo_b) = shared_host_fixture(&pool).await;
        // Repo B's sibling snapshot, as if left over from an earlier sync/rescan.
        crate::db::update_repo_info_stats(
            &pool,
            repo_b.id,
            &crate::db::RepoInfoStats {
                deduplicated_size: 60,
                ..Default::default()
            },
        )
        .await
        .expect("seed repo b stats");
        let schedule_a = add_schedule(
            &pool,
            repo_a.id,
            agent.id,
            ScheduleType::Backup,
            "shared-schedule-a",
        )
        .await;
        upsert_shared_host_quota(&pool).await;

        // Archive-level delta (5) + sibling snapshot (60) = 65, under the critical
        // threshold of 100. Only the repo-wide total (45) + sibling snapshot (60) = 105
        // breaches it.
        let msg = backup_completed_message_with_repo_size(agent.id, repo_a.id, 5, 45);
        expect_backup(&pool, agent.id, repo_a.id).await;
        assert_completion_disables_schedule(&pool, &agent, &msg, schedule_a.id).await;
    }

    /// The agent reconnecting must both re-enable a schedule the scheduler auto-disabled
    /// for it, and record a `ScheduleReenabled` system event, so the reconnect isn't
    /// invisible outside server logs - matching the `ScheduleAutoDisabled` event the
    /// scheduler already records when it disables the schedule in the first place.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_reenables_schedule_and_records_system_event(pool: PgPool) {
        let agent =
            crate::db::insert_agent(&pool, "reconnect-event-agent", None, "hash", None, None)
                .await
                .expect("insert agent");
        let repo = insert_test_repo(
            &pool,
            "reconnect-event-repo",
            "/backups/reconnect-event",
            "backup",
            "storage.local",
        )
        .await;
        let schedule = add_schedule(
            &pool,
            repo.id,
            agent.id,
            ScheduleType::Backup,
            "reconnect-event-schedule",
        )
        .await;

        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
        for _ in 0..3 {
            crate::db::record_schedule_failure(&pool, schedule.id, agent.id, next, 3, true)
                .await
                .expect("record schedule failure");
        }
        let disabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(!disabled.enabled && disabled.auto_disabled_agent_unreachable);

        let state = build_test_state(pool.clone());
        let mut ui_rx = state.ui_broadcast.subscribe();
        // The real connection handler registers the agent before calling this - the
        // reconnect check now requires every target of a candidate schedule to be
        // currently connected, which for this single-target schedule means just the
        // reconnecting agent itself.
        let (tx, _rx) = mpsc::channel(1);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        reenable_system_disabled_schedules_on_reconnect(&state, agent.id, &agent.hostname).await;

        let reenabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(reenabled.enabled);
        assert!(!reenabled.auto_disabled_agent_unreachable);

        let events = crate::db::get_system_events(
            &pool,
            10,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .expect("get system events");
        let event = events
            .iter()
            .find(|e| matches!(e.event_type, SystemEventType::ScheduleReenabled))
            .expect("a ScheduleReenabled system event was recorded");
        assert_eq!(event.hostname.as_deref(), Some(agent.hostname.as_str()));
        assert!(event.message.contains(&schedule.id.to_string()));

        // Without this, SchedulesView.vue (which only refetches on mount or on a
        // DataChanged message) would never show the re-enabled schedule until a
        // manual reload.
        let mut saw_data_changed = false;
        while let Ok(msg) = ui_rx.try_recv() {
            if matches!(msg, ServerToUi::DataChanged) {
                saw_data_changed = true;
            }
        }
        assert!(
            saw_data_changed,
            "re-enabling a schedule on reconnect must broadcast DataChanged so it shows up live \
             in the UI"
        );
    }

    /// `auto_disabled_by_agent_id` isn't exposed on `ScheduleRow` (it's internal
    /// bookkeeping, not part of the schedule API), so tests that need to assert on it
    /// read it directly.
    async fn auto_disabled_by_agent_id(pool: &PgPool, schedule_id: i64) -> Option<i64> {
        sqlx::query_scalar!(
            "SELECT auto_disabled_by_agent_id FROM schedules WHERE id = $1",
            schedule_id,
        )
        .fetch_one(pool)
        .await
        .expect("select auto_disabled_by_agent_id")
    }

    /// Reproduces the exact bug the registry-connectivity check exists to prevent: for a
    /// multi-target schedule, `auto_disabled_by_agent_id` only ever names whichever
    /// target happened to be first-recorded when the threshold was crossed, not every
    /// target that contributed to the (schedule-wide) failure streak. Here "flaky"
    /// reconnects routinely while "broken" stays down the whole time, but the failure
    /// that actually crosses the threshold is recorded against "flaky" - so a reconnect
    /// handler that only checked `auto_disabled_by_agent_id` would re-enable the
    /// schedule the moment flaky reconnects, immediately reproducing the unbounded-retry
    /// problem for "broken", which this PR exists to fix.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_only_reenables_multi_target_schedule_once_every_target_is_connected(
        pool: PgPool,
    ) {
        let flaky = crate::db::insert_agent(&pool, "flaky-agent", None, "hash", None, None)
            .await
            .expect("insert flaky agent");
        let broken = crate::db::insert_agent(&pool, "broken-agent", None, "hash", None, None)
            .await
            .expect("insert broken agent");
        let repo = insert_test_repo(
            &pool,
            "multi-target-repo",
            "/backups/multi-target",
            "backup",
            "storage.local",
        )
        .await;
        let schedule =
            add_two_target_schedule(&pool, repo.id, "multi-target-schedule", flaky.id, broken.id)
                .await;

        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
        // Two failures attributed to "broken", then the third (threshold-crossing) one
        // attributed to "flaky" - so `auto_disabled_by_agent_id` ends up naming flaky,
        // even though broken is the target that's actually still down.
        crate::db::record_schedule_failure(&pool, schedule.id, broken.id, next, 3, true)
            .await
            .expect("record schedule failure 1");
        crate::db::record_schedule_failure(&pool, schedule.id, broken.id, next, 3, true)
            .await
            .expect("record schedule failure 2");
        crate::db::record_schedule_failure(&pool, schedule.id, flaky.id, next, 3, true)
            .await
            .expect("record schedule failure 3");
        let disabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(!disabled.enabled && disabled.auto_disabled_agent_unreachable);
        assert_eq!(
            auto_disabled_by_agent_id(&pool, schedule.id).await,
            Some(flaky.id)
        );

        let state = build_test_state(pool.clone());

        // Flaky reconnects, but broken is still down - must not re-enable the schedule.
        let (flaky_tx, _flaky_rx) = mpsc::channel(1);
        state
            .registry
            .register(flaky.id, flaky_tx, false, None, None)
            .await;
        reenable_system_disabled_schedules_on_reconnect(&state, flaky.id, &flaky.hostname).await;

        let still_disabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(
            !still_disabled.enabled && still_disabled.auto_disabled_agent_unreachable,
            "must not re-enable a multi-target schedule while another target is still \
             unreachable, even if the reconnecting agent is the one named by \
             auto_disabled_by_agent_id"
        );

        // Broken reconnects too - now every target is connected, so the schedule
        // resumes.
        let (broken_tx, _broken_rx) = mpsc::channel(1);
        state
            .registry
            .register(broken.id, broken_tx, false, None, None)
            .await;
        reenable_system_disabled_schedules_on_reconnect(&state, flaky.id, &flaky.hostname).await;

        let reenabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(reenabled.enabled);
        assert!(!reenabled.auto_disabled_agent_unreachable);
    }

    /// `auto_disabled_by_agent_id` only ever names whichever target happened to be
    /// first-recorded on the disabling tick - not necessarily the target that's
    /// actually been down the whole streak. If reconnect handling only reconsidered a
    /// schedule when *that specific* agent reconnects, a schedule could stay disabled
    /// forever once the credited agent has already recovered and stopped generating
    /// new reconnect events, even after the truly-broken target comes back too.
    /// Reconnect handling must reconsider a candidate schedule on *any* of its
    /// targets reconnecting - here "broken" reconnects (not "flaky", the one credited
    /// via `auto_disabled_by_agent_id`), and that alone must be enough to re-enable
    /// the schedule once every target, including the already-connected "flaky", is up.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_from_uncredited_target_reenables_schedule_once_all_connected(pool: PgPool) {
        let flaky = crate::db::insert_agent(&pool, "flaky-agent-2", None, "hash", None, None)
            .await
            .expect("insert flaky agent");
        let broken = crate::db::insert_agent(&pool, "broken-agent-2", None, "hash", None, None)
            .await
            .expect("insert broken agent");
        let repo = insert_test_repo(
            &pool,
            "uncredited-target-repo",
            "/backups/uncredited-target",
            "backup",
            "storage.local",
        )
        .await;
        let schedule = add_two_target_schedule(
            &pool,
            repo.id,
            "uncredited-target-schedule",
            flaky.id,
            broken.id,
        )
        .await;

        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
        // Same attribution as the sibling test: the threshold-crossing failure is
        // recorded against "flaky", so auto_disabled_by_agent_id ends up naming flaky
        // even though "broken" is the one reconnecting below.
        crate::db::record_schedule_failure(&pool, schedule.id, broken.id, next, 3, true)
            .await
            .expect("record schedule failure 1");
        crate::db::record_schedule_failure(&pool, schedule.id, broken.id, next, 3, true)
            .await
            .expect("record schedule failure 2");
        crate::db::record_schedule_failure(&pool, schedule.id, flaky.id, next, 3, true)
            .await
            .expect("record schedule failure 3");
        assert_eq!(
            auto_disabled_by_agent_id(&pool, schedule.id).await,
            Some(flaky.id)
        );

        let state = build_test_state(pool.clone());

        // Flaky already recovered and is connected, but generates no new reconnect
        // event here - only "broken" does.
        let (flaky_tx, _flaky_rx) = mpsc::channel(1);
        state
            .registry
            .register(flaky.id, flaky_tx, false, None, None)
            .await;
        let (broken_tx, _broken_rx) = mpsc::channel(1);
        state
            .registry
            .register(broken.id, broken_tx, false, None, None)
            .await;
        reenable_system_disabled_schedules_on_reconnect(&state, broken.id, &broken.hostname).await;

        let reenabled = crate::db::get_schedule_by_id(&pool, schedule.id)
            .await
            .expect("get schedule");
        assert!(
            reenabled.enabled,
            "the uncredited target's own reconnect must still re-enable the schedule once every \
             target is connected"
        );
        assert!(!reenabled.auto_disabled_agent_unreachable);
    }

    /// Records a backup of `repo_id` by `agent_id` as started now, with no
    /// schedule or run behind it.
    async fn insert_running_backup(pool: &PgPool, agent_id: i64, repo_id: i64) {
        crate::db::insert_backup_started(
            pool,
            agent_id,
            repo_id,
            None,
            Timestamp::now(),
            None,
            None,
        )
        .await
        .expect("insert started backup");
    }

    /// Builds the server state, connects `agent` to it and runs the catch-ups a
    /// reconnect triggers. Returns the state and the agent's end of the
    /// connection, to see what was dispatched.
    async fn reconnect_for_catch_ups(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
    ) -> (AppState, mpsc::Receiver<ServerToAgent>) {
        let state = build_test_state(pool.clone());
        let (tx, rx) = mpsc::channel(8);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        catch_up::run_catch_ups_on_reconnect(&state, agent.id, &agent.hostname).await;
        (state, rx)
    }

    /// Agent, repository and catch-up-enabled schedule for the reconnect catch-up
    /// tests below, with `agent_id` already carrying a missed occurrence.
    async fn insert_catch_up_fixture(
        pool: &PgPool,
        name: &str,
        next_run_at: Timestamp,
    ) -> (crate::db::AgentRow, i64) {
        let agent = crate::db::insert_agent(pool, name, None, "hash", None, None)
            .await
            .expect("insert agent");
        // Only a host marked as not always online is waited for.
        sqlx::query!(
            "UPDATE machines SET intermittent = true WHERE id = (SELECT machine_id FROM agents \
             WHERE id = $1)",
            agent.id
        )
        .execute(pool)
        .await
        .expect("mark the agent as not always online");
        let repo = insert_test_repo(
            pool,
            &format!("{name}-repo"),
            "/backups/catch-up",
            "backup",
            "storage.local",
        )
        .await;
        crate::db::update_repo_ssh_host_key(pool, repo.id, "ssh-ed25519 AAAACATCHUP")
            .await
            .expect("set repo host key");
        let schedule = crate::db::insert_schedule(
            pool,
            repo.id,
            &crate::db::ScheduleParams::for_test(&format!("{name}-schedule"), "0 2 * * *"),
            None,
        )
        .await
        .expect("insert schedule");
        crate::db::insert_schedule_targets(pool, schedule.id, &[(agent.id, 0)])
            .await
            .expect("insert schedule targets");
        crate::db::set_next_run_at(pool, schedule.id, next_run_at)
            .await
            .expect("set next run");
        crate::db::catch_up::mark_catch_up_pending(
            pool,
            schedule.id,
            agent.id,
            Timestamp::now()
                .checked_sub(shared::time::days(35))
                .unwrap(),
        )
        .await
        .expect("mark catch-up pending");
        (agent, schedule.id)
    }

    async fn pending_catch_ups(pool: &PgPool, agent_id: i64) -> usize {
        crate::db::catch_up::list_catch_up_candidates_for_agent(pool, agent_id)
            .await
            .expect("list catch-up candidates")
            .len()
    }

    async fn recorded_catch_up_events(pool: &PgPool) -> usize {
        crate::db::get_system_events(
            pool,
            20,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .expect("get system events")
        .iter()
        .filter(|e| matches!(e.event_type, SystemEventType::ScheduleCatchUp))
        .count()
    }

    /// The happy path: a host that missed a run comes back with plenty of time before
    /// the next scheduled one, so the run it missed is dispatched to it.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_runs_the_occurrence_the_host_missed(pool: PgPool) {
        let next_run = Timestamp::now()
            .checked_add(shared::time::hours(17))
            .unwrap();
        let (agent, schedule_id) = insert_catch_up_fixture(&pool, "catch-up-runs", next_run).await;

        let (state, mut rx) = reconnect_for_catch_ups(&pool, &agent).await;

        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a catch-up run must be dispatched on reconnect")
            .expect("registry channel open");
        assert!(
            matches!(first, ServerToAgent::ConfigUpdate(_)),
            "the catch-up must push a fresh config first, got: {first:?}"
        );
        let second = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the run trigger must follow the config push")
            .expect("registry channel open");
        let ServerToAgent::RunBackupNow { repo_id, .. } = second else {
            panic!("the catch-up must trigger the missed backup, got: {second:?}");
        };

        assert_eq!(
            pending_catch_ups(&pool, agent.id).await,
            0,
            "the marker must be cleared, so a second reconnect cannot run it again"
        );
        assert_eq!(recorded_catch_up_events(&pool).await, 1);
        assert!(
            crate::db::get_schedule_by_id(&pool, schedule_id)
                .await
                .expect("get schedule")
                .enabled
        );

        // Reports the backup done and waits for the dispatch task to finish:
        // returning while it is still running lets sqlx::test close the pool
        // underneath it, so whichever query it was on fails and its error path
        // is covered in some runs and not others (#353).
        state
            .completion_bus
            .publish(crate::ws::completion_bus::OperationOutcome {
                agent_id: agent.id,
                repo_id: repo_id.0,
                kind: shared::types::ScheduleType::Backup,
                run_id: None,
                success: true,
            });
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
    }

    /// The regular run is 30 minutes out and the floor is two hours: catching up now
    /// would only duplicate it, so the miss is dropped instead.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_skips_a_catch_up_when_the_next_run_is_close(pool: PgPool) {
        let next_run = Timestamp::now()
            .checked_add(shared::time::minutes(30))
            .unwrap();
        let (agent, _) = insert_catch_up_fixture(&pool, "catch-up-skips", next_run).await;

        let (_state, mut rx) = reconnect_for_catch_ups(&pool, &agent).await;

        assert!(
            rx.try_recv().is_err(),
            "nothing may be dispatched when the next scheduled run is inside the floor"
        );
        assert_eq!(
            pending_catch_ups(&pool, agent.id).await,
            0,
            "a skipped miss is dropped, not carried forward to the next reconnect"
        );
        assert_eq!(recorded_catch_up_events(&pool).await, 0);
    }

    /// Marking the agent as always online between the miss and the reconnect means
    /// the run is no longer wanted - the marker still goes, so it cannot resurface
    /// later.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn reconnect_drops_a_catch_up_the_agent_no_longer_wants(pool: PgPool) {
        let next_run = Timestamp::now()
            .checked_add(shared::time::hours(17))
            .unwrap();
        let (agent, _) = insert_catch_up_fixture(&pool, "catch-up-off", next_run).await;
        sqlx::query!(
            "UPDATE machines SET intermittent = false WHERE id = (SELECT machine_id FROM agents \
             WHERE id = $1)",
            agent.id,
        )
        .execute(&pool)
        .await
        .expect("mark the agent as always online");

        let (_state, mut rx) = reconnect_for_catch_ups(&pool, &agent).await;

        assert!(
            rx.try_recv().is_err(),
            "an agent no longer marked as not always online runs nothing"
        );
        let still_pending = sqlx::query_scalar!(
            "SELECT COUNT(*) FROM schedule_targets WHERE agent_id = $1 AND catch_up_pending_for \
             IS NOT NULL",
            agent.id,
        )
        .fetch_one(&pool)
        .await
        .expect("count pending");
        assert_eq!(still_pending, Some(0), "the stale marker must be cleared");
    }

    /// Serialises `msg` for [`handle_agent_message`].
    fn wire(msg: &AgentToServer) -> String {
        serde_json::to_string(msg).expect("serialize")
    }

    /// Every [`ServerToUi`] event pushed so far on `ui`.
    fn drain_ui(ui: &mut tokio::sync::broadcast::Receiver<ServerToUi>) -> Vec<ServerToUi> {
        std::iter::from_fn(|| ui.try_recv().ok()).collect()
    }

    fn check_completed(repo_id: i64, success: bool) -> String {
        wire(&AgentToServer::CheckCompleted {
            repo_id: RepoId(repo_id),
            success,
            duration_secs: 42,
            error_message: (!success).then(|| "segment 7 is corrupt".to_owned()),
        })
    }

    /// A `borg check` result from the agent that owns the repository settles
    /// whoever waits on it, is pushed to the UI under the repository's name
    /// and goes out as a check notification - succeeded or failed - named
    /// after the check schedule, or after the repository when that schedule
    /// has no name, or with no schedule at all.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_check_result_is_published_pushed_and_notified(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;

        // No check schedule yet, then a blank-named one, then a named one.
        for (schedule_name, success, event_type) in [
            (None, true, "check_success"),
            (Some(" "), false, "check_failed"),
            (Some("weekly check"), true, "check_success"),
        ] {
            if let Some(name) = schedule_name {
                sqlx::query!("DELETE FROM schedules WHERE schedule_type = 'check'")
                    .execute(&pool)
                    .await
                    .expect("clear check schedules");
                add_schedule(&pool, repo.id, agent.id, ScheduleType::Check, name).await;
            }
            let state = build_test_state(pool.clone());
            let mut outcomes = state.completion_bus.subscribe();
            let mut ui = state.ui_broadcast.subscribe();

            state
                .registry
                .expect_result(agent.id, repo.id, AwaitedResult::Check)
                .await;
            let (_channel, deliveries) = deliver_agent_message_with_state(
                &state,
                &agent,
                &check_completed(repo.id, success),
                &["check_success", "check_failed"],
            )
            .await;

            let outcome = outcomes.try_recv().expect("the result is published");
            assert_eq!(
                (outcome.agent_id, outcome.repo_id, outcome.success),
                (agent.id, repo.id, success)
            );
            assert!(drain_ui(&mut ui).iter().any(|event| matches!(
                event,
                ServerToUi::CheckCompleted { target_name, success: pushed, .. }
                    if target_name == "handler-test-repo" && *pushed == success
            )));
            assert_eq!(deliveries, vec![event_type.to_owned()]);
        }
    }

    /// A check result for a repository the agent does not back up is
    /// dropped: nothing waiting on it hears of it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_check_result_from_a_rogue_agent_is_dropped(pool: PgPool) {
        let (_agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "check-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();

        handle_agent_message(
            &check_completed(repo.id, true),
            &rogue.hostname,
            rogue.id,
            &state,
        )
        .await;

        assert!(outcomes.try_recv().is_err());
    }

    /// Reports in `pool` for `agent_id`.
    async fn reports_of(pool: &PgPool, agent_id: i64) -> Vec<crate::db::ReportRow> {
        crate::db::list_reports_for_agent(pool, agent_id, None, 10, 0, None)
            .await
            .expect("list reports")
    }

    /// The report a [`backup_report_message`] carries.
    fn report_in(msg: &str) -> BackupReport {
        let message: serde_json::Value = serde_json::from_str(msg).expect("parse message");
        let report = message
            .get("payload")
            .and_then(|payload| payload.get("report"))
            .cloned()
            .expect("a backup completion's report");
        serde_json::from_value(report).expect("parse the report")
    }

    /// A backup result that settles no run of the agent's in flight - one
    /// never dispatched, with or without a run id, or one cancelled since -
    /// is refused before it touches anything: nothing is stored, published,
    /// pushed or sent, and the refusal names the agent but not its text.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_that_settles_no_run_is_refused(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        expect_backup_run(&pool, agent.id, repo.id, "run-cancelled").await;
        crate::db::cancel_backup_report(&pool, agent.id, repo.id)
            .await
            .expect("cancel the run");
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        for run_id in [None, Some("run-never-sent"), Some("run-cancelled")] {
            let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), run_id);
            let ((_, deliveries), logs) = crate::test_support::formatted_logs_while(Box::pin(
                deliver_agent_message_with_state(&state, &agent, &msg, &["backup_failed"]),
            ))
            .await;

            assert!(deliveries.is_empty(), "run {run_id:?}: {deliveries:?}");
            assert!(
                logs.contains("refusing a completion that matches no run in flight")
                    && logs.contains(&format!("agent_id={}", agent.id))
                    && logs.contains("kind=backup"),
                "run {run_id:?}: {logs}"
            );
            assert!(!logs.contains("Connection closed by remote host"), "{logs}");
        }
        assert!(outcomes.try_recv().is_err());
        assert!(drain_ui(&mut ui).is_empty());
        let reports = reports_of(&pool, agent.id).await;
        assert_eq!(reports.len(), 1, "only the cancelled run's own report");
        assert_eq!(
            reports.first().unwrap().status,
            shared::types::ReportStatus::Cancelled
        );
    }

    /// The result of a dispatched run settles it, and a repeat of the same
    /// result is refused: one report, one published outcome, one notification.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_settles_its_run_once(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        expect_backup_run(&pool, agent.id, repo.id, "run-once").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), Some("run-once"));

        let (_, deliveries) =
            deliver_agent_message_with_state(&state, &agent, &msg, &["backup_failed"]).await;
        assert_eq!(deliveries, vec!["backup_failed".to_owned()]);
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert!(outcomes.try_recv().is_ok());
        assert!(
            outcomes.try_recv().is_err(),
            "the repeat must not be published"
        );
        let deliveries: i64 =
            sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM notification_deliveries")
                .fetch_one(&pool)
                .await
                .expect("count deliveries");
        assert_eq!(deliveries, 1);
        let reports = reports_of(&pool, agent.id).await;
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports.first().unwrap().status,
            shared::types::ReportStatus::Failed
        );
    }

    /// A result without a run id settles the backup the agent recorded as
    /// started at the same time, rather than adding a report of its own,
    /// archive and all.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_without_a_run_id_settles_the_backup_it_started(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        expect_backup(&pool, agent.id, repo.id).await;
        let report = report_in(&backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            None,
            BackupStatus::Success,
        ));

        let completed = wire(&AgentToServer::BackupCompleted {
            report: BackupReport {
                archive_name: Some("legacy-archive".to_owned()),
                ..report
            },
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        });
        handle_agent_message(&completed, &agent.hostname, agent.id, &state).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        let reports = reports_of(&pool, agent.id).await;
        assert_eq!(reports.len(), 1, "{reports:?}");
        let report = reports.first().unwrap();
        assert_eq!(report.status, shared::types::ReportStatus::Success);
        assert_eq!(report.archive_name.as_deref(), Some("legacy-archive"));
    }

    /// When the run a backup result settles cannot be looked up, the result
    /// is dropped and logged rather than handled unchecked.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_whose_run_cannot_be_looked_up_is_dropped(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        hide_table(&pool, Hidden::BackupReports).await;

        let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), Some("run-1"));
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &msg,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(
            logs.contains("failed to look up the run a backup completion settles"),
            "{logs}"
        );
        assert!(outcomes.try_recv().is_err());
    }

    /// A result whose run was settled by a repeat that got there first is
    /// not recorded twice, and says so.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_that_lost_the_race_to_its_run_is_not_recorded(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool.clone());
        let report = report_in(&backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-settled"),
            BackupStatus::Success,
        ));

        let (settled, logs) = crate::test_support::formatted_logs_while(Box::pin(
            super::completion::persist_backup_completed_report(
                &state,
                &agent.hostname,
                agent.id,
                BackupStatus::Success,
                report,
            ),
        ))
        .await;

        assert_eq!(settled, super::completion::BackupSettlement::Superseded);
        assert!(
            logs.contains("no longer matches an in-flight run"),
            "{logs}"
        );
        assert!(reports_of(&pool, agent.id).await.is_empty());
    }

    /// Two copies of one backup result can both find their run in flight;
    /// the one whose write then finds it settled by the other sets nothing
    /// off: nothing is published, pushed or sent, and no sync starts.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_that_lost_the_race_sets_nothing_off(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        expect_backup_run(&pool, agent.id, repo.id, "run-raced").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();
        // The copy that wins: it has settled the run but not yet committed,
        // so the loser still finds the run in flight, then waits on its row.
        let mut winner = pool.begin().await.expect("begin");
        sqlx::query!(
            "UPDATE backup_reports SET status = 'success', finished_at = now() WHERE agent_id = \
             $1 AND run_id = $2",
            agent.id,
            "run-raced",
        )
        .execute(&mut *winner)
        .await
        .expect("settle the run");
        let msg = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-raced"),
            BackupStatus::Failed,
        );

        let ((_, deliveries), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            let (delivered, ()) = tokio::join!(
                deliver_agent_message_with_state(
                    &state,
                    &agent,
                    &msg,
                    &["backup_success", "backup_failed"]
                ),
                async {
                    crate::test_support::wait_for_blocked_query(&pool).await;
                    winner.commit().await.expect("commit the winner");
                },
            );
            delivered
        }))
        .await;

        assert!(
            logs.contains("no longer matches an in-flight run"),
            "{logs}"
        );
        assert!(deliveries.is_empty(), "{deliveries:?}");
        assert!(outcomes.try_recv().is_err());
        assert!(drain_ui(&mut ui).is_empty());
        assert!(!logs.contains("post-backup sync queued"), "{logs}");
        let reports = reports_of(&pool, agent.id).await;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(
            reports.first().unwrap().status,
            shared::types::ReportStatus::Success,
            "the winner's result stands"
        );

        // Such a result, had it won, would have set all of that off.
        expect_backup_run(&pool, agent.id, repo.id, "run-next").await;
        let msg = backup_failed_message(agent.id, repo.id, Some(schedule.id), Some("run-next"));
        let ((_, deliveries), logs) = crate::test_support::formatted_logs_while(Box::pin(
            deliver_agent_message_with_state(&state, &agent, &msg, &["backup_failed"]),
        ))
        .await;
        assert_eq!(deliveries, vec!["backup_failed".to_owned()]);
        assert!(outcomes.try_recv().is_ok());
        assert!(logs.contains("post-backup sync queued"), "{logs}");
    }

    /// A backup the agent starts without a run id is the one its result
    /// without a run id settles: starting it does not abandon it, only the
    /// backup the agent had running before.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_started_without_a_run_id_settles_on_its_result(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let earlier = Timestamp::utc(2026, 6, 5, 11, 0, 0).unwrap();
        crate::test_support::expect_backup_completion(&pool, agent.id, repo.id, earlier).await;
        let result = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            None,
            BackupStatus::Success,
        );
        let started = wire(&AgentToServer::BackupStarted {
            repo_id: RepoId(repo.id),
            schedule_id: Some(schedule.id),
            started_at: report_in(&result).started_at,
            borg_command: Some("borg create ::legacy-1 /home".into()),
            run_id: None,
        });

        handle_agent_message(&started, &agent.hostname, agent.id, &state).await;
        handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert!(outcomes.try_recv().is_ok());
        let reports = reports_of(&pool, agent.id).await;
        let status_at = |at: Timestamp| {
            reports
                .iter()
                .find(|report| report.started_at == at)
                .map(|report| report.status)
        };
        assert_eq!(reports.len(), 2, "{reports:?}");
        assert_eq!(
            status_at(report_in(&result).started_at),
            Some(shared::types::ReportStatus::Success)
        );
        assert_eq!(
            status_at(earlier),
            Some(shared::types::ReportStatus::Failed),
            "the backup it replaced is abandoned"
        );
    }

    /// A check result counts only for a check the server sent that agent,
    /// and only once: one nobody asked for, and a repeat, are refused.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_check_result_counts_only_for_a_check_that_was_sent(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();
        let result = check_completed(repo.id, false);

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &result,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;
        assert!(outcomes.try_recv().is_err());
        assert!(drain_ui(&mut ui).is_empty());
        assert!(logs.contains("kind=check"), "{logs}");
        assert!(!logs.contains("segment 7 is corrupt"), "{logs}");

        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Check)
            .await;
        handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
        handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
        assert!(outcomes.try_recv().is_ok());
        assert!(
            outcomes.try_recv().is_err(),
            "the repeat must not be published"
        );
    }

    /// Once a session has used up its budget of completions, even one the
    /// server is waiting for is dropped, and the first drop is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn completions_past_a_sessions_budget_are_dropped(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();
        let mut completions = CompletionBudget::new();
        let result = check_completed(repo.id, true);
        for _ in 0..super::completion_budget::COMPLETION_BURST {
            handle_session_message(&result, &agent.hostname, agent.id, &state, &mut completions)
                .await;
        }

        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Check)
            .await;
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            handle_session_message(&result, &agent.hostname, agent.id, &state, &mut completions),
        ))
        .await;

        assert!(logs.contains("faster than allowed"), "{logs}");
        assert!(outcomes.try_recv().is_err());
        assert!(
            state
                .registry
                .take_awaited(agent.id, repo.id, AwaitedResult::Check)
                .await,
            "the dropped result must not have used up the check it answers"
        );
    }

    /// A backup result past the session's budget is dropped like any other
    /// completion: the run it answers is left in flight, unsettled.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_result_past_a_sessions_budget_is_dropped(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let mut completions = CompletionBudget::new();
        let spent = check_completed(repo.id, true);
        for _ in 0..super::completion_budget::COMPLETION_BURST {
            handle_session_message(&spent, &agent.hostname, agent.id, &state, &mut completions)
                .await;
        }
        expect_backup_run(&pool, agent.id, repo.id, "run-over-budget").await;
        let result = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-over-budget"),
            BackupStatus::Success,
        );

        handle_session_message(&result, &agent.hostname, agent.id, &state, &mut completions).await;

        assert!(outcomes.try_recv().is_err());
        let reports = reports_of(&pool, agent.id).await;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(
            reports.first().unwrap().status,
            shared::types::ReportStatus::Pending
        );
    }

    /// Rejections and cancellations are published to every waiter, so an agent
    /// that repeats them is throttled the same way.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn rejections_and_cancellations_draw_on_a_sessions_budget(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool);
        let messages = [
            wire(&AgentToServer::BackupRejected {
                repo_id: RepoId(repo.id),
                reason: "busy".to_owned(),
            }),
            wire(&AgentToServer::BackupCancelled {
                repo_id: RepoId(repo.id),
            }),
        ];
        for message in &messages {
            let mut outcomes = state.completion_bus.subscribe();
            let mut completions = CompletionBudget::new();
            handle_session_message(message, &agent.hostname, agent.id, &state, &mut completions)
                .await;
            assert!(outcomes.try_recv().is_ok(), "within budget: {message}");

            for _ in 1..super::completion_budget::COMPLETION_BURST {
                completions.admit(CompletionKind::Backup, agent.id, &agent.hostname);
            }
            handle_session_message(message, &agent.hostname, agent.id, &state, &mut completions)
                .await;
            assert!(outcomes.try_recv().is_err(), "past the budget: {message}");
        }
    }

    /// The free text of a backup's start, log and result, and of a check
    /// result, is cut to its limit before it is stored or pushed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn over_long_agent_text_is_cut_on_receipt(pool: PgPool) {
        use super::agent_text::{
            MAX_ARCHIVE_NAME_CHARS, MAX_BACKUP_LOG_LINE_CHARS, MAX_BORG_COMMAND_CHARS,
            MAX_ERROR_MESSAGE_CHARS, MAX_WARNING_CHARS, MAX_WARNINGS,
        };
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
        let state = build_test_state(pool.clone());
        let mut ui = state.ui_broadcast.subscribe();
        let long = "z".repeat(MAX_BORG_COMMAND_CHARS * 2);
        let cut_to = |max: usize| max.saturating_add("...".len());

        expect_backup_run(&pool, agent.id, repo.id, "run-long").await;
        let started = wire(&AgentToServer::BackupStarted {
            repo_id: RepoId(repo.id),
            schedule_id: Some(schedule.id),
            started_at: Timestamp::utc(2026, 6, 5, 12, 0, 0).unwrap(),
            borg_command: Some(format!("borg create ::{long}")),
            run_id: Some("run-long".to_owned()),
        });
        handle_agent_message(&started, &agent.hostname, agent.id, &state).await;
        let started_report = reports_of(&pool, agent.id).await;
        assert_eq!(
            started_report
                .first()
                .and_then(|r| r.borg_command.as_ref())
                .map(|c| c.chars().count()),
            Some(cut_to(MAX_BORG_COMMAND_CHARS))
        );

        let log = wire(&AgentToServer::BackupLog {
            repo_id: RepoId(repo.id),
            schedule_id: Some(schedule.id),
            line: long.clone(),
        });
        handle_agent_message(&log, &agent.hostname, agent.id, &state).await;

        let msg = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-long"),
            BackupStatus::Warning,
        );
        let report = BackupReport {
            error_message: Some(long.clone()),
            warnings: vec![long.clone(); MAX_WARNINGS + 1],
            borg_command: Some(long.clone()),
            archive_name: Some("a".repeat(MAX_ARCHIVE_NAME_CHARS + 1)),
            ..report_in(&msg)
        };
        let completed = wire(&AgentToServer::BackupCompleted {
            report,
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        });
        handle_agent_message(&completed, &agent.hostname, agent.id, &state).await;

        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Check)
            .await;
        let check = wire(&AgentToServer::CheckCompleted {
            repo_id: RepoId(repo.id),
            success: false,
            duration_secs: 1,
            error_message: Some(long.clone()),
        });
        handle_agent_message(&check, &agent.hostname, agent.id, &state).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        let stored = reports_of(&pool, agent.id).await;
        assert_eq!(stored.len(), 1, "the result settles the started row");
        let stored = stored.first().unwrap();
        assert_eq!(
            stored.error_message.as_ref().map(|e| e.chars().count()),
            Some(cut_to(MAX_ERROR_MESSAGE_CHARS))
        );
        assert_eq!(stored.warnings.len(), MAX_WARNINGS + 1);
        assert_eq!(
            stored.warnings.first().map(|w| w.chars().count()),
            Some(cut_to(MAX_WARNING_CHARS))
        );
        assert_eq!(
            stored.warnings.last().map(String::as_str),
            Some("1 more warning not shown")
        );
        assert_eq!(
            stored.archive_name, None,
            "an archive name is dropped rather than cut to some other archive's"
        );
        let events = drain_ui(&mut ui);
        assert!(events.iter().any(|event| matches!(
            event,
            ServerToUi::BackupStarted {
                archive_name: None,
                ..
            }
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ServerToUi::BackupCompleted { report, .. } if report.archive_name.is_none()
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ServerToUi::BackupLog { line, .. }
                if line.chars().count() == cut_to(MAX_BACKUP_LOG_LINE_CHARS)
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ServerToUi::CheckCompleted { error_message: Some(error), .. }
                if error.chars().count() == cut_to(MAX_ERROR_MESSAGE_CHARS)
        )));
    }

    /// A verify result from the agent that owns the repository settles
    /// whoever waits on it and is pushed to the UI; one from another agent is
    /// dropped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_verify_result_is_published_and_pushed_only_for_the_owner(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "verify-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();
        let verified = wire(&AgentToServer::VerifyCompleted {
            repo_id: RepoId(repo.id),
            success: false,
            duration_secs: 9,
            error_message: Some("archive data mismatch".into()),
            files_verified: 12,
        });

        for sender in [rogue.id, agent.id] {
            state
                .registry
                .expect_result(sender, repo.id, AwaitedResult::Verify)
                .await;
        }
        handle_agent_message(&verified, &rogue.hostname, rogue.id, &state).await;
        assert!(outcomes.try_recv().is_err());
        assert!(drain_ui(&mut ui).is_empty());

        handle_agent_message(&verified, &agent.hostname, agent.id, &state).await;
        let outcome = outcomes.try_recv().expect("the result is published");
        assert!(!outcome.success);
        let pushed = drain_ui(&mut ui);
        assert!(pushed.iter().any(|event| matches!(
            event,
            ServerToUi::VerifyCompleted { target_name, error_message, .. }
                if target_name == "handler-test-repo"
                    && error_message.as_deref() == Some("archive data mismatch")
        )));
        assert!(matches!(pushed.last(), Some(ServerToUi::DataChanged)));
    }

    /// A status update is only logged, but still checked against the
    /// repositories the agent backs up: one for another agent's repository
    /// records a security violation.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_status_update_for_a_foreign_repository_is_a_violation(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "status-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let update = |repo_id| {
            wire(&AgentToServer::StatusUpdate {
                repo_id: RepoId(repo_id),
                status: shared::types::AgentStatus::Online,
            })
        };

        handle_agent_message(&update(repo.id), &agent.hostname, agent.id, &state).await;
        handle_agent_message(&update(repo.id), &rogue.hostname, rogue.id, &state).await;

        let violations: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM system_events WHERE event_type = \
             'security_violation'"
        )
        .fetch_one(&pool)
        .await
        .expect("count violations");
        assert_eq!(violations, 1);
    }

    fn vm(name: &str) -> shared::vm::DiscoveredVm {
        shared::vm::DiscoveredVm {
            name: name.into(),
            state: shared::vm::VmState::Running,
            mode: shared::vm::VmSnapshotMode::Incremental,
            disk_count: 1,
            disk_bytes: 4096,
        }
    }

    /// A VM scan is recorded and handed to whoever asked for it; a failed
    /// scan is handed over as it is without replacing what was recorded, and
    /// a scan nobody asked for (sent on connect) is only recorded.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_vm_scan_is_recorded_and_answered(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-scan-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_scans
            .insert("scan-1".to_owned(), agent.id, tx)
            .await;
        let scan = wire(&AgentToServer::VmScanResult {
            request_id: Some("scan-1".into()),
            vms: vec![vm("web01")],
            error: None,
        });
        handle_agent_message(&scan, &agent.hostname, agent.id, &state).await;
        let (vms, error) = rx.await.expect("the scan is answered");
        assert_eq!((vms.len(), error), (1, None));

        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_scans
            .insert("scan-2".to_owned(), agent.id, tx)
            .await;
        let failed = wire(&AgentToServer::VmScanResult {
            request_id: Some("scan-2".into()),
            vms: Vec::new(),
            error: Some("libvirt is not running".into()),
        });
        handle_agent_message(&failed, &agent.hostname, agent.id, &state).await;
        let (_, error) = rx.await.expect("the failure is answered");
        assert_eq!(error.as_deref(), Some("libvirt is not running"));

        let unprompted = wire(&AgentToServer::VmScanResult {
            request_id: None,
            vms: vec![vm("web01"), vm("db01")],
            error: None,
        });
        handle_agent_message(&unprompted, &agent.hostname, agent.id, &state).await;

        let recorded: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM agent_vms WHERE agent_id = $1",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count VMs");
        assert_eq!(recorded, 2);
    }

    fn snapshot_outcome(name: &str, error: Option<&str>) -> shared::vm::VmSnapshotOutcome {
        shared::vm::VmSnapshotOutcome {
            name: name.into(),
            action: shared::vm::VmRunAction::Increment,
            mode: shared::vm::VmSnapshotMode::Incremental,
            staged_bytes: 2048,
            chain_length: 3,
            error: error.map(str::to_owned),
        }
    }

    /// The answer to a borg check replaces what the agent last reported and
    /// tells the open UIs to refresh.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_borg_status_answer_is_kept_and_pushed_to_the_ui(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "borg-status-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let mut ui = state.ui_broadcast.subscribe();
        let status = shared::borg::BorgStatus::Available {
            version: "1.4.1".into(),
        };

        handle_agent_message(
            &wire(&AgentToServer::BorgStatus {
                status: status.clone(),
            }),
            &agent.hostname,
            agent.id,
            &state,
        )
        .await;

        assert_eq!(state.registry.borg(agent.id).await, Some(status));
        assert!(matches!(
            ui.try_recv(),
            Ok(shared::protocol::ServerToUi::DataChanged)
        ));
    }

    /// An agent that has borg 2 is sent its config again, which may lack the
    /// repositories that need it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_borg_2_is_kept_and_answered_with_the_config(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "borg-2-host", None, "hash", None, None)
            .await
            .unwrap();
        let state = build_test_state(pool);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let mut ui = state.ui_broadcast.subscribe();
        let status = shared::borg::BorgStatus::available("2.0.0b25".to_owned());
        let report = AgentToServer::Borg2Status {
            status: status.clone(),
        };

        handle_agent_message(&wire(&report), &agent.hostname, agent.id, &state).await;

        assert_eq!(state.registry.borg_2(agent.id).await, Some(status));
        assert!(matches!(
            ui.try_recv(),
            Ok(shared::protocol::ServerToUi::DataChanged)
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(_))
        ));
    }

    /// A VM snapshot report from a backup run records every outcome.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_vm_snapshot_report_is_recorded(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-report-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let report = wire(&AgentToServer::VmSnapshotReport {
            schedule_id: None,
            outcomes: vec![
                snapshot_outcome("web01", None),
                snapshot_outcome("db01", Some("disk busy")),
            ],
        });

        handle_agent_message(&report, &agent.hostname, agent.id, &state).await;

        let staged: Vec<i64> = sqlx::query_scalar!(
            "SELECT staged_bytes FROM agent_vms WHERE agent_id = $1",
            agent.id
        )
        .fetch_all(&pool)
        .await
        .expect("read outcomes");
        assert_eq!(staged, vec![2048, 2048]);
    }

    /// A failed manual VM snapshot is still handed to whoever asked for it,
    /// error and all.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_vm_stage_is_answered(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-stage-fail", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_stages
            .insert("stage-1".to_owned(), agent.id, tx)
            .await;

        let stage = wire(&AgentToServer::VmStageResult {
            request_id: Some("stage-1".into()),
            outcome: snapshot_outcome("web01", Some("no space left")),
        });
        handle_agent_message(&stage, &agent.hostname, agent.id, &state).await;

        let outcome = rx.await.expect("the stage is answered");
        assert_eq!(outcome.error.as_deref(), Some("no space left"));
    }

    /// When the database is gone, VM scans, snapshot reports and stages are
    /// still answered; only recording them fails, and that is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn vm_results_the_database_rejects_are_still_answered(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-db-down", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let (scan_tx, scan_rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_scans
            .insert("scan".to_owned(), agent.id, scan_tx)
            .await;
        let (stage_tx, stage_rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_stages
            .insert("stage".to_owned(), agent.id, stage_tx)
            .await;
        pool.close().await;

        let messages = [
            AgentToServer::VmScanResult {
                request_id: Some("scan".into()),
                vms: vec![vm("web01")],
                error: None,
            },
            AgentToServer::VmSnapshotReport {
                schedule_id: Some(1),
                outcomes: vec![snapshot_outcome("web01", None)],
            },
            AgentToServer::VmStageResult {
                request_id: Some("stage".into()),
                outcome: snapshot_outcome("web01", None),
            },
        ];
        for msg in &messages {
            handle_agent_message(&wire(msg), &agent.hostname, agent.id, &state).await;
        }

        assert_eq!(scan_rx.await.expect("the scan is answered").0.len(), 1);
        assert_eq!(stage_rx.await.expect("the stage is answered").name, "web01");
    }

    /// Encryption-migration and delete-archives results reach whoever waits
    /// on them; a result nobody waits on (a repeat, or a request that timed
    /// out) is dropped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn migration_and_delete_results_are_answered_once(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "answers-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let (migrated_tx, migrated_rx) = tokio::sync::oneshot::channel();
        state
            .pending_migrations
            .insert("migrate-1".to_owned(), agent.id, migrated_tx)
            .await;
        let (deleted_tx, deleted_rx) = tokio::sync::oneshot::channel();
        state
            .pending_deletes
            .insert("delete-1".to_owned(), agent.id, deleted_tx)
            .await;
        let migrated = wire(&AgentToServer::MigrateEncryptionCompleted {
            request_id: "migrate-1".into(),
            success: true,
            error_message: None,
        });
        let deleted = wire(&AgentToServer::DeleteArchivesResult {
            request_id: "delete-1".into(),
            success: true,
            deleted_count: 3,
            error_message: None,
        });

        for msg in [&migrated, &deleted, &migrated, &deleted] {
            handle_agent_message(msg, &agent.hostname, agent.id, &state).await;
        }

        assert_eq!(
            migrated_rx.await.expect("the migration is answered"),
            (true, None)
        );
        assert_eq!(
            deleted_rx.await.expect("the delete is answered"),
            (true, 3, None)
        );
    }

    /// A dry-run result nobody waits on is dropped without effect.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_unexpected_dry_run_result_is_dropped(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "dry-run-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();

        let result = wire(&AgentToServer::DryRunResult {
            request_id: "never-asked".into(),
            files: Vec::new(),
            total_size: 0,
            error_message: None,
        });
        handle_agent_message(&result, &agent.hostname, agent.id, &state).await;

        assert!(drain_ui(&mut ui).is_empty());
    }

    /// A live file nobody asked for is dropped with a warning.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_unexpected_live_file_is_dropped(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "live-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);

        let read = wire(&AgentToServer::LiveFileRead {
            request_id: "never-asked".into(),
            file: shared::live_file::LiveFile::Binary,
        });
        let logs = crate::test_support::warnings_while(Box::pin(handle_agent_message(
            &read,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(crate::test_support::logged(
            &logs,
            "unexpected LiveFileRead with no pending request"
        ));
        // With nothing listening for warnings, it is dropped all the same.
        handle_agent_message(&read, &agent.hostname, agent.id, &state).await;
    }

    /// What a restore test found reaches whoever waits on it, an agent that
    /// could not run it says so, and a report nobody asked for is dropped
    /// with a warning.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_restore_test_is_answered_with_what_it_found(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "tested-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let (found_tx, found_rx) = tokio::sync::oneshot::channel();
        let (refused_tx, refused_rx) = tokio::sync::oneshot::channel();
        let pending = &state.pending_restore_tests;
        pending.insert("found".to_owned(), agent.id, found_tx).await;
        pending
            .insert("refused".to_owned(), agent.id, refused_tx)
            .await;
        let found = wire(&AgentToServer::RestoreTestCompleted {
            request_id: "found".into(),
            report: shared::restore_test::RestoreTestReport {
                files_verified: 2,
                bytes_verified: 9,
                failure: Some("etc/hosts: size differs".to_owned()),
            },
        });
        let refused = wire(&AgentToServer::OperationFailed {
            request_id: "refused".into(),
            error: "restores are off".into(),
        });
        for msg in [&found, &refused] {
            handle_agent_message(msg, &agent.hostname, agent.id, &state).await;
        }

        let report = found_rx.await.unwrap().unwrap();
        assert_eq!(report.files_verified, 2);
        assert_eq!(report.failure.as_deref(), Some("etc/hosts: size differs"));
        assert_eq!(
            refused_rx.await.unwrap(),
            Err("restores are off".to_owned())
        );
        let logs = crate::test_support::warnings_while(Box::pin(handle_agent_message(
            &found,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;
        assert!(crate::test_support::logged(
            &logs,
            "unexpected RestoreTestCompleted with no pending request"
        ));
    }

    /// Whatever text of an agent's ends up in the server's log stays on its
    /// line, so an agent cannot forge an entry there.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_cannot_forge_a_log_line(pool: PgPool) {
        const FORGED: &str = "x\nFORGED entry";
        let agent = crate::db::insert_agent(&pool, "forging-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool);
        let text = || FORGED.to_owned();
        let (others_tx, _others_rx) = tokio::sync::oneshot::channel();
        state
            .pending_dryruns
            .insert(text(), agent.id.saturating_add(1), others_tx)
            .await;

        let messages = [
            AgentToServer::VmScanResult {
                request_id: None,
                vms: Vec::new(),
                error: Some(text()),
            },
            AgentToServer::VmStageResult {
                request_id: None,
                outcome: shared::vm::VmSnapshotOutcome {
                    name: text(),
                    action: shared::vm::VmRunAction::Skipped,
                    mode: shared::vm::VmSnapshotMode::Incremental,
                    staged_bytes: 0,
                    chain_length: 0,
                    error: Some(text()),
                },
            },
            AgentToServer::VmBuildResult {
                request_id: text(),
                outcome: None,
                error: Some(text()),
            },
            AgentToServer::RestartFailed {
                error_message: text(),
            },
            AgentToServer::BackupRejected {
                repo_id: RepoId(1),
                reason: text(),
            },
            AgentToServer::RestoreCompleted {
                request_id: text(),
                success: true,
                files_restored: 0,
                error_message: None,
            },
            AgentToServer::MigrateEncryptionCompleted {
                request_id: text(),
                success: true,
                error_message: None,
            },
            // This one is a request sent to another agent.
            AgentToServer::DryRunResult {
                request_id: text(),
                files: Vec::new(),
                total_size: 0,
                error_message: None,
            },
            AgentToServer::DryRunResult {
                request_id: format!("{FORGED} 2"),
                files: Vec::new(),
                total_size: 0,
                error_message: None,
            },
            AgentToServer::LiveFileRead {
                request_id: text(),
                file: shared::live_file::LiveFile::Binary,
            },
            AgentToServer::RestoreTestCompleted {
                request_id: text(),
                report: shared::restore_test::RestoreTestReport {
                    files_verified: 0,
                    bytes_verified: 0,
                    failure: None,
                },
            },
            AgentToServer::OperationFailed {
                request_id: format!("{FORGED} 3"),
                error: text(),
            },
            AgentToServer::UnsupportedMessage {
                request_id: format!("{FORGED} 4"),
                message_type: text(),
            },
            AgentToServer::UpdateStaged {
                request_id: text(),
                version: text(),
            },
            AgentToServer::DeleteArchivesResult {
                request_id: text(),
                success: true,
                deleted_count: 0,
                error_message: None,
            },
        ];
        for message in &messages {
            let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
                handle_agent_message(&wire(message), &agent.hostname, agent.id, &state),
            ))
            .await;
            assert!(logs.contains("FORGED entry"), "{message:?} logs nothing");
            assert!(
                !logs.lines().any(|line| line.starts_with("FORGED")),
                "{message:?}: {logs}"
            );
        }
    }

    /// Messages the server only logs - a second Hello, a failed restart, a
    /// repository initialised on the agent's own initiative, answers that
    /// belong to an HTTP request's own channel - and text that is not a
    /// message at all change nothing.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn messages_the_server_only_logs_change_nothing(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "log-only-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let mut ui = state.ui_broadcast.subscribe();
        let mut outcomes = state.completion_bus.subscribe();

        let messages = [
            wire(&AgentToServer::Hello {
                hostname: agent.hostname.clone(),
                token: "ignored".into(),
                agent_version: "1.0.0".into(),
                agent_git_sha: None,
                agent_build_time: None,
                agent_commit_count: None,
                supports_restart: false,
                restart_unavailable_reason: None,
                instance_id: None,
                snapshot_tools: Vec::new(),
                vss_snapshots: false,
                borg: None,
                running_backups: None,
            }),
            wire(&AgentToServer::RestartFailed {
                error_message: "systemd refused".into(),
            }),
            wire(&AgentToServer::InitRepoCompleted {
                repo_path: "/backup/new".into(),
                success: true,
                error_message: None,
            }),
            wire(&AgentToServer::SearchResult {
                request_id: "search-1".into(),
                entries: Vec::new(),
                done: true,
            }),
            "not a message".to_owned(),
        ];
        for msg in &messages {
            handle_agent_message(msg, &agent.hostname, agent.id, &state).await;
        }

        assert!(drain_ui(&mut ui).is_empty());
        assert!(outcomes.try_recv().is_err());
        let events: i64 = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM system_events")
            .fetch_one(&pool)
            .await
            .expect("count events");
        assert_eq!(events, 0);
    }

    /// Frames a fake agent socket has been sent, in order.
    pub(super) type SentFrames = std::sync::Arc<std::sync::Mutex<Vec<Message>>>;

    /// The sending half of a fake agent socket that records every frame.
    pub(super) fn recording_sink() -> (
        impl Sink<Message, Error = std::io::Error> + Unpin,
        SentFrames,
    ) {
        let sent = SentFrames::default();
        let sink = Box::pin(futures_util::sink::unfold(
            std::sync::Arc::clone(&sent),
            |sent: SentFrames, frame: Message| async move {
                sent.lock().unwrap().push(frame);
                Ok::<_, std::io::Error>(sent)
            },
        ));
        (sink, sent)
    }

    /// The sending half of a fake agent socket whose peer has gone: every
    /// send fails, and keeps failing.
    fn failing_sink() -> impl Sink<Message, Error = std::io::Error> + Unpin {
        futures_util::sink::drain::<Message>()
            .sink_map_err(|never| match never {})
            .with_flat_map(|_frame: Message| {
                futures_util::stream::iter([Err(std::io::Error::other("connection reset by peer"))])
            })
    }

    /// The receiving half of a fake agent socket: `frames`, then the end of
    /// the connection.
    fn frames(frames: Vec<Message>) -> impl Stream<Item = Result<Message, std::io::Error>> + Unpin {
        futures_util::stream::iter(frames.into_iter().map(Ok))
    }

    /// The receiving half of a fake agent socket that sends `frames` and then
    /// stays open.
    fn frames_then_open(
        frames: Vec<Message>,
    ) -> impl Stream<Item = Result<Message, std::io::Error>> + Unpin {
        futures_util::stream::iter(frames.into_iter().map(Ok))
            .chain(futures_util::stream::pending())
    }

    /// The `ServerToAgent` messages among `sent`, decoded.
    fn sent_messages(sent: &SentFrames) -> Vec<ServerToAgent> {
        sent.lock()
            .unwrap()
            .iter()
            .filter_map(|frame| match frame {
                Message::Text(text) => serde_json::from_str(text.as_str()).ok(),
                _ => None,
            })
            .collect()
    }

    /// The reason of the close frame among `sent`, if any.
    pub(super) fn close_reason(sent: &SentFrames) -> Option<String> {
        close_frame(sent).map(|close| close.reason.to_string())
    }

    /// The close frame among `sent`, if any.
    fn close_frame(sent: &SentFrames) -> Option<CloseFrame> {
        sent.lock().unwrap().iter().find_map(|frame| match frame {
            Message::Close(Some(close)) => Some(close.clone()),
            _ => None,
        })
    }

    fn hello_frame(hostname: &str, token: &str) -> Message {
        hello_frame_holding(hostname, token, None)
    }

    /// A Hello from process `instance-1` naming `running_backups` as the
    /// runs it holds.
    fn hello_frame_holding(
        hostname: &str,
        token: &str,
        running_backups: Option<Vec<String>>,
    ) -> Message {
        Message::Text(
            wire(&AgentToServer::Hello {
                hostname: hostname.into(),
                token: token.into(),
                agent_version: "1.0.0".into(),
                agent_git_sha: None,
                agent_build_time: None,
                agent_commit_count: None,
                supports_restart: true,
                restart_unavailable_reason: None,
                instance_id: Some("instance-1".into()),
                snapshot_tools: Vec::new(),
                vss_snapshots: false,
                borg: None,
                running_backups,
            })
            .into(),
        )
    }

    const SOCKET_TOKEN: &str = "socket-test-token";

    /// An agent whose token is [`SOCKET_TOKEN`].
    async fn socket_agent(pool: &PgPool, hostname: &str) -> crate::db::AgentRow {
        let hash = bcrypt::hash(SOCKET_TOKEN, 4).expect("hash token");
        crate::db::insert_agent(pool, hostname, None, &hash, None, None)
            .await
            .expect("insert agent")
    }

    fn enroll_frame(hostname: &str, token: &str) -> Message {
        Message::Text(
            wire(&AgentToServer::Enroll {
                hostname: hostname.into(),
                domain: None,
                enrollment_token: token.into(),
            })
            .into(),
        )
    }

    const ENROLLMENT_TOKEN: &str = "enr_test-enrollment-token";

    /// A token created by an admin, with `lifetime` left (negative: already
    /// past) and optionally restricted to `hostname`.
    async fn enrollment_token(
        pool: &PgPool,
        plaintext: &str,
        lifetime: shared::time::SignedDuration,
        hostname: Option<&str>,
    ) -> i64 {
        let admin =
            crate::test_support::insert_auth_user(pool, &format!("admin-{plaintext}")).await;
        crate::db::enrollment_tokens::insert_enrollment_token(
            pool,
            &crate::db::enrollment_tokens::NewEnrollmentToken {
                token_hash: &crate::api::tokens::hash_token(plaintext),
                hint: "enr_test",
                created_by: admin.user_id,
                expires_at: shared::time::Timestamp::now().saturating_add(lifetime),
                hostname,
                tag_ids: &[],
            },
        )
        .await
        .expect("insert enrollment token")
        .id
    }

    /// What the server answered an enrollment with.
    async fn enroll_answer(state: &AppState, hostname: &str, token: &str) -> ServerToAgent {
        let (sink, sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![enroll_frame(hostname, token)]),
            state.clone(),
        ))
        .await;
        sent_messages(&sent)
            .into_iter()
            .next()
            .expect("the server answers an enrollment")
    }

    fn assert_refused(answer: &ServerToAgent) {
        let json = serde_json::to_value(answer).expect("serialize");
        assert_eq!(
            json.pointer("/type"),
            Some(&serde_json::json!("EnrollRefused")),
            "{answer:?}"
        );
        assert_eq!(
            json.pointer("/payload/reason"),
            Some(&serde_json::json!(shared::enrollment::ENROLLMENT_REFUSED))
        );
    }

    /// A host with a valid token gets an agent token it can connect with, and
    /// the use is audited without either token.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_host_enrolls_with_a_token_and_then_authenticates(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());

        let ServerToAgent::Enrolled { token } =
            enroll_answer(&state, "enrolled-host", ENROLLMENT_TOKEN).await
        else {
            panic!("the host was not enrolled");
        };

        assert!(token.len() >= 64, "an agent token carries 32 random bytes");
        assert!(
            verify_agent_token(&pool, "enrolled-host", &token)
                .await
                .is_some(),
            "the agent connects with the token it was given"
        );
        let events = crate::test_support::audit_events(&pool).await;
        assert_eq!(
            serde_json::to_value(&events).expect("serialize"),
            serde_json::json!([{
                "action": "use_enrollment_token",
                "details": { "hostname": "enrolled-host", "domain": null },
            }])
        );
        let logged = format!("{events:?}");
        assert!(!logged.contains(&token) && !logged.contains(ENROLLMENT_TOKEN));

        let tokens = crate::db::enrollment_tokens::list_enrollment_tokens(&pool)
            .await
            .unwrap();
        let listed: Vec<(shared::enrollment::EnrollmentTokenStatus, Option<&str>)> = tokens
            .iter()
            .map(|t| {
                (
                    t.status(shared::time::Timestamp::now()),
                    t.used_by.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [(
                shared::enrollment::EnrollmentTokenStatus::Used,
                Some("enrolled-host")
            )]
        );
    }

    /// A hostname or domain the server cannot register is refused with the reason, and
    /// the token is not spent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_unacceptable_hostname_or_domain_is_refused_and_keeps_the_token(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool);
        let too_long = "h".repeat(300);

        let blank = enroll_answer(&state, "", ENROLLMENT_TOKEN).await;
        let long_name = enroll_answer(&state, &too_long, ENROLLMENT_TOKEN).await;
        let (sink, sent) = recording_sink();
        let long_domain = Message::Text(
            wire(&AgentToServer::Enroll {
                hostname: "fine-host".into(),
                domain: Some(too_long.clone()),
                enrollment_token: ENROLLMENT_TOKEN.into(),
            })
            .into(),
        );
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![long_domain]),
            state.clone(),
        ))
        .await;

        for answer in [blank, long_name] {
            assert!(matches!(answer, ServerToAgent::EnrollRefused { .. }));
        }
        assert!(matches!(
            sent_messages(&sent).as_slice(),
            [ServerToAgent::EnrollRefused { .. }]
        ));
        assert!(matches!(
            enroll_answer(&state, "fine-host", ENROLLMENT_TOKEN).await,
            ServerToAgent::Enrolled { .. }
        ));
    }

    /// An enrollment naming a hostname that holds a line break, a control
    /// sequence or a right-to-left override is refused like such a `Hello`:
    /// before the hostname is logged or stored, and without spending the
    /// token.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_enrollment_with_an_unusable_hostname_is_refused_unlogged(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());
        let forged = "forged-host\n2026-01-01T00:00:00Z INFO admin logged in";
        let ansi = "ansi-host\u{1b}[2J";
        let reversed = "reversed-host\u{202e}";

        for hostname in [forged, ansi, reversed] {
            let (answer, logs) = crate::test_support::formatted_logs_while(Box::pin(
                enroll_answer(&state, hostname, ENROLLMENT_TOKEN),
            ))
            .await;
            assert!(
                matches!(&answer, ServerToAgent::EnrollRefused { reason } if !reason.contains("-host")),
                "{answer:?}"
            );
            assert!(
                logs.contains("enrollment refused for its hostname or domain"),
                "{logs}"
            );
            for part in [
                "forged-host",
                "admin logged in",
                "ansi-host",
                "reversed-host",
            ] {
                assert!(!logs.contains(part), "{logs}");
            }
        }

        let agents = crate::db::list_agents(&pool, true)
            .await
            .expect("list agents");
        assert!(agents.is_empty(), "{} stored", agents.len());
        assert!(matches!(
            enroll_answer(&state, "fine-host", ENROLLMENT_TOKEN).await,
            ServerToAgent::Enrolled { .. }
        ));
    }

    /// An enrollment whose domain holds a line break, a control sequence or a
    /// direction override is refused without the domain being logged or
    /// stored, and its token is not spent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_enrollment_with_an_unusable_domain_is_refused_unlogged(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());
        let request = enroll_frame("domain-host", ENROLLMENT_TOKEN);

        for domain in [
            "forged.example\n2026-01-01T00:00:00Z INFO admin logged in",
            "ansi.example\u{1b}[2J",
            "reversed.example\u{202e}",
        ] {
            let (sink, sent) = recording_sink();
            let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
                ClientIp::default(),
                sink,
                frames(vec![with_payload_field(&request, "domain", domain)]),
                state.clone(),
            )))
            .await;
            let answers = sent_messages(&sent);
            assert!(
                matches!(answers.as_slice(), [ServerToAgent::EnrollRefused { reason }] if !reason.contains(".example")),
                "{answers:?}"
            );
            assert!(
                logs.contains("enrollment refused for its hostname or domain"),
                "{logs}"
            );
            for part in [
                "forged.example",
                "admin logged in",
                "ansi.example",
                "reversed.example",
            ] {
                assert!(!logs.contains(part), "{logs}");
            }
        }

        assert_eq!(
            crate::db::list_agents(&pool, true)
                .await
                .map(|agents| agents.len())
                .ok(),
            Some(0)
        );
        let unspent = enroll_answer(&state, "domain-host", ENROLLMENT_TOKEN).await;
        assert!(
            matches!(unspent, ServerToAgent::Enrolled { .. }),
            "{unspent:?}"
        );
    }

    /// A database that rejects the write refuses the enrollment without telling
    /// the host why, and does not spend the token.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_database_failure_refuses_the_enrollment(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        reject_writes(&pool, WriteRejecting::EnrollmentTokens).await;
        let state = build_test_state(pool);

        let answer = enroll_answer(&state, "db-down-host", ENROLLMENT_TOKEN).await;

        assert_eq!(
            serde_json::to_value(&answer).expect("serialize"),
            serde_json::json!({
                "type": "EnrollRefused",
                "payload": { "reason": "enrollment failed" },
            })
        );
    }

    /// An Enroll after the handshake is not a second way in: it is logged and
    /// ignored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_enroll_after_the_handshake_is_ignored(pool: PgPool) {
        socket_agent(&pool, "enrolled-twice").await;
        let state = build_test_state(pool);
        let (sink, sent) = recording_sink();

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![
                hello_frame("enrolled-twice", SOCKET_TOKEN),
                enroll_frame("enrolled-twice", ENROLLMENT_TOKEN),
            ]),
            state,
        )))
        .await;

        assert!(logs.contains("unexpected Enroll after handshake"), "{logs}");
        assert!(
            sent_messages(&sent)
                .iter()
                .all(|message| !matches!(message, ServerToAgent::Enrolled { .. }))
        );
    }

    /// The tags a token carries land on the agent that uses it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_enrolled_agent_gets_the_tags_of_its_token(pool: PgPool) {
        let tag = crate::db::insert_tag(&pool, "enrolled-tag", "#336699", "agent")
            .await
            .unwrap();
        let admin = crate::test_support::insert_auth_user(&pool, "tagging-admin").await;
        crate::db::enrollment_tokens::insert_enrollment_token(
            &pool,
            &crate::db::enrollment_tokens::NewEnrollmentToken {
                token_hash: &crate::api::tokens::hash_token(ENROLLMENT_TOKEN),
                hint: "enr_test",
                created_by: admin.user_id,
                expires_at: shared::time::Timestamp::now()
                    .saturating_add(shared::time::SignedDuration::from_secs(3600)),
                hostname: None,
                tag_ids: &[tag.id],
            },
        )
        .await
        .unwrap();
        let state = build_test_state(pool.clone());

        assert!(matches!(
            enroll_answer(&state, "tagged-host", ENROLLMENT_TOKEN).await,
            ServerToAgent::Enrolled { .. }
        ));

        let agents = crate::db::list_all_agent_tags(&pool).await.unwrap();
        let names: Vec<&str> = agents.iter().map(|t| t.tag_name.as_str()).collect();
        assert_eq!(names, ["enrolled-tag"]);
    }

    /// A token is spent by the first host that uses it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_cannot_be_used_twice(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());

        let first = enroll_answer(&state, "first-host", ENROLLMENT_TOKEN).await;
        let second = enroll_answer(&state, "second-host", ENROLLMENT_TOKEN).await;

        assert!(matches!(first, ServerToAgent::Enrolled { .. }));
        assert_refused(&second);
        assert!(
            matches!(
                crate::db::get_agent_token_hashes(&pool, "second-host").await,
                Err(crate::error::ApiError::NotFound(_))
            ),
            "the second host was not registered"
        );
    }

    /// Two hosts racing for one token: exactly one gets it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_one_of_two_simultaneous_hosts_gets_the_token(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());

        let (a, b) = tokio::join!(
            enroll_answer(&state, "racer-a", ENROLLMENT_TOKEN),
            enroll_answer(&state, "racer-b", ENROLLMENT_TOKEN),
        );

        let enrolled = [a, b]
            .iter()
            .filter(|answer| matches!(answer, ServerToAgent::Enrolled { .. }))
            .count();
        assert_eq!(enrolled, 1);
    }

    /// A token past its lifetime is refused, as is one that never existed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_expired_or_unknown_token_is_refused(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(-1),
            None,
        )
        .await;
        let state = build_test_state(pool.clone());

        assert_refused(&enroll_answer(&state, "late-host", ENROLLMENT_TOKEN).await);
        assert_refused(&enroll_answer(&state, "late-host", "enr_never-issued").await);
    }

    /// A revoked token is refused.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_revoked_token_is_refused(pool: PgPool) {
        let id = enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        assert!(
            crate::db::enrollment_tokens::revoke_enrollment_token(&pool, id)
                .await
                .unwrap()
        );
        let state = build_test_state(pool);

        assert_refused(&enroll_answer(&state, "revoked-host", ENROLLMENT_TOKEN).await);
    }

    /// A token restricted to one hostname is refused for any other, and stays
    /// usable for the right one.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_bound_to_a_hostname_only_works_for_it(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            Some("db-02"),
        )
        .await;
        let state = build_test_state(pool);

        assert_refused(&enroll_answer(&state, "web-01", ENROLLMENT_TOKEN).await);
        assert!(matches!(
            enroll_answer(&state, "db-02", ENROLLMENT_TOKEN).await,
            ServerToAgent::Enrolled { .. }
        ));
    }

    /// Hostnames match without regard to case, as they do when an agent logs in: a
    /// token restricted to `DB-02` is for the host that reports itself as `db-02`.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_bound_to_a_hostname_ignores_its_case(pool: PgPool) {
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            Some("DB-02"),
        )
        .await;
        let state = build_test_state(pool);

        assert_refused(&enroll_answer(&state, "web-01", ENROLLMENT_TOKEN).await);
        assert!(matches!(
            enroll_answer(&state, "db-02", ENROLLMENT_TOKEN).await,
            ServerToAgent::Enrolled { .. }
        ));
    }

    /// A hostname that is already registered cannot be enrolled again, and the
    /// failed attempt does not spend the token.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_taken_hostname_does_not_spend_the_token(pool: PgPool) {
        socket_agent(&pool, "taken-host").await;
        enrollment_token(
            &pool,
            ENROLLMENT_TOKEN,
            shared::time::SignedDuration::from_secs(3600),
            None,
        )
        .await;
        let state = build_test_state(pool);

        let taken = enroll_answer(&state, "taken-host", ENROLLMENT_TOKEN).await;
        let free = enroll_answer(&state, "free-host", ENROLLMENT_TOKEN).await;

        assert!(matches!(taken, ServerToAgent::EnrollRefused { .. }));
        assert!(matches!(free, ServerToAgent::Enrolled { .. }));
    }

    /// A connection whose first frame is not a Hello - another message, a
    /// binary frame, or nothing at all - is closed with the reason why.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_connection_that_does_not_start_with_hello_is_closed(pool: PgPool) {
        let state = build_test_state(pool);
        for first in [
            vec![Message::Text(wire(&AgentToServer::Pong).into())],
            vec![Message::Binary(vec![1, 2, 3].into())],
            Vec::new(),
        ] {
            let (sink, sent) = recording_sink();
            Box::pin(serve_agent(
                ClientIp::default(),
                sink,
                frames(first),
                state.clone(),
            ))
            .await;
            assert_eq!(
                close_reason(&sent).as_deref(),
                Some("expected Hello message")
            );
        }
    }

    /// The code of the close frame among `sent`, if any.
    pub(super) fn close_code(sent: &SentFrames) -> Option<u16> {
        close_frame(sent).map(|close| close.code)
    }

    /// RFC 6455's "Try Again Later", which agents reconnect after.
    pub(super) const TRY_AGAIN_LATER: u16 = 1013;

    /// A Hello naming a hostname that is too long, or that holds a line
    /// break or control sequence, is refused before the hostname is looked
    /// up, logged or stored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_hello_with_an_unusable_hostname_is_refused_unlogged(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let forged = "forged-host\n2026-01-01T00:00:00Z INFO admin logged in";
        let ansi = "ansi-host\u{1b}[2J";
        let long = "long-host".repeat(100);

        for hostname in [forged, ansi, long.as_str()] {
            let (sink, sent) = recording_sink();
            let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
                ClientIp::default(),
                sink,
                frames(vec![hello_frame(hostname, SOCKET_TOKEN)]),
                state.clone(),
            )))
            .await;
            assert_eq!(
                close_reason(&sent).as_deref(),
                Some(connection::INVALID_HOSTNAME_REASON)
            );
            assert!(
                logs.contains("agent reported an invalid hostname"),
                "{logs}"
            );
            for part in ["forged-host", "admin logged in", "ansi-host", "long-host"] {
                assert!(!logs.contains(part), "{logs}");
            }
        }

        let events: i64 = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM system_events")
            .fetch_one(&pool)
            .await
            .expect("count events");
        assert_eq!(events, 0);
    }

    /// A first frame built from `frame`, its payload's `field` set to `value`.
    fn with_payload_field(frame: &Message, field: &str, value: &str) -> Message {
        let mut message: serde_json::Value =
            serde_json::from_str(frame.to_text().unwrap()).unwrap();
        message
            .get_mut("payload")
            .and_then(serde_json::Value::as_object_mut)
            .unwrap()
            .insert(field.to_owned(), value.into());
        Message::Text(message.to_string().into())
    }

    /// A Hello whose version, commit or build time holds a line break, a
    /// control sequence or a direction override, or is too long, is refused
    /// with the code agents stop on, even with the right token. None of it
    /// is logged, and nothing of the Hello is stored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_hello_with_unusable_build_details_is_refused_unlogged(pool: PgPool) {
        let agent = socket_agent(&pool, "build-host").await;
        let state = build_test_state(pool.clone());
        let hello = hello_frame("build-host", SOCKET_TOKEN);
        let long = "long-build".repeat(30);
        let values = [
            "1.0\n2026-01-01T00:00:00Z INFO admin logged in",
            "ansi-build\u{1b}[2J",
            "reversed-build\u{202e}",
            long.as_str(),
        ];

        for field in ["agent_version", "agent_git_sha", "agent_build_time"] {
            for value in values {
                let (sink, sent) = recording_sink();
                let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
                    ClientIp::default(),
                    sink,
                    frames(vec![with_payload_field(&hello, field, value)]),
                    state.clone(),
                )))
                .await;
                assert_eq!(
                    (close_reason(&sent).as_deref(), close_code(&sent)),
                    (Some(connection::INVALID_BUILD_REASON), Some(4001)),
                    "{field}"
                );
                assert!(
                    logs.contains("agent reported invalid build details"),
                    "{logs}"
                );
                for part in [
                    "admin logged in",
                    "ansi-build",
                    "reversed-build",
                    "long-build",
                ] {
                    assert!(!logs.contains(part), "{logs}");
                }
            }
        }

        let stored = crate::db::get_agent_by_id(&pool, agent.id)
            .await
            .expect("agent");
        assert_eq!(
            (
                stored.last_seen_at,
                stored.agent_version,
                stored.agent_git_sha
            ),
            (None, None, None)
        );
    }

    /// Once one address has failed to authenticate too often, its next Hello
    /// is turned away with a code the agent retries after - even with the
    /// right token, which is not checked - and the refusal is not recorded
    /// again. Another address still gets in.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repeated_failed_hellos_from_one_address_are_throttled(pool: PgPool) {
        let agent = socket_agent(&pool, "throttled-host").await;
        let state = build_test_state(pool.clone());
        let attacker = ClientIp(Some(std::net::IpAddr::from([198, 51, 100, 7])));
        let hello_from = |client: ClientIp, token: &'static str| {
            let (sink, sent) = recording_sink();
            let session = serve_agent(
                client,
                sink,
                frames(vec![hello_frame("throttled-host", token)]),
                state.clone(),
            );
            async move {
                Box::pin(session).await;
                sent
            }
        };

        for _ in 0..AUTH_FAILURES_PER_WINDOW {
            let sent = hello_from(attacker, "wrong-token").await;
            assert_eq!(
                close_reason(&sent).as_deref(),
                Some("authentication failed")
            );
        }
        let failures = hello_from(attacker, "wrong-token").await;
        let throttled = hello_from(attacker, SOCKET_TOKEN).await;
        let other = hello_from(
            ClientIp(Some(std::net::IpAddr::from([198, 51, 100, 8]))),
            SOCKET_TOKEN,
        )
        .await;

        for sent in [&failures, &throttled] {
            assert_eq!(
                close_reason(sent).as_deref(),
                Some(connection::THROTTLED_REASON)
            );
            assert_eq!(close_code(sent), Some(TRY_AGAIN_LATER));
        }
        assert_eq!(close_reason(&other), None);
        let recorded: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM system_events WHERE event_type = 'auth_failed'"
        )
        .fetch_one(&pool)
        .await
        .expect("count failures");
        assert_eq!(
            recorded,
            i64::from(AUTH_FAILURES_PER_WINDOW),
            "only the failures that were checked are recorded"
        );
        let seen = crate::db::get_agent_by_id(&pool, agent.id)
            .await
            .expect("agent");
        assert!(seen.last_seen_at.is_some(), "the other address connected");
    }

    /// A close frame the peer can no longer take is only logged.
    #[tokio::test]
    async fn a_close_frame_that_cannot_be_sent_is_dropped() {
        let (output, logs) = crate::test_support::formatted_logs_while(Box::pin(send_close(
            &mut failing_sink(),
            "expected Hello message",
        )))
        .await;
        assert_eq!(output, ());
        assert!(logs.contains("ws send failed"), "{logs}");
    }

    /// A Hello with a token that matches no agent registered under its
    /// hostname - a wrong token, or a hostname nobody registered - is refused
    /// with a close frame and recorded as a failed authentication.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_hello_with_a_wrong_token_is_refused(pool: PgPool) {
        let agent = socket_agent(&pool, "known-host").await;
        let state = build_test_state(pool.clone());

        for (hostname, token) in [
            ("known-host", "wrong-token"),
            ("unknown-host", SOCKET_TOKEN),
        ] {
            let (sink, sent) = recording_sink();
            Box::pin(serve_agent(
                ClientIp::default(),
                sink,
                frames(vec![hello_frame(hostname, token)]),
                state.clone(),
            ))
            .await;
            assert_eq!(
                close_reason(&sent).as_deref(),
                Some("authentication failed")
            );
            assert!(sent_messages(&sent).is_empty());
        }
        assert!(!state.registry.is_connected(agent.id).await);

        let failures: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM system_events WHERE event_type = 'auth_failed'"
        )
        .fetch_one(&pool)
        .await
        .expect("count failures");
        assert_eq!(failures, 2);
    }

    /// Hostnames are case-insensitive: an agent registered as `Mixed-Case-Host`
    /// that reports its OS hostname as `mixed-case-host` is let in, and the
    /// server knows it by the name it was registered under.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_hello_matches_the_registered_hostname_whatever_its_case(pool: PgPool) {
        let agent = socket_agent(&pool, "Mixed-Case-Host").await;
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();

        let (sink, sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("mixed-case-host", SOCKET_TOKEN)]),
            state.clone(),
        ))
        .await;

        assert_eq!(close_reason(&sent), None);
        let pushed = drain_ui(&mut ui);
        assert!(
            pushed.iter().any(|e| matches!(
                e,
                ServerToUi::AgentConnected { hostname, agent_id }
                    if *hostname == agent.hostname && *agent_id == agent.id
            )),
            "{pushed:?}"
        );
    }

    /// With the database gone an agent cannot be authenticated; it is
    /// refused, and the failure to record that is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_cannot_connect_while_the_database_is_gone(pool: PgPool) {
        socket_agent(&pool, "db-down-host").await;
        let state = build_test_state(pool.clone());
        pool.close().await;

        let (sink, sent) = recording_sink();
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("db-down-host", SOCKET_TOKEN)]),
            state,
        )))
        .await;

        assert_eq!(
            close_reason(&sent).as_deref(),
            Some("authentication failed")
        );
        assert!(logs.contains("failed to insert system event"), "{logs}");
    }

    /// A connected agent's session: pings and binary frames are ignored, its
    /// messages are handled, the operation it was running is released when
    /// it goes, and the UI hears it connect and disconnect.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_session_runs_until_the_agent_goes(pool: PgPool) {
        let agent = socket_agent(&pool, "session-host").await;
        let state = build_test_state(pool.clone());
        let mut ui = state.ui_broadcast.subscribe();
        state
            .repo_op_tracker
            .set(
                7,
                shared::protocol::RepoOpKind::AgentBackup,
                agent.hostname.clone(),
                Some(agent.id),
            )
            .await;

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![
                hello_frame("session-host", SOCKET_TOKEN),
                Message::Ping(Vec::new().into()),
                Message::Binary(vec![0].into()),
                Message::Text(wire(&AgentToServer::Pong).into()),
            ]),
            state.clone(),
        ))
        .await;

        let pushed = drain_ui(&mut ui);
        assert!(
            pushed
                .iter()
                .any(|e| matches!(e, ServerToUi::AgentConnected { .. }))
        );
        assert!(pushed.iter().any(|e| matches!(
            e,
            ServerToUi::RepoOpChanged {
                repo_id: 7,
                op: None
            }
        )));
        assert!(matches!(
            pushed.last(),
            Some(ServerToUi::AgentDisconnected { .. })
        ));
        assert!(!state.registry.is_connected(agent.id).await);
        assert!(state.repo_op_tracker.get(7).await.is_none());
    }

    /// Shutting the server down ends every agent session.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn shutdown_ends_an_agent_session(pool: PgPool) {
        let agent = socket_agent(&pool, "shutdown-host").await;
        let state = build_test_state(pool);
        let (sink, _sent) = recording_sink();
        let session = tokio::spawn(serve_agent(
            ClientIp::default(),
            sink,
            frames_then_open(vec![hello_frame("shutdown-host", SOCKET_TOKEN)]),
            state.clone(),
        ));
        timeout(Duration::from_secs(10), async {
            while !state.registry.is_connected(agent.id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent connects");

        state.shutdown_token.cancel();

        timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends")
            .expect("the session does not panic");
        assert!(!state.registry.is_connected(agent.id).await);
    }

    /// Regenerating an agent's token or deleting the agent ends the session
    /// it has open: the connection leaves the registry, the agent is told
    /// why, and the UI learns it is gone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn revoking_an_agent_ends_its_session(pool: PgPool) {
        let agent = socket_agent(&pool, "revoked-host").await;
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();
        let (sink, sent) = recording_sink();
        let session = tokio::spawn(serve_agent(
            ClientIp::default(),
            sink,
            frames_then_open(vec![hello_frame("revoked-host", SOCKET_TOKEN)]),
            state.clone(),
        ));
        wait_for_agent_connected(&mut ui)
            .await
            .expect("the agent connects");

        assert!(state.registry.revoke(agent.id).await);
        assert!(!state.registry.is_connected(agent.id).await);

        timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends")
            .expect("the session does not panic");
        assert_eq!(
            close_reason(&sent).as_deref(),
            Some(connection::REVOKED_REASON)
        );
        assert!(
            drain_ui(&mut ui)
                .iter()
                .any(|e| matches!(e, ServerToUi::AgentDisconnected { .. }))
        );
    }

    /// A session whose token was being checked when it was revoked does not
    /// start, though the token matched when it was read.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_revoked_while_it_is_checked_opens_no_session(pool: PgPool) {
        let agent = socket_agent(&pool, "racing-host").await;
        let state = build_test_state(pool.clone());
        let lock = crate::test_support::lock_agents(&pool).await;
        let (sink, sent) = recording_sink();
        let session = tokio::spawn(serve_agent(
            ClientIp::default(),
            sink,
            frames_then_open(vec![hello_frame("racing-host", SOCKET_TOKEN)]),
            state.clone(),
        ));
        crate::test_support::wait_for_blocked_query(&pool).await;

        state.registry.revoke(agent.id).await;
        lock.commit().await.expect("release the lock");

        timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends")
            .expect("the session does not panic");
        assert!(!state.registry.is_connected(agent.id).await);
        assert_eq!(
            close_reason(&sent).as_deref(),
            Some(connection::REVOKED_REASON)
        );
    }

    /// Waits until the next `AgentConnected` reaches the UI broadcast.
    async fn wait_for_agent_connected(
        ui: &mut tokio::sync::broadcast::Receiver<ServerToUi>,
    ) -> Result<(), tokio::time::error::Elapsed> {
        timeout(Duration::from_secs(10), async {
            while !drain_ui(ui)
                .iter()
                .any(|e| matches!(e, ServerToUi::AgentConnected { .. }))
            {
                tokio::task::yield_now().await;
            }
        })
        .await
    }

    /// A connection that outlives its host's reboot is closed long after the
    /// agent reconnected; closing it must leave the live session registered
    /// and the UI told nothing about a disconnect.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_stale_session_closing_leaves_the_replacement_registered(pool: PgPool) {
        let agent = socket_agent(&pool, "rebooted-host").await;
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();
        let (close_stale, stale_closed) = tokio::sync::oneshot::channel::<()>();
        let stale_frames = Box::pin(
            frames(vec![hello_frame("rebooted-host", SOCKET_TOKEN)]).chain(
                futures_util::stream::once(stale_closed)
                    .filter_map(|_| std::future::ready(None::<Result<Message, std::io::Error>>)),
            ),
        );
        let (stale_sink, _stale_sent) = recording_sink();
        let stale = tokio::spawn(serve_agent(
            ClientIp::default(),
            stale_sink,
            stale_frames,
            state.clone(),
        ));
        // The live session must register after the stale one, or the stale
        // one would be the current connection when it closes.
        wait_for_agent_connected(&mut ui)
            .await
            .expect("the stale session connects");
        let (live_sink, _live_sent) = recording_sink();
        let live = tokio::spawn(serve_agent(
            ClientIp::default(),
            live_sink,
            frames_then_open(vec![hello_frame("rebooted-host", SOCKET_TOKEN)]),
            state.clone(),
        ));
        wait_for_agent_connected(&mut ui)
            .await
            .expect("the live session connects");

        close_stale.send(()).expect("the stale session is waiting");
        timeout(Duration::from_secs(10), stale)
            .await
            .expect("the stale session ends")
            .expect("the stale session does not panic");

        assert!(state.registry.is_connected(agent.id).await);
        assert!(drain_ui(&mut ui).is_empty());
        state.shutdown_token.cancel();
        timeout(Duration::from_secs(10), live)
            .await
            .expect("the live session ends")
            .expect("the live session does not panic");
    }

    /// A session whose agent can no longer be written to ends at the first
    /// message the server has for it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_session_ends_when_the_agent_cannot_be_written_to(pool: PgPool) {
        let agent = socket_agent(&pool, "gone-host").await;
        let state = build_test_state(pool);
        let session = tokio::spawn(serve_agent(
            ClientIp::default(),
            failing_sink(),
            frames_then_open(vec![hello_frame("gone-host", SOCKET_TOKEN)]),
            state.clone(),
        ));
        timeout(Duration::from_secs(10), async {
            while !state.registry.is_connected(agent.id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent connects");

        // Whichever message comes first ends it: this one, or the session's
        // own first ping.
        let _ = state.registry.send_to(agent.id, ServerToAgent::Ping).await;

        timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends")
            .expect("the session does not panic");
        assert!(!state.registry.is_connected(agent.id).await);
    }

    /// An agent that connects while its previous session is still registered
    /// replaces it, and every backup the old session had running is failed
    /// and settled for whoever waits on it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_replacing_session_fails_the_old_sessions_backups(pool: PgPool) {
        let agent = socket_agent(&pool, "replaced-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        let state = build_test_state(pool.clone());
        let (old_tx, _old_rx) = mpsc::channel(1);
        state
            .registry
            .register(agent.id, old_tx, false, None, None)
            .await;
        let mut outcomes = state.completion_bus.subscribe();

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("replaced-host", SOCKET_TOKEN)]),
            state,
        ))
        .await;

        let outcome = outcomes.try_recv().expect("the old backup is settled");
        assert_eq!((outcome.repo_id, outcome.success), (repo.id, false));
        let started: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM backup_reports WHERE agent_id = $1 AND status = \
             'started'",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count started");
        assert_eq!(started, 0);
    }

    /// An agent that comes back as a new process after its previous session
    /// already closed lost the backup it was running: that run is failed and
    /// its end announced, while a run it had not started yet is handed to the
    /// new process.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_restarted_agent_fails_the_backup_its_previous_process_was_running(pool: PgPool) {
        let agent = socket_agent(&pool, "restarted-host").await;
        let (_owner, repo, schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, run_id) VALUES ($1, $2, $3, now() - interval '1 hour', now(), 'started', \
             'run-lost'), ($1, $2, $3, now(), now(), 'pending', 'run-queued')",
            agent.id,
            repo.id,
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("insert started and pending runs");
        crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
            .await
            .expect("pin host key");
        let state = build_test_state(pool.clone());
        // The previous process connected and has since gone away.
        state
            .registry
            .record_instance(agent.id, Some("instance-0"))
            .await;
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        let (sink, sent) = recording_sink();
        let connection = tokio::spawn(serve_agent(
            ClientIp::default(),
            sink,
            frames_then_open(vec![hello_frame("restarted-host", SOCKET_TOKEN)]),
            state,
        ));
        timeout(Duration::from_secs(10), async {
            while !sent_messages(&sent).iter().any(|m| {
                matches!(
                    m,
                    ServerToAgent::RunBackupNow { run_id: Some(run_id), .. }
                        if run_id == "run-queued"
                )
            }) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the queued run is sent");
        connection.abort();

        let outcome = outcomes.try_recv().expect("the lost backup is settled");
        assert_eq!((outcome.repo_id, outcome.success), (repo.id, false));
        let statuses: Vec<(Option<String>, String)> = sqlx::query!(
            "SELECT run_id, status FROM backup_reports WHERE agent_id = $1 ORDER BY started_at",
            agent.id
        )
        .fetch_all(&pool)
        .await
        .expect("list reports")
        .into_iter()
        .map(|r| (r.run_id, r.status))
        .collect();
        assert_eq!(
            statuses,
            vec![
                (Some("run-lost".to_owned()), "failed".to_owned()),
                (Some("run-queued".to_owned()), "pending".to_owned()),
            ]
        );
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            ServerToUi::BackupStopped { repo_id, schedule_id: Some(s), .. }
                if *repo_id == repo.id && *s == schedule.id
        )));
    }

    /// The same agent process reconnecting before the server noticed its
    /// old socket was cut (a reverse proxy restarting) replaces that
    /// connection, but it is still running its backup and will report it:
    /// the backup is left running for that report.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_same_process_replacing_its_lingering_connection_keeps_its_backup(pool: PgPool) {
        let agent = socket_agent(&pool, "proxied-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        let state = build_test_state(pool.clone());
        let (old_tx, _old_rx) = mpsc::channel(1);
        state
            .registry
            .register(agent.id, old_tx, false, None, Some("instance-1".into()))
            .await;
        state
            .registry
            .record_instance(agent.id, Some("instance-1"))
            .await;
        let mut outcomes = state.completion_bus.subscribe();

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("proxied-host", SOCKET_TOKEN)]),
            state,
        ))
        .await;

        assert!(
            outcomes.try_recv().is_err(),
            "nothing announces the backup's end"
        );
        let started: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM backup_reports WHERE agent_id = $1 AND status = \
             'started'",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count started");
        assert_eq!(started, 1);
    }

    /// The same agent process reconnecting (a network blip) carried on with
    /// its backup, so the backup is left running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reconnecting_agent_process_keeps_its_running_backup(pool: PgPool) {
        let agent = socket_agent(&pool, "blip-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        let state = build_test_state(pool.clone());
        state
            .registry
            .record_instance(agent.id, Some("instance-1"))
            .await;

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("blip-host", SOCKET_TOKEN)]),
            state,
        ))
        .await;

        let started: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM backup_reports WHERE agent_id = $1 AND status = \
             'started'",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count started");
        assert_eq!(started, 1);
    }

    /// The same process reconnecting lists the runs it still holds; a
    /// `started` run it does not list is over (its borg was stopped, or it
    /// finished while the result was lost), so it is failed and its end
    /// announced instead of staying "running" until someone cancels it. One
    /// it lists keeps running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reconnecting_agent_fails_the_started_runs_it_no_longer_holds(pool: PgPool) {
        let agent = socket_agent(&pool, "gargoyle").await;
        let (_owner, repo, schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, run_id) VALUES ($1, $2, $3, now() - interval '3 days', now(), 'started', \
             'run-stuck'), ($1, $2, $3, now(), now(), 'started', 'run-held')",
            agent.id,
            repo.id,
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("insert started runs");
        let state = build_test_state(pool.clone());
        state
            .registry
            .record_instance(agent.id, Some("instance-1"))
            .await;
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame_holding(
                "gargoyle",
                SOCKET_TOKEN,
                Some(vec!["run-held".to_owned()]),
            )]),
            state,
        ))
        .await;

        let outcome = outcomes.try_recv().expect("the stuck run is settled");
        assert_eq!((outcome.repo_id, outcome.success), (repo.id, false));
        let runs: Vec<(Option<String>, String, Option<String>)> = sqlx::query!(
            "SELECT run_id, status, error_message FROM backup_reports WHERE agent_id = $1 ORDER \
             BY started_at",
            agent.id
        )
        .fetch_all(&pool)
        .await
        .expect("list reports")
        .into_iter()
        .map(|r| (r.run_id, r.status, r.error_message))
        .collect();
        let [
            (stuck_id, stuck_status, stuck_error),
            (held_id, held_status, _),
        ] = runs.as_slice()
        else {
            panic!("expected the two runs: {runs:?}");
        };
        assert_eq!(stuck_id.as_deref(), Some("run-stuck"));
        assert_eq!(stuck_status, "failed");
        assert!(
            stuck_error
                .as_deref()
                .is_some_and(|m| m.contains("reconnected without this backup")),
            "{runs:?}"
        );
        assert_eq!(held_id.as_deref(), Some("run-held"));
        assert_eq!(held_status, "started");
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            ServerToUi::BackupStopped { repo_id, schedule_id: Some(s), .. }
                if *repo_id == repo.id && *s == schedule.id
        )));
    }

    /// An agent too old to list its runs says nothing about them, so its
    /// running backup is left alone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_that_lists_no_runs_keeps_its_running_backup(pool: PgPool) {
        let agent = socket_agent(&pool, "old-agent-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             run_id) VALUES ($1, $2, now(), now(), 'started', 'run-1')",
            agent.id,
            repo.id,
        )
        .execute(&pool)
        .await
        .expect("insert started run");
        let state = build_test_state(pool.clone());
        state
            .registry
            .record_instance(agent.id, Some("instance-1"))
            .await;

        let (sink, _sent) = recording_sink();
        Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("old-agent-host", SOCKET_TOKEN)]),
            state,
        ))
        .await;

        let status: String =
            sqlx::query_scalar!("SELECT status FROM backup_reports WHERE run_id = 'run-1'")
                .fetch_one(&pool)
                .await
                .expect("load run");
        assert_eq!(status, "started");
    }

    /// An agent answering a cancel with "nothing running here" settles the
    /// run it was handed as cancelled, so the user's cancel takes effect.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_not_running_settles_the_run_as_cancelled(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        let msg = wire(&AgentToServer::BackupNotRunning {
            repo_id: RepoId(repo.id),
        });
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;

        assert!(!outcomes.try_recv().expect("the run is settled").success);
        let row = sqlx::query!(
            "SELECT status, cancellation_acknowledged FROM backup_reports WHERE agent_id = $1",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("load report");
        assert_eq!(row.status, "cancelled");
        assert!(row.cancellation_acknowledged);
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(events.iter().any(
            |e| matches!(e, ServerToUi::BackupStopped { repo_id, .. } if *repo_id == repo.id)
        ));
    }

    /// A "nothing running" answer the database cannot record is logged, and
    /// the cancellation is left unacknowledged so the next reconnect asks
    /// again.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_not_running_that_cannot_be_recorded_is_logged(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        let state = build_test_state(pool);

        let msg = wire(&AgentToServer::BackupNotRunning {
            repo_id: RepoId(repo.id),
        });
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &msg,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(
            logs.contains("failed to settle a backup the agent is not running"),
            "{logs}"
        );
        assert!(
            !logs.contains("failed to acknowledge cancellation"),
            "{logs}"
        );
    }

    /// When a restarted agent's lost backups cannot be failed, the new
    /// session carries on and the failure is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_restarted_agent_survives_a_database_that_rejects_the_cleanup(pool: PgPool) {
        let agent = socket_agent(&pool, "restarted-db-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        let state = build_test_state(pool);
        state
            .registry
            .record_instance(agent.id, Some("instance-0"))
            .await;

        let (sink, _sent) = recording_sink();
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("restarted-db-host", SOCKET_TOKEN)]),
            state,
        )))
        .await;

        assert!(
            logs.contains("failed to abandon the previous agent process's backups"),
            "{logs}"
        );
    }

    /// The system reset asks every agent to cancel every repository, so most
    /// answers name a repository with nothing in flight, or one the agent is
    /// not even assigned. Those change nothing and raise no alarm.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn backup_not_running_with_nothing_in_flight_is_quiet(pool: PgPool) {
        let (_agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let other = crate::db::insert_agent(&pool, "unassigned-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        let msg = wire(&AgentToServer::BackupNotRunning {
            repo_id: RepoId(repo.id),
        });
        handle_agent_message(&msg, &other.hostname, other.id, &state).await;

        assert!(outcomes.try_recv().is_err());
        assert!(ui.try_recv().is_err());
        let violations: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM system_events WHERE event_type = \
             'security_violation'"
        )
        .fetch_one(&pool)
        .await
        .expect("count security events");
        assert_eq!(violations, 0);
    }

    /// When the old session's backups cannot be failed, the new session
    /// carries on and the failure is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_replacing_session_survives_a_database_that_rejects_the_cleanup(pool: PgPool) {
        let agent = socket_agent(&pool, "replaced-db-host").await;
        let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        insert_running_backup(&pool, agent.id, repo.id).await;
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        let state = build_test_state(pool);
        let (old_tx, _old_rx) = mpsc::channel(1);
        state
            .registry
            .register(agent.id, old_tx, false, None, None)
            .await;

        let (sink, _sent) = recording_sink();
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(serve_agent(
            ClientIp::default(),
            sink,
            frames(vec![hello_frame("replaced-db-host", SOCKET_TOKEN)]),
            state,
        )))
        .await;

        assert!(
            logs.contains("failed to abandon stale in-flight backups on agent reconnect"),
            "{logs}"
        );
    }

    /// On connecting, an agent is handed its config, told about backups the
    /// user cancelled while it was away, and given the runs it missed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reconnecting_agent_is_caught_up(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, run_id) VALUES ($1, $2, $3, now(), now(), 'pending', 'run-pending'), ($1, \
             $2, $3, now() - interval '1 hour', now(), 'cancelled', NULL)",
            agent.id,
            repo.id,
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("insert pending and cancelled runs");
        // A repository the server has reached before has its host key pinned.
        crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
            .await
            .expect("pin host key");
        let state = build_test_state(pool);
        let mut to_agent = connect(&state, agent.id).await;

        let (mut sink, sent) = recording_sink();
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None),
        ))
        .await;

        // Catching up leaves the connection open.
        assert_eq!(close_reason(&sent), None);
        let messages = sent_messages(&sent);
        assert!(
            matches!(messages.first(), Some(ServerToAgent::ConfigUpdate(_))),
            "{messages:?}\n{logs}"
        );
        assert!(messages.iter().any(|m| matches!(
            m,
            ServerToAgent::CancelBackup { repo_id } if repo_id.0 == repo.id
        )));
        assert_eq!(
            next_backup(&mut to_agent).await.as_deref(),
            Some("run-pending")
        );
        assert_eq!(
            crate::test_support::jobs_on_record(&state.pool, agent.id).await,
            [
                crate::repo_jobs::RepoJobKind::CancelledBackup,
                crate::repo_jobs::RepoJobKind::Backup
            ]
        );
    }

    /// Only the runs a person queued with Run now are handed to a
    /// reconnecting agent. The ones the scheduler queued for occurrences the
    /// agent missed are not: one backup each would stack up back to back,
    /// with no repository lock, ordering or dependency check, where the
    /// catch-up decides on at most one run.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reconnecting_agent_is_handed_only_the_runs_a_person_queued(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let now = shared::time::Timestamp::now();
        for (hours_ago, run_id) in [(3, "run-missed-1"), (2, "run-missed-2")] {
            crate::db::insert_automatic_backup_pending(
                &pool,
                agent.id,
                repo.id,
                schedule.id,
                run_id,
                now.checked_sub(shared::time::hours(hours_ago)).unwrap(),
            )
            .await
            .expect("insert scheduled run");
        }
        crate::db::insert_backup_pending(
            &pool,
            agent.id,
            repo.id,
            Some(schedule.id),
            "run-manual",
            now,
        )
        .await
        .expect("insert manual run");
        crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
            .await
            .expect("pin host key");
        let state = build_test_state(pool.clone());
        let mut to_agent = connect(&state, agent.id).await;

        let (mut sink, sent) = recording_sink();
        send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;

        assert_eq!(
            next_backup(&mut to_agent).await.as_deref(),
            Some("run-manual")
        );
        run_to_its_end(&pool, &state, agent.id, repo.id, "run-manual").await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(10))
            .await;
        assert!(
            !has_backup(&mut to_agent) && !sent_messages(&sent).iter().any(is_backup),
            "only the manual run may be handed over"
        );
    }

    /// A run queued with Run now whose schedule was deleted while the agent
    /// was away is failed, not handed over: without its schedule the agent
    /// would run it with another schedule's sources and retention. Whoever
    /// waits on the repository hears of it, unless another backup is running
    /// there.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_queued_run_of_a_deleted_schedule_is_failed_on_reconnect(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let now = Timestamp::now();
        let state = build_test_state(pool.clone());
        let mut ui = state.ui_broadcast.subscribe();
        for (run_id, other_running) in [("run-deleted", false), ("run-beside", true)] {
            crate::db::insert_backup_pending(
                &pool,
                agent.id,
                repo.id,
                Some(schedule.id),
                run_id,
                now.checked_add(shared::time::hours(i64::from(other_running)))
                    .unwrap(),
            )
            .await
            .expect("queue run");
            // What deleting the schedule leaves in its reports.
            sqlx::query!(
                "UPDATE backup_reports SET schedule_id = NULL WHERE run_id = $1",
                run_id
            )
            .execute(&pool)
            .await
            .expect("detach run");
            if other_running {
                insert_running_backup(&pool, agent.id, repo.id).await;
            }

            let (mut sink, sent) = recording_sink();
            send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;

            let messages = sent_messages(&sent);
            assert!(messages.is_empty(), "{messages:?}");
            let row = sqlx::query!(
                "SELECT status, error_message FROM backup_reports WHERE run_id = $1",
                run_id
            )
            .fetch_one(&pool)
            .await
            .expect("load run");
            assert_eq!(row.status, "failed");
            assert_eq!(
                row.error_message.as_deref(),
                Some("not run: its schedule was deleted before the agent could start it")
            );
            let stopped = drain_ui(&mut ui)
                .iter()
                .any(|e| matches!(e, ServerToUi::BackupStopped { .. }));
            assert_eq!(stopped, !other_running, "{run_id}");
        }
    }

    /// Catching up an agent that cannot be written to, or whose config cannot
    /// be assembled, logs each message it could not hand over.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catchup_that_cannot_be_delivered_is_logged(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status) VALUES ($1, $2, $3, now(), now(), 'pending'), ($1, $2, $3, now() - interval \
             '1 hour', now(), 'cancelled')",
            agent.id,
            repo.id,
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("insert pending and cancelled runs");
        // A repository the server has reached before has its host key pinned.
        crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
            .await
            .expect("pin host key");
        let state = build_test_state(pool.clone());

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            send_reconnect_catchup(&state, &mut failing_sink(), &agent.hostname, agent.id, None),
        ))
        .await;
        assert!(logs.contains("ws send failed"), "{logs}");
        assert!(
            logs.contains("failed to notify agent of cancelled backup on reconnect"),
            "{logs}"
        );
        // The run is left for the next reconnect.
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(10))
            .await;
        let pending = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM backup_reports WHERE agent_id = $1 AND status = \
             'pending'",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count pending runs");
        assert_eq!(pending, 1);
        assert_eq!(
            crate::test_support::jobs_on_record(&pool, agent.id).await,
            [],
            "what was not sent is no job"
        );

        pool.close().await;
        let (mut sink, sent) = recording_sink();
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None),
        ))
        .await;
        assert!(
            logs.contains("failed to assemble config on connect"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to close queued runs of deleted schedules on reconnect"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to look up the runs queued for the agent on reconnect"),
            "{logs}"
        );
        assert!(sent_messages(&sent).is_empty());
    }

    /// A message that cannot be serialised is not sent.
    #[tokio::test]
    async fn a_message_that_cannot_be_serialised_is_not_sent() {
        // JSON object keys must be strings; serde_json refuses tuple keys.
        let unserialisable = std::collections::HashMap::from([((1, 2), "value")]);
        let (mut sink, sent) = recording_sink();

        assert!(!send_ws_message(&mut sink, &unserialisable).await);
        assert!(sent.lock().unwrap().is_empty());
    }

    /// Tables a test makes the database refuse every write to.
    #[derive(Clone, Copy)]
    enum WriteRejecting {
        BackupReports,
        CanaryResults,
        EnrollmentTokens,
        RepoLastOp,
        ScheduleRepos,
        Schedules,
        SystemEvents,
    }

    /// Makes every insert into `table`, and every update of one of its rows,
    /// fail from now on, as a database refusing the write would.
    async fn reject_writes(pool: &PgPool, table: WriteRejecting) {
        match table {
            WriteRejecting::BackupReports => sqlx::query!(
                "ALTER TABLE backup_reports ADD CONSTRAINT test_rejects_writes CHECK (false) NOT \
                 VALID"
            ),
            WriteRejecting::CanaryResults => sqlx::query!(
                "ALTER TABLE canary_results ADD CONSTRAINT test_rejects_writes CHECK (false) NOT \
                 VALID"
            ),
            WriteRejecting::EnrollmentTokens => sqlx::query!(
                "ALTER TABLE enrollment_tokens ADD CONSTRAINT test_rejects_writes CHECK (false) \
                 NOT VALID"
            ),
            WriteRejecting::RepoLastOp => sqlx::query!(
                "ALTER TABLE repo_last_op ADD CONSTRAINT test_rejects_writes CHECK (false) NOT \
                 VALID"
            ),
            WriteRejecting::ScheduleRepos => sqlx::query!(
                "ALTER TABLE schedule_repos ADD CONSTRAINT test_rejects_writes CHECK (false) NOT \
                 VALID"
            ),
            WriteRejecting::Schedules => sqlx::query!(
                "ALTER TABLE schedules ADD CONSTRAINT test_rejects_writes CHECK (false) NOT VALID"
            ),
            WriteRejecting::SystemEvents => sqlx::query!(
                "ALTER TABLE system_events ADD CONSTRAINT test_rejects_writes CHECK (false) NOT \
                 VALID"
            ),
        }
        .execute(pool)
        .await
        .expect("reject writes");
    }

    /// Tables a test hides from every query.
    #[derive(Clone, Copy)]
    enum Hidden {
        Agents,
        BackupReports,
        NotificationRules,
        RepoRelocationPendingHosts,
        RepoStats,
        ScheduleRepos,
    }

    /// Hides `table` from every query from now on, as a database missing it
    /// would.
    async fn hide_table(pool: &PgPool, table: Hidden) {
        match table {
            Hidden::Agents => sqlx::query!("ALTER TABLE agents RENAME TO agents_hidden"),
            Hidden::BackupReports => {
                sqlx::query!("ALTER TABLE backup_reports RENAME TO backup_reports_hidden")
            }
            Hidden::NotificationRules => {
                sqlx::query!("ALTER TABLE notification_rules RENAME TO notification_rules_hidden")
            }
            Hidden::RepoRelocationPendingHosts => sqlx::query!(
                "ALTER TABLE repo_relocation_pending_hosts RENAME TO \
                 repo_relocation_pending_hosts_hidden"
            ),
            Hidden::RepoStats => sqlx::query!("ALTER TABLE repo_stats RENAME TO repo_stats_hidden"),
            Hidden::ScheduleRepos => {
                sqlx::query!("ALTER TABLE schedule_repos RENAME TO schedule_repos_hidden")
            }
        }
        .execute(pool)
        .await
        .expect("hide table");
    }

    /// Makes every update of `schedules` quietly leave its row as it was, as a
    /// concurrent writer that got there first would.
    async fn skip_schedule_updates(pool: &PgPool) {
        sqlx::query!(
            "CREATE FUNCTION test_skip_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             RETURN NULL; END $$"
        )
        .execute(pool)
        .await
        .expect("create trigger function");
        sqlx::query!(
            "CREATE TRIGGER test_skip_update BEFORE UPDATE ON schedules FOR EACH ROW EXECUTE \
             FUNCTION test_skip_update()"
        )
        .execute(pool)
        .await
        .expect("create trigger");
    }

    /// A schedule auto-disabled while `agent` was unreachable, as the
    /// scheduler leaves it.
    async fn auto_disabled_schedule(
        pool: &PgPool,
        agent: &crate::db::AgentRow,
        repo_id: i64,
    ) -> i64 {
        let schedule = add_schedule(pool, repo_id, agent.id, ScheduleType::Backup, "nightly").await;
        sqlx::query!(
            "UPDATE schedules SET enabled = false, auto_disabled_agent_unreachable = true, \
             auto_disabled_by_agent_id = $2 WHERE id = $1",
            schedule.id,
            agent.id
        )
        .execute(pool)
        .await
        .expect("auto-disable schedule");
        schedule.id
    }

    /// Re-enabling the schedules an agent's outage disabled stops at the
    /// first lookup the database fails, logging it, and reports a re-enable
    /// it could not record; a schedule someone else re-enabled first is left
    /// alone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reenabling_on_reconnect_survives_the_database(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let schedule_id = auto_disabled_schedule(&pool, &agent, repo.id).await;
        let state = build_test_state(pool.clone());
        let (tx, _rx) = mpsc::channel(1);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let reenable = || {
            crate::test_support::formatted_logs_while(Box::pin(
                reenable_system_disabled_schedules_on_reconnect(&state, agent.id, &agent.hostname),
            ))
        };

        // Someone else got there first: nothing to do, nothing recorded.
        skip_schedule_updates(&pool).await;
        let ((), logs) = reenable().await;
        assert!(!logs.contains("re-enabling schedules"), "{logs}");
        sqlx::query!("DROP TRIGGER test_skip_update ON schedules")
            .execute(&pool)
            .await
            .expect("drop trigger");

        reject_writes(&pool, WriteRejecting::SystemEvents).await;
        let ((), logs) = reenable().await;
        assert!(
            logs.contains("failed to record schedule-reenabled system event"),
            "{logs}"
        );
        let enabled: bool =
            sqlx::query_scalar!("SELECT enabled FROM schedules WHERE id = $1", schedule_id)
                .fetch_one(&pool)
                .await
                .expect("read schedule");
        assert!(enabled);

        auto_disabled_schedule(&pool, &agent, repo.id).await;
        reject_writes(&pool, WriteRejecting::Schedules).await;
        let ((), logs) = reenable().await;
        assert!(
            logs.contains("failed to re-enable auto-disabled schedules on agent reconnect"),
            "{logs}"
        );

        hide_table(&pool, Hidden::Agents).await;
        let ((), logs) = reenable().await;
        assert!(
            logs.contains("failed to look up target agents for auto-disabled schedules"),
            "{logs}"
        );

        pool.close().await;
        let ((), logs) = reenable().await;
        assert!(
            logs.contains("failed to list auto-disabled schedules on agent reconnect"),
            "{logs}"
        );
    }

    /// A message from an agent that cannot be checked against its
    /// repositories, because the database is gone, is refused; a violation
    /// the database will not record is still refused, and logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repository_checks_fail_closed(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "violation-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");

        reject_writes(&pool, WriteRejecting::SystemEvents).await;
        let (allowed, logs) = crate::test_support::formatted_logs_while(Box::pin(
            validate_agent_repo(&pool, rogue.id, repo.id, &rogue.hostname, "BackupStarted"),
        ))
        .await;
        assert!(!allowed);
        assert!(
            logs.contains("failed to insert security_violation system event"),
            "{logs}"
        );

        pool.close().await;
        let (allowed, logs) = crate::test_support::formatted_logs_while(Box::pin(
            validate_agent_repo(&pool, agent.id, repo.id, &agent.hostname, "BackupStarted"),
        ))
        .await;
        assert!(!allowed);
        assert!(
            logs.contains("DB error checking agent repo access"),
            "{logs}"
        );
    }

    /// A pong the database cannot record is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_pong_the_database_cannot_record_is_logged(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "pong-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        pool.close().await;

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &wire(&AgentToServer::Pong),
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(logs.contains("failed to update last_seen_at"), "{logs}");
    }

    /// A VM build result is handed to whoever asked for it, with the agent's
    /// error if the build failed; a snapshot report logs how many domains it
    /// covers; a manual snapshot nobody waits on is only recorded.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn vm_builds_reports_and_unprompted_stages_are_handled(pool: PgPool) {
        let agent = crate::db::insert_agent(&pool, "vm-build-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_builds
            .insert("build-1".to_owned(), agent.id, tx)
            .await;
        let (built_tx, built_rx) = tokio::sync::oneshot::channel();
        state
            .pending_vm_builds
            .insert("build-2".to_owned(), agent.id, built_tx)
            .await;
        let built = shared::vm::VmBuildOutcome {
            name: "web01-restored".into(),
            images: vec!["/var/lib/libvirt/images/web01-restored.qcow2".into()],
            merged_increments: 2,
            defined: true,
            started: false,
        };

        let messages = [
            AgentToServer::VmBuildResult {
                request_id: "build-1".into(),
                outcome: None,
                error: Some("virt-install failed".into()),
            },
            AgentToServer::VmBuildResult {
                request_id: "build-2".into(),
                outcome: Some(built.clone()),
                error: None,
            },
            AgentToServer::VmSnapshotReport {
                schedule_id: None,
                outcomes: vec![snapshot_outcome("web01", None)],
            },
            AgentToServer::VmStageResult {
                request_id: None,
                outcome: snapshot_outcome("db01", None),
            },
        ];
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            for msg in &messages {
                handle_agent_message(&wire(msg), &agent.hostname, agent.id, &state).await;
            }
        }))
        .await;

        let (outcome, error) = rx.await.expect("the build is answered");
        assert!(outcome.is_none());
        assert_eq!(error.as_deref(), Some("virt-install failed"));
        assert_eq!(
            built_rx.await.expect("the second build is answered"),
            (Some(built), None)
        );
        assert!(logs.contains("domains=1"), "{logs}");
        let recorded: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM agent_vms WHERE agent_id = $1",
            agent.id
        )
        .fetch_one(&pool)
        .await
        .expect("count VMs");
        assert_eq!(recorded, 2);
    }

    /// A backup start the database will not record is logged, and so is the
    /// clean-up of the run it replaces; the UI still hears the backup start.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_start_the_database_rejects_is_logged(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        // An earlier run the agent abandoned when it restarted, and the
        // pending row "Run now" left for the run that is starting.
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             run_id) VALUES ($1, $2, now() - interval '1 hour', now(), 'started', 'run-orphan'), \
             ($1, $2, now(), now(), 'pending', 'run-new')",
            agent.id,
            repo.id
        )
        .execute(&pool)
        .await
        .expect("insert pending run");
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();

        let started = wire(&AgentToServer::BackupStarted {
            repo_id: RepoId(repo.id),
            schedule_id: None,
            started_at: Timestamp::now(),
            borg_command: Some("borg create ::nightly-1".into()),
            run_id: Some("run-new".into()),
        });
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &started,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(
            logs.contains("failed to insert backup started row"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to clean up orphaned backup rows"),
            "{logs}"
        );
        assert!(drain_ui(&mut ui).iter().any(|e| matches!(
            e,
            ServerToUi::BackupStarted { archive_name: Some(name), .. } if name == "nightly-1"
        )));
    }

    /// Indexing a finished backup's archive that cannot be queued is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn indexing_that_cannot_be_queued_is_logged(pool: PgPool) {
        let state = build_test_state(pool.clone());
        pool.close().await;

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            spawn_post_backup_indexing(&state, 1, "nightly-1".into());
            assert!(
                state
                    .background_task_tracker
                    .wait_until_idle(Duration::from_secs(10))
                    .await
            );
        }))
        .await;

        assert!(
            logs.contains("failed to queue archive indexing after backup"),
            "{logs}"
        );
    }

    /// A repository quota breach is logged with its level and notified even
    /// when the quota takes no action; with no repository, or a server quota
    /// whose usage cannot be read, the server quota check gives up quietly.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn quota_checks_without_an_action_only_notify(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        crate::db::quota::upsert_quota(
            &pool,
            repo.id,
            Some(10),
            None,
            QuotaAction::NotifyOnly,
            QuotaAction::NotifyOnly,
            true,
        )
        .await
        .expect("set repo quota");
        crate::db::server_quota::upsert_server_quota(
            &pool,
            "host.local",
            Some(10),
            None,
            QuotaAction::NotifyOnly,
            QuotaAction::NotifyOnly,
            true,
        )
        .await
        .expect("set server quota");
        let state = build_test_state(pool.clone());

        // Under both quotas: nothing to report.
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            check_repo_quota_after_backup(
                &state,
                &agent.hostname,
                agent.id,
                repo.id,
                Some(schedule.id),
                5,
                &repo.name,
            )
            .await;
            check_server_quota_after_backup(
                &state,
                &agent.hostname,
                agent.id,
                repo.id,
                Some(schedule.id),
                5,
                &repo.name,
            )
            .await;
        }))
        .await;
        assert!(!logs.contains("quota exceeded"), "{logs}");

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            check_repo_quota_after_backup(
                &state,
                &agent.hostname,
                agent.id,
                repo.id,
                Some(schedule.id),
                100,
                &repo.name,
            )
            .await;
            check_server_quota_after_backup(
                &state,
                &agent.hostname,
                agent.id,
                repo.id,
                Some(schedule.id),
                100,
                &repo.name,
            )
            .await;
        }))
        .await;
        assert!(logs.contains("repository quota exceeded"), "{logs}");
        assert!(logs.contains("server quota exceeded"), "{logs}");
        assert!(logs.contains("quota_status=\"warning\""), "{logs}");

        // No such repository: no host to look up a quota for.
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            check_server_quota_after_backup(&state, "h", agent.id, -1, None, 100, "gone"),
        ))
        .await;
        assert!(!logs.contains("server quota exceeded"), "{logs}");

        hide_table(&pool, Hidden::RepoStats).await;
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            check_server_quota_after_backup(&state, "h", agent.id, repo.id, None, 100, &repo.name),
        ))
        .await;
        assert!(!logs.contains("server quota exceeded"), "{logs}");
    }

    /// A failed backup of a repository that no longer exists is a plain
    /// failure; one of an away repository whose skip cannot be recorded is
    /// still reported as skipped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn classifying_a_failure_survives_the_database(pool: PgPool) {
        let (agent, repo, schedule) = absent_repo_fixture(&pool, true).await;

        let gone = classify_failed_backup(&pool, -1, "gone", &agent.hostname, None, None).await;
        assert_eq!(gone.reason, None);

        reject_writes(&pool, WriteRejecting::SystemEvents).await;
        let (away, logs) =
            crate::test_support::formatted_logs_while(Box::pin(classify_failed_backup(
                &pool,
                repo.id,
                &repo.name,
                &agent.hostname,
                Some((schedule.id, schedule.name.as_str())),
                None,
            )))
            .await;
        assert!(away.reason.is_some());
        assert!(
            logs.contains("failed to record backup-skipped-repo-offline system event"),
            "{logs}"
        );
    }

    /// A repository catch-up for a schedule that does not exist is not
    /// recorded; one the database rejects is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn marking_a_catch_up_survives_the_database(pool: PgPool) {
        let (_agent, repo, schedule) = create_agent_repo_schedule(&pool).await;

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            mark_repo_catch_up_pending(&pool, -1, repo.id, &repo.name, None),
        ))
        .await;
        assert!(!logs.contains("will be caught up"), "{logs}");

        reject_writes(&pool, WriteRejecting::ScheduleRepos).await;
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            mark_repo_catch_up_pending(&pool, schedule.id, repo.id, &repo.name, None),
        ))
        .await;
        assert!(
            logs.contains("failed to record a pending repository catch-up"),
            "{logs}"
        );
    }

    /// A reported backup settles its target's pending dependency catch-up;
    /// settling either kind of catch-up when the database is gone is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn settling_catch_ups(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let dependency_host_id: i64 = sqlx::query_scalar!(
            "INSERT INTO dependency_hosts (name, address, port) VALUES ('nas', 'nas.local', 445) \
             RETURNING id"
        )
        .fetch_one(&pool)
        .await
        .expect("insert dependency host");
        sqlx::query!(
            "INSERT INTO dependency_catch_ups (schedule_id, agent_id, dependency_host_id, \
             pending_for) VALUES ($1, $2, $3, now())",
            schedule.id,
            agent.id,
            dependency_host_id
        )
        .execute(&pool)
        .await
        .expect("insert dependency catch-up");

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
            settle_dependency_catch_up(&pool, schedule.id, agent.id),
        ))
        .await;
        assert!(
            logs.contains("settled the target's pending dependency catch-up"),
            "{logs}"
        );

        pool.close().await;
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            settle_dependency_catch_up(&pool, schedule.id, agent.id).await;
            clear_repo_catch_up_on_success(&pool, schedule.id, repo.id).await;
        }))
        .await;
        assert!(
            logs.contains("failed to clear a dependency catch-up"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to clear a repository catch-up"),
            "{logs}"
        );
    }

    /// When the notification channels cannot be read, a check result's and a
    /// backup's notifications are dropped and logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn notifications_that_cannot_be_dispatched_are_logged(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool.clone());
        hide_table(&pool, Hidden::NotificationRules).await;

        expect_backup(&pool, agent.id, repo.id).await;
        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Check)
            .await;
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            handle_agent_message(
                &check_completed(repo.id, true),
                &agent.hostname,
                agent.id,
                &state,
            )
            .await;
            handle_agent_message(
                &backup_report_message(
                    agent.id,
                    repo.id,
                    Some(schedule.id),
                    None,
                    BackupStatus::Success,
                ),
                &agent.hostname,
                agent.id,
                &state,
            )
            .await;
            assert!(
                state
                    .background_task_tracker
                    .wait_until_idle(Duration::from_mins(1))
                    .await
            );
        }))
        .await;

        assert!(
            logs.matches("notification dispatch failed").count() >= 2,
            "{logs}"
        );
    }

    /// A finished backup the database will not record is logged at every
    /// step that needs it - the report, the repository's last operation, the
    /// host's relocation flag - and the UI still hears it finish.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_finished_backup_the_database_rejects_is_logged(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        expect_backup(&pool, agent.id, repo.id).await;
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        reject_writes(&pool, WriteRejecting::RepoLastOp).await;
        hide_table(&pool, Hidden::RepoRelocationPendingHosts).await;
        let state = build_test_state(pool);
        let mut ui = state.ui_broadcast.subscribe();

        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(async {
            handle_agent_message(
                &backup_report_message(
                    agent.id,
                    repo.id,
                    Some(schedule.id),
                    None,
                    BackupStatus::Success,
                ),
                &agent.hostname,
                agent.id,
                &state,
            )
            .await;
            state
                .background_task_tracker
                .wait_until_idle(Duration::from_mins(1))
                .await;
        }))
        .await;

        assert!(logs.contains("failed to persist backup report"), "{logs}");
        assert!(
            logs.contains("failed to persist last_op for backup"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to clear relocation_pending for host"),
            "{logs}"
        );
        assert!(
            drain_ui(&mut ui)
                .iter()
                .any(|e| matches!(e, ServerToUi::BackupCompleted { .. }))
        );
    }

    /// A finished backup reported by an agent that does not back up the
    /// repository is dropped: no report is stored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_finished_backup_from_a_rogue_agent_is_dropped(pool: PgPool) {
        let (_agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "completed-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());

        handle_agent_message(
            &backup_report_message(
                rogue.id,
                repo.id,
                Some(schedule.id),
                None,
                BackupStatus::Success,
            ),
            &rogue.hostname,
            rogue.id,
            &state,
        )
        .await;

        let reports: i64 = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM backup_reports")
            .fetch_one(&pool)
            .await
            .expect("count reports");
        assert_eq!(reports, 0);
    }

    /// A backup the agent refused to start settles whoever waits on it as a
    /// failure.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_rejected_backup_settles_as_a_failure(pool: PgPool) {
        let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();

        let rejected = wire(&AgentToServer::BackupRejected {
            repo_id: RepoId(repo.id),
            reason: "another backup is running".into(),
        });
        handle_agent_message(&rejected, &agent.hostname, agent.id, &state).await;

        let outcome = outcomes.try_recv().expect("the rejection is published");
        assert_eq!((outcome.repo_id, outcome.success), (repo.id, false));
    }

    fn canary_verified(repo_id: i64, archive_name: &str) -> String {
        wire(&AgentToServer::CanaryVerified {
            repo_id: RepoId(repo_id),
            success: true,
            nonce: "nonce-1".into(),
            archive_name: archive_name.into(),
            error_message: None,
            run_id: None,
        })
    }

    /// A canary result is stored against the repository's backup schedule,
    /// with no archive when the agent named none; with no backup schedule, a
    /// schedule lookup the database fails, or a store the database rejects,
    /// it is logged and still pushed to the UI. One from another agent is
    /// dropped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn canary_results_are_stored_or_logged(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        let rogue = crate::db::insert_agent(&pool, "canary-rogue", None, "hash", None, None)
            .await
            .expect("insert agent");
        let state = build_test_state(pool.clone());
        let mut ui = state.ui_broadcast.subscribe();
        let repo_id = repo.id;
        let deliver = |msg: String, hostname: String, agent_id: i64| {
            let state = state.clone();
            crate::test_support::formatted_logs_while(Box::pin(async move {
                state
                    .registry
                    .expect_result(agent_id, repo_id, AwaitedResult::Canary)
                    .await;
                handle_agent_message(&msg, &hostname, agent_id, &state).await;
            }))
        };

        deliver(
            canary_verified(repo.id, ""),
            rogue.hostname.clone(),
            rogue.id,
        )
        .await;
        assert!(drain_ui(&mut ui).is_empty());

        deliver(
            canary_verified(repo.id, ""),
            agent.hostname.clone(),
            agent.id,
        )
        .await;
        let archive: Option<String> = sqlx::query_scalar!(
            "SELECT archive_name FROM canary_results WHERE schedule_id = $1",
            schedule.id
        )
        .fetch_one(&pool)
        .await
        .expect("read canary result");
        assert_eq!(archive, None);

        reject_writes(&pool, WriteRejecting::CanaryResults).await;
        let ((), logs) = deliver(
            canary_verified(repo.id, "nightly-1"),
            agent.hostname.clone(),
            agent.id,
        )
        .await;
        assert!(logs.contains("failed to insert canary result"), "{logs}");

        hide_table(&pool, Hidden::ScheduleRepos).await;
        let ((), logs) = deliver(
            canary_verified(repo.id, "nightly-1"),
            agent.hostname.clone(),
            agent.id,
        )
        .await;
        assert!(
            logs.contains("failed to look up schedule for canary result"),
            "{logs}"
        );

        sqlx::query!("ALTER TABLE schedule_repos_hidden RENAME TO schedule_repos")
            .execute(&pool)
            .await
            .expect("restore table");
        sqlx::query!(
            "UPDATE schedules SET schedule_type = 'check' WHERE id = $1",
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("make it a check schedule");
        let ((), logs) = deliver(
            canary_verified(repo.id, "nightly-1"),
            agent.hostname.clone(),
            agent.id,
        )
        .await;
        assert!(
            logs.contains("no backup schedule found for canary result"),
            "{logs}"
        );
        assert!(
            drain_ui(&mut ui)
                .iter()
                .any(|e| matches!(e, ServerToUi::CanaryVerified { .. }))
        );
    }

    /// A cancellation the database will not record is logged, and the
    /// backup still settles as a failure.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_cancellation_the_database_rejects_is_logged(pool: PgPool) {
        let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status) VALUES ($1, $2, $3, now(), now(), 'started'), ($1, $2, $3, now() - interval \
             '1 hour', now(), 'cancelled')",
            agent.id,
            repo.id,
            schedule.id
        )
        .execute(&pool)
        .await
        .expect("insert started and cancelled runs");
        reject_writes(&pool, WriteRejecting::BackupReports).await;
        let state = build_test_state(pool);
        let mut outcomes = state.completion_bus.subscribe();

        let cancelled = wire(&AgentToServer::BackupCancelled {
            repo_id: RepoId(repo.id),
        });
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &cancelled,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;

        assert!(
            logs.contains("failed to update cancelled backup report"),
            "{logs}"
        );
        assert!(
            logs.contains("failed to acknowledge cancellation"),
            "{logs}"
        );
        assert!(
            !outcomes
                .try_recv()
                .expect("the cancellation is published")
                .success
        );
        state.shutdown_token.cancel();
        state
            .background_task_tracker
            .wait_until_idle(Duration::from_secs(10))
            .await;
    }
}
