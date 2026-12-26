// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Ends backup runs that stay `started` although nothing will ever finish
//! them.
//!
//! A run is `started` from the agent's `BackupStarted` until its
//! `BackupCompleted`. Waiting for that has no timeout on purpose: a backup
//! may take days. But a borg that blocks for good (on a FIFO in its sources,
//! say) never completes, and its row stayed open, holding the repository's
//! borg lock on the agent, until someone cancelled it. Two things close such
//! a run now, each failing it, alerting, and waking whatever waits on it:
//!
//! - **Age**: a run `started` longer than the System page's limit is stopped
//!   on its agent and marked failed ([`sweep`]).
//! - **Reconnect**: an agent that reconnects as the same process lists the
//!   runs it still holds, and every other `started` run of it is marked
//!   failed ([`reconcile_on_reconnect`]). A restarted agent's runs were
//!   already failed on reconnect.

use std::time::Duration;

use shared::{
    notifications::{EventType, NotificationEvent},
    time::{SignedDuration, Timestamp},
};

use crate::{
    AppState,
    db::{self, StaleRun},
    error::ApiError,
    notifications, repo_jobs,
    settings::StartedRunLimit,
    ws::stopped_backup,
};

/// How often [`sweep`] looks for runs past the limit.
pub const SWEEP_INTERVAL: Duration = Duration::from_mins(5);

/// Stops and fails every run `started` for longer than the configured limit,
/// and drops the records of jobs no agent will report the end of.
pub async fn sweep(state: &AppState) {
    if let Err(e) = fail_runs_past_the_limit(state).await {
        tracing::error!(error = %e, "could not fail the backups past the started-run limit");
    }
    if let Err(e) = repo_jobs::drop_expired(&state.pool).await {
        tracing::error!(error = %e, "could not drop the records of expired jobs");
    }
}

async fn fail_runs_past_the_limit(state: &AppState) -> Result<(), ApiError> {
    let hours = i64::try_from(StartedRunLimit::load(&state.pool).await?.get()).unwrap_or(i64::MAX);
    let cutoff = Timestamp::now().saturating_sub(SignedDuration::from_hours(hours));
    let runs = db::fail_started_backups_older_than(&state.pool, cutoff, hours).await?;
    settle(state, runs, StopOnAgent::Yes).await;
    Ok(())
}

/// Fails `agent_id`'s `started` runs that the agent, reconnecting as the
/// same process, did not list among the ones it still holds.
pub async fn reconcile_on_reconnect(state: &AppState, agent_id: i64, running: &[String]) {
    let failed = db::fail_started_backups_not_running(&state.pool, agent_id, running).await;
    match failed {
        Ok(runs) => settle(state, runs, StopOnAgent::No).await,
        Err(e) => tracing::error!(
            agent_id,
            error = %e,
            "could not fail the backups a reconnected agent no longer runs"
        ),
    }
}

/// Whether the agent may still be running a run that was failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopOnAgent {
    /// It may: ask it to cancel, so borg lets go of the repository.
    Yes,
    /// It said it is not.
    No,
}

async fn settle(state: &AppState, runs: Vec<StaleRun>, stop: StopOnAgent) {
    for run in runs {
        let run_id = run.run_id.as_deref().unwrap_or_default();
        tracing::warn!(
            hostname = %run.hostname,
            repo_id = run.repo_id,
            run_id,
            "{}",
            run.error_message
        );
        match stop {
            StopOnAgent::Yes => {
                // Best effort: an agent that is away does not get it, but
                // its own watchdog stops a borg that makes no progress.
                if let Err(e) =
                    repo_jobs::send_cancel(&state.pool, &state.registry, run.agent_id, run.repo_id)
                        .await
                {
                    tracing::info!(
                        hostname = %run.hostname,
                        repo_id = run.repo_id,
                        error = %e,
                        "could not ask the agent to stop a run past the limit"
                    );
                }
            }
            StopOnAgent::No => {}
        }
        stopped_backup::announce_stopped(state, run.agent_id, run.repo_id, run.schedule_id).await;
        alert(state, run).await;
    }
}

/// Sends the run's failure out as a `backup_failed` notification.
async fn alert(state: &AppState, run: StaleRun) {
    let repo_name = db::get_repo_name(&state.pool, run.repo_id)
        .await
        .unwrap_or_else(|_| format!("repository {}", run.repo_id));
    let (schedule_name, next_run_at) = match run.schedule_id {
        Some(id) => db::get_schedule_name_and_next_run_at(&state.pool, id, &repo_name)
            .await
            .map_or((None, None), |(name, next)| (Some(name), next)),
        None => (None, None),
    };
    let event = NotificationEvent {
        event_type: EventType::BackupFailed,
        hostname: run.hostname,
        repo_name,
        status: shared::types::BackupStatus::Failed.to_string(),
        error_message: Some(run.error_message),
        timestamp: Timestamp::now(),
        repo_id: Some(run.repo_id),
        agent_id: Some(run.agent_id),
        schedule_id: run.schedule_id,
        schedule_name,
        archive_name: None,
        run_id: run.run_id,
        duration_secs: None,
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at,
        activity_url: None,
    };
    let service = state.notification_service.clone();
    let task_registry = state.task_registry.clone();
    state.background_task_tracker.spawn_tracked(async move {
        if let Err(e) = notifications::dispatch(&service, event, &task_registry).await {
            tracing::error!(error = %e, "notification dispatch failed");
        }
    });
}

#[cfg(test)]
mod tests {
    use shared::protocol::ServerToAgent;
    use sqlx::PgPool;
    use tokio::sync::mpsc;

    use super::*;
    use crate::test_support::{build_test_state, insert_test_repo, logged, warnings_while};

    async fn started_run(pool: &PgPool, agent_id: i64, repo_id: i64, run_id: &str, hours_ago: i64) {
        let at = Timestamp::now().saturating_sub(SignedDuration::from_hours(hours_ago));
        db::insert_backup_pending(pool, agent_id, repo_id, None, run_id, at)
            .await
            .expect("insert pending run");
        db::insert_backup_started(pool, agent_id, repo_id, None, at, None, Some(run_id))
            .await
            .expect("start run");
    }

    async fn status(pool: &PgPool, run_id: &str) -> String {
        sqlx::query_scalar!(
            "SELECT status FROM backup_reports WHERE run_id = $1",
            run_id
        )
        .fetch_one(pool)
        .await
        .expect("load run")
    }

    /// The incident: a run stuck for three days. The sweep stops it on its
    /// agent (so borg lets go of the repository), fails it, and wakes
    /// whatever waits on it; a run inside the limit is left alone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_sweep_stops_and_fails_a_run_started_past_the_limit(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"stale-runs-test-key-material");
        let agent = db::insert_agent(&pool, "gargoyle", None, "hash", None, None)
            .await
            .expect("insert agent");
        let stuck_repo = insert_test_repo(&state, "gargoyle-nightly").await;
        let busy_repo = insert_test_repo(&state, "gargoyle-busy").await;
        started_run(&pool, agent.id, stuck_repo, "run-stuck", 72).await;
        started_run(&pool, agent.id, busy_repo, "run-busy", 2).await;
        let (agent_tx, mut agent_rx) = mpsc::channel(4);
        state
            .registry
            .register(agent.id, agent_tx, false, None, None)
            .await;
        let mut outcomes = state.completion_bus.subscribe();

        let warnings = warnings_while(sweep(&state)).await;

        assert!(
            logged(&warnings, "still running on 'gargoyle' after 48 hours"),
            "{warnings:?}"
        );
        assert_eq!(status(&pool, "run-stuck").await, "failed");
        assert_eq!(status(&pool, "run-busy").await, "started");
        assert!(matches!(
            agent_rx.try_recv(),
            Ok(ServerToAgent::CancelBackup { repo_id }) if repo_id.0 == stuck_repo
        ));
        assert!(
            agent_rx.try_recv().is_err(),
            "only the stuck run is stopped"
        );
        let outcome = outcomes.try_recv().expect("the stuck run is settled");
        assert_eq!((outcome.repo_id, outcome.success), (stuck_repo, false));
        // The Backup Failed notification is sent before anything else runs.
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
    }

    /// A database that cannot be reached is logged, not a crash of the loop
    /// that sweeps, nor of the connection that reconciles.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_database_that_cannot_be_reached_is_logged(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"stale-runs-test-key-material");
        pool.close().await;

        let warnings = warnings_while(async {
            sweep(&state).await;
            reconcile_on_reconnect(&state, 1, &[]).await;
        })
        .await;

        assert!(
            logged(
                &warnings,
                "could not fail the backups past the started-run limit"
            ),
            "{warnings:?}"
        );
        assert!(
            logged(
                &warnings,
                "could not fail the backups a reconnected agent no longer runs"
            ),
            "{warnings:?}"
        );
    }

    /// The limit comes from the System page: lowering it reaches runs the
    /// default would have left running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_sweep_uses_the_configured_limit(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"stale-runs-test-key-material");
        let agent = db::insert_agent(&pool, "bot", None, "hash", None, None)
            .await
            .expect("insert agent");
        let repo = insert_test_repo(&state, "bot-nightly").await;
        started_run(&pool, agent.id, repo, "run-long", 5).await;

        sweep(&state).await;
        assert_eq!(status(&pool, "run-long").await, "started");

        StartedRunLimit::try_from(4)
            .expect("a valid limit")
            .store(&pool)
            .await
            .expect("store limit");
        sweep(&state).await;
        assert_eq!(status(&pool, "run-long").await, "failed");
    }

    /// Reconciling on reconnect fails what the agent no longer holds, and
    /// does not ask the agent to cancel what it says it is not running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reconciling_fails_unheld_runs_without_cancelling_on_the_agent(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"stale-runs-test-key-material");
        let agent = db::insert_agent(&pool, "gargoyle", None, "hash", None, None)
            .await
            .expect("insert agent");
        let repo = insert_test_repo(&state, "gargoyle-nightly").await;
        started_run(&pool, agent.id, repo, "run-gone", 1).await;
        let (agent_tx, mut agent_rx) = mpsc::channel(4);
        state
            .registry
            .register(agent.id, agent_tx, false, None, None)
            .await;

        reconcile_on_reconnect(&state, agent.id, &[]).await;

        assert_eq!(status(&pool, "run-gone").await, "failed");
        assert!(agent_rx.try_recv().is_err());
    }
}
