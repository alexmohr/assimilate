// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Repository maintenance results: `borg check`, archive verification and
//! canary restores.

use shared::{
    protocol::ServerToUi,
    time::Timestamp,
    types::{ReportStatus, ScheduleType, canary_failure_warning},
};

use super::{
    agent_text,
    completion::{conclude_refused, refuse_unsolicited},
    notify::{spawn_labelled_dispatch, spawn_notification_dispatch},
    validate_agent_repo,
};
use crate::{
    AppState,
    db::{self, summary_reports::CheckResult},
    notifications::{EventType, NotificationEvent},
    ws::{completion_bus::OperationOutcome, registry::AwaitedResult},
};

/// Whether the server is waiting on a `kind` result of `repo_id` from
/// `agent_id`; if so, it now waits on one fewer. One nobody asked for is
/// refused and logged by agent and hostname only.
async fn was_awaited(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    repo_id: i64,
    kind: AwaitedResult,
) -> bool {
    let awaited = state.registry.take_awaited(agent_id, repo_id, kind).await;
    if !awaited {
        refuse_unsolicited(agent_id, hostname, kind.into());
    }
    awaited
}

/// Keeps a check's or verification's result for the summary reports. Failing
/// to is logged: the result itself has already been passed on.
async fn record_result(pool: &sqlx::PgPool, result: CheckResult) {
    if let Err(e) = db::summary_reports::insert_check_result(pool, result).await {
        tracing::error!(error = %e, ?result, "failed to record a check result");
    }
}

pub(super) struct CheckCompletedArgs<'a> {
    pub(super) hostname: &'a str,
    pub(super) agent_id: i64,
    pub(super) state: &'a AppState,
    pub(super) repo_id: shared::types::RepoId,
    pub(super) success: bool,
    pub(super) duration_secs: i64,
    pub(super) error_message: Option<String>,
}

pub(super) async fn handle_check_completed(args: CheckCompletedArgs<'_>) {
    let CheckCompletedArgs {
        hostname,
        agent_id,
        state,
        repo_id,
        success,
        duration_secs,
        error_message,
    } = args;

    tracing::info!(
        hostname = %hostname,
        repo_id = ?repo_id,
        success,
        duration_secs,
        "check completed"
    );
    let outcome = OperationOutcome {
        agent_id,
        repo_id: repo_id.0,
        kind: ScheduleType::Check,
        run_id: None,
        success,
    };
    if !validate_agent_repo(&state.pool, agent_id, repo_id.0, hostname, "CheckCompleted").await {
        conclude_refused(state, hostname, outcome);
        return;
    }
    crate::open_checks::close_reported(&state.pool, agent_id, repo_id.0).await;
    if !was_awaited(state, agent_id, hostname, repo_id.0, AwaitedResult::Check).await {
        return;
    }
    let error_message = agent_text::bounded_error(error_message);
    state.completion_bus.publish(outcome);
    record_result(
        &state.pool,
        CheckResult {
            agent_id,
            repo_id: repo_id.0,
            kind: ScheduleType::Check,
            success,
        },
    )
    .await;
    let repo_name = db::get_repo_name(&state.pool, repo_id.0)
        .await
        .unwrap_or_else(|_| repo_id.0.to_string());
    state.ui_broadcast.send(ServerToUi::CheckCompleted {
        hostname: hostname.to_owned(),
        agent_id,
        target_name: repo_name.clone(),
        success,
        error_message: error_message.clone(),
    });

    let finding = Finding {
        kind: ScheduleType::Check,
        repo_id: repo_id.0,
        repo_name,
        success,
        duration_secs,
        error_message,
    };
    notify_finding(state, hostname, agent_id, finding).await;

    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// What a check or verify found, as its notification tells it.
struct Finding {
    kind: ScheduleType,
    repo_id: i64,
    repo_name: String,
    success: bool,
    duration_secs: i64,
    error_message: Option<String>,
}

/// Tells the notification channels. A verify goes out under the rules for
/// checks, so that whoever follows those hears of it, but named as a verify.
async fn notify_finding(state: &AppState, hostname: &str, agent_id: i64, finding: Finding) {
    let Finding {
        kind,
        repo_id,
        repo_name,
        success,
        duration_secs,
        error_message,
    } = finding;
    // The agent only reports a repo id, not which schedule triggered the
    // run, so infer it from the agent/repo/type combination.
    let schedule = db::get_schedule_for_agent_repo(&state.pool, agent_id, repo_id, kind)
        .await
        .ok()
        .flatten();
    let schedule_name = match &schedule {
        Some(s) if !s.name.trim().is_empty() => Some(s.name.clone()),
        Some(_) => Some(repo_name.clone()),
        None => None,
    };
    let next_run_at = schedule.as_ref().and_then(|s| s.next_run_at);

    let label = match (kind, success) {
        (ScheduleType::Verify, true) => Some("Verify succeeded"),
        (ScheduleType::Verify, false) => Some("Verify failed"),
        (ScheduleType::Check | ScheduleType::Backup, _) => None,
    };
    let event_type = if success {
        EventType::CheckSuccess
    } else {
        EventType::CheckFailed
    };
    let event = NotificationEvent {
        event_type,
        hostname: hostname.to_owned(),
        repo_name,
        status: if success { "success" } else { "failed" }.to_owned(),
        error_message,
        timestamp: Timestamp::now(),
        repo_id: Some(repo_id),
        agent_id: Some(agent_id),
        schedule_id: schedule.map(|s| s.id),
        schedule_name,
        archive_name: None,
        run_id: None,
        duration_secs: Some(duration_secs),
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at,
        activity_url: None,
    };
    spawn_labelled_dispatch(state, event, label);
}

pub(super) struct VerifyCompletedArgs<'a> {
    pub(super) hostname: &'a str,
    pub(super) agent_id: i64,
    pub(super) state: &'a AppState,
    pub(super) repo_id: shared::types::RepoId,
    pub(super) success: bool,
    pub(super) duration_secs: i64,
    pub(super) error_message: Option<String>,
    pub(super) files_verified: i64,
}

pub(super) async fn handle_verify_completed(args: VerifyCompletedArgs<'_>) {
    let VerifyCompletedArgs {
        hostname,
        agent_id,
        state,
        repo_id,
        success,
        duration_secs,
        error_message,
        files_verified,
    } = args;

    tracing::info!(
        hostname = %hostname,
        repo_id = ?repo_id,
        success,
        duration_secs,
        files_verified,
        "verify completed"
    );
    let outcome = OperationOutcome {
        agent_id,
        repo_id: repo_id.0,
        kind: ScheduleType::Verify,
        run_id: None,
        success,
    };
    if !validate_agent_repo(
        &state.pool,
        agent_id,
        repo_id.0,
        hostname,
        "VerifyCompleted",
    )
    .await
    {
        conclude_refused(state, hostname, outcome);
        return;
    }
    crate::open_checks::close_reported(&state.pool, agent_id, repo_id.0).await;
    if !was_awaited(state, agent_id, hostname, repo_id.0, AwaitedResult::Verify).await {
        return;
    }
    let error_message = agent_text::bounded_error(error_message);
    state.completion_bus.publish(outcome);
    record_result(
        &state.pool,
        CheckResult {
            agent_id,
            repo_id: repo_id.0,
            kind: ScheduleType::Verify,
            success,
        },
    )
    .await;
    let repo_name = db::get_repo_name(&state.pool, repo_id.0)
        .await
        .unwrap_or_else(|_| repo_id.0.to_string());
    state.ui_broadcast.send(ServerToUi::VerifyCompleted {
        hostname: hostname.to_owned(),
        agent_id,
        target_name: repo_name.clone(),
        success,
        error_message: error_message.clone(),
    });
    // The agent verifies the newest archive it wrote, and does not name it.
    let error_message = (!success).then(|| {
        format!(
            "verify of the newest archive of '{hostname}' in '{repo_name}' failed: {}",
            error_message.as_deref().unwrap_or("no detail")
        )
    });
    let finding = Finding {
        kind: ScheduleType::Verify,
        repo_id: repo_id.0,
        repo_name,
        success,
        duration_secs,
        error_message,
    };
    notify_finding(state, hostname, agent_id, finding).await;
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

pub(super) struct CanaryVerifiedArgs<'a> {
    pub(super) hostname: &'a str,
    pub(super) agent_id: i64,
    pub(super) state: &'a AppState,
    pub(super) repo_id: shared::types::RepoId,
    pub(super) success: bool,
    pub(super) nonce: String,
    pub(super) archive_name: String,
    pub(super) error_message: Option<String>,
    pub(super) run_id: Option<String>,
}

pub(super) async fn handle_canary_verified(args: CanaryVerifiedArgs<'_>) {
    let CanaryVerifiedArgs {
        hostname,
        agent_id,
        state,
        repo_id,
        success,
        nonce,
        archive_name,
        error_message,
        run_id,
    } = args;

    tracing::info!(
        hostname = %hostname,
        repo_id = ?repo_id,
        success,
        "canary verification completed"
    );
    if !validate_agent_repo(&state.pool, agent_id, repo_id.0, hostname, "CanaryVerified").await {
        return;
    }
    if !was_awaited(state, agent_id, hostname, repo_id.0, AwaitedResult::Canary).await {
        return;
    }
    // Worded and cut exactly as in the report of an agent that put it there
    // itself, so it is not added a second time.
    let failure = (!success).then(|| {
        agent_text::bounded_warning(canary_failure_warning(
            &archive_name,
            error_message.as_deref(),
        ))
    });
    let nonce = agent_text::bounded_nonce(nonce);
    let archive_name =
        agent_text::bounded_archive_name(archive_name).filter(|name| !name.is_empty());
    let error_message = agent_text::bounded_error(error_message);

    let recorded = db::record_canary_on_run(
        &state.pool,
        &db::CanaryOutcome {
            agent_id,
            repo_id: repo_id.0,
            run_id: run_id.as_deref(),
            archive_name: archive_name.as_deref(),
            failure: failure.as_deref(),
        },
    )
    .await
    .inspect_err(|e| {
        tracing::error!(
            hostname = %hostname,
            repo_id = ?repo_id,
            error = %e,
            "failed to record canary result on its run"
        );
    });
    if run_id.is_some() && matches!(recorded, Ok(None)) {
        refuse_unsolicited(agent_id, hostname, AwaitedResult::Canary.into());
        return;
    }
    let run = recorded.ok().flatten();
    let schedule_id = match &run {
        Some(run) => run.schedule_id,
        None => guessed_backup_schedule(state, hostname, agent_id, repo_id.0).await,
    };

    let check = CanaryCheck {
        success,
        nonce,
        archive_name,
        error_message,
    };
    store_canary_result(state, hostname, repo_id.0, schedule_id, &check).await;
    let target_name = db::get_repo_name(&state.pool, repo_id.0)
        .await
        .unwrap_or_else(|_| repo_id.0.to_string());
    if !success {
        notify_canary_failed(
            state,
            hostname,
            CanaryFailure {
                agent_id,
                repo_id: repo_id.0,
                repo_name: target_name.clone(),
                schedule_id,
                check: check.clone(),
                run,
            },
        )
        .await;
    }
    state.ui_broadcast.send(ServerToUi::CanaryVerified {
        hostname: hostname.to_owned(),
        agent_id,
        target_name,
        success,
        error_message: check.error_message,
    });
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// A canary check as the agent reported it, its text cut to the limits.
#[derive(Clone)]
struct CanaryCheck {
    success: bool,
    nonce: String,
    archive_name: Option<String>,
    error_message: Option<String>,
}

async fn store_canary_result(
    state: &AppState,
    hostname: &str,
    repo_id: i64,
    schedule_id: Option<i64>,
    check: &CanaryCheck,
) {
    let Some(schedule_id) = schedule_id else {
        tracing::warn!(
            hostname = %hostname,
            repo_id,
            "no backup schedule found for canary result, skipping insert"
        );
        return;
    };
    if let Err(e) = db::insert_canary_result(
        &state.pool,
        schedule_id,
        check.success,
        &check.nonce,
        check.error_message.as_deref(),
        check.archive_name.as_deref(),
    )
    .await
    {
        tracing::error!(error = %e, "failed to insert canary result");
    }
}

/// The backup schedule a canary result most likely belongs to, for one whose
/// run could not be found.
async fn guessed_backup_schedule(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    repo_id: i64,
) -> Option<i64> {
    db::get_schedule_for_agent_repo(&state.pool, agent_id, repo_id, ScheduleType::Backup)
        .await
        .map_err(|e| {
            tracing::warn!(
                hostname = %hostname,
                repo_id,
                error = %e,
                "failed to look up schedule for canary result"
            );
        })
        .ok()
        .flatten()
        .map(|s| s.id)
}

struct CanaryFailure {
    agent_id: i64,
    repo_id: i64,
    repo_name: String,
    schedule_id: Option<i64>,
    check: CanaryCheck,
    run: Option<db::CanaryRun>,
}

async fn notify_canary_failed(state: &AppState, hostname: &str, failure: CanaryFailure) {
    let CanaryFailure {
        agent_id,
        repo_id,
        repo_name,
        schedule_id,
        check,
        run,
    } = failure;
    let schedule = match schedule_id {
        Some(sid) => db::get_schedule_name_and_next_run_at(&state.pool, sid, &repo_name)
            .await
            .ok(),
        None => None,
    };
    let (schedule_name, next_run_at) =
        schedule.map_or((None, None), |(name, next)| (Some(name), next));
    let status = run.as_ref().map_or(ReportStatus::Warning, |run| run.status);
    let event = NotificationEvent {
        event_type: EventType::CanaryFailed,
        hostname: hostname.to_owned(),
        repo_name,
        status: status.to_string(),
        error_message: check.error_message,
        timestamp: Timestamp::now(),
        repo_id: Some(repo_id),
        agent_id: Some(agent_id),
        schedule_id,
        schedule_name,
        archive_name: check.archive_name,
        run_id: run.and_then(|run| run.run_id),
        duration_secs: None,
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at,
        activity_url: None,
    };
    spawn_notification_dispatch(state, event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        build_test_state, formatted_logs_while, insert_agent_schedule, insert_test_repo,
    };

    const KEY: &[u8] = b"maintenance-test-key";

    /// The recorded results as (schedule, is it a verification, success),
    /// latest first.
    async fn recorded(pool: &sqlx::PgPool) -> Vec<(Option<i64>, bool, bool)> {
        db::summary_reports::check_results(pool, Timestamp::UNIX_EPOCH, Timestamp::MAX)
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.schedule_id, row.is_verify, row.success))
            .collect()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn checks_and_verifications_are_kept_for_the_reports(pool: sqlx::PgPool) {
        let state = build_test_state(pool.clone(), KEY);
        let repo = insert_test_repo(&state, "offsite").await;
        let agent = db::insert_agent(&pool, "web-01", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let schedule = insert_agent_schedule(&pool, repo, agent, "Weekly check").await;
        sqlx::query!(
            "UPDATE schedules SET schedule_type = 'check' WHERE id = $1",
            schedule
        )
        .execute(&pool)
        .await
        .unwrap();
        let repo_id = shared::types::RepoId(repo);
        for kind in [AwaitedResult::Check, AwaitedResult::Verify] {
            state.registry.expect_result(agent, repo, kind).await;
        }

        handle_check_completed(CheckCompletedArgs {
            hostname: "web-01",
            agent_id: agent,
            state: &state,
            repo_id,
            success: true,
            duration_secs: 1,
            error_message: None,
        })
        .await;
        handle_verify_completed(VerifyCompletedArgs {
            hostname: "web-01",
            agent_id: agent,
            state: &state,
            repo_id,
            success: false,
            duration_secs: 1,
            error_message: Some("damaged".to_owned()),
            files_verified: 3,
        })
        .await;

        assert_eq!(
            recorded(&pool).await,
            [(None, true, false), (Some(schedule), false, true)]
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_result_that_cannot_be_kept_is_logged(pool: sqlx::PgPool) {
        let result = CheckResult {
            agent_id: 1,
            repo_id: 1,
            kind: ScheduleType::Check,
            success: true,
        };
        let ((), log) = formatted_logs_while(record_result(&pool, result)).await;
        assert!(log.contains("failed to record a check result"), "{log}");
        assert_eq!(recorded(&pool).await.len(), 0);
    }
}
