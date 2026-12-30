// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restore tests on a schedule: a random sample of files of the newest
//! archive is extracted on the host it is of, compared with the archive and
//! deleted again.
//!
//! A test takes its turn on the repository like a backup does. One that could
//! not be carried out (the agent went away, is too old, or its host refuses
//! restores) is recorded as such and never as a failure: it says nothing
//! about the archive.

use std::time::Duration;

use shared::{
    protocol::{RepoOpKind, ServerToAgent, ServerToUi},
    restore_test::{
        RESTORE_TEST_TIMEOUT, RestoreTestReport, RestoreTestRequest, RestoreTestState,
        RestoreTestStatus, RestoreTestTarget,
    },
    time::Timestamp,
    types::{IndexStatus, RepoId, SystemEventType},
};
use tokio::sync::oneshot;
use uuid::Uuid;

use self::sample::Sampler;
use crate::{
    AppState, archive_index,
    db::{
        self,
        restore_tests::{Outcome, TargetTests, TestableTarget, Wanted},
    },
    error::ApiError,
    notifications::{EventType, NotificationEvent},
    repo_jobs,
    ws::{handler::spawn_notification_dispatch, registry::AgentRegistry},
};

mod sample;

/// How often the server looks for tests that are due.
const TICK_INTERVAL: Duration = Duration::from_mins(5);

/// How long the server waits for an agent: longer than the agent takes at
/// most, so the agent's own answer always comes first.
const ANSWER_TIMEOUT: Duration = RESTORE_TEST_TIMEOUT.saturating_add(Duration::from_mins(5));

/// How often a waiting test checks that its agent is still there.
const LINK_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Checks an agent may miss in a row before its test is given up. One that
/// only lost its connection keeps testing, and answers once it is back.
const MISSED_LINK_CHECKS: u32 = 12;

/// Starts the tests that are due, every [`TICK_INTERVAL`] until
/// `shutdown_token` fires.
pub async fn run_ticks(state: AppState, shutdown_token: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(TICK_INTERVAL);
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        start_due(&state, Timestamp::now()).await;
    }
}

/// The tests due at `now`: none while the schedules are paused. They stay due.
async fn due_targets(pool: &sqlx::PgPool, now: Timestamp) -> Result<Vec<TestableTarget>, ApiError> {
    if crate::schedule_pause::paused_until(pool, now)
        .await?
        .is_some()
    {
        return Ok(Vec::new());
    }
    db::restore_tests::testable_targets(pool, Wanted::Due(now)).await
}

/// Starts every test due at `now` whose agent is connected. The others stay
/// due: a host is not woken for a test.
async fn start_due(state: &AppState, now: Timestamp) {
    let due = match due_targets(&state.pool, now).await {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "failed to look for due restore tests");
            return;
        }
    };
    for target in due {
        if !state.registry.is_connected(target.agent_id).await {
            continue;
        }
        if let Err(e) = start(state, target).await {
            tracing::error!(error = %e, "failed to start a restore test");
        }
    }
}

/// Starts a test of `target` in the background. Returns whether it did:
/// another test of the same target may have started in the meantime.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the test cannot be recorded.
pub async fn start(state: &AppState, target: TestableTarget) -> Result<bool, ApiError> {
    let Some(id) = db::restore_tests::start(&state.pool, &target).await? else {
        return Ok(false);
    };
    state.ui_broadcast.send(ServerToUi::DataChanged);
    let task = state.clone();
    state.background_task_tracker.spawn_tracked(async move {
        let outcome = tokio::select! {
            outcome = take_turn(&task, id, &target) => outcome,
            // The next start of the server settles it.
            () = task.shutdown_token.cancelled() => return,
        };
        settle(&task, id, &target, outcome).await;
    });
    Ok(true)
}

/// Runs the test once the repository is free, and keeps it for that long.
async fn take_turn(
    state: &AppState,
    id: Uuid,
    target: &TestableTarget,
) -> Result<RestoreTestReport, String> {
    let op = state
        .repo_op_tracker
        .set_guarded(
            target.repo_id,
            RepoOpKind::RestoreTest,
            target.hostname.clone(),
            state.task_registry.clone(),
        )
        .await;
    let lock = state.repo_lock.acquire(target.repo_id).await;
    op.begin().await;
    announce(state, target.repo_id).await;
    let result = test(state, id, target).await;
    op.clear_now().await;
    drop(lock);
    announce(state, target.repo_id).await;
    result
}

/// Tells the UI what uses the repository now.
async fn announce(state: &AppState, repo_id: i64) {
    let op = state.repo_op_tracker.get(repo_id).await;
    state
        .ui_broadcast
        .send(ServerToUi::RepoOpChanged { repo_id, op });
}

async fn test(
    state: &AppState,
    id: Uuid,
    target: &TestableTarget,
) -> Result<RestoreTestReport, String> {
    ensure_indexed(state, target).await?;
    let mut sampler = Sampler::new(Timestamp::now(), rand::random::<f64>);
    archive_index::tree::for_each_entry(
        &state.pool,
        target.repo_id,
        &target.archive_name,
        |dir, entry| sampler.offer(dir, entry),
    )
    .await
    .map_err(|e| format!("could not read the archive's file list: {e}"))?;
    let files = sampler.finish();
    if files.is_empty() {
        return Err("the archive holds no regular file a restore test could extract".to_owned());
    }
    ask_agent(
        state,
        target,
        RestoreTestRequest {
            request_id: id.to_string(),
            repo_id: RepoId(target.repo_id),
            archive_name: target.archive_name.clone(),
            files,
        },
    )
    .await
}

/// Makes sure the archive's file list is there to pick from. The caller holds
/// the repository, so no other indexing of it is under way.
async fn ensure_indexed(state: &AppState, target: &TestableTarget) -> Result<(), String> {
    let TestableTarget {
        repo_id,
        archive_name,
        ..
    } = target;
    let unreadable = |e: ApiError| format!("could not read the archive's file list: {e}");
    let status = || archive_index::read_index_status_for_use(&state.pool, *repo_id, archive_name);
    if status().await.map_err(unreadable)? == Some(IndexStatus::Done) {
        return Ok(());
    }
    let archive_id = archive_index::ensure_index_job(&state.pool, *repo_id, archive_name)
        .await
        .map_err(unreadable)?;
    let mut ignore_progress = |_: u64, _: Option<&str>| {};
    let indexing = archive_index::run_indexing_with_lock_held(
        &state.pool,
        &state.encryption_key,
        *repo_id,
        archive_name,
        &mut ignore_progress,
        &state.task_registry,
    );
    archive_index::supervise_index_job(&state.pool, archive_id, archive_name, indexing).await;
    if status().await.map_err(unreadable)? == Some(IndexStatus::Done) {
        Ok(())
    } else {
        Err("the archive's file list could not be read from the repository".to_owned())
    }
}

/// Has the agent run the test, and waits for its answer for as long as the
/// agent is there. An agent too old to know the request says so at once.
async fn ask_agent(
    state: &AppState,
    target: &TestableTarget,
    request: RestoreTestRequest,
) -> Result<RestoreTestReport, String> {
    let gone = || format!("the agent on {} is not connected", target.hostname);
    let instance = state
        .registry
        .instance_id(target.agent_id)
        .await
        .ok_or_else(gone)?;
    crate::borg_2::check_agent(state, target.agent_id, &target.hostname, target.repo_id)
        .await
        .map_err(|e| e.to_string())?;
    let request_id = request.request_id.clone();
    let (tx, rx) = oneshot::channel();
    let pending = &state.pending_restore_tests;
    pending
        .insert(request_id.clone(), target.agent_id, tx)
        .await;
    let msg = ServerToAgent::RestoreTest(request);
    let job = repo_jobs::record(&state.pool, target.agent_id, instance.as_deref(), &msg).await;
    let sent = state
        .registry
        .send_to_instance(target.agent_id, instance.as_deref(), msg)
        .await;
    let answer = if sent.is_err() {
        repo_jobs::forget(&state.pool, target.agent_id, job).await;
        Err(gone())
    } else {
        answer_from(&state.registry, target, instance.as_deref(), rx).await
    };
    pending.remove(&request_id).await;
    answer
}

/// The answer that arrives on `rx`, unless the agent process `instance` can
/// no longer send one or takes longer than [`ANSWER_TIMEOUT`].
async fn answer_from(
    registry: &AgentRegistry,
    target: &TestableTarget,
    instance: Option<&str>,
    rx: oneshot::Receiver<Result<RestoreTestReport, String>>,
) -> Result<RestoreTestReport, String> {
    let went_away = || format!("the agent on {} went away during the test", target.hostname);
    tokio::select! {
        biased;
        answer = rx => answer.unwrap_or_else(|_| Err(went_away())),
        () = lost(registry, target.agent_id, instance) => Err(went_away()),
        () = tokio::time::sleep(ANSWER_TIMEOUT) => {
            Err(format!("the agent on {} did not answer in time", target.hostname))
        }
    }
}

/// Returns once the agent process `instance` will not answer any more: the
/// agent restarted, or stayed away for [`MISSED_LINK_CHECKS`].
async fn lost(registry: &AgentRegistry, agent_id: i64, instance: Option<&str>) {
    let mut missed: u32 = 0;
    while missed < MISSED_LINK_CHECKS {
        tokio::time::sleep(LINK_CHECK_INTERVAL).await;
        match registry.instance_id(agent_id).await {
            Some(current) if current.as_deref() == instance => missed = 0,
            Some(_) => return,
            None => missed = missed.saturating_add(1),
        }
    }
}

/// Records how the test ended, writes it to the activity log, and notifies
/// about a failure.
async fn settle(
    state: &AppState,
    id: Uuid,
    target: &TestableTarget,
    result: Result<RestoreTestReport, String>,
) {
    let outcome = outcome_of(result);
    if let Err(e) = db::restore_tests::finish(&state.pool, id, &outcome).await {
        tracing::error!(error = %e, "failed to record a restore test's outcome");
    }
    let (event_type, message) = event_for(target, &outcome);
    if let Err(e) =
        db::insert_repo_system_event(&state.pool, event_type, target.repo_id, &message).await
    {
        tracing::error!(error = %e, "failed to log a restore test's outcome");
    }
    if outcome.status == RestoreTestStatus::Failed {
        spawn_notification_dispatch(state, failure_notification(target, outcome));
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

fn outcome_of(result: Result<RestoreTestReport, String>) -> Outcome {
    match result {
        Ok(report) => Outcome {
            status: if report.failure.is_some() {
                RestoreTestStatus::Failed
            } else {
                RestoreTestStatus::Passed
            },
            files_verified: i32::try_from(report.files_verified).unwrap_or(i32::MAX),
            bytes_verified: i64::try_from(report.bytes_verified).unwrap_or(i64::MAX),
            error_message: report.failure,
        },
        Err(reason) => Outcome {
            status: RestoreTestStatus::NotRun,
            files_verified: 0,
            bytes_verified: 0,
            error_message: Some(reason),
        },
    }
}

/// What the activity log says about `outcome`.
fn event_for(target: &TestableTarget, outcome: &Outcome) -> (SystemEventType, String) {
    let subject = format!(
        "of archive {} on {} ({})",
        target.archive_name, target.hostname, target.repo_name
    );
    let error = outcome
        .error_message
        .as_deref()
        .unwrap_or("no reason given");
    match outcome.status {
        RestoreTestStatus::Passed => (
            SystemEventType::RestoreTestPassed,
            format!(
                "Restore test {subject} passed: {} files verified",
                outcome.files_verified
            ),
        ),
        RestoreTestStatus::Failed => (
            SystemEventType::RestoreTestFailed,
            format!("Restore test {subject} failed: {error}"),
        ),
        RestoreTestStatus::NotRun | RestoreTestStatus::Running => (
            SystemEventType::RestoreTestNotRun,
            format!("Restore test {subject} could not run: {error}"),
        ),
    }
}

fn failure_notification(target: &TestableTarget, outcome: Outcome) -> NotificationEvent {
    NotificationEvent {
        event_type: EventType::RestoreTestFailed,
        hostname: target.hostname.clone(),
        repo_name: target.repo_name.clone(),
        status: outcome.status.to_string(),
        error_message: outcome.error_message,
        timestamp: Timestamp::now(),
        repo_id: Some(target.repo_id),
        agent_id: Some(target.agent_id),
        schedule_id: Some(target.schedule_id),
        schedule_name: Some(target.schedule_name.clone()),
        archive_name: Some(target.archive_name.clone()),
        run_id: None,
        duration_secs: None,
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at: None,
        activity_url: None,
    }
}

/// Ends the tests an earlier server process left under way. A failure is
/// logged; those tests then stay listed as running until the next start.
pub async fn release_interrupted(pool: &sqlx::PgPool) {
    match db::restore_tests::release_interrupted(pool).await {
        Ok(0) => {}
        Ok(released) => tracing::info!(released, "ended interrupted restore tests"),
        Err(e) => tracing::warn!("failed to end interrupted restore tests: {e}"),
    }
}

/// What `tests` say about their target at `now`. A failed test counts until
/// one passes, however old it is.
#[must_use]
pub fn state_of(tests: &TargetTests, now: Timestamp) -> RestoreTestState {
    if tests.failed {
        return RestoreTestState::Failed;
    }
    // Without a passed test, the first one tried says since when one should
    // have passed.
    let since = tests.verified_at.or(tests.tried_since);
    let stale = since.is_some_and(|since| {
        now.checked_sub(shared::time::days(
            i64::from(tests.interval_days).saturating_mul(2),
        ))
        .is_some_and(|limit| since < limit)
    });
    match (stale, tests.verified_at) {
        (true, _) => RestoreTestState::Stale,
        (false, Some(_)) => RestoreTestState::Verified,
        (false, None) => RestoreTestState::Pending,
    }
}

/// `tests` as the API returns them.
#[must_use]
pub fn describe(tests: TargetTests, now: Timestamp) -> RestoreTestTarget {
    RestoreTestTarget {
        state: state_of(&tests, now),
        schedule_id: tests.schedule_id,
        schedule_name: tests.schedule_name,
        agent_id: tests.agent_id,
        hostname: tests.hostname,
        repo_id: tests.repo_id,
        repo_name: tests.repo_name,
        running: tests.running,
        verified_at: tests.verified_at,
        last_status: tests.last_status,
        last_finished_at: tests.last_finished_at,
        last_archive_name: tests.last_archive_name,
        last_files: tests.last_files,
        last_bytes: tests.last_bytes,
        last_error: tests.last_error,
    }
}

#[cfg(test)]
pub(crate) mod tests;
