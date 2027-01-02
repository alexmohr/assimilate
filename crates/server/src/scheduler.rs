// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use shared::{
    protocol::{ServerToAgent, ServerToUi},
    schedule::calculate_next_run,
    time::Timestamp,
    types::{OnFailure, RepoId, ReportStatus, ScheduleType, ScheduleWakeOverride, SystemEventType},
};
use sqlx::PgPool;
use uuid::Uuid;

pub use self::in_flight::InFlightSchedules;
use self::{in_flight::FirstAttempt, supervise::supervise};
use crate::{
    AppState, RepoLock,
    api::repos::{lock_for_sync, sync_existing_archives},
    borg_2,
    borg_2::AgentWithoutBorg2,
    db,
    db::DueScheduleRow,
    power,
    repo_op_tracker::RepoOpTracker,
    tunnel::TunnelManager,
    ws::{
        completion_bus, completion_bus::CompletionBus, registry::AgentRegistry,
        ui_broadcast::UiBroadcast,
    },
};

mod in_flight;
mod supervise;

const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_RETENTION_INTERVAL: Duration = Duration::from_hours(1);
const DEFAULT_SYNC_CHECK_INTERVAL: Duration = Duration::from_mins(1);
const DEFAULT_SESSION_CLEANUP_INTERVAL: Duration = Duration::from_hours(1);

/// Reads `var` as a whole number of seconds, falling back to `default` when unset or
/// unparsable - mirrors [`shared::borg::kill_escalation_delay`]'s override pattern.
/// Clamped to a 1s minimum: unlike `kill_escalation_delay`'s `Duration` (which only ever
/// feeds `tokio::time::sleep`), these feed `tokio::time::interval`, which *panics* on a
/// zero period - an operator setting e.g. `SCHEDULER_TICK_INTERVAL_SECS=0` would otherwise
/// panic the whole `run()` future on first poll and silently kill scheduled backups,
/// retention cleanup, disk sync, and session cleanup together.
pub(crate) fn duration_from_env_secs(var: &str, default: Duration) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(default, |secs| Duration::from_secs(secs.max(1)))
}

/// Overridable via `SCHEDULER_TICK_INTERVAL_SECS`. Coverage-instrumented e2e runs set
/// this (and `SCHEDULER_SYNC_CHECK_INTERVAL_SECS`) to a value longer than any test run
/// so only `tokio::time::interval`'s guaranteed-immediate first tick ever fires -
/// without this, the number of real ticks completed during a live e2e session depends
/// on how long that session happens to run, and every line each tick's call graph
/// touches shows up in the coverage report with a hit count that swings by exactly one
/// tick's worth between CI runs, which `coverage-diff-check.yml` reports as a
/// regression even though nothing about the code changed.
fn tick_interval() -> Duration {
    duration_from_env_secs("SCHEDULER_TICK_INTERVAL_SECS", DEFAULT_TICK_INTERVAL)
}

/// Overridable via `SCHEDULER_RETENTION_INTERVAL_SECS`.
fn retention_interval() -> Duration {
    duration_from_env_secs(
        "SCHEDULER_RETENTION_INTERVAL_SECS",
        DEFAULT_RETENTION_INTERVAL,
    )
}

/// Overridable via `SCHEDULER_SYNC_CHECK_INTERVAL_SECS` - see [`tick_interval`].
fn sync_check_interval() -> Duration {
    duration_from_env_secs(
        "SCHEDULER_SYNC_CHECK_INTERVAL_SECS",
        DEFAULT_SYNC_CHECK_INTERVAL,
    )
}

/// Overridable via `SCHEDULER_SESSION_CLEANUP_INTERVAL_SECS`.
fn session_cleanup_interval() -> Duration {
    duration_from_env_secs(
        "SCHEDULER_SESSION_CLEANUP_INTERVAL_SECS",
        DEFAULT_SESSION_CLEANUP_INTERVAL,
    )
}
const SYNC_WARN_DURATION: Duration = Duration::from_mins(5);
/// Default number of consecutive failures to reach a schedule's agent (offline or
/// unreachable at trigger time) tolerated before the schedule is disabled rather than
/// retried again - see [`db::record_schedule_failure`]. Matches the `schedules
/// .missed_backup_threshold` column's DB default; each schedule's own configured
/// value (`DueScheduleRow::missed_backup_threshold`) is used at the actual call site
/// in [`record_schedule_failure_once`], so this constant only backs schedules with no
/// targets (never actually reached) and tests exercising `db::record_schedule_failure`
/// directly. A disabled schedule is re-enabled automatically once every one of its
/// targets reconnects (see
/// `ws::handler::connection::reenable_system_disabled_schedules_on_reconnect`).
const MAX_CONSECUTIVE_FAILURES: i32 = 3;
/// Fallback backoff (hours), applied by [`persist_schedule_failure`] when the
/// schedule's own cron expression can't be evaluated for `next_run_at` (an invalid
/// expression, one with no next occurrence, or an ambiguous/invalid local time for this
/// particular tick). Without some fixed backoff here, a schedule in that state would
/// never get a real `next_run_at` to fall back on and would keep re-triggering on every
/// scheduler tick forever - the exact unbounded-retry problem this whole mechanism
/// exists to prevent.
const CRON_EVAL_FAILURE_BACKOFF_HOURS: i64 = 1;

/// Ticks due schedules on [`tick_interval`] until `shutdown_token` fires. Split out of
/// `run()` (rather than an inline closure) purely to keep `run()` itself under the
/// line-count limit now that `TickDeps` carries the notification fields too.
async fn run_schedule_ticks(state: AppState, shutdown_token: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(tick_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        let ticked = dispatch_due_schedules(&TickDeps {
            pool: &state.pool,
            registry: &state.registry,
            encryption_key: &state.encryption_key,
            tunnel_manager: &state.tunnel_manager,
            completion_bus: &state.completion_bus,
            repo_lock: &state.repo_lock,
            repo_op_tracker: &state.repo_op_tracker,
            ui_broadcast: &state.ui_broadcast,
            background_task_tracker: &state.background_task_tracker,
            power_sessions: &state.power_sessions,
            notification_service: &state.notification_service,
            task_registry: &state.task_registry,
            in_flight: &state.in_flight_schedules,
        })
        .await;
        match ticked {
            // Each run carries on as its own task: one waiting for a repository
            // lock or a host to wake must not hold up the next tick's schedules.
            Ok(_) => state.metrics.record_scheduler_tick(Timestamp::now()),
            Err(e) => tracing::error!(error = %e, "scheduler tick failed"),
        }
    }
}

/// Releases, on [`crate::power::power_hold_sweep_interval`], the power holds a
/// previous server process left behind once their runs are done - see
/// [`crate::power::release_orphaned_holds`].
async fn run_power_hold_sweeps(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(crate::power::power_hold_sweep_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        crate::power::release_orphaned_holds(crate::power::PowerCtx {
            pool: &state.pool,
            registry: &state.registry,
            ui_broadcast: &state.ui_broadcast,
            power_sessions: &state.power_sessions,
        })
        .await;
    }
}

/// Fails backup runs that stayed `started` past the System page's limit; see
/// [`crate::stale_runs`].
async fn run_stale_run_sweeps(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(crate::stale_runs::SWEEP_INTERVAL);
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        crate::stale_runs::sweep(&state).await;
    }
}

/// Main scheduler loop: ticks schedules, runs retention, syncs repos, and cleans up sessions.
/// Every inner loop races its interval tick against `state.shutdown_token`, so the whole
/// function returns promptly once shutdown starts instead of keeping the process alive
/// (and, in a coverage build, keeping LLVM's atexit-flush from ever running) until the
/// runtime is torn down out from under it.
///
/// Each loop runs as its own supervised task (see [`supervise`]): a panic in one is logged
/// and that loop restarted, instead of silently stopping scheduled backups, catch-ups,
/// maintenance and session cleanup along with it.
pub async fn run(state: AppState) {
    let _receiver = state.completion_bus.subscribe();

    tokio::join!(
        supervised("schedule ticks", &state, run_schedule_ticks),
        supervised("retention cleanup", &state, run_retention_ticks),
        supervised("index eviction", &state, run_index_eviction_ticks),
        supervised("repository sync", &state, run_repo_sync_ticks),
        supervised("repository catch-up", &state, run_repo_catch_up_ticks),
        supervised("power hold sweep", &state, run_power_hold_sweeps),
        supervised("maintenance", &state, run_maintenance_ticks),
        supervised("server backup", &state, run_server_backup_ticks),
        supervised("session cleanup", &state, run_session_cleanup_ticks),
        supervised("stale run sweep", &state, run_stale_run_sweeps),
        supervised("mount sweep", &state, crate::mounts::run_sweeps),
        supervised("restore tests", &state, crate::restore_tests::run_ticks),
        supervised(
            "summary reports",
            &state,
            crate::notifications::summary_report::run_ticks
        ),
    );
}

/// Supervises one of [`run`]'s loops, starting it afresh with its own copy of `state`
/// whenever it stops unexpectedly.
fn supervised<Fut>(
    name: &'static str,
    state: &AppState,
    run_loop: fn(AppState, tokio_util::sync::CancellationToken) -> Fut,
) -> impl Future<Output = ()> + use<Fut>
where
    Fut: Future<Output = ()> + Send + 'static,
{
    let state = state.clone();
    let shutdown_token = state.shutdown_token.clone();
    supervise(name, shutdown_token, move || {
        run_loop(state.clone(), state.shutdown_token.clone())
    })
}

/// Its own loop rather than a step inside `tick`: a pass can spend the SSH probe timeout
/// on each repository it asks, and the schedule tick is what every other backup on the
/// server waits behind.
///
/// Named for the repository half because that is where it started, but it also ends host
/// waits that have run out of time - see `catch_up::expire_agent_catch_ups` - and asks
/// dependency hosts whether they are back - see `dependencies::catch_up` - and runs
/// backups that lost a source once more - see `incomplete`.
async fn run_repo_catch_up_ticks(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(crate::repo_catch_up::poll_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        // Both halves of the give-up window, on the same pass: a repository is asked
        // whether it is back, and a host that was never going to come back stops being
        // waited for.
        crate::catch_up::expire_agent_catch_ups(&state).await;
        crate::repo_catch_up::run_pending_repo_catch_ups(&state).await;
        crate::dependencies::catch_up::run_pending_dependency_catch_ups(&state).await;
        crate::incomplete::run_due_catch_ups(&state, Timestamp::now()).await;
    }
}

/// Prunes old reports, events and delivery history on [`retention_interval`].
async fn run_retention_ticks(state: AppState, shutdown_token: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(retention_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        retention_tick(&state.pool).await;
    }
}

/// One retention pass; a failure is logged and the next tick tries again.
async fn retention_tick(pool: &sqlx::PgPool) {
    if let Err(e) = run_retention_cleanup(pool).await {
        tracing::error!(error = %e, "retention cleanup failed");
    }
}

/// Syncs the repositories whose `sync_schedule` has come due, on [`sync_check_interval`].
async fn run_repo_sync_ticks(state: AppState, shutdown_token: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(sync_check_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        run_repo_sync(
            &state.pool,
            &state.encryption_key,
            &state.ui_broadcast,
            &state.repo_op_tracker,
            &state.repo_lock,
            &state.background_task_tracker,
            &state.task_registry,
        )
        .await;
    }
}

/// Deletes expired sessions on [`session_cleanup_interval`].
async fn run_session_cleanup_ticks(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(session_cleanup_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        session_cleanup_tick(&state.pool).await;
    }
}

/// Deletes the sessions that have expired and the single sign-on logins
/// nobody came back from; a failure is logged and the next
/// tick tries again.
async fn session_cleanup_tick(pool: &sqlx::PgPool) {
    match db::delete_expired_sessions(pool).await {
        Ok(count) if count > 0 => {
            tracing::debug!(count, "deleted expired sessions");
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(error = %e, "session cleanup failed");
        }
    }
    if let Err(e) = db::oidc::delete_expired_logins(pool).await {
        tracing::warn!(error = %e, "cleanup of abandoned single sign-on logins failed");
    }
}

/// Waits for the next tick. Returns `false` once the server shuts down.
async fn ticked(
    interval: &mut tokio::time::Interval,
    shutdown_token: &tokio_util::sync::CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        () = shutdown_token.cancelled() => false,
        _ = interval.tick() => true,
    }
}

/// Runs the maintenance of append-only repositories as it comes due: the
/// agents' key cannot delete from them, so the server prunes and compacts them.
/// Offsite copies come due on the same tick.
async fn run_maintenance_ticks(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(maintenance_check_interval());
    while ticked(&mut interval, &shutdown_token).await {
        crate::maintenance::notices::sweep(&state).await;
        crate::maintenance::undo::remove_old_files(&state).await;
        crate::maintenance::run_due(&state).await;
        crate::offsite::run_due(&state).await;
    }
}

/// Backs up the server itself whenever its own schedule comes due.
async fn run_server_backup_ticks(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(maintenance_check_interval());
    while ticked(&mut interval, &shutdown_token).await {
        crate::server_backup::run_due(&state).await;
    }
}

/// How often the scheduler looks for append-only repositories whose
/// maintenance has come due. Cron resolves to the minute, so a minute is as
/// fine as it needs to be.
fn maintenance_check_interval() -> std::time::Duration {
    std::time::Duration::from_mins(1)
}

/// Check every repo with a `sync_schedule` cron and trigger a sync if due.
pub async fn run_repo_sync(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    ui_broadcast: &UiBroadcast,
    repo_op_tracker: &RepoOpTracker,
    repo_lock: &RepoLock,
    background_task_tracker: &crate::background_tasks::BackgroundTaskTracker,
    task_registry: &shared::task_registry::TaskRegistry,
) {
    let repos = match db::list_repos_with_sync_schedule(pool).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "failed to list repos for sync");
            return;
        }
    };

    let tz = db::get_schedule_timezone(pool)
        .await
        .unwrap_or(jiff::tz::TimeZone::UTC);
    let now = Timestamp::now();

    let importing_ids: std::collections::HashSet<i64> =
        match db::list_importing_repo_ids(pool).await {
            Ok(ids) => ids.into_iter().collect(),
            Err(e) => {
                tracing::error!(error = %e, "failed to list importing repos for sync guard");
                return;
            }
        };

    for repo in repos {
        if !repo.enabled {
            continue;
        }

        if importing_ids.contains(&repo.id) {
            tracing::debug!(
                repo_id = repo.id,
                "skipping scheduled sync: import in progress"
            );
            continue;
        }

        let Some(ref cron_expr) = repo.sync_schedule else {
            continue;
        };

        // Counted from the last attempt, not the last success: a repository
        // that cannot be reached would otherwise stay due and be tried again,
        // and reported as failed again, on every check.
        let from = repo
            .last_synced_at
            .max(repo.last_sync_failed_at)
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let next_run = match calculate_next_run(cron_expr, from, &tz) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(
                    repo_id = repo.id,
                    cron = %cron_expr,
                    error = %e,
                    "invalid sync_schedule cron, skipping"
                );
                continue;
            }
        };

        if next_run > now {
            continue;
        }

        // ImportingGuard::acquire's returned guard is held for the task's lifetime
        // so a panic inside sync_existing_archives still clears
        // repo_import_state.importing (via spawned cleanup, since Drop can't
        // await) instead of leaving it permanently "importing" - which would
        // also block this repo's own periodic sync forever, since it's skipped
        // above whenever `importing_ids` contains it.
        let importing_guard =
            match db::ImportingGuard::acquire(pool, repo.id, task_registry.clone()).await {
                Ok(guard) => guard,
                Err(e) => {
                    tracing::error!(
                        repo_id = repo.id,
                        error = %e,
                        "failed to set importing flag for scheduled sync"
                    );
                    continue;
                }
            };

        // set_guarded's returned guard is held for the task's lifetime so a panic
        // inside sync_existing_archives still clears this repo's entry (via
        // spawned cleanup, since Drop can't await) instead of leaving it
        // permanently "active" - see RepoOpGuard. The guard only ever clears the
        // exact operation it was created for, so it can't clobber a later
        // operation that reuses this repo_id after this one's own clear_now()
        // already ran. While a backup is still running on the repository, the
        // sync only counts as queued behind it until it gets the lock.
        let op_clear_guard = repo_op_tracker
            .set_guarded(
                repo.id,
                shared::protocol::RepoOpKind::ServerSync,
                "server".to_owned(),
                task_registry.clone(),
            )
            .await;
        ui_broadcast.send(ServerToUi::RepoOpChanged {
            repo_id: repo.id,
            op: repo_op_tracker.get(repo.id).await,
        });

        // Claimed synchronously (before spawning) rather than inside run_scheduled_repo_sync,
        // so background_task_tracker.any_active() reflects this task immediately instead of
        // only once it gets its first poll - the same race class fixed for
        // enrich_archive_stats_background in #371. Without this, a test that only waits on
        // repo_op_tracker (which clears earlier, right after sync_existing_archives returns)
        // can observe run_scheduled_repo_sync's own bookkeeping - handle_scheduled_sync_success
        // in particular - as a scheduling coincidence, which is exactly what produced
        // non-deterministic coverage on scheduler.rs.
        let task_guard = background_task_tracker.begin();
        let task = ScheduledRepoSync {
            pool: pool.clone(),
            encryption_key: *encryption_key,
            ui_broadcast: ui_broadcast.clone(),
            op_clear_guard,
            importing_guard,
            repo_lock: repo_lock.clone(),
            background_task_tracker: background_task_tracker.clone(),
            task_guard,
            task_registry: task_registry.clone(),
            repo_id: repo.id,
            repo_name: repo.name.clone(),
        };
        tokio::spawn(run_scheduled_repo_sync(task));
    }
}

struct ScheduledRepoSync {
    pool: PgPool,
    encryption_key: [u8; 32],
    ui_broadcast: UiBroadcast,
    op_clear_guard: crate::repo_op_tracker::RepoOpGuard,
    importing_guard: db::ImportingGuard,
    repo_lock: RepoLock,
    background_task_tracker: crate::background_tasks::BackgroundTaskTracker,
    task_guard: crate::background_tasks::BackgroundTaskGuard,
    task_registry: shared::task_registry::TaskRegistry,
    repo_id: i64,
    repo_name: String,
}

async fn run_scheduled_repo_sync(task: ScheduledRepoSync) {
    let ScheduledRepoSync {
        pool,
        encryption_key,
        ui_broadcast,
        op_clear_guard,
        importing_guard,
        repo_lock,
        background_task_tracker,
        task_guard: _task_guard,
        task_registry,
        repo_id,
        repo_name,
    } = task;

    let _repo_guard = lock_for_sync(&repo_lock, &ui_broadcast, repo_id, &op_clear_guard).await;
    let start = std::time::Instant::now();
    let sync_result = sync_existing_archives(
        &pool,
        &encryption_key,
        repo_id,
        &ui_broadcast,
        &background_task_tracker,
        &task_registry,
    )
    .await;

    op_clear_guard.clear_now().await;
    ui_broadcast.send(ServerToUi::RepoOpChanged {
        repo_id,
        op: op_clear_guard.current_op().await,
    });

    match sync_result {
        Ok((added, removed)) => {
            handle_scheduled_sync_success(ScheduledSyncSuccess {
                pool: &pool,
                ui_broadcast: &ui_broadcast,
                importing_guard,
                repo_id,
                repo_name: &repo_name,
                elapsed: start.elapsed(),
                added,
                removed,
            })
            .await;
        }
        Err(crate::error::ApiError::NotFound(ref reason)) => {
            tracing::warn!(
                repo_id,
                repo_name = %repo_name,
                reason = %reason,
                "skipping sync for repo that no longer exists"
            );
            importing_guard.clear_now().await;
            crate::api::repos::clear_import_progress_state(&pool, &ui_broadcast, repo_id).await;
            ui_broadcast.send(ServerToUi::DataChanged);
        }
        Err(e) => {
            let elapsed = start.elapsed();
            let msg = format!(
                "periodic sync failed for '{repo_name}' after {:.1}s: {e}",
                elapsed.as_secs_f64()
            );
            tracing::error!("{msg}");
            if let Err(log_err) =
                db::insert_repo_system_event(&pool, SystemEventType::RepoSyncFailed, repo_id, &msg)
                    .await
            {
                tracing::error!(error = %log_err, "failed to log sync event");
            }
            importing_guard.clear_now().await;
            if let Err(e2) = db::set_repo_import_error(&pool, repo_id, Some(&format!("{e}"))).await
            {
                tracing::error!(repo_id, error = %e2, "failed to set import_error");
            }
            crate::api::repos::clear_import_progress_state(&pool, &ui_broadcast, repo_id).await;
            ui_broadcast.send(ServerToUi::DataChanged);
        }
    }
}

/// Arguments for [`handle_scheduled_sync_success`], bundled (rather than
/// passed individually) to stay under clippy's argument-count limit.
struct ScheduledSyncSuccess<'a> {
    pool: &'a PgPool,
    ui_broadcast: &'a UiBroadcast,
    importing_guard: db::ImportingGuard,
    repo_id: i64,
    repo_name: &'a str,
    elapsed: std::time::Duration,
    added: u64,
    removed: u64,
}

/// Handles bookkeeping and logging after a scheduled sync completed
/// successfully: clears importing/error state and records a system event for
/// content changes or a slow-sync warning.
async fn handle_scheduled_sync_success(success: ScheduledSyncSuccess<'_>) {
    let ScheduledSyncSuccess {
        pool,
        ui_broadcast,
        importing_guard,
        repo_id,
        repo_name,
        elapsed,
        added,
        removed,
    } = success;
    let duration_secs = elapsed.as_secs();

    if let Err(e) = db::update_repo_last_synced(pool, repo_id).await {
        tracing::error!(repo_id, error = %e, "failed to update last_synced_at");
    }
    if let Err(e) = db::update_repo_last_op(
        pool,
        repo_id,
        shared::protocol::RepoOpKind::ServerSync,
        Timestamp::now(),
        "server",
    )
    .await
    {
        tracing::error!(repo_id, error = %e, "failed to update last_op after sync");
    }

    importing_guard.clear_now().await;
    if let Err(e) = db::set_repo_import_error(pool, repo_id, None).await {
        tracing::error!(repo_id, error = %e, "failed to clear import_error after sync");
    }
    crate::api::repos::clear_import_progress_state(pool, ui_broadcast, repo_id).await;
    ui_broadcast.send(ServerToUi::DataChanged);

    if added > 0 || removed > 0 {
        let msg = format!(
            "periodic sync for '{repo_name}': added {added}, removed {removed} archives in \
             {duration_secs}s",
        );
        tracing::info!("{msg}");
        let recorded =
            db::insert_repo_system_event(pool, SystemEventType::RepoSync, repo_id, &msg).await;
        if let Err(e) = recorded {
            tracing::error!(error = %e, "failed to log sync event");
        }
    }

    if elapsed > SYNC_WARN_DURATION {
        let msg = format!(
            "periodic sync for '{repo_name}' took {duration_secs}s (exceeds {}s threshold)",
            SYNC_WARN_DURATION.as_secs()
        );
        tracing::error!("{msg}");
        let recorded =
            db::insert_repo_system_event(pool, SystemEventType::RepoSyncSlow, repo_id, &msg).await;
        if let Err(e) = recorded {
            tracing::error!(error = %e, "failed to log slow sync event");
        }
    }
}

/// Not user-configurable (unlike the settings-driven cutoffs in
/// `run_retention_cleanup`): this is background account-security bookkeeping
/// rather than a report/event retention policy a user would want to tune.
const LOGIN_ATTEMPT_RETENTION_DAYS: i64 = 90;

/// Not user-configurable either: no summary report looks back further than the
/// last one sent, and the protection score reads the latest results, which stay.
const CHECK_RESULT_RETENTION_DAYS: i64 = 90;

/// Reads a `*_retention_days` setting, falling back to `legacy` (the old
/// single `retention_days` setting) and then `default` if unset or
/// unparseable.
async fn retention_days_setting(
    pool: &PgPool,
    key: &str,
    legacy: Option<i64>,
    default: i64,
) -> Result<i64, crate::error::ApiError> {
    Ok(db::get_parsed_setting::<i64>(pool, key)
        .await?
        .or(legacy)
        .unwrap_or(default))
}

/// The instant records kept for `days` must be newer than, or `None` when the
/// setting `key` deletes nothing: `0` (or less) keeps them forever, and a
/// window reaching back past the earliest representable instant - a value
/// stored before the API capped it - is logged and skipped, so it holds up
/// neither the other cleanups nor the scheduler.
fn retention_cutoff(key: &str, days: i64, now: Timestamp) -> Option<Timestamp> {
    if days <= 0 {
        return None;
    }
    let cutoff = now.checked_sub(shared::time::days(days));
    if cutoff.is_none() {
        tracing::warn!(
            setting = key,
            days,
            "retention setting out of range, skipping its cleanup"
        );
    }
    cutoff
}

async fn run_retention_cleanup(pool: &PgPool) -> Result<(), crate::error::ApiError> {
    let legacy_retention = db::get_parsed_setting::<i64>(pool, "retention_days").await?;

    let report_days = retention_days_setting(pool, "report_retention_days", None, 0).await?;
    let failed_days =
        retention_days_setting(pool, "failed_report_retention_days", legacy_retention, 365).await?;
    let event_days =
        retention_days_setting(pool, "system_event_retention_days", legacy_retention, 90).await?;
    let notification_delivery_days = retention_days_setting(
        pool,
        "notification_delivery_retention_days",
        legacy_retention,
        30,
    )
    .await?;
    let run_event_days =
        retention_days_setting(pool, "run_event_retention_days", legacy_retention, 90).await?;

    let mut events_deleted: u64 = 0;
    let mut reports_deleted: u64 = 0;
    let mut archive_reports_deleted: u64 = 0;
    let mut login_attempts_deleted: u64 = 0;
    let mut notification_deliveries_deleted: u64 = 0;
    let mut run_events_deleted: u64 = 0;
    let mut restore_runs_deleted: u64 = 0;
    let mut restore_tests_deleted: u64 = 0;

    if let Some(cutoff) =
        Timestamp::now().checked_sub(shared::time::days(LOGIN_ATTEMPT_RETENTION_DAYS))
    {
        login_attempts_deleted = db::delete_login_attempts_before(pool, cutoff).await?;
    }
    let checks_from =
        Timestamp::now().saturating_sub(shared::time::days(CHECK_RESULT_RETENTION_DAYS));
    db::summary_reports::delete_check_results_before(pool, checks_from).await?;

    let now = Timestamp::now();
    if let Some(cutoff) = retention_cutoff("report_retention_days", report_days, now) {
        archive_reports_deleted =
            db::delete_backup_reports_with_archive_before(pool, cutoff).await?;
    }

    if let Some(cutoff) = retention_cutoff("failed_report_retention_days", failed_days, now) {
        reports_deleted = db::delete_backup_reports_before(pool, cutoff).await?;
    }

    if let Some(cutoff) = retention_cutoff("system_event_retention_days", event_days, now) {
        events_deleted = db::delete_system_events_before(pool, cutoff).await?;
        restore_runs_deleted =
            db::restore_runs::delete_finished_restore_runs_before(pool, cutoff).await?;
        restore_tests_deleted = db::restore_tests::delete_before(pool, cutoff).await?;
    }

    if let Some(cutoff) = retention_cutoff(
        "notification_delivery_retention_days",
        notification_delivery_days,
        now,
    ) {
        notification_deliveries_deleted =
            db::delete_notification_deliveries_before(pool, cutoff).await?;
    }

    if let Some(cutoff) = retention_cutoff("run_event_retention_days", run_event_days, now) {
        run_events_deleted = db::run_events::delete_run_events_before(pool, cutoff).await?;
    }

    if events_deleted > 0
        || reports_deleted > 0
        || archive_reports_deleted > 0
        || login_attempts_deleted > 0
        || notification_deliveries_deleted > 0
        || run_events_deleted > 0
        || restore_runs_deleted > 0
        || restore_tests_deleted > 0
    {
        tracing::info!(
            events_deleted,
            reports_deleted,
            archive_reports_deleted,
            login_attempts_deleted,
            notification_deliveries_deleted,
            run_events_deleted,
            restore_runs_deleted,
            restore_tests_deleted,
            report_days,
            failed_days,
            event_days,
            notification_delivery_days,
            run_event_days,
            "retention cleanup completed"
        );
    }

    Ok(())
}

/// Evicts stale archive content indexes on the retention interval.
///
/// Its own loop rather than a step of the retention cleanup: a pass waits for
/// each repository's lock, which a long sync can hold for a while. The pass
/// itself is raced against shutdown too, so a wait on a lock never holds the
/// process open; dropping it mid-batch only rolls that batch's transaction
/// back.
async fn run_index_eviction_ticks(
    state: AppState,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(retention_interval());
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            () = run_index_eviction(&state.pool, &state.repo_lock) => {}
        }
    }
}

/// One pass of the archive content-index eviction, logging rather than
/// propagating a failure so the next interval simply tries again.
async fn run_index_eviction(pool: &PgPool, repo_lock: &crate::RepoLock) {
    match crate::archive_index::eviction::run_index_eviction(pool, repo_lock).await {
        Ok(outcome) if outcome.archives > 0 => {
            tracing::info!(
                archives = outcome.archives,
                dir_rows = outcome.dir_rows,
                paths = outcome.paths,
                "evicted stale archive content indexes"
            );
        }
        Ok(_) => {}
        Err(e) => tracing::error!(error = %e, "archive content-index eviction failed"),
    }
}

/// Dependencies needed to evaluate and trigger due schedules. Bundled into one
/// struct (rather than passed as individual arguments) to keep `tick`'s
/// signature manageable as the scheduler grows more cross-cutting concerns
/// (op tracking, broadcasts) beyond the original trigger/wait logic.
#[derive(Clone, Copy)]
struct TickDeps<'a> {
    pool: &'a PgPool,
    registry: &'a AgentRegistry,
    encryption_key: &'a [u8; 32],
    tunnel_manager: &'a TunnelManager,
    completion_bus: &'a CompletionBus,
    repo_lock: &'a RepoLock,
    repo_op_tracker: &'a RepoOpTracker,
    ui_broadcast: &'a UiBroadcast,
    background_task_tracker: &'a crate::background_tasks::BackgroundTaskTracker,
    power_sessions: &'a crate::power::PowerSessionTracker,
    notification_service: &'a crate::notifications::NotificationService,
    task_registry: &'a shared::task_registry::TaskRegistry,
    /// Schedules with a run still on its way to its first target, which a
    /// tick must not start again - see [`in_flight`].
    in_flight: &'a InFlightSchedules,
}

/// The schedules to start at `now`: none while they are paused.
async fn due_schedules(
    pool: &PgPool,
    now: Timestamp,
) -> Result<Vec<db::DueScheduleRow>, crate::error::ApiError> {
    if crate::schedule_pause::holds_schedules(pool, now).await? {
        return Ok(Vec::new());
    }
    db::list_due_schedules(pool, now).await
}

/// Starts a run, as its own task, for every due schedule that has none on its
/// way to its first target yet, and returns without waiting for any of them.
/// Each returned receiver hears when its run has attempted its first target
/// (or ended without one).
async fn dispatch_due_schedules(
    deps: &TickDeps<'_>,
) -> Result<Vec<tokio::sync::oneshot::Receiver<()>>, crate::error::ApiError> {
    let TickDeps {
        pool,
        registry,
        encryption_key,
        tunnel_manager,
        completion_bus,
        repo_lock,
        repo_op_tracker,
        ui_broadcast,
        background_task_tracker,
        power_sessions,
        notification_service,
        task_registry,
        in_flight,
    } = *deps;
    let now = Timestamp::now();
    let due = due_schedules(pool, now).await?;

    if due.is_empty() {
        return Ok(Vec::new());
    }

    let tz = db::get_schedule_timezone(pool).await?;

    // Group rows by schedule_id, preserving ORDER BY s.id, st.execution_order from the query.
    let mut schedule_groups: Vec<(i64, String, Vec<DueScheduleRow>)> = Vec::new();
    for row in due {
        match schedule_groups.last_mut() {
            Some((id, _, targets)) if *id == row.schedule_id => {
                targets.push(row);
            }
            _ => {
                let cron = row.cron_expression.clone();
                schedule_groups.push((row.schedule_id, cron, vec![row]));
            }
        }
    }

    let mut dispatched = Vec::with_capacity(schedule_groups.len());
    for (schedule_id, cron, targets) in schedule_groups {
        let Some(first) = targets.first() else {
            continue;
        };
        let on_failure = first.on_failure;
        // Its `next_run_at` only moves on once that run attempts its first
        // target, so until then the schedule still reads as due.
        let Some(claim) = in_flight.claim(schedule_id) else {
            tracing::debug!(
                schedule_id,
                "schedule's previous run has not reached its first target yet, not starting \
                 another"
            );
            continue;
        };

        let run_id = Uuid::new_v4().to_string();

        for target in &targets {
            let run = db::PendingRun {
                agent_id: target.agent_id,
                repo_id: target.repo_id,
                schedule_id: Some(schedule_id),
                run_id: &run_id,
                triggered_at: now,
            };
            let trigger = db::PendingTrigger::Automatic;
            if let Err(e) = db::insert_pending_run(pool, target.schedule_type, run, trigger).await {
                tracing::warn!(
                    schedule_id,
                    hostname = %target.hostname,
                    error = %e,
                    "failed to insert pending record"
                );
            }
        }

        let (triggered_tx, triggered_rx) = FirstAttempt::new(claim);
        // Claimed synchronously (before spawning) rather than inside run_sequential_schedule,
        // so background_task_tracker.any_active() reflects this task immediately instead of
        // only once it gets its first poll - same pattern as run_scheduled_repo_sync above,
        // fixed for the same reason (#371). Without this, await_target_completion (which can
        // run for as long as every target's backup takes) is a fully untracked tokio::spawn:
        // whether it finishes before e2e teardown polls background_ops_in_flight and stops
        // containers is a scheduling race, producing non-deterministic coverage on this
        // function whenever a multi-target schedule actually fires during a run.
        let task_guard = background_task_tracker.begin();
        let ctx = SequentialExecution {
            pool: pool.clone(),
            registry: registry.clone(),
            encryption_key: *encryption_key,
            tunnel_manager: tunnel_manager.clone(),
            completion_bus: completion_bus.clone(),
            repo_lock: repo_lock.clone(),
            repo_op_tracker: repo_op_tracker.clone(),
            ui_broadcast: ui_broadcast.clone(),
            power_sessions: power_sessions.clone(),
            notification_service: notification_service.clone(),
            task_registry: task_registry.clone(),
            schedule_id,
            cron,
            targets,
            on_failure,
            triggered_at: now,
            tz: tz.clone(),
            run_id,
            triggered_tx,
            task_guard,
        };
        tokio::spawn(async move {
            run_sequential_schedule(ctx).await;
        });
        dispatched.push(triggered_rx);
    }

    Ok(dispatched)
}

/// One tick, waiting until every run it started has attempted its first
/// target, so a test sees that target's messages and bookkeeping as soon as
/// this returns.
#[cfg(test)]
async fn tick(deps: &TickDeps<'_>) -> Result<(), crate::error::ApiError> {
    let dispatched = dispatch_due_schedules(deps).await?;
    futures_util::future::join_all(dispatched).await;
    Ok(())
}

fn build_trigger_msg(
    schedule_type: ScheduleType,
    repo_id: RepoId,
    schedule_id: i64,
    run_id: &str,
) -> ServerToAgent {
    match schedule_type {
        ScheduleType::Check => ServerToAgent::RunCheckNow {
            repo_id,
            request_id: None,
        },
        ScheduleType::Verify => ServerToAgent::RunVerifyNow {
            repo_id,
            request_id: None,
        },
        ScheduleType::Backup => ServerToAgent::RunBackupNow {
            repo_id,
            schedule_id: Some(schedule_id),
            request_id: None,
            run_id: Some(run_id.to_string()),
        },
    }
}

fn schedule_type_label(schedule_type: ScheduleType) -> &'static str {
    match schedule_type {
        ScheduleType::Check => "check",
        ScheduleType::Verify => "verify",
        ScheduleType::Backup => "backup",
    }
}

/// The op kind to record while a triggered schedule target is in flight, so the
/// repo detail page can show that the repository is actually locked right now
/// rather than only ever showing the last completed operation.
pub(crate) fn repo_op_kind_for(schedule_type: ScheduleType) -> shared::protocol::RepoOpKind {
    match schedule_type {
        ScheduleType::Backup => shared::protocol::RepoOpKind::AgentBackup,
        ScheduleType::Check => shared::protocol::RepoOpKind::AgentCheck,
        ScheduleType::Verify => shared::protocol::RepoOpKind::AgentVerify,
    }
}

struct SequentialExecution {
    pool: PgPool,
    registry: AgentRegistry,
    encryption_key: [u8; 32],
    tunnel_manager: TunnelManager,
    completion_bus: CompletionBus,
    repo_lock: RepoLock,
    repo_op_tracker: RepoOpTracker,
    ui_broadcast: UiBroadcast,
    power_sessions: crate::power::PowerSessionTracker,
    notification_service: crate::notifications::NotificationService,
    task_registry: shared::task_registry::TaskRegistry,
    schedule_id: i64,
    cron: String,
    targets: Vec<DueScheduleRow>,
    on_failure: OnFailure,
    triggered_at: Timestamp,
    tz: jiff::tz::TimeZone,
    run_id: String,
    /// Signalled once the first target's messages have been sent (or skipped),
    /// releasing the schedule's in-flight claim - see [`in_flight`].
    triggered_tx: FirstAttempt,
    /// Held for the lifetime of `run_sequential_schedule`; dropping it (task
    /// completion or panic) is what `background_task_tracker.any_active()`
    /// observes - see the claim site in [`dispatch_due_schedules`] above.
    task_guard: crate::background_tasks::BackgroundTaskGuard,
}

struct SequentialTargetCtx<'a> {
    pool: &'a PgPool,
    registry: &'a AgentRegistry,
    encryption_key: &'a [u8; 32],
    tunnel_manager: &'a TunnelManager,
    completion_bus: &'a CompletionBus,
    repo_lock: &'a RepoLock,
    repo_op_tracker: &'a RepoOpTracker,
    ui_broadcast: &'a UiBroadcast,
    power_sessions: &'a crate::power::PowerSessionTracker,
    notification_service: &'a crate::notifications::NotificationService,
    task_registry: &'a shared::task_registry::TaskRegistry,
    schedule_id: i64,
    schedule_name: &'a str,
    cron: &'a str,
    on_failure: OnFailure,
    now: Timestamp,
    tz: &'a jiff::tz::TimeZone,
    run_id: &'a str,
    missed_backup_threshold: i32,
    /// Agents of this tick a dependency already kept from running, and which
    /// one. A target writing several repositories is one row per repository;
    /// once a dependency has failed its check and its wake for the first,
    /// the rest are skipped without waiting out the same wake again.
    dependencies_down: &'a tokio::sync::Mutex<
        std::collections::HashMap<i64, db::dependency_hosts::RequiredDependency>,
    >,
    /// Agents of this tick already reported as offline, so that one writing
    /// several repositories is reported once.
    reported_offline: &'a std::sync::Mutex<std::collections::HashSet<i64>>,
    /// What this run does about each machine it needs: the schedule's own
    /// per-machine choices, and which repository hosts it waits for.
    repo_wait: &'a crate::repo_wait::RepoWaitPlan,
}

impl<'a> SequentialTargetCtx<'a> {
    fn power_ctx(&self) -> power::PowerCtx<'a> {
        power::PowerCtx {
            pool: self.pool,
            registry: self.registry,
            ui_broadcast: self.ui_broadcast,
            power_sessions: self.power_sessions,
        }
    }
}

enum TargetControl {
    Continue,
    Stop,
}

async fn run_sequential_schedule(ctx: SequentialExecution) {
    let SequentialExecution {
        pool,
        registry,
        encryption_key,
        tunnel_manager,
        completion_bus,
        repo_lock,
        repo_op_tracker,
        ui_broadcast,
        power_sessions,
        notification_service,
        task_registry,
        schedule_id,
        cron,
        targets,
        on_failure,
        triggered_at: now,
        tz,
        run_id,
        triggered_tx,
        task_guard: _task_guard,
    } = ctx;
    let mut marked_triggered = false;
    let mut recorded_failure = false;
    let mut streak_cleared = false;
    let mut triggered_tx = Some(triggered_tx);

    // Every target of a schedule shares the schedule's own override.
    let schedule_override = targets
        .first()
        .map_or(ScheduleWakeOverride::HostDefault, |t| t.wake_override);
    let repo_wait =
        crate::repo_wait::RepoWaitPlan::load(&pool, schedule_id, schedule_override, &targets).await;
    let targets = repo_wait.order_targets(&pool, targets).await;

    let schedule_name = targets.first().map_or("", |t| t.schedule_name.as_str());
    let missed_backup_threshold = targets
        .first()
        .map_or(MAX_CONSECUTIVE_FAILURES, |t| t.missed_backup_threshold);
    let dependencies_down = tokio::sync::Mutex::default();
    let reported_offline = std::sync::Mutex::default();
    let target_ctx = SequentialTargetCtx {
        pool: &pool,
        registry: &registry,
        encryption_key: &encryption_key,
        tunnel_manager: &tunnel_manager,
        completion_bus: &completion_bus,
        repo_lock: &repo_lock,
        repo_op_tracker: &repo_op_tracker,
        ui_broadcast: &ui_broadcast,
        power_sessions: &power_sessions,
        notification_service: &notification_service,
        task_registry: &task_registry,
        schedule_id,
        schedule_name,
        cron: &cron,
        on_failure,
        now,
        tz: &tz,
        run_id: &run_id,
        missed_backup_threshold,
        dependencies_down: &dependencies_down,
        reported_offline: &reported_offline,
        repo_wait: &repo_wait,
    };

    let mut remaining = targets.iter().peekable();
    while let Some(target) = remaining.next() {
        match run_sequential_target(
            &target_ctx,
            target,
            &mut marked_triggered,
            &mut recorded_failure,
            &mut triggered_tx,
            remaining.peek().is_none(),
            &mut streak_cleared,
        )
        .await
        {
            TargetControl::Continue => {}
            TargetControl::Stop => {
                for skipped in remaining.by_ref() {
                    settle_target_report(
                        &target_ctx,
                        skipped,
                        ReportStatus::Skipped,
                        STOPPED_REASON,
                    )
                    .await;
                }
            }
        }
    }

    // Only a tick where every attempted target reached its agent counts as fully
    // healthy. A single schedule-wide counter can't track per-target failure state,
    // so if this tick recorded a failure for one target, a different target
    // succeeding in the same tick must not wipe out that count - otherwise a
    // permanently unreachable target in an `on_failure: Continue` schedule would
    // never reach MAX_CONSECUTIVE_FAILURES as long as some other target keeps
    // succeeding. mark_schedule_triggered_once (called from the per-target success
    // arm above) only ever advances next_run_at/last_run_at; the counter itself
    // resets here, unless it already did when the tick's last target was
    // dispatched with no failure recorded (see record_target_dispatched). A tick
    // that reached no agent at all - its best-effort targets failed, and there was
    // no other - says nothing about the streak either way.
    let healthy = marked_triggered && !recorded_failure && !streak_cleared;
    // Such a tick has still used up its occurrence. Before the claim goes, or the
    // next tick would find the schedule due and start it once more.
    if !marked_triggered && !recorded_failure {
        settle_next_run(&target_ctx, None).await;
    }
    signal_first_target_attempted(&mut triggered_tx);
    finish_run(&pool, schedule_id, &run_id, healthy).await;
}

/// Closes what the run left open, and ends the schedule's streak of failures
/// if the run was `healthy` and has not done so yet.
async fn finish_run(pool: &PgPool, schedule_id: i64, run_id: &str, healthy: bool) {
    crate::open_checks::close_run(pool, run_id).await;
    if healthy && let Err(e) = db::reset_schedule_consecutive_failures(pool, schedule_id).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "sequential: failed to reset schedule failure count"
        );
    }
}

/// Why the targets a run stops before reach are settled as skipped.
const STOPPED_REASON: &str =
    "not run: an earlier required target of this run failed, and the schedule stops on failure";

/// Why a target was not dispatched, as far as [`fail_target`] needs to know.
#[derive(Debug, Clone)]
enum TargetFailure {
    /// Its agent could not be reached: a connectivity problem, which a
    /// reconnect may let a catch-up make up for.
    AgentUnreachable,
    /// Its agent's configuration could not be assembled: a local/data
    /// problem, which a reconnect does nothing about.
    ConfigError,
    /// Something it needs - a dependency, or the repository host the run
    /// waits for - was away, which has already been reported and its report
    /// settled.
    AlreadyReported,
    /// Its agent does not have the borg the repository needs.
    NoBorg2(AgentWithoutBorg2),
}

/// Whether a target whose agent was away is made up for once the agent
/// reconnects. Decided once, by [`mark_catch_up_pending`], and handed to
/// everything that reports the miss - its settled report, the Activity Log
/// entry and the notification - so none of them can tell a different story.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchUp {
    /// A catch-up is recorded and runs the target once the agent is back.
    Recorded,
    /// Nothing will run it: the agent is not marked as not always online,
    /// or recording the catch-up failed.
    NotRecorded,
}

/// Records a target's failure and signals that the first target has been attempted,
/// in that order - the signal releases the schedule's in-flight claim, and if it fired
/// first, the next tick could start the schedule again before the DB write moved its
/// `next_run_at` on (and a test's `tick()` would read the failure count too early).
/// A best-effort target moves nothing on, so it leaves the claim to the targets after
/// it, or to the end of the run.
/// Shared by every `run_sequential_target` failure path, which differ only in
/// why the target was not dispatched (`failure`).
///
/// The target's `pending` report is settled here, unless that was already
/// done with its own reason: left `pending`, it would read as a run still on
/// its way.
async fn fail_target(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    failure: TargetFailure,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> TargetControl {
    let offline = match failure {
        TargetFailure::AgentUnreachable => {
            // Marked before the best-effort return below: the host missed this run
            // whichever target it was writing when it went unreachable.
            let catch_up = mark_catch_up_pending(ctx, target).await;
            let (status, reason) = unreachable_report(&target.hostname, catch_up);
            settle_target_report(ctx, target, status, &reason).await;
            Some(catch_up)
        }
        TargetFailure::ConfigError => {
            let reason = format!(
                "not run: the configuration for agent '{}' could not be assembled",
                target.hostname
            );
            settle_target_report(ctx, target, ReportStatus::Failed, &reason).await;
            None
        }
        TargetFailure::NoBorg2(why) => {
            let reason = format!("not run: {why}");
            settle_target_report(ctx, target, ReportStatus::Failed, &reason).await;
            None
        }
        TargetFailure::AlreadyReported => None,
    };
    let agent_unreachable = offline.is_some();
    if !target.required {
        tracing::warn!(
            schedule_id = ctx.schedule_id,
            hostname = %target.hostname,
            repo_id = target.repo_id,
            agent_unreachable,
            "sequential: best-effort target failed, continuing"
        );
        return TargetControl::Continue;
    }
    record_schedule_failure_once(ctx, target, offline, recorded_failure).await;
    signal_first_target_attempted(triggered_tx);
    control_after_required_failure(ctx.on_failure)
}

/// How the report of a target whose agent was not there is settled: skipped
/// when a catch-up was recorded to run it once the agent is back, failed when
/// nothing will.
fn unreachable_report(hostname: &str, catch_up: CatchUp) -> (ReportStatus, String) {
    let reason = format!("not run: agent '{hostname}' was not connected when the run was due");
    match catch_up {
        CatchUp::Recorded => (
            ReportStatus::Skipped,
            format!("{reason}; it is caught up once the agent reconnects"),
        ),
        CatchUp::NotRecorded => (ReportStatus::Failed, reason),
    }
}

/// Settles the `pending` report this run recorded for `target`, which was
/// never sent to its agent. Left `pending`, it would read as a run still on
/// its way until something else settled it.
async fn settle_target_report(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    status: ReportStatus,
    reason: &str,
) {
    if let Err(e) = db::settle_pending_report_for_target(
        ctx.pool,
        ctx.run_id,
        target.agent_id,
        target.repo_id,
        status,
        reason,
    )
    .await
    {
        tracing::error!(
            schedule_id = ctx.schedule_id,
            hostname = %target.hostname,
            repo_id = target.repo_id,
            error = %e,
            "sequential: failed to settle the report of a target that was not run"
        );
    }
}

/// What a failed *required* target does to the rest of the run. A best-effort
/// target never reaches here: its failure is reported and the run carries on
/// regardless of the schedule's `on_failure` setting.
fn control_after_required_failure(on_failure: OnFailure) -> TargetControl {
    match on_failure {
        OnFailure::Stop => TargetControl::Stop,
        OnFailure::Continue => TargetControl::Continue,
    }
}

/// Remembers that this target missed the occurrence this tick was running, so
/// `crate::catch_up` can run it once the host reconnects. Per target rather than once
/// per tick (unlike [`record_schedule_failure_once`], which counts a schedule-wide
/// streak): one host coming back must not re-run the backup for targets that never
/// missed anything.
///
/// Only connectivity failures get here. A local/data failure (a config-assembly error,
/// say) is not something a reconnect fixes, so catching it up on reconnect would just
/// repeat the same failure.
///
/// Returns whether a catch-up was recorded.
async fn mark_catch_up_pending(ctx: &SequentialTargetCtx<'_>, target: &DueScheduleRow) -> CatchUp {
    // Only a host marked as not always online is waited for. An always-on
    // agent that was not there is reported as a failure, and a reconnect does
    // not make that backup any less missed.
    if !target.agent_intermittent {
        return CatchUp::NotRecorded;
    }
    if let Err(e) = db::catch_up::mark_catch_up_pending(
        ctx.pool,
        ctx.schedule_id,
        target.agent_id,
        target.due_at,
    )
    .await
    {
        tracing::error!(
            schedule_id = ctx.schedule_id,
            hostname = %target.hostname,
            error = %e,
            "sequential: failed to record a pending catch-up for this target"
        );
        return CatchUp::NotRecorded;
    }
    CatchUp::Recorded
}

async fn run_sequential_target(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    marked_triggered: &mut bool,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
    is_last_target: bool,
    streak_cleared: &mut bool,
) -> TargetControl {
    let schedule_id = ctx.schedule_id;
    let schedule_type = target.schedule_type;

    // Kept until the target is done with.
    let ticket = match take_turn(
        ctx,
        target,
        marked_triggered,
        recorded_failure,
        triggered_tx,
    )
    .await
    {
        Ok(ticket) => ticket,
        Err(control) => return control,
    };

    // Make sure the source and repository hosts are reachable before anything
    // else that assumes they are, waking each independently and concurrently
    // (one being slow doesn't hold up the other). Every target that reaches
    // here is matched by exactly one `teardown_power_for_target` call on
    // every exit path below, so a host this run wakes is never left running
    // because of an early return. Done before acquiring the repo lock below,
    // since waking doesn't touch the repo itself - a slow wake (up to
    // wake_timeout_seconds) must not hold the lock and block an unrelated,
    // already-reachable target from starting.
    let (agent_row, repo_row, repo_reachable) = ensure_target_power(ctx, target).await;
    let mut power = TargetPowerState::new(ctx, target, agent_row.as_ref(), repo_row.as_ref());
    if let Some(control) = check_before_dispatch(
        ctx,
        target,
        &mut power,
        repo_reachable,
        recorded_failure,
        triggered_tx,
    )
    .await
    {
        return control;
    }

    // Acquire the per-repo lock to prevent concurrent backups across schedules.
    let Ok(_repo_guard) = ticket.lock_repository(ctx.pool, ctx.repo_lock).await else {
        return skip_cancelled_target(ctx, power, target, marked_triggered, triggered_tx).await;
    };

    ctx.tunnel_manager
        .ensure_agent_tunnel_connected(target.agent_id)
        .await;

    let config_failure = push_pre_run_config(ctx, target).await;
    // recorded_failure is not guarded on marked_triggered: an earlier target in
    // this same tick succeeding must not suppress recording a later target's
    // failure - each is a distinct target that can fail independently, and a
    // schedule with `on_failure: Continue` processes every target regardless of
    // earlier outcomes.
    if let Some(failure) = config_failure {
        return fail_target_with_teardown(
            ctx,
            power,
            target,
            failure,
            recorded_failure,
            triggered_tx,
        )
        .await;
    }

    let repo_id = RepoId(target.repo_id);
    let msg = build_trigger_msg(schedule_type, repo_id, schedule_id, ctx.run_id);
    let action = schedule_type_label(schedule_type);

    // Subscribed only now - holding the repo lock, right before the command
    // goes out - so nothing this target ever reads predates its own command.
    // Subscribing before queueing on the lock would buffer the completion of
    // whichever run on this agent and repository held it first, and the wait
    // below would take that as this target's own (#748).
    let rx = ctx.completion_bus.subscribe();

    match crate::run_dispatch::send_trigger(ctx.pool, ctx.registry, target_site(ctx, target), msg)
        .await
    {
        Ok(
            crate::run_dispatch::TriggerSent::CancelledBeforeDispatch
            | crate::run_dispatch::TriggerSent::AlreadyStarted,
        ) => {
            return skip_cancelled_target(ctx, power, target, marked_triggered, triggered_tx).await;
        }
        Ok(crate::run_dispatch::TriggerSent::Sent) => {
            *streak_cleared = record_target_dispatched(
                ctx,
                target,
                schedule_type,
                action,
                marked_triggered,
                is_last_target && !*recorded_failure,
            )
            .await;
            signal_first_target_attempted(triggered_tx);
        }
        Err(e) => {
            tracing::warn!(
                hostname = %target.hostname,
                repo_id = target.repo_id,
                action,
                schedule_id,
                error = %e,
                "sequential: agent not connected, skipping target"
            );
            return fail_target_with_teardown(
                ctx,
                power,
                target,
                TargetFailure::AgentUnreachable,
                recorded_failure,
                triggered_tx,
            )
            .await;
        }
    }

    let control = await_target_completion(ctx, target, rx).await;
    teardown_power_for_target(power).await;
    control
}

/// Records a successfully dispatched target: logs it, marks the repo as
/// actively in use for the lifetime of the lock guard (not just while the
/// agent happens to be reporting progress, so the repo detail page can show
/// it's locked right now rather than only ever showing the last completed
/// operation), and marks the schedule triggered. Split out of
/// [`run_sequential_target`] purely to keep that function's line count down.
///
/// `streak_settled` - the tick's last target has now been dispatched with no
/// failure recorded - also clears the missed-backup streak right here, so the
/// schedule stops reading "N missed" as soon as that backup starts rather than
/// once it finishes. Not any earlier: every failure a tick records happens
/// before a target is dispatched, so until the last one is, a later target can
/// still fail (a config error on a host that *is* connected, say), and a reset
/// ahead of it would restart the streak at 1 every tick and keep it from ever
/// reaching the auto-disable threshold. For a single-target schedule this is
/// its only dispatch. Returns whether the streak was cleared, so the post-loop
/// reset in [`run_sequential_schedule`] - the same condition, checked once the
/// backup has finished - does not repeat it.
async fn record_target_dispatched(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    schedule_type: ScheduleType,
    action: &str,
    marked_triggered: &mut bool,
    streak_settled: bool,
) -> bool {
    let schedule_id = ctx.schedule_id;
    tracing::info!(
        hostname = %target.hostname,
        repo_id = target.repo_id,
        action,
        schedule_id,
        "sequential: triggered"
    );
    ctx.repo_op_tracker
        .set(
            target.repo_id,
            repo_op_kind_for(schedule_type),
            target.hostname.clone(),
            Some(target.agent_id),
        )
        .await;
    ctx.ui_broadcast.send(ServerToUi::RepoOpChanged {
        repo_id: target.repo_id,
        op: ctx.repo_op_tracker.get(target.repo_id).await,
    });
    if !*marked_triggered {
        mark_schedule_triggered_once(ctx, marked_triggered).await;
    }
    if !streak_settled {
        return false;
    }
    match db::reset_schedule_consecutive_failures(ctx.pool, schedule_id).await {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(
                schedule_id,
                error = %e,
                "sequential: failed to reset the missed-backup streak at dispatch"
            );
            false
        }
    }
}

/// Which target of the run `target` is, for its timeline and its trigger.
fn target_site<'a>(
    ctx: &SequentialTargetCtx<'a>,
    target: &'a DueScheduleRow,
) -> power::RunEventSite<'a> {
    power::RunEventSite {
        run_id: ctx.run_id,
        agent_id: target.agent_id,
        repo_id: target.repo_id,
        hostname: &target.hostname,
    }
}

/// Settles a target whose run was cancelled before its trigger went out: no
/// backup reached the agent, so there is nothing to wait for, only the hosts
/// woken for it to tear down. Not a failure - the operator stopped this run -
/// but the occurrence is spent all the same, so the schedule is marked
/// triggered as a dispatched run would have marked it, rather than left due to
/// fire again on the next tick. The rest of the run goes on, and each target
/// the cancel covered ends up here in turn.
async fn skip_cancelled_target(
    ctx: &SequentialTargetCtx<'_>,
    power: TargetPowerState<'_>,
    target: &DueScheduleRow,
    marked_triggered: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> TargetControl {
    tracing::info!(
        hostname = %target.hostname,
        repo_id = target.repo_id,
        schedule_id = ctx.schedule_id,
        "sequential: cancelled or started before dispatch, not starting this target"
    );
    teardown_power_for_target(power).await;
    spend_occurrence(ctx, marked_triggered, triggered_tx).await;
    TargetControl::Continue
}

/// Marks the schedule triggered, as a dispatched target would have, for one
/// that will not be dispatched and is not a failure either.
async fn spend_occurrence(
    ctx: &SequentialTargetCtx<'_>,
    marked_triggered: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) {
    if !*marked_triggered {
        mark_schedule_triggered_once(ctx, marked_triggered).await;
    }
    signal_first_target_attempted(triggered_tx);
}

/// Everything that has to happen before the first host of `target` is woken:
/// its turn in the job queue, so that no host is woken for a backup that could
/// not start yet, and a look at the repository host. `Err` if the target is
/// not to be run.
async fn take_turn(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    marked_triggered: &mut bool,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> Result<crate::job_queue::JobTicket, TargetControl> {
    let Some(ticket) = wait_for_turn(ctx, target).await else {
        spend_occurrence(ctx, marked_triggered, triggered_tx).await;
        return Err(TargetControl::Continue);
    };
    // A repository host this run waits for and never wakes is asked first:
    // if it is not there, nothing - the agent included - is woken for a
    // backup that could not be written.
    match skip_if_waited_repo_host_is_down(ctx, target, recorded_failure, triggered_tx).await {
        Some(control) => Err(control),
        None => Ok(ticket),
    }
}

/// Waits in the job queue until `target` may run, however long that takes.
/// `None` when it will not: it was cancelled there, or its schedule came due
/// again while it still waited. Its report is settled then.
async fn wait_for_turn(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
) -> Option<crate::job_queue::JobTicket> {
    let spec = crate::job_queue::JobSpec {
        kind: repo_op_kind_for(target.schedule_type),
        origin: shared::job_queue::JobOrigin::Schedule,
        repo: crate::job_queue::JobRepo::load(ctx.pool, target.repo_id).await,
        agent: Some(crate::job_queue::JobAgent {
            id: target.agent_id,
            hostname: target.hostname.clone(),
        }),
        schedule_id: Some(ctx.schedule_id),
        run_id: Some(ctx.run_id.to_owned()),
        due_at: target.due_at,
    };
    ctx.repo_lock
        .jobs()
        .admit(ctx.pool, spec)
        .await
        .inspect_err(|why| {
            tracing::info!(
                hostname = %target.hostname,
                repo_id = target.repo_id,
                schedule_id = ctx.schedule_id,
                reason = %why,
                "sequential: not starting this target"
            );
        })
        .ok()
}

/// The rows and reachability context [`run_sequential_target`] needs to pass
/// on to [`teardown_power_for_target`] once it's done with a target,
/// bundled to keep both functions' argument counts down.
struct TargetPowerState<'a> {
    ctx: power::PowerCtx<'a>,
    agent: Option<&'a db::AgentRow>,
    repo: Option<&'a db::RepoRow>,
    /// This target's pairing, independent of whether `agent`/`repo` above
    /// were actually fetched -- teardown needs the sibling ID even when its
    /// own row lookup failed.
    agent_id: i64,
    repo_id: i64,
    run_id: &'a str,
    hostname: &'a str,
    /// What this target's dependency check holds on to until the run is done.
    dependencies: crate::dependencies::DependencyCheck,
}

/// Checks - and, per the schedule's wake override, wakes - every dependency
/// host this target needs. Returns `None` when they all answer and the run may
/// go ahead, or the control a target that cannot run hands back: the run is
/// reported as skipped or failed by [`crate::dependencies::report_scheduled_down`]
/// and counts as one miss, the same as an agent that was not there.
async fn check_target_dependencies<'a>(
    ctx: &SequentialTargetCtx<'a>,
    target: &DueScheduleRow,
    power: &mut TargetPowerState<'a>,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> Option<TargetControl> {
    let site = target_site(ctx, target);
    let already_down = ctx
        .dependencies_down
        .lock()
        .await
        .get(&target.agent_id)
        .cloned();
    let first_for_target = already_down.is_none();
    let down = if let Some(down) = already_down {
        down
    } else {
        power.dependencies = crate::dependencies::check(
            ctx.power_ctx(),
            ctx.schedule_id,
            site,
            crate::dependencies::WakePolicy::Wake(target.wake_override),
        )
        .await;
        let down = power.dependencies.down.clone()?;
        ctx.dependencies_down
            .lock()
            .await
            .insert(target.agent_id, down.clone());
        down
    };
    tracing::warn!(
        schedule_id = ctx.schedule_id,
        hostname = %target.hostname,
        repo_id = target.repo_id,
        dependency = %down.name,
        "sequential: a dependency did not answer, not starting this target"
    );
    crate::dependencies::report_scheduled_down(
        &crate::dependencies::ScheduledDown {
            pool: ctx.pool,
            notification_service: ctx.notification_service,
            task_registry: ctx.task_registry,
            schedule_id: ctx.schedule_id,
            schedule_name: ctx.schedule_name,
            agent_id: target.agent_id,
            hostname: &target.hostname,
            repo_id: target.repo_id,
            run_id: ctx.run_id,
            due_at: target.due_at,
            now: ctx.now,
            first_for_target,
        },
        &down,
    )
    .await;
    let power = take_power(power);
    Some(
        fail_target_with_teardown(
            ctx,
            power,
            target,
            TargetFailure::AlreadyReported,
            recorded_failure,
            triggered_tx,
        )
        .await,
    )
}

/// The [`crate::repo_wait::SkippedTarget`] for one target of this run.
fn skipped_target<'a>(
    ctx: &SequentialTargetCtx<'a>,
    target: &'a DueScheduleRow,
) -> crate::repo_wait::SkippedTarget<'a> {
    crate::repo_wait::SkippedTarget {
        pool: ctx.pool,
        notification_service: ctx.notification_service,
        task_registry: ctx.task_registry,
        schedule_id: ctx.schedule_id,
        schedule_name: ctx.schedule_name,
        run_id: ctx.run_id,
        target,
        now: ctx.now,
    }
}

/// Skips a target whose repository host this run waits for, never wakes, and
/// finds down, before anything is woken for it. Reported as skipped and
/// caught up once the host answers, and counted as one miss, the same as a
/// dependency that kept a target from starting. `None` lets the target go
/// ahead.
async fn skip_if_waited_repo_host_is_down(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> Option<TargetControl> {
    let site = target_site(ctx, target);
    let reason = ctx
        .repo_wait
        .check_before_power(ctx.power_ctx(), site)
        .await?;
    tracing::info!(
        schedule_id = ctx.schedule_id,
        hostname = %target.hostname,
        repo_id = target.repo_id,
        "sequential: the repository host this schedule waits for did not answer, not starting \
         this target"
    );
    crate::repo_wait::report_skipped(&skipped_target(ctx, target), reason).await;
    Some(
        fail_target(
            ctx,
            target,
            TargetFailure::AlreadyReported,
            recorded_failure,
            triggered_tx,
        )
        .await,
    )
}

impl<'a> TargetPowerState<'a> {
    /// The state of one target whose hosts were just made reachable.
    fn new(
        ctx: &SequentialTargetCtx<'a>,
        target: &'a DueScheduleRow,
        agent: Option<&'a db::AgentRow>,
        repo: Option<&'a db::RepoRow>,
    ) -> Self {
        Self {
            ctx: ctx.power_ctx(),
            agent,
            repo,
            agent_id: target.agent_id,
            repo_id: target.repo_id,
            run_id: ctx.run_id,
            hostname: &target.hostname,
            dependencies: crate::dependencies::DependencyCheck::default(),
        }
    }
}

/// Everything that can still keep a target from being dispatched once its
/// hosts were woken. A repository host this run waits for that was woken and
/// still does not answer skips the target before anything is sent to the
/// agent - the same as one it never wakes, except that what this run woke is
/// torn down. Then whatever else a backup needs - the share its pre-backup
/// commands mount; not for a check or verify, which read the repository, not
/// the source. `None` lets the target go ahead.
async fn check_before_dispatch<'a>(
    ctx: &SequentialTargetCtx<'a>,
    target: &DueScheduleRow,
    power: &mut TargetPowerState<'a>,
    repo_reachable: Option<bool>,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> Option<TargetControl> {
    if repo_reachable == Some(false)
        && let Some(reason) = ctx
            .repo_wait
            .policy(target.repo_id)
            .and_then(|policy| policy.wait)
    {
        crate::repo_wait::report_skipped(&skipped_target(ctx, target), reason).await;
        let power = take_power(power);
        return Some(
            fail_target_with_teardown(
                ctx,
                power,
                target,
                TargetFailure::AlreadyReported,
                recorded_failure,
                triggered_tx,
            )
            .await,
        );
    }
    if !matches!(target.schedule_type, ScheduleType::Backup) {
        return None;
    }
    check_target_dependencies(ctx, target, power, recorded_failure, triggered_tx).await
}

/// Takes a target's power state out of its slot to tear it down, leaving one
/// that holds nothing behind.
fn take_power<'a>(power: &mut TargetPowerState<'a>) -> TargetPowerState<'a> {
    std::mem::replace(
        power,
        TargetPowerState {
            ctx: power.ctx,
            agent: None,
            repo: None,
            agent_id: power.agent_id,
            repo_id: power.repo_id,
            run_id: power.run_id,
            hostname: power.hostname,
            dependencies: crate::dependencies::DependencyCheck::default(),
        },
    )
}

/// [`fail_target`], but first tears down anything this target's own
/// [`ensure_target_power`] call turned on -- the shared tail of every
/// pre-dispatch failure path in [`run_sequential_target`].
async fn fail_target_with_teardown(
    ctx: &SequentialTargetCtx<'_>,
    power: TargetPowerState<'_>,
    target: &DueScheduleRow,
    failure: TargetFailure,
    recorded_failure: &mut bool,
    triggered_tx: &mut Option<FirstAttempt>,
) -> TargetControl {
    teardown_power_for_target(power).await;
    fail_target(ctx, target, failure, recorded_failure, triggered_tx).await
}

/// Fetches the source and repository host rows, makes sure each is
/// reachable (waking it first if it's configured to and isn't already), and
/// registers this target's participation in each host's
/// [`PowerSessionTracker`](crate::power::PowerSessionTracker) session.
/// Returns the rows (or `None` for one the DB lookup failed for) so the
/// caller can pass them on to [`teardown_power_for_target`] later. The two
/// hosts are checked concurrently -- one being slow to wake doesn't hold up
/// the other.
async fn ensure_target_power(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
) -> (Option<db::AgentRow>, Option<db::RepoRow>, Option<bool>) {
    let power_ctx = ctx.power_ctx();
    let agent_row = match db::get_agent_by_id(ctx.pool, target.agent_id).await {
        Ok(row) => Some(row),
        Err(e) => {
            tracing::warn!(
                agent_id = target.agent_id,
                error = %e,
                "sequential: failed to load agent for power management, skipping wake"
            );
            None
        }
    };
    let repo_row = match db::get_repo_by_id(ctx.pool, target.repo_id).await {
        Ok(row) => Some(row),
        Err(e) => {
            tracing::warn!(
                repo_id = target.repo_id,
                error = %e,
                "sequential: failed to load repo for power management, skipping wake"
            );
            None
        }
    };

    // Reserve both hosts *before* attempting to reach them, not once the
    // attempt resolves: two targets concurrently waking the same host must
    // both be counted for the whole waking window, or the one that resolves
    // first can tear the host down (see teardown_power_for_target) while the
    // other is still relying on it being up.
    let owner = power::HoldOwner::target(ctx.run_id, target.agent_id, target.repo_id);
    if agent_row.is_some() {
        ctx.power_sessions
            .reserve(power::PowerHostKey::Agent(target.agent_id), owner)
            .await;
    }
    if let Some(repo) = &repo_row {
        ctx.power_sessions
            .reserve(power::PowerHostKey::RepoHost(repo.repo_host_id), owner)
            .await;
    }

    let (agent_outcome, repo_outcome) = tokio::join!(
        async {
            match &agent_row {
                Some(agent) => {
                    power::ensure_agent_online(
                        power_ctx,
                        agent,
                        target.repo_id,
                        ctx.run_id,
                        ctx.repo_wait
                            .wake_override_for(target.wake_override, agent.machine_id),
                    )
                    .await
                }
                None => power::AgentPowerOutcome::default(),
            }
        },
        async {
            match &repo_row {
                Some(repo) => {
                    power::ensure_repo_online(
                        power_ctx,
                        repo,
                        target.agent_id,
                        ctx.run_id,
                        &target.hostname,
                        ctx.repo_wait
                            .wake_override_for(target.wake_override, repo.machine_id),
                    )
                    .await
                }
                None => power::RepoPowerOutcome::default(),
            }
        },
    );

    if agent_row.is_some() {
        ctx.power_sessions
            .record_outcome(
                power::PowerHostKey::Agent(target.agent_id),
                agent_outcome.woke,
                agent_outcome.started_agent,
            )
            .await;
    }
    if let Some(repo) = &repo_row {
        ctx.power_sessions
            .record_outcome(
                power::PowerHostKey::RepoHost(repo.repo_host_id),
                repo_outcome.woke,
                false,
            )
            .await;
    }
    (agent_row, repo_row, repo_outcome.reachable)
}

/// Shuts down / stops each of `agent_row`/`repo_row`'s hosts if this run's
/// [`PowerSessionTracker`](crate::power::PowerSessionTracker) says it's both
/// safe (no other concurrently-running target still relying on the host) and
/// warranted (this session actually woke or started it). A no-op for a host
/// whose row was never fetched -- see the `is_some()` guards around the
/// matching `begin()` calls in [`run_sequential_target`].
///
/// `power.agent`/`power.repo` are re-fetched here rather than reused as-is:
/// they were snapshotted before the backup ran, which can take hours, so an
/// admin toggling `shutdown_after_backup`/`stop_agent_after_backup` mid-run
/// would otherwise have teardown act on stale settings. Falls back to the
/// snapshot if the re-fetch itself fails (e.g. the row was deleted
/// mid-run), so the [`PowerSessionTracker`](crate::power::PowerSessionTracker)
/// reservation this target holds is still reliably released either way.
async fn teardown_power_for_target(power: TargetPowerState<'_>) {
    // Released ahead of the hosts' own teardown, so a repository host that is
    // also a dependency is shut down by whichever hold on it ends last - this
    // target's own repository session, below, when it is the same machine.
    crate::dependencies::release(
        power.ctx,
        &power.dependencies,
        power::RunEventSite {
            run_id: power.run_id,
            agent_id: power.agent_id,
            repo_id: power.repo_id,
            hostname: power.hostname,
        },
    )
    .await;
    // Independent hosts, torn down concurrently for the same reason
    // ensure_target_power wakes them concurrently: one host's SSH round-trip
    // (up to SSH_ACTION_TIMEOUT) must not add to, rather than overlap, the
    // other's -- this runs while the success path still holds the per-repo
    // lock, and on the failure path before signalling that the first target
    // has been attempted.
    tokio::join!(
        async {
            if let Some(agent) = power.agent {
                let fresh = db::get_agent_by_id(power.ctx.pool, agent.id).await.ok();
                power::teardown_agent_power(
                    power.ctx,
                    fresh.as_ref().unwrap_or(agent),
                    power.repo_id,
                    power.run_id,
                )
                .await;
            }
        },
        async {
            if let Some(repo) = power.repo {
                let fresh = db::get_repo_by_id(power.ctx.pool, repo.id).await.ok();
                power::teardown_repo_power(
                    power.ctx,
                    fresh.as_ref().unwrap_or(repo),
                    repo.repo_host_id,
                    power.agent_id,
                    power.run_id,
                    power.hostname,
                )
                .await;
            }
        },
    );
}

fn signal_first_target_attempted(triggered_tx: &mut Option<FirstAttempt>) {
    if let Some(first_attempt) = triggered_tx.take() {
        first_attempt.signal();
    }
}

/// Checks that the target's agent has the borg its repository needs, then
/// pushes a fresh config to the target agent before triggering the run. Returns
/// why the target cannot run, if it cannot.
async fn push_pre_run_config(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
) -> Option<TargetFailure> {
    let schedule_id = ctx.schedule_id;
    let config = async {
        let version = db::get_repo_borg_version(ctx.pool, target.repo_id).await?;
        let can_open =
            borg_2::agent_can_open(ctx.registry, target.agent_id, &target.hostname, version).await;
        if let Err(why) = can_open {
            return Ok(Err(why));
        }
        borg_2::config_message(ctx.pool, ctx.registry, ctx.encryption_key, target.agent_id)
            .await
            .map(Ok)
    };
    match config.await {
        Ok(Err(why)) => {
            tracing::warn!(schedule_id, error = %why, "sequential: skipping target");
            Some(TargetFailure::NoBorg2(why))
        }
        Ok(Ok(config_msg)) => {
            if let Err(e) = ctx.registry.send_to(target.agent_id, config_msg).await {
                tracing::warn!(
                    hostname = %target.hostname,
                    schedule_id,
                    error = %e,
                    "sequential: agent not connected for pre-run config push, skipping target"
                );
                return Some(TargetFailure::AgentUnreachable);
            }
            None
        }
        Err(e) => {
            tracing::warn!(
                hostname = %target.hostname,
                schedule_id,
                error = %e,
                "sequential: failed to assemble config, skipping target"
            );
            // A persistent config-assembly error (e.g. a corrupted encrypted passphrase)
            // is just as capable of retrying forever on every tick as an unreachable
            // agent - route it through the same backoff/auto-disable path rather than
            // leaving next_run_at untouched. Reported as a local/data failure (not
            // agent_unreachable), so the disable it may cause won't be silently cleared
            // by an unrelated agent reconnect - see the doc comment on
            // db::record_schedule_failure.
            Some(TargetFailure::ConfigError)
        }
    }
}

/// Computes the schedule's next occurrence of `cron` from `failed_at`, logging and
/// returning `None` on an invalid cron expression - used by [`persist_schedule_failure`]
/// to fall back to a fixed backoff when the cron itself can't be evaluated.
/// [`mark_schedule_triggered_once`] needs this same starting point too, but gets
/// it via [`db::advance_schedule_run`], which both it and the manual/catch-up
/// dispatch path in `run_dispatch.rs` now share.
fn calculate_next_run_or_log(
    ctx: &SequentialTargetCtx<'_>,
    cron: &str,
    failed_at: Timestamp,
) -> Option<Timestamp> {
    calculate_next_run(cron, failed_at, ctx.tz)
        .inspect_err(|e| {
            tracing::error!(
                schedule_id = ctx.schedule_id,
                cron = %cron,
                error = %e,
                "sequential: invalid cron expression"
            );
        })
        .ok()
}

/// Writes one failure of the schedule and moves its `next_run_at` on. Like
/// [`db::advance_schedule_run`], this counts from the moment of the failure and from the
/// cron expression as it is then: the target may have waited hours for a host or for the
/// repository lock before it failed, and an occurrence that passed meanwhile must not be
/// tried again right away.
async fn persist_schedule_failure(
    ctx: &SequentialTargetCtx<'_>,
    agent_id: i64,
    agent_unreachable: bool,
) -> Result<db::ScheduleFailureOutcome, crate::error::ApiError> {
    let failed_at = Timestamp::now();
    let mut tx = ctx.pool.begin().await?;
    let current = db::lock_schedule_cron(&mut tx, ctx.schedule_id).await?;
    let cron = current.as_deref().unwrap_or(ctx.cron);
    let next = calculate_next_run_or_log(ctx, cron, failed_at).unwrap_or_else(|| {
        failed_at
            .checked_add(shared::time::hours(CRON_EVAL_FAILURE_BACKOFF_HOURS))
            .unwrap_or(failed_at)
    });
    let outcome = db::record_schedule_failure(
        &mut *tx,
        ctx.schedule_id,
        agent_id,
        next,
        ctx.missed_backup_threshold,
        agent_unreachable,
    )
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

async fn mark_schedule_triggered_once(ctx: &SequentialTargetCtx<'_>, marked_triggered: &mut bool) {
    // A dispatched run that cannot be booked the usual way - the expression no
    // longer parses, say - must not leave the schedule due, or it would back up
    // again and again without a pause.
    *marked_triggered =
        db::advance_schedule_run(ctx.pool, ctx.schedule_id, ctx.cron, ctx.tz, ctx.now).await
            || settle_next_run(ctx, Some(ctx.now)).await;
}

/// Moves the schedule's `next_run_at` on, see [`db::settle_next_run`], and
/// records it in the Activity Log if the schedule has no next run any more.
/// Returns whether it is no longer due.
async fn settle_next_run(ctx: &SequentialTargetCtx<'_>, last_run_at: Option<Timestamp>) -> bool {
    let schedule_id = ctx.schedule_id;
    let unreadable = match db::settle_next_run(ctx.pool, schedule_id, ctx.tz, last_run_at).await {
        Ok(unreadable) => unreadable,
        Err(e) => {
            tracing::error!(
                schedule_id,
                error = %e,
                "sequential: failed to move the schedule's next run on"
            );
            return false;
        }
    };
    let Some(reason) = unreadable else {
        return true;
    };
    let message = format!(
        "Schedule '{}' does not run again until its cron expression is corrected: {reason}",
        ctx.schedule_name
    );
    tracing::error!(schedule_id, "{message}");
    let event = SystemEventType::ScheduleAutoDisabled;
    if let Err(e) = db::insert_system_event(ctx.pool, event, None, &message).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "sequential: failed to record that a schedule has no next run"
        );
    }
    ctx.ui_broadcast.send(ServerToUi::DataChanged);
    true
}

/// Records that this schedule failed to reach `agent_id`, backing off `next_run_at`
/// to the next scheduled occurrence (instead of the every-30s tick cadence) and
/// auto-disabling the schedule once its configured `missed_backup_threshold`
/// (`ctx.missed_backup_threshold`) is reached. Only the first target failure of a
/// tick counts, mirroring [`mark_schedule_triggered_once`],
/// since a schedule with multiple targets shouldn't be double-counted for one tick -
/// callers don't need to guard this themselves, it early-returns if `recorded_failure`
/// is already `true`. The Activity Log entry and the notification are about a host
/// rather than the schedule, so those go out for every host that was offline.
/// `offline` is `Some` only for a connectivity miss, carrying whether a catch-up
/// was recorded for it. `agent_id` is recorded as the schedule's
/// `auto_disabled_by_agent_id` only then, so a reconnect only ever re-enables a
/// schedule that was disabled for connectivity reasons - see
/// `ws::handler::connection::reenable_system_disabled_schedules_on_reconnect` and the doc comment
/// on [`db::record_schedule_failure`] for why a local/data failure (`offline` is
/// `None`, e.g. a config-assembly error) must not be cleared by an unrelated
/// reconnect.
///
/// `recorded_failure` is set to `true` as soon as a failure is being processed for
/// this tick, regardless of whether the DB write or cron calculation below actually
/// succeeds: "a failure occurred but couldn't be recorded" must still suppress the
/// post-loop [`db::reset_schedule_consecutive_failures`] call the same way a
/// successfully-recorded failure does, or a transient DB error would wipe a real,
/// already-persisted failure count.
///
/// Unlike [`mark_schedule_triggered_once`] (which leaves a schedule with an
/// unevaluatable cron without a next run), this function backs off by
/// [`CRON_EVAL_FAILURE_BACKOFF_HOURS`] then, so the failure is counted. Skipping the
/// DB write here entirely would mean `consecutive_failures` never increments and
/// `next_run_at` never advances, so the schedule stays "due" and gets retried on every
/// tick forever - reproducing, for an unparseable/unsatisfiable cron, the exact
/// unbounded-retry problem this whole mechanism exists to fix for an unreachable agent.
async fn record_schedule_failure_once(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    offline: Option<CatchUp>,
    recorded_failure: &mut bool,
) {
    if *recorded_failure {
        if let Some(catch_up) = offline {
            dispatch_agent_offline_notification(ctx, target, catch_up).await;
        }
        return;
    }
    let agent_unreachable = offline.is_some();
    let (agent_id, repo_id, hostname) = (target.agent_id, target.repo_id, target.hostname.as_str());
    *recorded_failure = true;
    let schedule_id = ctx.schedule_id;
    match persist_schedule_failure(ctx, agent_id, agent_unreachable).await {
        Ok(outcome) => {
            // Fired for every connectivity miss, including the one that goes on to
            // auto-disable the schedule below: that notification is about the
            // schedule's overall state, not about this specific run, so it doesn't
            // stand in for telling the user this backup itself didn't start.
            if let Some(catch_up) = offline {
                dispatch_agent_offline_notification(ctx, target, catch_up).await;
            }
            if outcome.auto_disabled {
                tracing::error!(
                    schedule_id,
                    consecutive_failures = outcome.consecutive_failures,
                    agent_unreachable,
                    persisted_auto_disabled_agent_unreachable =
                        outcome.auto_disabled_agent_unreachable,
                    "sequential: schedule auto-disabled after repeated failures"
                );
                // Derived from what record_schedule_failure actually persisted, not
                // from this call's own `agent_unreachable` argument: the two can
                // diverge when an earlier local/data failure in the same streak
                // already marked failure_streak_pure_connectivity false, in which case
                // auto_disabled_agent_unreachable stays false even though this
                // specific call was a connectivity failure - reporting "unreachable"
                // here would contradict both the UI's "Auto-disabled - error" label
                // and the fact that a reconnect will never auto-heal it.
                let reason = if outcome.auto_disabled_agent_unreachable {
                    format!("agent '{hostname}' stayed unreachable")
                } else {
                    "a local or configuration problem".to_owned()
                };
                let msg = format!(
                    "Schedule '{}' auto-disabled after {} consecutive failures: {reason}",
                    ctx.schedule_name, outcome.consecutive_failures
                );
                if let Err(e) = db::insert_system_event(
                    ctx.pool,
                    SystemEventType::ScheduleAutoDisabled,
                    Some(hostname),
                    &msg,
                )
                .await
                {
                    tracing::error!(
                        schedule_id,
                        error = %e,
                        "sequential: failed to record schedule-auto-disabled system event"
                    );
                }
                dispatch_schedule_auto_disabled_notification(
                    ctx,
                    agent_id,
                    repo_id,
                    hostname,
                    schedule_id,
                    &reason,
                )
                .await;
                ctx.ui_broadcast.send(ServerToUi::DataChanged);
            } else {
                tracing::warn!(
                    schedule_id,
                    consecutive_failures = outcome.consecutive_failures,
                    max = ctx.missed_backup_threshold,
                    agent_unreachable,
                    "sequential: target failed, backing off to next scheduled run"
                );
            }
        }
        Err(e) => {
            tracing::error!(
                schedule_id,
                error = %e,
                "sequential: failed to record schedule failure"
            );
        }
    }
}

/// The parts of a schedule-level notification that differ between the
/// auto-disabled and agent-offline alerts; everything else is taken from the
/// sequential-execution context.
struct ScheduleNotification<'a> {
    event_type: crate::notifications::EventType,
    agent_id: i64,
    repo_id: i64,
    hostname: &'a str,
    status: &'static str,
    error_message: String,
}

/// Builds the notification for one target of the running schedule and hands
/// it to the configured channels. Looks up the repo name for the event payload
/// rather than threading it all the way through `SequentialTargetCtx`/
/// `DueScheduleRow`, since only these alerts need it.
async fn dispatch_schedule_notification(
    ctx: &SequentialTargetCtx<'_>,
    notification: ScheduleNotification<'_>,
) -> Result<(), crate::notifications::NotificationError> {
    let repo_name = db::get_repo_name(ctx.pool, notification.repo_id)
        .await
        .unwrap_or_default();
    let event = crate::notifications::NotificationEvent {
        event_type: notification.event_type,
        hostname: notification.hostname.to_owned(),
        repo_name,
        status: notification.status.to_owned(),
        error_message: Some(notification.error_message),
        timestamp: ctx.now,
        repo_id: Some(notification.repo_id),
        agent_id: Some(notification.agent_id),
        schedule_id: Some(ctx.schedule_id),
        schedule_name: Some(ctx.schedule_name.to_owned()),
        archive_name: None,
        run_id: None,
        duration_secs: None,
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at: None,
        activity_url: None,
    };
    crate::notifications::dispatch(ctx.notification_service, event, ctx.task_registry).await
}

/// Dispatches a [`notifications::EventType::ScheduleAutoDisabled`] event so a
/// configured channel (email/webhook/push) can alert on this the same way it
/// already can for a failed/warning backup - `record_schedule_failure_once`
/// only ever wrote a system event before, which never leaves the Activity page.
async fn dispatch_schedule_auto_disabled_notification(
    ctx: &SequentialTargetCtx<'_>,
    agent_id: i64,
    repo_id: i64,
    hostname: &str,
    schedule_id: i64,
    reason: &str,
) {
    let notification = ScheduleNotification {
        event_type: crate::notifications::EventType::ScheduleAutoDisabled,
        agent_id,
        repo_id,
        hostname,
        status: "auto_disabled",
        error_message: reason.to_owned(),
    };
    if let Err(e) = dispatch_schedule_notification(ctx, notification).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "sequential: failed to dispatch schedule-auto-disabled notification"
        );
    }
}

/// Tells the Activity Log and any configured channel that this run's agent was
/// not there to start it, without waiting for the schedule to cross
/// `missed_backup_threshold` and auto-disable. Says so once per host and run,
/// however many repositories the host would have written. Only called for a genuine
/// connectivity miss (`agent_unreachable`), never for a local/data failure such
/// as a config-assembly error - see the doc comment on
/// [`record_schedule_failure_once`].
///
/// What it says follows `catch_up`, the same outcome the target's report was
/// settled from, so the two always agree. With a catch-up recorded (the agent
/// is marked as not always online), the absence was expected: a
/// [`SystemEventType::BackupSkippedAgentOffline`] warning and the matching
/// skip notification, next to a skipped report. Without one - the agent is
/// expected to be there, or its catch-up could not be recorded - nothing will
/// make the run up, so it is a failure: a
/// [`SystemEventType::BackupFailedAgentOffline`] entry next to the failed
/// report, and a plain `backup_failed` notification, so the rules people
/// already have for failed backups cover it.
///
/// The repository host being away is reported from
/// `ws::handler::failure::classify_failed_backup` instead, not here: that miss only
/// exists once a backup has actually run and failed, and it is the failure
/// notification itself that has to become the skip, rather than a second one
/// firing alongside it.
async fn dispatch_agent_offline_notification(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    catch_up: CatchUp,
) {
    let (agent_id, repo_id, schedule_id) = (target.agent_id, target.repo_id, ctx.schedule_id);
    let first_report = ctx
        .reported_offline
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(agent_id);
    if !first_report {
        return;
    }
    let hostname = target.hostname.as_str();
    let (system_event, event_type, status, verb) = match catch_up {
        CatchUp::Recorded => (
            SystemEventType::BackupSkippedAgentOffline,
            crate::notifications::EventType::BackupSkippedAgentOffline,
            "skipped",
            "could not be started",
        ),
        CatchUp::NotRecorded => (
            SystemEventType::BackupFailedAgentOffline,
            crate::notifications::EventType::BackupFailed,
            "failed",
            "failed",
        ),
    };
    let msg = format!(
        "Backup for schedule '{}' {verb}: agent '{hostname}' is offline",
        ctx.schedule_name
    );
    if let Err(e) = db::insert_system_event(ctx.pool, system_event, Some(hostname), &msg).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "sequential: failed to record the agent-offline system event"
        );
    }

    let notification = ScheduleNotification {
        event_type,
        agent_id,
        repo_id,
        hostname,
        status,
        error_message: format!("agent '{hostname}' is offline"),
    };
    if let Err(e) = dispatch_schedule_notification(ctx, notification).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "sequential: failed to dispatch the agent-offline notification"
        );
    }
}

async fn await_target_completion(
    ctx: &SequentialTargetCtx<'_>,
    target: &DueScheduleRow,
    rx: tokio::sync::broadcast::Receiver<completion_bus::OperationOutcome>,
) -> TargetControl {
    let schedule_id = ctx.schedule_id;
    let repo_id_val = target.repo_id;

    let awaited = completion_bus::AwaitedOperation {
        agent_id: target.agent_id,
        repo_id: repo_id_val,
        kind: target.schedule_type,
        run_id: Some(ctx.run_id),
    };
    let outcome = completion_bus::wait_for_completion(ctx.registry, rx, awaited).await;

    crate::run_dispatch::show_run_ended(
        ctx.repo_op_tracker,
        ctx.ui_broadcast,
        repo_id_val,
        target.agent_id,
    )
    .await;

    let success = match outcome {
        completion_bus::CompletionOutcome::Success => true,
        completion_bus::CompletionOutcome::Failed => false,
        completion_bus::CompletionOutcome::AgentDisconnected => {
            tracing::error!(
                schedule_id,
                hostname = %target.hostname,
                repo_id = target.repo_id,
                "sequential: agent disconnected before reporting completion"
            );
            false
        }
    };

    if !success {
        if !target.required {
            tracing::warn!(
                schedule_id,
                hostname = %target.hostname,
                repo_id = repo_id_val,
                "sequential: best-effort target reported failure, continuing"
            );
            return TargetControl::Continue;
        }
        match control_after_required_failure(ctx.on_failure) {
            TargetControl::Stop => {
                tracing::warn!(
                    schedule_id,
                    hostname = %target.hostname,
                    "sequential: stopping remaining targets due to failure"
                );
                return TargetControl::Stop;
            }
            TargetControl::Continue => {}
        }
    }

    TargetControl::Continue
}

#[cfg(test)]
mod tests {
    use std::{sync::OnceLock, time::Duration};

    use shared::types::AcknowledgedFilter;
    use tempfile::TempDir;
    use tokio::sync::{Mutex, mpsc};

    use super::*;
    use crate::{
        db::{self, InsertRepoParams, ScheduleParams},
        repo_op_tracker::RepoOpTracker,
        tunnel::TunnelManager,
        ws::{completion_bus::CompletionBus, registry::AgentRegistry, ui_broadcast::UiBroadcast},
    };

    /// Clears `var` on drop, panic or not - so a failed `assert_eq!` partway through
    /// [`interval_overrides_read_env_and_fall_back_to_defaults`]'s loop can't leak an
    /// override into every later test in the same `cargo test` process. Same hazard
    /// class `crate::borg::acquire_test_binary_gate` guards against for the borg binary.
    struct EnvVarClearGuard(&'static str);

    impl Drop for EnvVarClearGuard {
        fn drop(&mut self) {
            // SAFETY: caller holds `scheduler_env_lock()` for the guard's lifetime.
            unsafe { std::env::remove_var(self.0) };
        }
    }

    // Combined into one test: all four cases mutate process-wide env vars, causing
    // races when run in parallel with each other (mirrors
    // `shared::borg::kill_escalation_delay_reads_env_override_and_falls_back_to_default`).
    // Also races `run_returns_promptly_when_shutdown_token_is_cancelled`, which reads
    // these same four vars from a concurrently-scheduled task - guarded by
    // `scheduler_env_lock()`, same pattern as `crate::borg::acquire_test_binary_gate`.
    #[tokio::test]
    async fn interval_overrides_read_env_and_fall_back_to_defaults() {
        let _guard = scheduler_env_lock().await;
        for (var, default, get) in [
            (
                "SCHEDULER_TICK_INTERVAL_SECS",
                DEFAULT_TICK_INTERVAL,
                tick_interval as fn() -> Duration,
            ),
            (
                "SCHEDULER_RETENTION_INTERVAL_SECS",
                DEFAULT_RETENTION_INTERVAL,
                retention_interval,
            ),
            (
                "SCHEDULER_SYNC_CHECK_INTERVAL_SECS",
                DEFAULT_SYNC_CHECK_INTERVAL,
                sync_check_interval,
            ),
            (
                "SCHEDULER_SESSION_CLEANUP_INTERVAL_SECS",
                DEFAULT_SESSION_CLEANUP_INTERVAL,
                session_cleanup_interval,
            ),
        ] {
            let _clear_on_drop = EnvVarClearGuard(var);

            unsafe { std::env::set_var(var, "2") };
            assert_eq!(get(), Duration::from_secs(2), "{var} override");

            unsafe { std::env::remove_var(var) };
            assert_eq!(get(), default, "{var} default");

            unsafe { std::env::set_var(var, "not-a-number") };
            assert_eq!(get(), default, "{var} invalid falls back to default");

            unsafe { std::env::set_var(var, "0") };
            assert_eq!(
                get(),
                Duration::from_secs(1),
                "{var} zero clamps to 1s (tokio::time::interval panics on a zero period)"
            );
        }
    }

    /// `run()`'s four inner loops each race their interval tick against
    /// `shutdown_token.cancelled()` with `biased;` ordering the cancellation arm
    /// first, so cancelling immediately after spawning always wins even on a
    /// freshly-created `interval` (whose first `tick()` resolves immediately,
    /// same as the cancellation future, rather than after a full period) - without
    /// `biased`, `tokio::select!` would break that tie randomly instead of
    /// deterministically preferring shutdown. `run()` returns without ever
    /// touching the DB, so a lazily-connected, never-reachable pool is fine here.
    /// A retention pass or session cleanup that cannot reach the database
    /// logs the failure and returns, so the loop carries on with the next tick.
    #[tokio::test]
    async fn a_cleanup_tick_that_cannot_reach_the_database_only_logs() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://localhost:1/nonexistent_test_db")
            .unwrap();

        retention_tick(&pool).await;
        session_cleanup_tick(&pool).await;

        assert!(pool.acquire().await.is_err());
    }

    /// Session cleanup deletes expired sessions and keeps the others.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn session_cleanup_tick_deletes_only_expired_sessions(pool: sqlx::PgPool) {
        let user = db::insert_user(&pool, "session-cleanup-user", "hash")
            .await
            .unwrap();
        let expired = Timestamp::now().checked_sub(shared::time::days(1)).unwrap();
        let valid = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
        db::insert_session(&pool, "expired-session", user.id, expired, false, false)
            .await
            .unwrap();
        db::insert_session(&pool, "valid-session", user.id, valid, false, false)
            .await
            .unwrap();

        session_cleanup_tick(&pool).await;

        assert!(db::get_session(&pool, "expired-session").await.is_err());
        assert!(db::get_session(&pool, "valid-session").await.is_ok());
    }

    #[tokio::test]
    async fn run_returns_promptly_when_shutdown_token_is_cancelled() {
        let _guard = scheduler_env_lock().await;
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let state = crate::test_support::build_test_state(pool, b"scheduler-shutdown-test-key");
        let shutdown_token = state.shutdown_token.clone();

        let handle = tokio::spawn(run(state));
        shutdown_token.cancel();

        let result = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            result.is_ok(),
            "scheduler::run did not exit within 5s after shutdown_token cancellation"
        );
    }

    static SCHEDULER_ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    /// Serializes tests that mutate the process-wide `SCHEDULER_*_INTERVAL_SECS` env
    /// vars against each other and against `run()` reading them from a concurrently-
    /// scheduled task - same hazard class `crate::borg::acquire_test_binary_gate`
    /// guards against for the borg binary.
    async fn scheduler_env_lock() -> tokio::sync::MutexGuard<'static, ()> {
        SCHEDULER_ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .await
    }

    /// Installs a fake borg whose `list` and `info` print the given JSON, the
    /// way a repository sync reads them. Hold
    /// [`acquire_test_binary_gate`](crate::borg::acquire_test_binary_gate)
    /// for the whole test.
    async fn install_sync_borg(
        list_json: &str,
        info_all_json: &str,
        info_repo_json: &str,
    ) -> (TempDir, crate::borg::TestBinaryOverrideGuard) {
        let script = format!(
            r#"#!/bin/sh
set -eu
case "$1" in
  list)
    case " $* " in
      *" --json "*) cat <<'EOF'
{list_json}
EOF
        ;;
      *) ;;
    esac
    ;;
  info)
    case " $* " in
      *" --glob-archives "*) cat <<'EOF'
{info_all_json}
EOF
        ;;
      *"::"*) cat <<'EOF'
{info_all_json}
EOF
        ;;
      *) cat <<'EOF'
{info_repo_json}
EOF
        ;;
    esac
    ;;
  *)
    exit 1
    ;;
esac
"#
        );
        crate::test_support::install_fake_borg(&script).await
    }

    /// What `borg info` reports for a repository holding some data.
    const POPULATED_REPO_INFO_JSON: &str = r#"{
  "cache": {
    "stats": {
      "total_size": 1000,
      "total_csize": 600,
      "unique_csize": 500,
      "total_chunks": 10,
      "unique_chunks": 8
    }
  }
}"#;

    /// A `borg list --json` listing of one archive named `name`, made on `hostname`.
    fn one_archive_listing(name: &str, hostname: &str) -> String {
        format!(
            concat!(
                r#"{{"archives":[{{"name":"{name}","hostname":"{hostname}","#,
                r#""start":"2026-06-05T10:00:00Z","end":"2026-06-05T10:05:00Z","#,
                r#""duration":300.0,"stats":{{"original_size":1000,"compressed_size":500,"#,
                r#""deduplicated_size":250,"nfiles":2}}}}]}}"#,
            ),
            name = name,
            hostname = hostname,
        )
    }

    /// The passphrase every fixture repository uses, encrypted with `key`.
    fn encrypted_test_pass(key: &[u8; 32]) -> Vec<u8> {
        shared::crypto::encrypt_passphrase("test-pass", key).unwrap()
    }

    /// What sets one fixture repository apart from another.
    struct TestRepo<'a> {
        name: &'a str,
        repo_path: &'a str,
        ssh_host: &'a str,
        passphrase_encrypted: &'a [u8],
        encryption: &'a str,
    }

    impl<'a> TestRepo<'a> {
        /// A repokey repository on the storage host the sync tests use.
        fn on_storage(name: &'a str, repo_path: &'a str, passphrase_encrypted: &'a [u8]) -> Self {
            Self {
                name,
                repo_path,
                ssh_host: "storage.local",
                passphrase_encrypted,
                encryption: "repokey",
            }
        }

        /// An unencrypted repository on `ssh_host`, the kind the tick tests
        /// assemble a config for.
        fn unencrypted(
            name: &'a str,
            repo_path: &'a str,
            ssh_host: &'a str,
            passphrase_encrypted: &'a [u8],
        ) -> Self {
            Self {
                name,
                repo_path,
                ssh_host,
                passphrase_encrypted,
                encryption: "none",
            }
        }
    }

    async fn insert_test_repo(pool: &sqlx::PgPool, repo: TestRepo<'_>) -> db::RepoRow {
        db::insert_repo(
            pool,
            &InsertRepoParams {
                name: repo.name,
                repo_path: repo.repo_path,
                ssh_user: "borg",
                ssh_host: repo.ssh_host,
                ssh_port: 22,
                passphrase_encrypted: repo.passphrase_encrypted,
                compression: "lz4",
                encryption: repo.encryption,
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap()
    }

    async fn set_sync_schedule(pool: &sqlx::PgPool, repo_id: i64, cron: &str) {
        sqlx::query!(
            "UPDATE repos SET sync_schedule = $2 WHERE id = $1",
            repo_id,
            cron,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Runs one pass of `run_repo_sync` and waits for everything it started,
    /// returning the tracker the pass claimed repositories in.
    async fn run_repo_sync_and_wait(pool: &sqlx::PgPool, key: &[u8; 32]) -> RepoOpTracker {
        let repo_op_tracker = RepoOpTracker::default();
        let background_task_tracker = crate::background_tasks::BackgroundTaskTracker::default();
        run_repo_sync(
            pool,
            key,
            &UiBroadcast::new(),
            &repo_op_tracker,
            &RepoLock::default(),
            &background_task_tracker,
            &shared::task_registry::TaskRegistry::default(),
        )
        .await;
        background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
        repo_op_tracker
    }

    #[test]
    fn sync_due_when_next_run_in_past() {
        let cron_expr = "0 0,12 * * *";
        let last_synced = Timestamp::utc(2026, 1, 1, 0, 0, 0).unwrap();
        let now = Timestamp::utc(2026, 1, 1, 13, 0, 0).unwrap();
        let tz = jiff::tz::TimeZone::UTC;

        let next = calculate_next_run(cron_expr, last_synced, &tz).unwrap();
        assert!(next <= now);
    }

    #[test]
    fn sync_not_due_when_next_run_in_future() {
        let cron_expr = "0 0,12 * * *";
        let last_synced = Timestamp::utc(2026, 1, 1, 0, 0, 0).unwrap();
        let now = Timestamp::utc(2026, 1, 1, 11, 0, 0).unwrap();
        let tz = jiff::tz::TimeZone::UTC;

        let next = calculate_next_run(cron_expr, last_synced, &tz).unwrap();
        assert!(next > now);
    }

    #[test]
    fn sync_due_when_never_synced() {
        let cron_expr = "0 0,12 * * *";
        let last_synced = Timestamp::UNIX_EPOCH;
        let now = Timestamp::now();
        let tz = jiff::tz::TimeZone::UTC;

        let next = calculate_next_run(cron_expr, last_synced, &tz).unwrap();
        assert!(next <= now);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_full_reimports_and_prunes_stale_archives(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        let list_json = one_archive_listing("fresh-archive", "scheduler-test-host");
        let (_borg_dir, _borg_guard) =
            install_sync_borg(&list_json, &list_json, POPULATED_REPO_INFO_JSON).await;
        let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-scheduler").unwrap();
        let agent = db::insert_agent(
            &pool,
            "scheduler-test-host",
            Some("Scheduler Test Host"),
            "hash",
            None,
            None,
        )
        .await
        .unwrap();
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "scheduler-test-repo",
                "/backup/test",
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;

        let stale_started_at = Timestamp::now().checked_sub(shared::time::days(1)).unwrap();
        let stale_finished_at = stale_started_at
            .checked_add(shared::time::minutes(5))
            .unwrap();
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, original_size, compressed_size, deduplicated_size, repo_unique_csize, \
             files_processed, duration_secs, error_message, warnings, borg_version, matched, \
             archive_name, borg_command) VALUES ($1, $2, NULL, $3, $4, 'success', 10, 5, 5, 5, 1, \
             300, NULL, '{}'::text[], NULL, true, $5, NULL)",
            agent.id,
            repo.id,
            stale_started_at,
            stale_finished_at,
            "stale-archive",
        )
        .execute(&pool)
        .await
        .unwrap();

        let background_task_tracker = crate::background_tasks::BackgroundTaskTracker::default();
        let task_registry = shared::task_registry::TaskRegistry::default();
        sync_existing_archives(
            &pool,
            &encryption_key,
            repo.id,
            &UiBroadcast::new(),
            &background_task_tracker,
            &task_registry,
        )
        .await
        .expect("sync_existing_archives failed");

        // sync_existing_archives fires archive-stat enrichment in the background
        // (enrich_archive_stats_background) rather than awaiting it, so the assertions
        // below would otherwise race that task's completion - whether it finishes before
        // this test function returns and tears down its tokio runtime is a scheduling
        // coincidence, which is exactly what produces non-deterministic coverage on the
        // functions it calls (parse_archive_stats, enrich_single_archive_stats, ...).
        background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;

        let stale_count = sqlx::query_scalar!(
            "SELECT COUNT(*)::BIGINT FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
            repo.id,
            "stale-archive",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        .unwrap_or(0);
        assert_eq!(stale_count, 0);

        let fresh_count = sqlx::query_scalar!(
            "SELECT COUNT(*)::BIGINT FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
            repo.id,
            "fresh-archive",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        .unwrap_or(0);
        assert_eq!(fresh_count, 1);
    }

    /// Exercises `run_repo_sync` end-to-end (not just the `sync_existing_archives`
    /// call it eventually makes) so the due-sync-check loop, the `RepoOpTracker`
    /// guard construction, and `run_scheduled_repo_sync`'s bookkeeping are all
    /// covered by something other than a direct call to the inner sync function.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_triggers_due_scheduled_sync_and_clears_repo_op(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        let empty_list_json = r#"{"archives":[]}"#;
        let info_repo_json = r#"{
  "cache": {
    "stats": {
      "total_size": 0,
      "total_csize": 0,
      "unique_csize": 0,
      "total_chunks": 0,
      "unique_chunks": 0
    }
  }
}"#;
        let (_borg_dir, _borg_guard) =
            install_sync_borg(empty_list_json, empty_list_json, info_repo_json).await;
        let encryption_key =
            shared::crypto::derive_key(b"test-secret-key-for-scheduled-sync").unwrap();
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "scheduled-sync-test-repo",
                "/backup/scheduled-sync-test",
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;

        // Every-minute cron with no prior sync (repo.last_synced_at is NULL) is
        // immediately due, so run_repo_sync must pick this repo up on this tick.
        set_sync_schedule(&pool, repo.id, "* * * * *").await;

        // run_repo_sync only starts run_scheduled_repo_sync in the background. Its
        // background_task_tracker guard is now claimed synchronously before the spawn and held
        // for the whole task (including handle_scheduled_sync_success, which runs after
        // repo_op_tracker has already cleared), so assert_idle alone is sufficient to know
        // everything - not just repo_op_tracker's earlier-clearing entry - has finished.
        let repo_op_tracker = run_repo_sync_and_wait(&pool, &encryption_key).await;
        assert!(
            !repo_op_tracker.any_active().await,
            "repo_op_tracker should have cleared the scheduled sync's entry"
        );

        let last_synced_at = sqlx::query_scalar!(
            "SELECT last_synced_at FROM repo_stats WHERE repo_id = $1",
            repo.id,
        )
        .fetch_optional(&pool)
        .await
        .unwrap()
        .flatten();
        assert!(
            last_synced_at.is_some(),
            "run_repo_sync should have run the due sync and recorded last_synced_at"
        );
    }

    /// A repository that has just synced is not due again until its next cron time,
    /// so a tick leaves it alone: nothing starts and nothing is claimed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_leaves_a_repo_whose_next_sync_is_not_due(pool: sqlx::PgPool) {
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "not-due-test-repo",
                "/backup/not-due-test",
                b"encrypted_data",
            ),
        )
        .await;
        // Once a year, on the first of January, and it synced a moment ago: the next
        // run is months away whatever day the test runs.
        set_sync_schedule(&pool, repo.id, "0 0 1 1 *").await;
        db::update_repo_last_synced(&pool, repo.id).await.unwrap();

        let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-not-due").unwrap();
        let repo_op_tracker = run_repo_sync_and_wait(&pool, &encryption_key).await;
        assert!(
            !repo_op_tracker.any_active().await,
            "a repo that is not due must not be claimed"
        );
    }

    /// A scheduled sync that finds new archives records a repo-sync system
    /// event naming the repository and the counts. The e2e demo reaches this
    /// only when one of its periodic syncs happens to find a change, so it is
    /// covered here with a fake borg that always reports a new archive.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_records_archives_added_by_a_scheduled_sync(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        let list_json = one_archive_listing("added-archive", "added-sync-host");
        let (_borg_dir, _borg_guard) =
            install_sync_borg(&list_json, &list_json, POPULATED_REPO_INFO_JSON).await;
        let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-added-sync").unwrap();
        db::insert_agent(&pool, "added-sync-host", None, "hash", None, None)
            .await
            .unwrap();
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "added-sync-test-repo",
                "/backup/added-sync-test",
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;
        set_sync_schedule(&pool, repo.id, "* * * * *").await;
        run_repo_sync_and_wait(&pool, &encryption_key).await;

        let sync_events = sqlx::query_scalar!(
            "SELECT message FROM system_events WHERE event_type = $1",
            SystemEventType::RepoSync.to_string(),
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(sync_events.len(), 1, "{sync_events:?}");
        assert!(
            sync_events.first().is_some_and(|message| message
                .contains("periodic sync for 'added-sync-test-repo': added 1, removed 0 archives")),
            "{sync_events:?}"
        );
    }

    async fn sync_failure_count(pool: &sqlx::PgPool) -> usize {
        sqlx::query_scalar!(
            "SELECT id FROM system_events WHERE event_type = $1",
            SystemEventType::RepoSyncFailed.to_string(),
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .len()
    }

    /// A repository that cannot be synced is tried once per occurrence of its sync
    /// schedule, not on every check. The passes share nothing but the database, so
    /// this holds across a server restart too.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_waits_for_the_next_occurrence_after_a_failure(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _borg_guard) = install_sync_borg("not json", "not json", "not json").await;
        let encryption_key =
            shared::crypto::derive_key(b"test-secret-key-for-sync-backoff").unwrap();
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "sync-backoff-test-repo",
                "/backup/sync-backoff-test",
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;
        set_sync_schedule(&pool, repo.id, "0 0 1 1 *").await;

        run_repo_sync_and_wait(&pool, &encryption_key).await;
        run_repo_sync_and_wait(&pool, &encryption_key).await;
        assert_eq!(
            sync_failure_count(&pool).await,
            1,
            "a failed sync must not be retried before its next occurrence"
        );

        sqlx::query!("UPDATE system_events SET created_at = created_at - INTERVAL '2 years'")
            .execute(&pool)
            .await
            .unwrap();
        run_repo_sync_and_wait(&pool, &encryption_key).await;
        assert_eq!(
            sync_failure_count(&pool).await,
            2,
            "it must be tried again once the next occurrence has come"
        );
    }

    /// A sync that comes due during a backup waits for it, and the repository keeps
    /// showing the backup until then.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_queues_behind_a_running_backup(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _borg_guard) = install_sync_borg("not json", "not json", "not json").await;
        let fixture = TickFixture::new(&pool);
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "sync-behind-backup-repo",
                "/backup/sync-behind-backup",
                &encrypted_test_pass(&fixture.key),
            ),
        )
        .await;
        set_sync_schedule(&pool, repo.id, "* * * * *").await;
        let backup_lock = fixture.repo_lock.acquire(repo.id).await;
        fixture
            .repo_op_tracker
            .set(
                repo.id,
                shared::protocol::RepoOpKind::AgentBackup,
                "gremlin".to_owned(),
                Some(1),
            )
            .await;
        let mut ui_rx = fixture.ui_broadcast.subscribe();

        run_repo_sync(
            &pool,
            &fixture.key,
            &fixture.ui_broadcast,
            &fixture.repo_op_tracker,
            &fixture.repo_lock,
            &fixture.background_task_tracker,
            &fixture.task_registry,
        )
        .await;
        fixture.repo_op_tracker.clear(repo.id).await;
        drop(backup_lock);
        fixture
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;

        let ops: Vec<_> = std::iter::from_fn(|| ui_rx.try_recv().ok())
            .filter_map(|event| match event {
                ServerToUi::RepoOpChanged { op, .. } => Some(op.map(|op| (op.kind, op.queued))),
                _ => None,
            })
            .collect();
        assert_eq!(
            ops,
            [
                Some((shared::protocol::RepoOpKind::AgentBackup, 1)),
                Some((shared::protocol::RepoOpKind::ServerSync, 0)),
                None,
            ]
        );
        assert!(!fixture.repo_op_tracker.any_active().await);
    }

    /// A scheduled sync that fails is not silent: it records a sync-failed
    /// system event, keeps the error on the repository for the dashboard, and
    /// releases the repository for the next attempt.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_repo_sync_records_a_failed_scheduled_sync(pool: sqlx::PgPool) {
        let _borg_lock = crate::borg::acquire_test_binary_gate().await;
        // Not JSON, so reading the archive list fails on the first attempt.
        let (_borg_dir, _borg_guard) = install_sync_borg("not json", "not json", "not json").await;
        let encryption_key =
            shared::crypto::derive_key(b"test-secret-key-for-failed-sync").unwrap();
        let repo = insert_test_repo(
            &pool,
            TestRepo::on_storage(
                "failed-sync-test-repo",
                "/backup/failed-sync-test",
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;
        set_sync_schedule(&pool, repo.id, "* * * * *").await;
        let repo_op_tracker = run_repo_sync_and_wait(&pool, &encryption_key).await;
        assert!(
            !repo_op_tracker.any_active().await,
            "repo_op_tracker should have cleared the failed sync's entry"
        );

        let failure_events = sqlx::query_scalar!(
            "SELECT message FROM system_events WHERE event_type = $1",
            SystemEventType::RepoSyncFailed.to_string(),
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(failure_events.len(), 1, "{failure_events:?}");
        assert!(
            failure_events.first().is_some_and(
                |message| message.contains("periodic sync failed for 'failed-sync-test-repo'")
            ),
            "{failure_events:?}"
        );

        let import_error = sqlx::query_scalar!(
            "SELECT error FROM repo_import_state WHERE repo_id = $1",
            repo.id
        )
        .fetch_optional(&pool)
        .await
        .unwrap()
        .flatten();
        assert!(
            import_error.is_some(),
            "the failure should stay on the repository"
        );
    }

    /// A scheduled sync that changed the repository records what it added
    /// and removed. Called directly, since whether a real sync finds
    /// archives to add depends on what the fake borg lists.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_scheduled_sync_that_changed_the_repo_records_an_event(pool: sqlx::PgPool) {
        let (repo, importing_guard) = insert_syncing_repo(&pool, "changed-sync-test-repo").await;

        handle_scheduled_sync_success(ScheduledSyncSuccess {
            pool: &pool,
            ui_broadcast: &UiBroadcast::new(),
            importing_guard,
            repo_id: repo.id,
            repo_name: "changed-sync-test-repo",
            elapsed: Duration::from_secs(3),
            added: 2,
            removed: 1,
        })
        .await;

        let events = db::get_system_events(
            &pool,
            10,
            shared::types::AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == SystemEventType::RepoSync
                    && event.message
                        == "periodic sync for 'changed-sync-test-repo': added 2, removed 1 \
                            archives in 3s"),
            "{events:?}"
        );
    }

    /// Inserts a repository named `name` and marks it as syncing, as a
    /// scheduled sync does before it reports back.
    async fn insert_syncing_repo(
        pool: &sqlx::PgPool,
        name: &str,
    ) -> (db::RepoRow, db::ImportingGuard) {
        let encryption_key =
            shared::crypto::derive_key(b"test-secret-key-for-synced-repo").unwrap();
        let repo = insert_test_repo(
            pool,
            TestRepo::on_storage(
                name,
                &format!("/backup/{name}"),
                &encrypted_test_pass(&encryption_key),
            ),
        )
        .await;
        let importing_guard = db::ImportingGuard::acquire(
            pool,
            repo.id,
            shared::task_registry::TaskRegistry::default(),
        )
        .await
        .unwrap();
        (repo, importing_guard)
    }

    /// A scheduled sync that ran past the warning threshold records a
    /// slow-sync event about its repository.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_slow_scheduled_sync_records_a_slow_sync_event(pool: sqlx::PgPool) {
        let (repo, importing_guard) = insert_syncing_repo(&pool, "slow-sync-test-repo").await;

        handle_scheduled_sync_success(ScheduledSyncSuccess {
            pool: &pool,
            ui_broadcast: &UiBroadcast::new(),
            importing_guard,
            repo_id: repo.id,
            repo_name: "slow-sync-test-repo",
            elapsed: SYNC_WARN_DURATION.saturating_add(Duration::from_secs(1)),
            added: 0,
            removed: 0,
        })
        .await;

        let readers_only = crate::db::SystemEventScope {
            hostnames: None,
            repo_ids: Some(&[repo.id]),
        };
        let events = db::get_system_events(
            &pool,
            10,
            shared::types::AcknowledgedFilter::All,
            readers_only,
        )
        .await
        .unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_type)
                .collect::<Vec<_>>(),
            vec![SystemEventType::RepoSyncSlow]
        );
        let others = crate::db::SystemEventScope {
            hostnames: None,
            repo_ids: Some(&[repo.id.saturating_add(1)]),
        };
        assert!(
            db::get_system_events(&pool, 10, shared::types::AcknowledgedFilter::All, others)
                .await
                .unwrap()
                .is_empty(),
            "the event is about this repository alone"
        );
    }

    // tick() integration tests
    // Run with:
    //   DATABASE_URL=postgres://borg:borg_secret@localhost:5432/borg \
    //     cargo test -p server --test-threads=1

    const TICK_TEST_HOSTNAME: &str = "tick-test-agent";
    const TICK_TEST_KEY_MATERIAL: &[u8] = b"tick-test-scheduler-secret-key";

    fn tick_test_key() -> [u8; 32] {
        shared::crypto::derive_key(TICK_TEST_KEY_MATERIAL).unwrap()
    }

    fn dummy_tunnel(pool: sqlx::PgPool) -> TunnelManager {
        TunnelManager::new(pool, UiBroadcast::new(), "127.0.0.1:0".parse().unwrap())
    }

    async fn setup_due_schedule(pool: &sqlx::PgPool, key: &[u8; 32]) -> (i64, i64, i64) {
        let agent = db::insert_agent(pool, TICK_TEST_HOSTNAME, None, "hash", None, None)
            .await
            .unwrap();
        let repo = insert_tick_repo(pool, key, "tick", "ssh-ed25519 AAAATICKTEST").await;
        let schedule_id = insert_tick_schedule(
            pool,
            repo.id,
            "tick-sched",
            shared::types::OnFailure::Stop,
            &[(agent.id, 0)],
        )
        .await;
        make_due(pool, schedule_id).await;
        (repo.id, schedule_id, agent.id)
    }

    /// An unencrypted repository named `{stem}-repo` at `/backup/{stem}` with a
    /// pinned SSH host key, so a tick can assemble a config for it.
    async fn insert_tick_repo(
        pool: &sqlx::PgPool,
        key: &[u8; 32],
        stem: &str,
        ssh_host_key: &str,
    ) -> db::RepoRow {
        let repo = insert_test_repo(
            pool,
            TestRepo::unencrypted(
                &format!("{stem}-repo"),
                &format!("/backup/{stem}"),
                "host.local",
                &encrypted_test_pass(key),
            ),
        )
        .await;
        db::update_repo_ssh_host_key(pool, repo.id, ssh_host_key)
            .await
            .unwrap();
        repo
    }

    /// A backup schedule named `name` on `repo_id`, run nightly on `targets`.
    async fn insert_tick_schedule(
        pool: &sqlx::PgPool,
        repo_id: i64,
        name: &str,
        on_failure: shared::types::OnFailure,
        targets: &[(i64, i32)],
    ) -> i64 {
        let schedule = db::insert_schedule(
            pool,
            repo_id,
            &ScheduleParams {
                keep_yearly: 0,
                on_failure,
                ..ScheduleParams::for_test(name, "0 3 * * *")
            },
            None,
        )
        .await
        .unwrap();
        db::insert_schedule_targets(pool, schedule.id, targets)
            .await
            .unwrap();
        schedule.id
    }

    /// Records one failure of `schedule_id` against `agent_id` the way a tick
    /// does, with the default auto-disable threshold.
    async fn record_failure(
        pool: &sqlx::PgPool,
        schedule_id: i64,
        agent_id: i64,
        next: Timestamp,
        agent_unreachable: bool,
    ) -> db::ScheduleFailureOutcome {
        db::record_schedule_failure(
            pool,
            schedule_id,
            agent_id,
            next,
            MAX_CONSECUTIVE_FAILURES,
            agent_unreachable,
        )
        .await
        .unwrap()
    }

    /// Records `times` connectivity failures of `schedule_id` against
    /// `agent_id`, each pushing the next run a day out.
    async fn record_failures(pool: &sqlx::PgPool, schedule_id: i64, agent_id: i64, times: i32) {
        for _ in 0..times {
            let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
            record_failure(pool, schedule_id, agent_id, next, true).await;
        }
    }

    /// Points `schedule_id` at `new_target` alone, the way an edit of its
    /// targets does, telling the failure bookkeeping which agents it had before.
    async fn retarget(pool: &sqlx::PgPool, schedule_id: i64, before: &[i64], new_target: i64) {
        db::delete_schedule_targets(pool, schedule_id)
            .await
            .unwrap();
        db::insert_schedule_targets(pool, schedule_id, &[(new_target, 0)])
            .await
            .unwrap();
        db::reset_schedule_failure_tracking_if_target_dropped(
            pool,
            schedule_id,
            before,
            &[new_target],
        )
        .await
        .unwrap();
    }

    /// Every schedule that is due right now.
    async fn due_now(pool: &sqlx::PgPool) -> Vec<db::DueScheduleRow> {
        db::list_due_schedules(pool, Timestamp::now())
            .await
            .unwrap()
    }

    /// The tick-test schedule with a second target, `sibling`, auto-disabled by
    /// repeated connectivity failures of its first. Returns
    /// `(schedule_id, causing_agent_id, sibling_agent_id)`.
    async fn auto_disabled_by_the_first_of_two_targets(
        pool: &sqlx::PgPool,
        sibling: &str,
    ) -> (i64, i64, i64) {
        let (_, schedule_id, causing_agent_id) = setup_due_schedule(pool, &tick_test_key()).await;
        let sibling_agent = db::insert_agent(pool, sibling, None, "hash", None, None)
            .await
            .unwrap();
        db::insert_schedule_targets(pool, schedule_id, &[(sibling_agent.id, 1)])
            .await
            .unwrap();
        record_failures(
            pool,
            schedule_id,
            causing_agent_id,
            MAX_CONSECUTIVE_FAILURES,
        )
        .await;
        (schedule_id, causing_agent_id, sibling_agent.id)
    }

    /// Makes `schedule_id` due, as if its cron occurrence had arrived an hour ago.
    async fn make_due(pool: &sqlx::PgPool, schedule_id: i64) {
        let past = Timestamp::now()
            .checked_sub(shared::time::hours(1))
            .unwrap();
        db::set_next_run_at(pool, schedule_id, past).await.unwrap();
    }

    async fn register_fake_agent(
        registry: &AgentRegistry,
        agent_id: i64,
    ) -> mpsc::Receiver<shared::protocol::ServerToAgent> {
        let (tx, rx) = mpsc::channel(32);
        registry.register(agent_id, tx, false, None, None).await;
        rx
    }

    /// With nothing due, `tick()` returns at once.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_with_nothing_due_returns_ok(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);

        fixture.run(&pool).await;

        let due = due_now(&pool).await;
        assert_eq!(
            due.len(),
            0,
            "nothing was due, so there was nothing to start"
        );
    }

    /// While schedules are paused a due one waits, tick after tick; it then
    /// runs once, on the first tick after the pause.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_paused_schedule_runs_once_when_the_pause_is_over(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        // A held run too close to the next regular one is left to that, so
        // that one is half a year away.
        let cron = Timestamp::now()
            .saturating_add(shared::time::hours(180 * 24))
            .to_zoned(jiff::tz::TimeZone::UTC)
            .strftime("0 0 1 %-m *")
            .to_string();
        sqlx::query!(
            "UPDATE schedules SET cron_expression = $2 WHERE id = $1",
            schedule_id,
            cron
        )
        .execute(&pool)
        .await
        .unwrap();
        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;
        let now = Timestamp::now();
        crate::schedule_pause::pause(&pool, now.saturating_add(shared::time::hours(4)), now)
            .await
            .unwrap();

        fixture.run(&pool).await;
        fixture.run(&pool).await;
        rx.try_recv().unwrap_err();
        assert_eq!(due_now(&pool).await.len(), 1, "held, not skipped");

        crate::schedule_pause::resume(&pool, Timestamp::now())
            .await
            .unwrap();
        fixture.run(&pool).await;
        fixture.run(&pool).await;

        let started = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|sent| matches!(sent, shared::protocol::ServerToAgent::RunBackupNow { .. }))
            .count();
        assert_eq!(started, 1);
    }

    /// `tick()` must send `ConfigUpdate` *before* the run trigger so the agent
    /// always executes with the current config.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_sends_config_update_before_run_trigger(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &key).await;

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        fixture.run(&pool).await;

        let first = rx
            .try_recv()
            .expect("expected ConfigUpdate as first message");
        assert!(
            matches!(first, shared::protocol::ServerToAgent::ConfigUpdate(_)),
            "first message must be ConfigUpdate, got: {first:?}"
        );

        let second = rx
            .try_recv()
            .expect("expected RunBackupNow as second message");
        match second {
            shared::protocol::ServerToAgent::RunBackupNow { repo_id: rid, .. } => {
                assert_eq!(rid.0, repo_id, "RunBackupNow repo_id mismatch");
            }
            other => panic!("expected RunBackupNow, got: {other:?}"),
        }
    }

    /// A scheduled run cancelled while it is still on its way to the agent -
    /// here, waiting for its repository - must not send its trigger once it
    /// gets there: the agent would already have answered the cancel with
    /// "nothing running" and would then run the backup regardless. The
    /// occurrence is spent all the same, so the schedule is no longer due.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_sends_no_trigger_for_a_run_cancelled_before_dispatch(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &key).await;
        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        let held = fixture.repo_lock.acquire(repo_id).await;
        tokio::join!(fixture.run(&pool), async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while fixture.repo_lock.queued(repo_id).await == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the run never queued for the repository lock");
            let cancelled = db::dispatch::cancel_pending_backup_reports(&pool, agent_id, repo_id)
                .await
                .unwrap();
            assert_eq!(cancelled.len(), 1, "the run's pending report is cancelled");
            drop(held);
        });
        fixture
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(30))
            .await;

        let mut sent = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            sent.push(msg);
        }
        assert!(
            matches!(
                sent.as_slice(),
                [shared::protocol::ServerToAgent::ConfigUpdate(_)]
            ),
            "only the config push may reach the agent, not the run; got {sent:?}"
        );
        assert!(
            due_now(&pool).await.is_empty(),
            "the cancelled occurrence is spent, not left due for the next tick"
        );
    }

    /// A scheduled run taken out of the job queue, whether it waits for its
    /// turn or for its repository, reaches nobody and is reported cancelled.
    /// The occurrence is spent.
    async fn tick_withdrawn_while_waiting_for(
        pool: sqlx::PgPool,
        reason: shared::job_queue::JobWaitReason,
    ) {
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &tick_test_key()).await;
        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;
        let jobs = fixture.repo_lock.jobs();
        let turn = crate::test_support::take_the_only_turn(&pool, jobs).await;
        let limited = reason == shared::job_queue::JobWaitReason::OverallLimit;
        let _turn = limited.then_some(turn);
        let held = fixture.repo_lock.acquire(repo_id).await;

        tokio::join!(fixture.run(&pool), async {
            crate::test_support::wait_until_held_up(jobs, reason).await;
            assert_eq!(jobs.withdraw_for_schedule(schedule_id), 1);
        });
        fixture
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(30))
            .await;
        drop(held);

        assert!(rx.try_recv().is_err(), "nothing may reach the agent");
        assert!(due_now(&pool).await.is_empty(), "the occurrence is spent");
        let cancelled = sqlx::query_scalar!(
            "SELECT error_message FROM backup_reports WHERE schedule_id = $1 AND status = \
             'cancelled'",
            schedule_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            cancelled.as_deref(),
            Some("cancelled while it was waiting in the job queue")
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_drops_a_run_cancelled_while_it_waits_for_a_turn(pool: sqlx::PgPool) {
        let reason = shared::job_queue::JobWaitReason::OverallLimit;
        tick_withdrawn_while_waiting_for(pool, reason).await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_drops_a_run_cancelled_while_it_waits_for_its_repository(pool: sqlx::PgPool) {
        let reason = shared::job_queue::JobWaitReason::Repository;
        tick_withdrawn_while_waiting_for(pool, reason).await;
    }

    /// A cancel that covers every target of a sequential run skips each of
    /// them in turn without sending a trigger, and spends the occurrence only
    /// once: the first skip marks the schedule triggered, the second leaves
    /// that alone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_every_target_of_a_sequential_run_cancelled_before_dispatch(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (repo_id, agent1_id, agent2_id) = setup_due_sequential_schedule(&pool, &key).await;
        let schedule_id = due_now(&pool)
            .await
            .first()
            .expect("the sequential schedule is due")
            .schedule_id;
        let fixture = TickFixture::new(&pool);
        let mut rx1 = register_fake_agent(&fixture.registry, agent1_id).await;
        let mut rx2 = register_fake_agent(&fixture.registry, agent2_id).await;
        let repo_lock = &fixture.repo_lock;
        let queued = move || async move {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while repo_lock.queued(repo_id).await == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("no target queued for the repository lock");
        };
        // What the schedule reads as once the first target is settled; a
        // second marking would overwrite it.
        let first_marked = Timestamp::now()
            .checked_sub(shared::time::hours(2))
            .unwrap();
        let next_run = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

        let held = fixture.repo_lock.acquire(repo_id).await;
        tokio::join!(fixture.run(&pool), async {
            queued().await;
            for agent_id in [agent1_id, agent2_id] {
                let cancelled =
                    db::dispatch::cancel_pending_backup_reports(&pool, agent_id, repo_id)
                        .await
                        .unwrap();
                assert_eq!(
                    cancelled.len(),
                    1,
                    "each target's pending report is cancelled"
                );
            }
            drop(held);
            // Queued behind the first target, so this runs once it is settled
            // and before the second target gets the repository.
            let between = fixture.repo_lock.acquire(repo_id).await;
            let schedule = db::get_schedule_by_id(&pool, schedule_id).await.unwrap();
            assert!(
                schedule.last_run_at.is_some(),
                "the first skipped target spends the occurrence"
            );
            db::mark_schedule_triggered(&pool, schedule_id, first_marked, next_run)
                .await
                .unwrap();
            queued().await;
            drop(between);
        });
        fixture
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(30))
            .await;

        for rx in [&mut rx1, &mut rx2] {
            let sent: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert!(
                !sent
                    .iter()
                    .any(|msg| matches!(msg, shared::protocol::ServerToAgent::RunBackupNow { .. })),
                "no target of a cancelled run may be started; got {sent:?}"
            );
        }
        let schedule = db::get_schedule_by_id(&pool, schedule_id).await.unwrap();
        assert_eq!(
            schedule.last_run_at.map(Timestamp::unix_secs),
            Some(first_marked.unix_secs()),
            "the second skipped target must not mark the schedule triggered again"
        );
        assert!(
            due_now(&pool).await.is_empty(),
            "the cancelled occurrence is spent, not left due for the next tick"
        );
    }

    /// `ConfigUpdate` sent before each trigger must reflect the *current* global
    /// excludes, not those that were in place when the schedule was created.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_config_carries_updated_global_excludes(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, _, agent_id) = setup_due_schedule(&pool, &key).await;

        // Set global excludes raw text; tick must deliver the current value.
        db::set_global_excludes_raw(&pool, "*.tmp").await.unwrap();

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        fixture.run(&pool).await;

        let msg = rx.try_recv().expect("expected ConfigUpdate");
        match msg {
            shared::protocol::ServerToAgent::ConfigUpdate(config) => {
                let all_excludes: Vec<_> = config
                    .repos
                    .iter()
                    .flat_map(|r| r.schedules.iter())
                    .flat_map(|s| s.exclude_patterns.iter().cloned())
                    .collect();
                assert!(
                    all_excludes.iter().any(|p| p == "*.tmp"),
                    "exclude '*.tmp' missing; got: {all_excludes:?}"
                );
                assert!(
                    !all_excludes.iter().any(|p| p == "*.log"),
                    "stale exclude '*.log' present; got: {all_excludes:?}"
                );
            }
            other => panic!("expected ConfigUpdate, got: {other:?}"),
        }
    }

    /// The config a run starts with carries the server's limit for a database
    /// dump that sends nothing.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_config_carries_the_dump_stall_limit(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, _, agent_id) = setup_due_schedule(&pool, &key).await;
        crate::settings::DumpStallTimeout::try_from(43_200)
            .unwrap()
            .store(&pool)
            .await
            .unwrap();
        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        fixture.run(&pool).await;

        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(update))
                if update.dump_stall_timeout_secs == Some(43_200)
        ));
    }

    /// Fetches the failure-tracking columns added for the agent-offline backoff, for
    /// assertions in the tests below.
    async fn schedule_failure_state(pool: &sqlx::PgPool, schedule_id: i64) -> (i32, bool, bool) {
        let row = sqlx::query!(
            "SELECT consecutive_failures, enabled, auto_disabled_agent_unreachable FROM schedules \
             WHERE id = $1",
            schedule_id,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (
            row.consecutive_failures,
            row.enabled,
            row.auto_disabled_agent_unreachable,
        )
    }

    /// When the target agent is not connected, `tick()` must not error, must back off
    /// `next_run_at` to the next scheduled occurrence (instead of retrying on every 30s
    /// tick forever), and must record the failure so repeated misses can eventually
    /// auto-disable the schedule.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_backs_off_and_records_failure_when_agent_disconnected(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture.run(&pool).await;

        let due = due_now(&pool).await;
        assert!(
            !due.iter().any(|s| s.schedule_id == schedule_id),
            "schedule must back off to the next scheduled run, not stay due for the next tick"
        );

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1, "one failure must be recorded");
        assert!(enabled, "a single failure must not disable the schedule");
        assert!(!auto_disabled);
    }

    /// What one tick reported for a due schedule whose agent is not connected.
    struct OfflineMiss {
        schedule_id: i64,
        agent_id: i64,
        /// Event types delivered to a webhook subscribed to `rules`.
        deliveries: Vec<String>,
    }

    /// Runs one tick against a due schedule whose agent is not connected, with a
    /// webhook subscribed to each of `rules`, and waits for every delivery.
    /// Shared by the two ways an offline agent can be reported, which differ only
    /// in the agent's own switch and in what they expect back.
    async fn tick_with_offline_agent(
        pool: &sqlx::PgPool,
        intermittent: bool,
        rules: &[&str],
    ) -> OfflineMiss {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(pool, &key).await;
        if intermittent {
            mark_agent_intermittent(pool, agent_id).await;
        }

        let channel_id = webhook_channel(pool, rules).await;

        let fixture = TickFixture::new(pool); // no agent registered

        fixture.run(pool).await;

        let outstanding = fixture.outstanding_deliveries().await;
        assert_eq!(
            outstanding, 0,
            "task_registry.shutdown must join the notification delivery task"
        );

        let deliveries = delivered_event_types(pool, channel_id).await;
        OfflineMiss {
            schedule_id,
            agent_id,
            deliveries,
        }
    }

    /// A webhook channel that can never be delivered to, subscribed to each
    /// of `rules`.
    async fn webhook_channel(pool: &sqlx::PgPool, rules: &[&str]) -> i64 {
        let channel_id: i64 = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES ($1, \
             'webhook', $2, true) RETURNING id",
            "test-webhook",
            serde_json::json!({ "url": "http://127.0.0.1:1/unreachable" }),
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for event_type in rules {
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
        channel_id
    }

    /// The event types of every delivery to `channel_id`.
    async fn delivered_event_types(pool: &sqlx::PgPool, channel_id: i64) -> Vec<String> {
        sqlx::query_scalar!(
            "SELECT event_type FROM notification_deliveries WHERE channel_id = $1",
            channel_id,
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn system_event_count(pool: &sqlx::PgPool, event_type: &str) -> usize {
        sqlx::query_scalar!(
            "SELECT event_type FROM system_events WHERE event_type = $1",
            event_type,
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .len()
    }

    /// A backup that can't even be started because its agent is offline must not be
    /// silent until the schedule crosses `missed_backup_threshold` and auto-disables -
    /// each individual miss should record a system event and dispatch a
    /// notification, well before that threshold. For an agent marked as not always
    /// online, that notification is the skip.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_dispatches_backup_skipped_agent_offline_notification_on_each_miss(
        pool: sqlx::PgPool,
    ) {
        let miss = tick_with_offline_agent(&pool, true, &["backup_skipped_agent_offline"]).await;
        let schedule_id = miss.schedule_id;

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 1,
            "a single miss must not yet cross missed_backup_threshold"
        );
        assert!(enabled);
        assert!(!auto_disabled);

        assert_eq!(
            miss.deliveries,
            vec!["backup_skipped_agent_offline".to_owned()],
            "a backup that couldn't be started because its agent is offline must dispatch a \
             backup_skipped_agent_offline notification"
        );
        assert_eq!(
            system_event_count(&pool, "backup_skipped_agent_offline").await,
            1,
            "the miss must also be recorded as a system event for the Activity Log"
        );
    }

    /// The other meaning of the same miss: an agent that is *not* marked as not
    /// always online is a server that should have been there, so its absence is a
    /// failed backup. The channel is subscribed to both events so a skip slipping
    /// through would show up here rather than being masked by a missing rule.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_reports_an_always_online_agent_that_is_offline_as_a_failed_backup(
        pool: sqlx::PgPool,
    ) {
        let miss = tick_with_offline_agent(
            &pool,
            false,
            &["backup_skipped_agent_offline", "backup_failed"],
        )
        .await;

        assert_eq!(
            miss.deliveries,
            vec!["backup_failed".to_owned()],
            "an always-online agent that is offline must be reported as a failed backup, never as \
             a skip"
        );
        assert_eq!(
            system_event_count(&pool, "backup_failed_agent_offline").await,
            1,
            "a run that never started has no backup report, so the Activity Log needs its own \
             record of the failure"
        );
        assert_eq!(
            system_event_count(&pool, "backup_skipped_agent_offline").await,
            0,
            "the failure must not also be recorded as a skip"
        );
        assert_eq!(
            catch_up_marker(&pool, miss.schedule_id, miss.agent_id).await,
            None,
            "and nothing waits for the agent to come back"
        );
    }

    /// The occurrence the next tick will run, i.e. the `next_run_at` that came due.
    async fn due_occurrence(pool: &sqlx::PgPool) -> Timestamp {
        due_now(pool).await.first().unwrap().due_at
    }

    /// Fetches a target's pending catch-up marker, for the tests below.
    async fn catch_up_marker(
        pool: &sqlx::PgPool,
        schedule_id: i64,
        agent_id: i64,
    ) -> Option<Timestamp> {
        sqlx::query_scalar!(
            "SELECT catch_up_pending_for FROM schedule_targets WHERE schedule_id = $1 AND \
             agent_id = $2",
            schedule_id,
            agent_id,
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// Marks the fixture agent as not always online - the one setting that makes
    /// its absence a skip that is caught up, rather than a failure.
    async fn mark_agent_intermittent(pool: &sqlx::PgPool, agent_id: i64) {
        sqlx::query!(
            "UPDATE machines SET intermittent = true WHERE id = (SELECT machine_id FROM agents \
             WHERE id = $1)",
            agent_id,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Owns everything a `tick()` needs besides the pool, so a test can hand it a
    /// borrowed `TickDeps` without threading a dozen separate locals through.
    struct TickFixture {
        registry: AgentRegistry,
        key: [u8; 32],
        tunnel: TunnelManager,
        bus: CompletionBus,
        repo_op_tracker: RepoOpTracker,
        ui_broadcast: UiBroadcast,
        background_task_tracker: crate::background_tasks::BackgroundTaskTracker,
        power_sessions: crate::power::PowerSessionTracker,
        notification_service: crate::notifications::NotificationService,
        task_registry: shared::task_registry::TaskRegistry,
        repo_lock: RepoLock,
        in_flight: InFlightSchedules,
    }

    impl TickFixture {
        fn new(pool: &sqlx::PgPool) -> Self {
            Self {
                registry: AgentRegistry::new(),
                key: tick_test_key(),
                tunnel: dummy_tunnel(pool.clone()),
                bus: CompletionBus::new(),
                repo_op_tracker: RepoOpTracker::default(),
                ui_broadcast: UiBroadcast::new(),
                background_task_tracker: crate::background_tasks::BackgroundTaskTracker::default(),
                power_sessions: crate::power::PowerSessionTracker::default(),
                notification_service: crate::test_support::test_notification_service(pool.clone()),
                task_registry: shared::task_registry::TaskRegistry::default(),
                repo_lock: RepoLock::default(),
                in_flight: InFlightSchedules::default(),
            }
        }

        fn deps<'a>(&'a self, pool: &'a sqlx::PgPool) -> TickDeps<'a> {
            TickDeps {
                pool,
                registry: &self.registry,
                encryption_key: &self.key,
                tunnel_manager: &self.tunnel,
                completion_bus: &self.bus,
                repo_lock: &self.repo_lock,
                repo_op_tracker: &self.repo_op_tracker,
                ui_broadcast: &self.ui_broadcast,
                background_task_tracker: &self.background_task_tracker,
                power_sessions: &self.power_sessions,
                notification_service: &self.notification_service,
                task_registry: &self.task_registry,
                in_flight: &self.in_flight,
            }
        }

        /// Runs one `tick()` against `pool` with everything this fixture owns.
        async fn run(&self, pool: &sqlx::PgPool) {
            tick(&self.deps(pool)).await.unwrap();
        }

        /// Makes `schedule_id` due and ticks, `times` times over.
        async fn miss_runs(&self, pool: &sqlx::PgPool, schedule_id: i64, times: i32) {
            for _ in 0..times {
                make_due(pool, schedule_id).await;
                self.run(pool).await;
            }
        }

        /// Waits for the notification deliveries the ticks started, returning
        /// how many were still running when it gave up.
        async fn outstanding_deliveries(&self) -> usize {
            self.task_registry
                .shutdown(std::time::Duration::from_secs(5))
                .await
        }
    }

    /// The occurrence an agent marked as not always online misses because it is
    /// unreachable must be remembered against that target, so the reconnect handler
    /// has something to run.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_records_a_pending_catch_up_when_the_agent_is_unreachable(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        mark_agent_intermittent(&pool, agent_id).await;
        let due_at = due_occurrence(&pool).await;

        // No agent is registered on `fixture.registry`, so the target is unreachable.
        tick(&fixture.deps(&pool)).await.unwrap();

        assert_eq!(
            catch_up_marker(&pool, schedule_id, agent_id).await,
            Some(due_at),
            "the missed occurrence must be recorded against the target that missed it"
        );
    }

    /// Thirty-five missed occurrences are still one catch-up: each miss overwrites the
    /// marker instead of queueing behind it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repeated_misses_do_not_stack_up_catch_ups(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        mark_agent_intermittent(&pool, agent_id).await;
        // Well past the default threshold, so the schedule is auto-disabled partway
        // through - exactly the state a long outage leaves behind.
        sqlx::query!(
            "UPDATE schedules SET missed_backup_threshold = 100 WHERE id = $1",
            schedule_id,
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut last_due_at = None;
        for _ in 0..35 {
            make_due(&pool, schedule_id).await;
            last_due_at = Some(due_occurrence(&pool).await);
            tick(&fixture.deps(&pool)).await.unwrap();
        }

        assert_eq!(
            catch_up_marker(&pool, schedule_id, agent_id).await,
            last_due_at,
            "only the most recent miss is remembered, so only one run can follow"
        );
        let pending = db::catch_up::list_catch_up_candidates_for_agent(&pool, agent_id)
            .await
            .unwrap();
        assert!(
            pending.len() <= 1,
            "35 missed occurrences must never produce more than one catch-up, got {}",
            pending.len()
        );
    }

    /// An agent that is expected to always be online is not waited for: its
    /// absence is a failure, and a reconnect does not make that backup any less
    /// missed, so nothing is recorded to run later.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_records_no_catch_up_when_the_agent_is_always_online(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &fixture.key).await;

        tick(&fixture.deps(&pool)).await.unwrap();

        assert_eq!(
            catch_up_marker(&pool, schedule_id, agent_id).await,
            None,
            "catch-up is opt-in per host; an always-online agent must not remember misses"
        );
    }

    /// Every report left for `repo_id`, as whose it is, how it was settled
    /// and why, by agent.
    async fn settled_reports(
        pool: &sqlx::PgPool,
        repo_id: i64,
    ) -> Vec<(i64, ReportStatus, Option<String>)> {
        sqlx::query!(
            "SELECT agent_id, status AS \"status: ReportStatus\", error_message FROM \
             backup_reports WHERE repo_id = $1 ORDER BY agent_id",
            repo_id,
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.agent_id, r.status, r.error_message))
        .collect()
    }

    /// The report of a run whose always-online agent was not there is settled
    /// as failed, with why: left `pending`, it read as a run still on its way,
    /// and was handed to the agent as a backup of its own when it reconnected.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_fails_the_report_of_an_always_online_agent_that_is_offline(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;

        fixture.run(&pool).await;

        assert_eq!(
            settled_reports(&pool, repo_id).await,
            vec![(
                agent_id,
                ReportStatus::Failed,
                Some(format!(
                    "not run: agent '{TICK_TEST_HOSTNAME}' was not connected when the run was due"
                )),
            )]
        );
    }

    /// For an agent that is not always online the miss is caught up when it
    /// reconnects, so its report is settled as skipped and says so.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_the_report_of_an_intermittent_agent_that_is_offline(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        mark_agent_intermittent(&pool, agent_id).await;

        fixture.run(&pool).await;

        assert_eq!(
            settled_reports(&pool, repo_id).await,
            vec![(
                agent_id,
                ReportStatus::Skipped,
                Some(format!(
                    "not run: agent '{TICK_TEST_HOSTNAME}' was not connected when the run was \
                     due; it is caught up once the agent reconnects"
                )),
            )]
        );
    }

    /// A target whose configuration cannot be assembled is never sent, so its
    /// report is settled as failed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_fails_the_report_of_a_target_whose_config_cannot_be_assembled(
        pool: sqlx::PgPool,
    ) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;
        // Not the key the passphrase was encrypted with.
        let wrong_key = [7u8; 32];

        tick(&TickDeps {
            encryption_key: &wrong_key,
            ..fixture.deps(&pool)
        })
        .await
        .unwrap();

        assert!(rx.try_recv().is_err(), "nothing is sent to the agent");
        assert_eq!(
            settled_reports(&pool, repo_id).await,
            vec![(
                agent_id,
                ReportStatus::Failed,
                Some(format!(
                    "not run: the configuration for agent '{TICK_TEST_HOSTNAME}' could not be \
                     assembled"
                )),
            )]
        );
    }

    /// A run that stops on a failed required target settles the reports of
    /// the targets it never reached as skipped, rather than leaving them
    /// `pending` until something else happens to settle them.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_stopped_run_skips_the_reports_of_the_targets_it_never_reached(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, agent1_id, agent2_id) =
            setup_due_sequential_schedule(&pool, &fixture.key).await;
        // The first target's agent is away; the second's is there.
        let mut rx2 = register_fake_agent(&fixture.registry, agent2_id).await;

        fixture.run(&pool).await;
        fixture
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert!(rx2.try_recv().is_err(), "the run stopped before agent 2");
        assert_eq!(
            settled_reports(&pool, repo_id).await,
            vec![
                (
                    agent1_id,
                    ReportStatus::Failed,
                    Some(
                        "not run: agent 'tick-test-agent-1' was not connected when the run was due"
                            .to_owned()
                    ),
                ),
                (
                    agent2_id,
                    ReportStatus::Skipped,
                    Some(STOPPED_REASON.to_owned()),
                ),
            ]
        );
    }

    /// A report that cannot be settled is logged, and the run carries on as
    /// it would have.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_report_that_cannot_be_settled_is_logged(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        // A pending report can still be recorded; settling it is refused.
        sqlx::query!(
            "ALTER TABLE backup_reports ADD CONSTRAINT test_keeps_reports_pending CHECK (status = \
             'pending') NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();

        let ((), logs) = crate::test_support::formatted_logs_while(fixture.run(&pool)).await;

        assert!(
            logs.contains("sequential: failed to settle the report of a target that was not run"),
            "{logs}"
        );
        assert_eq!(
            settled_reports(&pool, repo_id).await,
            vec![(agent_id, ReportStatus::Pending, None)]
        );
        let (consecutive_failures, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1, "the miss is still counted");
    }

    /// The single report [`settled_reports`] reads back for a tick-test target
    /// whose agent was not there, when no catch-up will run it.
    fn failed_as_not_connected(agent_id: i64) -> Vec<(i64, ReportStatus, Option<String>)> {
        vec![(
            agent_id,
            ReportStatus::Failed,
            Some(format!(
                "not run: agent '{TICK_TEST_HOSTNAME}' was not connected when the run was due"
            )),
        )]
    }

    /// An intermittent agent's miss whose catch-up cannot be recorded will
    /// not be made up for on reconnect, so its report is settled as failed,
    /// not as skipped "until the agent reconnects".
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_miss_whose_catch_up_cannot_be_recorded_fails_the_report(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        mark_agent_intermittent(&pool, agent_id).await;
        sqlx::query!(
            "ALTER TABLE schedule_targets ADD CONSTRAINT test_rejects_catch_ups CHECK \
             (catch_up_pending_for IS NULL) NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();
        // Subscribed to both, so a skip slipping through would show up here.
        let channel_id =
            webhook_channel(&pool, &["backup_skipped_agent_offline", "backup_failed"]).await;

        let ((), logs) = crate::test_support::formatted_logs_while(fixture.run(&pool)).await;

        assert!(
            logs.contains("sequential: failed to record a pending catch-up for this target"),
            "{logs}"
        );
        assert_eq!(
            settled_reports(&pool, repo_id).await,
            failed_as_not_connected(agent_id)
        );
        // The Activity Log and the notification tell the same story as the
        // report: nothing catches this run up, so it failed.
        assert_eq!(
            system_event_count(&pool, "backup_failed_agent_offline").await,
            1
        );
        assert_eq!(
            system_event_count(&pool, "backup_skipped_agent_offline").await,
            0
        );
        assert_eq!(fixture.outstanding_deliveries().await, 0);
        assert_eq!(
            delivered_event_types(&pool, channel_id).await,
            vec!["backup_failed".to_owned()]
        );
    }

    /// An agent that took the pre-run config but is gone by the time the run
    /// is sent was never handed the run: its report is settled as a miss, not
    /// left `pending` as if the run were on its way.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_gone_before_its_run_is_sent_fails_the_report(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        // Room for the config push only, so the run stays unsent until the
        // agent is gone.
        let (tx, rx) = mpsc::channel(1);
        fixture
            .registry
            .register(agent_id, tx.clone(), false, None, None)
            .await;

        let ((), logs) = crate::test_support::formatted_logs_while(async {
            tokio::join!(fixture.run(&pool), async {
                tokio::time::timeout(Duration::from_secs(30), async {
                    while tx.capacity() > 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the config was never pushed");
                drop(rx);
            });
        })
        .await;
        fixture
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert!(
            logs.contains("sequential: agent not connected, skipping target"),
            "{logs}"
        );
        assert!(
            !logs.contains("agent not connected for pre-run config push"),
            "the config push itself reached the agent: {logs}"
        );
        assert_eq!(
            settled_reports(&pool, repo_id).await,
            failed_as_not_connected(agent_id)
        );
    }

    /// A repository a schedule only writes to on a best-effort basis is not
    /// allowed to move the schedule's own failure bookkeeping: an offsite copy
    /// nobody promised must not push `next_run_at` back or count towards the
    /// auto-disable threshold.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_does_not_record_a_failure_for_a_best_effort_target(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, repo_id) = setup_due_schedule(&pool, &key).await;
        db::replace_schedule_repos(&pool, schedule_id, &[(repo_id, false)])
            .await
            .unwrap();

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture.run(&pool).await;
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the tick's background task must finish before asserting on its writes"
        );

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 0,
            "a best-effort target's failure is not the schedule's failure"
        );
        assert!(enabled);
        assert!(!auto_disabled);
    }

    /// The other half of the same rule: a required target failing in the same
    /// run still counts, and an earlier best-effort failure doesn't hide it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_records_a_failure_for_a_required_target_after_a_best_effort_one(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, repo_id) = setup_due_schedule(&pool, &key).await;
        let passphrase_enc = shared::crypto::encrypt_passphrase("test-pass", &key).unwrap();
        let offsite = db::insert_repo(
            &pool,
            &InsertRepoParams {
                name: "tick-repo-offsite",
                repo_path: "/backup/offsite",
                ssh_user: "borg",
                ssh_host: "offsite.local",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_enc,
                compression: "lz4",
                encryption: "none",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::replace_schedule_repos(&pool, schedule_id, &[(offsite.id, false), (repo_id, true)])
            .await
            .unwrap();

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture.run(&pool).await;
        // tick() returns as soon as the *first* target has been attempted, and
        // that one is best-effort here, so the required target's failure is
        // still being written when it does.
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the tick's background task must finish before asserting on its writes"
        );

        let (consecutive_failures, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
    }

    /// A run whose only target is written on a best-effort basis has had its
    /// turn even though that target failed: the schedule waits for its next
    /// occurrence instead of starting again on every tick. It reached no agent,
    /// so neither the last run nor the missed-backup streak changes.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_of_failed_best_effort_targets_uses_up_its_occurrence(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool); // no agent registered
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        record_failures(&pool, schedule_id, agent_id, 1).await;
        make_due(&pool, schedule_id).await;
        db::replace_schedule_repos(&pool, schedule_id, &[(repo_id, false)])
            .await
            .unwrap();

        fixture.run(&pool).await;
        assert!(due_now(&pool).await.is_empty(), "already moved on");
        fixture.run(&pool).await;
        fixture
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;

        assert_eq!(settled_reports(&pool, repo_id).await.len(), 1);
        let (consecutive_failures, enabled, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
        assert!(enabled);
        let (last_run, next_run) = run_times(&pool, schedule_id).await;
        assert_eq!(last_run, None);
        assert!(next_run.is_some());
    }

    /// A best-effort target that fails first leaves the schedule claimed until
    /// the run settles it: were the claim released before the next target was
    /// tried, a tick in between would start the same occurrence once more.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_best_effort_target_does_not_release_the_schedule(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool); // no agent registered
        let (repo_id, schedule_id, _) = setup_due_schedule(&pool, &fixture.key).await;
        let offsite =
            insert_tick_repo(&pool, &fixture.key, "offsite", "ssh-ed25519 AAAAOFFSITE").await;
        db::replace_schedule_repos(&pool, schedule_id, &[(offsite.id, false), (repo_id, true)])
            .await
            .unwrap();

        // Returns once the claim is released.
        fixture.run(&pool).await;

        let (consecutive_failures, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
        assert!(due_now(&pool).await.is_empty());
    }

    /// When the schedule last ran and when it runs next.
    async fn run_times(
        pool: &sqlx::PgPool,
        schedule_id: i64,
    ) -> (Option<Timestamp>, Option<Timestamp>) {
        let row = sqlx::query!(
            "SELECT last_run_at AS \"last_run_at: Timestamp\", next_run_at AS \"next_run_at: \
             Timestamp\" FROM schedules WHERE id = $1",
            schedule_id,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (row.last_run_at, row.next_run_at)
    }

    /// The tick-test schedule, due with a cron expression that no longer
    /// parses, and its agent connected. Hold on to the receiver.
    async fn due_with_an_unreadable_cron(
        pool: &sqlx::PgPool,
        fixture: &TickFixture,
    ) -> (i64, mpsc::Receiver<shared::protocol::ServerToAgent>) {
        let (_, schedule_id, agent_id) = setup_due_schedule(pool, &fixture.key).await;
        sqlx::query!(
            "UPDATE schedules SET cron_expression = 'not-a-valid-cron' WHERE id = $1",
            schedule_id,
        )
        .execute(pool)
        .await
        .unwrap();
        let (tx, rx) = mpsc::channel(8);
        fixture
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        (schedule_id, rx)
    }

    /// A schedule saved with an expression an older version accepted still has
    /// a next run. It starts once, and then not again: with nothing to work out
    /// the following run from, it would otherwise back up without a pause.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_with_an_unreadable_cron_stops_after_a_run(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (schedule_id, _rx) = due_with_an_unreadable_cron(&pool, &fixture).await;

        fixture.run(&pool).await;

        let (last_run, next_run) = run_times(&pool, schedule_id).await;
        assert!(last_run.is_some());
        assert_eq!(next_run, None);
        assert_eq!(system_event_count(&pool, "schedule_auto_disabled").await, 1);
    }

    /// Failing to say so in the Activity Log does not leave it due.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_stops_even_if_that_cannot_be_recorded(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (schedule_id, _rx) = due_with_an_unreadable_cron(&pool, &fixture).await;
        sqlx::query!(
            "ALTER TABLE system_events ADD CONSTRAINT test_rejects_events CHECK (false) NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();

        let ((), logs) = crate::test_support::formatted_logs_while(fixture.run(&pool)).await;

        assert!(
            logs.contains("sequential: failed to record that a schedule has no next run"),
            "{logs}"
        );
        assert_eq!(run_times(&pool, schedule_id).await.1, None);
    }

    /// A next run that cannot be written is logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_next_run_that_cannot_be_moved_on_is_logged(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (schedule_id, _rx) = due_with_an_unreadable_cron(&pool, &fixture).await;
        sqlx::query!(
            "ALTER TABLE schedules ADD CONSTRAINT test_rejects_runs CHECK (last_run_at IS NULL) \
             NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();

        let ((), logs) = crate::test_support::formatted_logs_while(fixture.run(&pool)).await;

        assert!(
            logs.contains("sequential: failed to move the schedule's next run on"),
            "{logs}"
        );
        assert_eq!(run_times(&pool, schedule_id).await.0, None);
    }

    /// A cron expression that can't be evaluated (here: syntactically invalid, but the
    /// same gap applies to one with no next occurrence or an ambiguous local time) must
    /// still count as a recorded failure with `next_run_at` pushed forward - not
    /// silently skipped. Otherwise `consecutive_failures` never increments and
    /// `next_run_at` never advances, so the schedule stays "due" and gets retried on
    /// every 30s tick forever, reproducing the exact unbounded-retry problem this whole
    /// mechanism exists to prevent, just triggered by a bad cron instead of an
    /// unreachable agent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_backs_off_and_records_failure_on_unevaluatable_cron(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;
        sqlx::query!(
            "UPDATE schedules SET cron_expression = $1 WHERE id = $2",
            "not-a-valid-cron",
            schedule_id,
        )
        .execute(&pool)
        .await
        .unwrap();

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture.run(&pool).await;

        let due = due_now(&pool).await;
        assert!(
            !due.iter().any(|s| s.schedule_id == schedule_id),
            "an unevaluatable cron must still back off next_run_at, not stay due for the next \
             tick forever"
        );

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 1,
            "the failure must still be recorded even though next_run_at couldn't be computed from \
             the cron itself"
        );
        assert!(enabled, "a single failure must not disable the schedule");
        assert!(!auto_disabled);
    }

    /// Runs the due schedule as a run that was triggered three hours ago and has
    /// been waiting since, with no agent to reach, and returns its new
    /// `next_run_at`. Its cron is edited from `at_trigger` to `edited` meanwhile.
    async fn next_run_after_a_late_failure(
        pool: &sqlx::PgPool,
        at_trigger: &str,
        edited: &str,
    ) -> Option<Timestamp> {
        let fixture = TickFixture::new(pool);
        let (_, schedule_id, _) = setup_due_schedule(pool, &fixture.key).await;
        sqlx::query!(
            "UPDATE schedules SET cron_expression = $1 WHERE id = $2",
            edited,
            schedule_id,
        )
        .execute(pool)
        .await
        .unwrap();
        let claim = fixture.in_flight.claim(schedule_id).unwrap();
        let (triggered_tx, _triggered_rx) = FirstAttempt::new(claim);

        // Boxed: the future is over the size clippy accepts.
        Box::pin(run_sequential_schedule(SequentialExecution {
            pool: pool.clone(),
            registry: fixture.registry.clone(),
            encryption_key: fixture.key,
            tunnel_manager: fixture.tunnel.clone(),
            completion_bus: fixture.bus.clone(),
            repo_lock: fixture.repo_lock.clone(),
            repo_op_tracker: fixture.repo_op_tracker.clone(),
            ui_broadcast: fixture.ui_broadcast.clone(),
            power_sessions: fixture.power_sessions.clone(),
            notification_service: fixture.notification_service.clone(),
            task_registry: fixture.task_registry.clone(),
            schedule_id,
            cron: at_trigger.to_owned(),
            targets: due_now(pool).await,
            on_failure: OnFailure::Stop,
            triggered_at: Timestamp::now()
                .checked_sub(shared::time::hours(3))
                .unwrap(),
            tz: jiff::tz::TimeZone::UTC,
            run_id: "late-failure-run".to_owned(),
            triggered_tx,
            task_guard: fixture.background_task_tracker.begin(),
        }))
        .await;

        assert_eq!(fixture.outstanding_deliveries().await, 0);
        let (consecutive_failures, _, _) = schedule_failure_state(pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
        db::get_schedule_by_id(pool, schedule_id)
            .await
            .unwrap()
            .next_run_at
    }

    /// An occurrence that passed while the run was still waiting must not be tried
    /// again the moment the run has failed.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_that_fails_late_backs_off_from_when_it_failed(pool: sqlx::PgPool) {
        let next = next_run_after_a_late_failure(&pool, "0 * * * *", "0 * * * *").await;

        assert!(next.is_some_and(|next| next > Timestamp::now()), "{next:?}");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_that_fails_late_keeps_a_cron_edited_meanwhile(pool: sqlx::PgPool) {
        let new_year = "0 0 1 1 *";
        let expected =
            calculate_next_run(new_year, Timestamp::now(), &jiff::tz::TimeZone::UTC).unwrap();

        let next = next_run_after_a_late_failure(&pool, "* * * * *", new_year).await;

        assert_eq!(next, Some(expected));
    }

    /// After `MAX_CONSECUTIVE_FAILURES` consecutive misses, the scheduler must give up
    /// and disable the schedule rather than retrying forever.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_auto_disables_schedule_after_max_consecutive_failures(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;

        let fixture = TickFixture::new(&pool); // no agent registered
        let mut ui_rx = fixture.ui_broadcast.subscribe();

        for attempt in 1..=MAX_CONSECUTIVE_FAILURES {
            // Simulate the missed run's cron occurrence having arrived again.
            make_due(&pool, schedule_id).await;

            fixture.run(&pool).await;

            let (consecutive_failures, enabled, auto_disabled) =
                schedule_failure_state(&pool, schedule_id).await;
            assert_eq!(consecutive_failures, attempt);
            if attempt < MAX_CONSECUTIVE_FAILURES {
                assert!(enabled, "must stay enabled before the threshold is reached");
                assert!(!auto_disabled);
            } else {
                assert!(!enabled, "must auto-disable once the threshold is reached");
                assert!(auto_disabled);
            }
        }

        let due = due_now(&pool).await;
        assert!(
            !due.iter().any(|s| s.schedule_id == schedule_id),
            "a disabled schedule must never be selected as due again"
        );

        // The auto-disable must not be invisible outside server logs.
        let events = db::get_system_events(
            &pool,
            10,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e.event_type, SystemEventType::ScheduleAutoDisabled)),
            "auto-disabling a schedule must record a ScheduleAutoDisabled system event"
        );

        // Nor invisible to a browser already looking at the schedules list: without a
        // broadcast, SchedulesView.vue (which only refetches on mount or on a
        // DataChanged message) would never show the new status until a manual reload.
        let mut saw_data_changed = false;
        while let Ok(msg) = ui_rx.try_recv() {
            if matches!(msg, ServerToUi::DataChanged) {
                saw_data_changed = true;
            }
        }
        assert!(
            saw_data_changed,
            "auto-disabling a schedule must broadcast DataChanged so it shows up live in the UI"
        );
    }

    /// Auto-disabling a schedule must not be visible only via a system event
    /// (which never leaves the Activity page) - a configured notification
    /// channel with a `schedule_auto_disabled` rule must actually be dispatched
    /// to, the same way a failed/warning backup already notifies.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_auto_disable_dispatches_a_schedule_auto_disabled_notification(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;

        let channel_id = webhook_channel(&pool, &["schedule_auto_disabled"]).await;

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture
            .miss_runs(&pool, schedule_id, MAX_CONSECUTIVE_FAILURES)
            .await;

        let outstanding = fixture.outstanding_deliveries().await;
        assert_eq!(
            outstanding, 0,
            "task_registry.shutdown must join the notification delivery task"
        );

        let delivery_event_types = delivered_event_types(&pool, channel_id).await;
        assert_eq!(
            delivery_event_types,
            vec!["schedule_auto_disabled".to_owned()],
            "auto-disabling the schedule must dispatch a schedule_auto_disabled notification"
        );
    }

    /// The tick that crosses `missed_backup_threshold` is both an individual miss and
    /// the miss that auto-disables the schedule - `backup_skipped_agent_offline` fires
    /// on every connectivity miss of an intermittent agent in `record_schedule_failure_once`,
    /// before the auto-disable check even runs, so a channel subscribed to both events
    /// must see `backup_skipped_agent_offline` on every tick *and* `schedule_auto_disabled`
    /// additionally on the final one, not one instead of the other.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_auto_disable_dispatches_both_notifications_on_the_final_miss(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        // The skip is what an agent marked as not always online produces; an
        // always-online one would report each miss as a failure instead.
        mark_agent_intermittent(&pool, agent_id).await;

        let channel_id = webhook_channel(
            &pool,
            &["backup_skipped_agent_offline", "schedule_auto_disabled"],
        )
        .await;

        let fixture = TickFixture::new(&pool); // no agent registered

        fixture
            .miss_runs(&pool, schedule_id, MAX_CONSECUTIVE_FAILURES)
            .await;

        let outstanding = fixture.outstanding_deliveries().await;
        assert_eq!(
            outstanding, 0,
            "task_registry.shutdown must join every notification delivery task"
        );

        let mut delivery_event_types = delivered_event_types(&pool, channel_id).await;
        delivery_event_types.sort();

        let mut expected: Vec<String> =
            vec!["backup_skipped_agent_offline".to_owned(); MAX_CONSECUTIVE_FAILURES as usize];
        expected.push("schedule_auto_disabled".to_owned());
        expected.sort();

        assert_eq!(
            delivery_event_types, expected,
            "every miss must dispatch backup_skipped_agent_offline, and the final miss must \
             additionally dispatch schedule_auto_disabled rather than replacing it"
        );
    }

    /// A schedule's own `missed_backup_threshold` - not the `MAX_CONSECUTIVE_FAILURES`
    /// default - must govern when the scheduler gives up and disables it. Below that
    /// custom threshold, misses must keep accumulating with the schedule still enabled
    /// (the "warning" zone the UI surfaces); at it, the schedule must be disabled, even
    /// though that count is well past the old hardcoded default of 3.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_honors_a_custom_missed_backup_threshold(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;
        let custom_threshold = MAX_CONSECUTIVE_FAILURES + 2;
        sqlx::query!(
            "UPDATE schedules SET missed_backup_threshold = $2 WHERE id = $1",
            schedule_id,
            custom_threshold,
        )
        .execute(&pool)
        .await
        .unwrap();

        let fixture = TickFixture::new(&pool); // no agent registered

        for attempt in 1..=custom_threshold {
            make_due(&pool, schedule_id).await;

            fixture.run(&pool).await;

            let (consecutive_failures, enabled, _) =
                schedule_failure_state(&pool, schedule_id).await;
            assert_eq!(consecutive_failures, attempt);
            if attempt <= MAX_CONSECUTIVE_FAILURES {
                assert!(
                    enabled,
                    "must stay enabled past the old hardcoded default of \
                     {MAX_CONSECUTIVE_FAILURES} misses, since this schedule's own threshold is \
                     higher"
                );
            }
            if attempt < custom_threshold {
                assert!(
                    enabled,
                    "must stay enabled before this schedule's own threshold is reached"
                );
            } else {
                assert!(
                    !enabled,
                    "must auto-disable once this schedule's own threshold is reached"
                );
            }
        }
    }

    /// A due schedule on the tick-test agent that has already missed one run,
    /// as a tick that could not reach its host leaves it. Returns
    /// `(repo_id, schedule_id, agent_id)`.
    async fn due_schedule_with_one_miss(pool: &sqlx::PgPool, key: &[u8; 32]) -> (i64, i64, i64) {
        let (repo_id, schedule_id, _) = setup_due_schedule(pool, key).await;
        let agent_id = db::get_agent_by_hostname(pool, TICK_TEST_HOSTNAME, None)
            .await
            .unwrap()
            .id;

        let next = Timestamp::now()
            .checked_add(shared::time::hours(1))
            .unwrap();
        record_failure(pool, schedule_id, agent_id, next, true).await;
        let (consecutive_failures, enabled, _) = schedule_failure_state(pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
        assert!(enabled, "a single failure must not disable the schedule");

        // Make the schedule due again for the recovering tick.
        make_due(pool, schedule_id).await;
        (repo_id, schedule_id, agent_id)
    }

    /// The "N missed" warning goes away when the backup starts, not only once
    /// it finishes: the first dispatch of a tick that reaches its host clears
    /// the streak while the backup is still running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_clears_the_missed_streak_as_soon_as_the_backup_starts(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = due_schedule_with_one_miss(&pool, &key).await;

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        fixture.run(&pool).await;

        // `tick` returns once the first target has been attempted; its backup
        // is still waiting on the completion that is published below.
        let reset_while_running = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if schedule_failure_state(&pool, schedule_id).await.0 == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            reset_while_running.is_ok(),
            "the streak must clear as soon as the backup is dispatched, before it completes"
        );

        while let Ok(message) = rx.try_recv() {
            drop(message);
        }
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the tick's background task must finish"
        );
    }

    /// A target dispatched early in a tick must not clear the streak ahead of a
    /// later target that then fails - here one whose agent is registered (so it
    /// reads as connected) but cannot be sent to. Resetting on the first
    /// dispatch would restart the streak at 1 on every tick, and the schedule
    /// could never reach its auto-disable threshold.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_later_failing_target_keeps_the_streak_climbing(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = due_schedule_with_one_miss(&pool, &key).await;
        let broken = db::insert_agent(&pool, "streak-broken-host", None, "hash", None, None)
            .await
            .unwrap();
        db::insert_schedule_targets(&pool, schedule_id, &[(broken.id, 1)])
            .await
            .unwrap();

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;
        // Connected as far as the fixture.registry can tell, but nothing is listening.
        drop(register_fake_agent(&fixture.registry, broken.id).await);

        fixture.run(&pool).await;

        // The healthy target is dispatched first; finish its backup so the
        // tick moves on to the one that fails.
        loop {
            match rx
                .recv()
                .await
                .expect("expected messages for the healthy target")
            {
                shared::protocol::ServerToAgent::RunBackupNow { .. } => break,
                other => drop(other),
            }
        }
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(10))
                .await,
            "the tick's background task must finish"
        );

        let (consecutive_failures, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 2,
            "the failing target must add to the streak it had, not restart it"
        );
    }

    /// `db::reset_schedule_consecutive_failures` (called from the post-loop `if
    /// !recorded_failure` arm in `run_sequential_schedule`, and at a run's first
    /// dispatch) is where `consecutive_failures` resets to 0, and is distinct from
    /// the reconnect/retarget paths that clear the *auto-disable* bookkeeping - it
    /// fires for the ordinary
    /// "agent recovers and a tick fully succeeds" case. A schedule that failed once
    /// and later recovers must start counting from zero again, not carry a stale
    /// failure count into whatever transient hiccup happens next.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_success_resets_consecutive_failures(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = due_schedule_with_one_miss(&pool, &key).await;

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;

        fixture.run(&pool).await;

        let trigger = loop {
            match rx.recv().await.expect("expected messages for the target") {
                shared::protocol::ServerToAgent::ConfigUpdate(_) => {}
                other => break other,
            }
        };
        assert!(
            matches!(
                trigger,
                shared::protocol::ServerToAgent::RunBackupNow { .. }
            ),
            "expected RunBackupNow, got: {trigger:?}"
        );
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the tick's background task must finish"
        );

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 0,
            "a fully successful tick must reset the failure count back to zero"
        );
        assert!(enabled);
        assert!(!auto_disabled);
    }

    /// A config-assembly failure (e.g. a corrupted encrypted passphrase) must still
    /// count toward the failure threshold and auto-disable the schedule, but - unlike
    /// an unreachable-agent failure - must never be recorded as
    /// `auto_disabled_agent_unreachable`: the agent reconnecting over the websocket
    /// says nothing about whether the underlying data problem was fixed, so an
    /// unrelated reconnect must not silently re-enable a schedule that's still broken.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_auto_disables_but_does_not_mark_unreachable_on_config_error(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;

        // A different encryption key than the one the passphrase was encrypted with
        // makes config assembly fail deterministically every tick - simulating a
        // corrupted encrypted passphrase without touching the DB directly.
        let wrong_key = [7u8; 32];
        let fixture = TickFixture::new(&pool);

        for attempt in 1..=MAX_CONSECUTIVE_FAILURES {
            make_due(&pool, schedule_id).await;

            tick(&TickDeps {
                encryption_key: &wrong_key,
                ..fixture.deps(&pool)
            })
            .await
            .unwrap();

            let (consecutive_failures, enabled, auto_disabled) =
                schedule_failure_state(&pool, schedule_id).await;
            assert_eq!(consecutive_failures, attempt);
            assert!(
                !auto_disabled,
                "a config-assembly failure must never set auto_disabled_agent_unreachable"
            );
            if attempt < MAX_CONSECUTIVE_FAILURES {
                assert!(enabled, "must stay enabled before the threshold is reached");
            } else {
                assert!(
                    !enabled,
                    "must still auto-disable once the threshold is reached"
                );
            }
        }

        // The agent "reconnecting" must not resurrect a schedule that's disabled for a
        // data/config reason, since nothing about the broken config actually changed.
        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(reenabled, Vec::<i64>::new());
        let (_, still_enabled, _) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !still_enabled,
            "must remain disabled until a human fixes it"
        );
    }

    /// A target whose agent has no borg 2 for its repository is reported as
    /// failed with the reason, and nothing is sent to the agent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_target_whose_agent_has_no_borg_2_fails_with_the_reason(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        crate::test_support::make_borg_2(&pool, repo_id).await;
        let fixture = TickFixture::new(&pool);
        let (tx, mut sent) = tokio::sync::mpsc::channel(8);
        fixture
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        let missing = shared::borg::BorgStatus::Missing {
            binary: "borg2".to_owned(),
        };
        fixture.registry.set_borg_2(agent_id, missing).await;

        tick(&TickDeps {
            encryption_key: &key,
            ..fixture.deps(&pool)
        })
        .await
        .unwrap();

        let reason = sqlx::query_scalar!(
            "SELECT error_message FROM backup_reports WHERE schedule_id = $1 AND status = 'failed'",
            schedule_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        .unwrap();
        assert!(reason.contains("needs borg 2"), "{reason}");
        assert!(sent.try_recv().is_err());
    }

    /// A streak that ends on a config-error failure must never be marked
    /// `auto_disabled_agent_unreachable`, even if earlier failures in that same
    /// streak were connectivity failures - an unrelated agent reconnect must not
    /// re-enable it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn record_schedule_failure_only_marks_unreachable_on_the_disabling_call(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

        // Two connectivity failures, then a config-error failure that crosses the
        // threshold and actually disables the schedule.
        record_failures(&pool, schedule_id, agent_id, MAX_CONSECUTIVE_FAILURES - 1).await;
        let outcome = record_failure(&pool, schedule_id, agent_id, next, false).await;
        assert!(outcome.auto_disabled);

        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(!enabled, "must be disabled once the threshold is crossed");
        assert!(
            !auto_disabled,
            "the disabling call was a config error, so the streak must not be marked \
             agent-unreachable just because earlier failures in it were"
        );

        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(
            reenabled,
            Vec::<i64>::new(),
            "an unrelated reconnect must not clear a streak that ended on a config error"
        );
    }

    /// `ScheduleFailureOutcome::auto_disabled` must reflect whether *this specific
    /// call* crossed the auto-disable threshold, not just whether the schedule ends
    /// up `enabled = false` - those can disagree if a concurrent write (e.g. a human
    /// PUT disabling the schedule for an unrelated reason) races an in-flight
    /// failure recording. Simulated here without an actual second connection racing:
    /// after the schedule was already disabled and had its failure count reset by
    /// something else, a single new failure lands - it must not be reported as the
    /// call that disabled the schedule, or the caller would log a misleading
    /// "auto-disabled after repeated failures" message and insert a
    /// `ScheduleAutoDisabled` system event that misattributes the real cause.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn record_schedule_failure_does_not_report_auto_disabled_for_an_unrelated_prior_disable(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

        // Simulates a concurrent human/quota disable landing between this schedule
        // being selected as due and an in-flight failure write reaching the DB:
        // enabled=false and consecutive_failures reset to 0, same as
        // set_schedule_enabled/update_schedule leave it.
        sqlx::query!(
            "UPDATE schedules SET enabled = false, consecutive_failures = 0 WHERE id = $1",
            schedule_id,
        )
        .execute(&pool)
        .await
        .unwrap();

        let outcome = record_failure(&pool, schedule_id, agent_id, next, true).await;
        assert_eq!(outcome.consecutive_failures, 1);
        assert!(
            !outcome.auto_disabled,
            "one failure after an unrelated disable must not be reported as the call that \
             auto-disabled the schedule"
        );
    }

    /// A streak that contains even one config-error failure must never be marked
    /// `auto_disabled_agent_unreachable`, even when the specific failure that crosses
    /// the threshold is itself a connectivity failure - the mid-streak data problem
    /// was never confirmed fixed, so an unrelated agent reconnect must not silently
    /// re-enable the schedule.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn record_schedule_failure_requires_the_whole_streak_to_be_pure_connectivity(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

        // Connectivity failure, then a config-error failure, then a connectivity
        // failure again that crosses the threshold and disables the schedule.
        record_failure(&pool, schedule_id, agent_id, next, true).await;
        record_failure(&pool, schedule_id, agent_id, next, false).await;
        let outcome = record_failure(&pool, schedule_id, agent_id, next, true).await;
        assert!(outcome.auto_disabled);
        assert!(
            !outcome.auto_disabled_agent_unreachable,
            "the returned outcome must reflect what was actually persisted (impure streak), not \
             this call's own agent_unreachable=true argument - callers deriving a disable reason \
             from this field must not report \"agent unreachable\" here"
        );

        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(!enabled, "must be disabled once the threshold is crossed");
        assert!(
            !auto_disabled,
            "the streak contained a config error, so it must not be marked agent-unreachable even \
             though the disabling call itself was a connectivity failure"
        );

        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(
            reenabled,
            Vec::<i64>::new(),
            "an unrelated reconnect must not clear a streak that contained a config error"
        );
    }

    /// The persisted `ScheduleAutoDisabled` system event's message must describe the
    /// reason actually recorded in the database (`auto_disabled_agent_unreachable`),
    /// not just whether the specific tick that crossed the threshold happened to be a
    /// connectivity failure. A config-error failure earlier in the same streak marks
    /// it impure, so even though the disabling tick here is a connectivity failure,
    /// the schedule ends up `auto_disabled_agent_unreachable = false` - the event text
    /// must say so ("a local or configuration problem"), not "stayed unreachable",
    /// since a reconnect will never auto-heal this schedule and an operator reading
    /// the event needs to know that.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn auto_disable_event_reason_reflects_persisted_state_not_the_disabling_ticks_own_kind(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, _) = setup_due_schedule(&pool, &key).await;
        let wrong_key = [7u8; 32];
        // No agent registered - every tick is a connectivity failure once the key is
        // correct again.
        let fixture = TickFixture::new(&pool);

        // Tick 1: config error (wrong key) - marks the streak impure.
        make_due(&pool, schedule_id).await;
        tick(&TickDeps {
            encryption_key: &wrong_key,
            ..fixture.deps(&pool)
        })
        .await
        .unwrap();

        // Ticks 2 and 3: connectivity failures (correct key, no agent connected) -
        // tick 3 crosses MAX_CONSECUTIVE_FAILURES and disables the schedule.
        for _ in 2..=MAX_CONSECUTIVE_FAILURES {
            make_due(&pool, schedule_id).await;
            fixture.run(&pool).await;
        }

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, MAX_CONSECUTIVE_FAILURES);
        assert!(!enabled, "must be disabled once the threshold is crossed");
        assert!(
            !auto_disabled,
            "the streak contained a config error, so it must not be marked agent-unreachable"
        );

        let events = db::get_system_events(
            &pool,
            10,
            AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .unwrap();
        let event = events
            .iter()
            .find(|e| matches!(e.event_type, SystemEventType::ScheduleAutoDisabled))
            .expect("a ScheduleAutoDisabled system event was recorded");
        assert!(
            event.message.contains("a local or configuration problem"),
            "event message must reflect the persisted (impure) reason: {}",
            event.message
        );
        assert!(
            !event.message.contains("stayed unreachable"),
            "event message must not claim the agent was unreachable when \
             auto_disabled_agent_unreachable ended up false: {}",
            event.message
        );
    }

    /// Retargeting an auto-disabled schedule away from the agent that caused the
    /// disable must clear the stale auto-disable bookkeeping - otherwise the old
    /// agent, no longer even a target, would incorrectly re-enable this schedule if
    /// it ever reconnects again, and the schedule would have no legitimate path back
    /// to enabled through the normal failure/reconnect cycle.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retargeting_clears_auto_disable_bookkeeping_for_the_dropped_agent(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, old_agent_id) = setup_due_schedule(&pool, &key).await;
        let new_agent =
            db::insert_agent(&pool, "retarget-test-new-agent", None, "hash", None, None)
                .await
                .unwrap();

        record_failures(&pool, schedule_id, old_agent_id, MAX_CONSECUTIVE_FAILURES).await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !enabled && auto_disabled,
            "setup must have auto-disabled it"
        );

        // Retarget the schedule away from the broken agent, the realistic remediation.
        retarget(&pool, schedule_id, &[old_agent_id], new_agent.id).await;

        let (consecutive_failures, still_enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(!still_enabled, "retargeting alone must not re-enable it");
        assert!(
            !auto_disabled,
            "the stale bookkeeping pointing at the dropped agent must be cleared"
        );
        assert_eq!(consecutive_failures, 0);

        // The old (now-unrelated) agent reconnecting must never re-enable this
        // schedule again - it isn't even a target of it anymore.
        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, old_agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(reenabled, Vec::<i64>::new());
    }

    /// Retargeting away from an agent a schedule is *partway* through a connectivity
    /// failure streak against - before it fully auto-disables - must reset the
    /// carried-over failure count too, not just once the schedule is already
    /// disabled. Otherwise a single failure from a brand new agent that has never
    /// failed could immediately cross the threshold on top of the stale count,
    /// wrongly auto-disabling the schedule and blaming the new agent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retargeting_before_full_disable_resets_partial_connectivity_failures(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, old_agent_id) = setup_due_schedule(&pool, &key).await;
        let new_agent = db::insert_agent(
            &pool,
            "retarget-partial-new-agent",
            None,
            "hash",
            None,
            None,
        )
        .await
        .unwrap();

        // One failure short of the threshold - still enabled, not yet auto-disabled.
        record_failures(
            &pool,
            schedule_id,
            old_agent_id,
            MAX_CONSECUTIVE_FAILURES - 1,
        )
        .await;
        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, MAX_CONSECUTIVE_FAILURES - 1);
        assert!(enabled && !auto_disabled, "must not be disabled yet");

        retarget(&pool, schedule_id, &[old_agent_id], new_agent.id).await;

        let (consecutive_failures, enabled, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 0,
            "the stale failure count against the dropped agent must not carry over to the new one"
        );
        assert!(enabled);
    }

    /// The opposite of the above: retargeting must never silently clear a failure
    /// streak that contains a local/config error, even partway through it - that
    /// state is documented as requiring a human to fix the actual cause and
    /// re-enable the schedule themselves, so an unrelated retarget must not give it
    /// a free pass.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retargeting_does_not_clear_a_config_error_failure_streak(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, old_agent_id) = setup_due_schedule(&pool, &key).await;
        let new_agent =
            db::insert_agent(&pool, "retarget-config-new-agent", None, "hash", None, None)
                .await
                .unwrap();
        let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

        // A config/data failure taints the streak's purity, one short of the threshold.
        record_failure(&pool, schedule_id, old_agent_id, next, false).await;
        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 1);
        assert!(enabled && !auto_disabled);

        retarget(&pool, schedule_id, &[old_agent_id], new_agent.id).await;

        let (consecutive_failures, enabled, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(
            consecutive_failures, 1,
            "a config-error-tainted streak must survive an unrelated retarget"
        );
        assert!(enabled);
    }

    /// For a multi-target schedule, editing the target list must not forgive a
    /// still-targeted, still-broken agent just because an unrelated sibling target
    /// was dropped in the same edit - only dropping the agent actually recorded as
    /// the cause (`auto_disabled_by_agent_id`) may reset the bookkeeping.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retargeting_a_multi_target_schedule_does_not_reset_if_causing_agent_still_targeted(
        pool: sqlx::PgPool,
    ) {
        let (schedule_id, causing_agent_id, sibling_agent_id) =
            auto_disabled_by_the_first_of_two_targets(&pool, "multi-drop-sibling").await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(!enabled && auto_disabled, "setup must auto-disable it");

        // Drop only the unrelated sibling; the causing agent stays a target.
        retarget(
            &pool,
            schedule_id,
            &[causing_agent_id, sibling_agent_id],
            causing_agent_id,
        )
        .await;

        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !enabled && auto_disabled,
            "dropping an unrelated sibling must not clear bookkeeping the causing agent is still \
             responsible for"
        );
        assert_eq!(consecutive_failures, MAX_CONSECUTIVE_FAILURES);
    }

    /// The inverse of the above: dropping the agent actually recorded as the cause of
    /// an auto-disable must clear the bookkeeping, even if an unrelated sibling target
    /// stays on the schedule.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retargeting_a_multi_target_schedule_resets_when_the_causing_agent_is_dropped(
        pool: sqlx::PgPool,
    ) {
        let (schedule_id, causing_agent_id, sibling_agent_id) =
            auto_disabled_by_the_first_of_two_targets(&pool, "multi-drop-causing").await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(!enabled && auto_disabled, "setup must auto-disable it");

        // Drop the causing agent; the unrelated sibling stays a target.
        retarget(
            &pool,
            schedule_id,
            &[causing_agent_id, sibling_agent_id],
            sibling_agent_id,
        )
        .await;

        let (consecutive_failures, still_enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !still_enabled,
            "dropping the causing agent alone must not re-enable the schedule"
        );
        assert!(
            !auto_disabled,
            "dropping the causing agent must clear the stale bookkeeping"
        );
        assert_eq!(consecutive_failures, 0);
    }

    /// A schedule the scheduler auto-disabled after repeated unreachable-agent
    /// failures must come back on its own once the agent reconnects - never stay off
    /// until a human notices, and never touch a schedule disabled for another reason.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reconnect_reenables_only_auto_disabled_schedules(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, auto_disabled_schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;

        record_failures(
            &pool,
            auto_disabled_schedule_id,
            agent_id,
            MAX_CONSECUTIVE_FAILURES,
        )
        .await;
        let (_, enabled, auto_disabled) =
            schedule_failure_state(&pool, auto_disabled_schedule_id).await;
        assert!(!enabled && auto_disabled, "setup must have disabled it");

        // A schedule disabled for an unrelated reason (e.g. a human, or quota
        // enforcement) targeting the same agent must be left untouched.
        let human_disabled_schedule_id = db::insert_schedule(
            &pool,
            db::get_schedule_by_id(&pool, auto_disabled_schedule_id)
                .await
                .unwrap()
                .repo_id
                .unwrap(),
            &ScheduleParams {
                enabled: false,
                keep_yearly: 0,
                ..ScheduleParams::for_test("human-disabled-sched", "0 3 * * *")
            },
            None,
        )
        .await
        .unwrap()
        .id;
        db::insert_schedule_targets(&pool, human_disabled_schedule_id, &[(agent_id, 0)])
            .await
            .unwrap();

        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();

        assert_eq!(reenabled, vec![auto_disabled_schedule_id]);
        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, auto_disabled_schedule_id).await;
        assert_eq!(consecutive_failures, 0);
        assert!(enabled);
        assert!(!auto_disabled);
        let (_, human_still_disabled, _) =
            schedule_failure_state(&pool, human_disabled_schedule_id).await;
        assert!(
            !human_still_disabled,
            "a schedule disabled for another reason must not be re-enabled"
        );
    }

    /// A schedule the scheduler auto-disabled must not be silently re-enabled on
    /// reconnect once something else has since taken over its `enabled` state -
    /// `set_schedule_enabled` must clear `auto_disabled_agent_unreachable`, or a
    /// later disable-for-another-reason (e.g. a human re-enables it, then quota
    /// enforcement disables it again) would look indistinguishable from the
    /// original auto-disable to the reconnect handler.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn set_schedule_enabled_clears_stale_auto_disabled_flag(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;

        record_failures(&pool, schedule_id, agent_id, MAX_CONSECUTIVE_FAILURES).await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !enabled && auto_disabled,
            "setup must have auto-disabled it"
        );

        // A human re-enables it, then something else (e.g. quota enforcement)
        // disables it again for an unrelated reason.
        db::set_schedule_enabled(&pool, schedule_id, true)
            .await
            .unwrap();
        db::set_schedule_enabled(&pool, schedule_id, false)
            .await
            .unwrap();

        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(!enabled);
        assert!(
            !auto_disabled,
            "a direct enabled write must clear the stale auto-disabled flag"
        );

        // Reconnect must not silently lift this unrelated disable.
        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(reenabled, Vec::<i64>::new());
        let (_, still_enabled, _) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !still_enabled,
            "schedule must stay disabled after reconnect"
        );
    }

    /// The end of a scheduled run takes down only its own backup: another agent
    /// that is backing up into the same repository stays shown.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_end_of_a_scheduled_run_leaves_another_agents_backup_shown(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &fixture.key).await;
        let (tx, _rx) = mpsc::channel(32);
        fixture
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        fixture.run(&pool).await;
        assert!(fixture.repo_op_tracker.agent_is_busy(agent_id).await);
        fixture
            .repo_op_tracker
            .start_agent_backup(repo_id, agent_id.saturating_add(1), "other-host".to_owned())
            .await;

        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });
        fixture
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;

        let shown = fixture.repo_op_tracker.get(repo_id).await;
        assert_eq!(shown.map(|op| op.actor).as_deref(), Some("other-host"));
        assert!(!fixture.repo_op_tracker.agent_is_busy(agent_id).await);
    }

    /// A schedule can have one target that's permanently unreachable and another
    /// that's always reachable. With `on_failure: Continue`, every tick processes
    /// both: the failing target's failure must keep counting toward auto-disable
    /// even though the other target succeeds in the very same tick and every tick
    /// after it - a schedule-wide reset triggered by the succeeding target must not
    /// erase the other target's failure count, or the unreachable target would
    /// retry forever exactly like the bug this feature fixes, just masked by its
    /// sibling target's success.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_disables_for_unreachable_target_despite_sibling_target_succeeding(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let unreachable_agent =
            db::insert_agent(&pool, "continue-test-unreachable", None, "hash", None, None)
                .await
                .unwrap();
        let reachable_agent =
            db::insert_agent(&pool, "continue-test-reachable", None, "hash", None, None)
                .await
                .unwrap();
        let repo =
            insert_tick_repo(&pool, &key, "continue-test", "ssh-ed25519 AAAACONTINUETEST").await;
        let schedule_id = insert_tick_schedule(
            &pool,
            repo.id,
            "continue-test-sched",
            shared::types::OnFailure::Continue,
            &[(unreachable_agent.id, 0), (reachable_agent.id, 1)],
        )
        .await;

        let fixture = TickFixture::new(&pool);
        let (tx, mut rx) = mpsc::channel(32);
        fixture
            .registry
            .register(reachable_agent.id, tx, false, None, None)
            .await;

        for attempt in 1..=MAX_CONSECUTIVE_FAILURES {
            make_due(&pool, schedule_id).await;

            fixture.run(&pool).await;

            // tick() only waits for the first target (the unreachable one, which is
            // what lets the assertions below run right after it returns) - the
            // reachable target's own trigger/completion runs in the background. Drive
            // it to completion and wait for the whole tick's background task to go
            // idle before the next iteration; otherwise its lingering
            // mark_schedule_triggered_once/await_target_completion call can straggle
            // into the next iteration and race this test's own forced next_run_at,
            // which is what made this test flake in CI.
            let trigger = loop {
                match rx
                    .recv()
                    .await
                    .expect("expected messages for the reachable target")
                {
                    shared::protocol::ServerToAgent::ConfigUpdate(_) => {}
                    other => break other,
                }
            };
            assert!(
                matches!(
                    trigger,
                    shared::protocol::ServerToAgent::RunBackupNow { .. }
                ),
                "expected RunBackupNow for the reachable target, got: {trigger:?}"
            );
            fixture.bus.publish(completion_bus::OperationOutcome {
                agent_id: reachable_agent.id,
                repo_id: repo.id,
                kind: shared::types::ScheduleType::Backup,
                run_id: None,
                success: true,
            });
            assert!(
                fixture
                    .background_task_tracker
                    .wait_until_idle(std::time::Duration::from_secs(5))
                    .await,
                "the tick's background task must finish before the next iteration"
            );

            let (consecutive_failures, enabled, auto_disabled) =
                schedule_failure_state(&pool, schedule_id).await;
            assert_eq!(
                consecutive_failures, attempt,
                "the reachable target succeeding must not reset the unreachable target's failure \
                 count"
            );
            if attempt < MAX_CONSECUTIVE_FAILURES {
                assert!(enabled);
                assert!(!auto_disabled);
            } else {
                assert!(!enabled, "must auto-disable once the threshold is reached");
                assert!(auto_disabled);
            }
        }
    }

    /// A multi-target schedule auto-disabled because of one specific unreachable
    /// target must not be re-enabled just because a *different* target of the same
    /// schedule reconnects - only the target whose failures actually caused the
    /// disable should bring it back. Without this, a schedule with one permanently-
    /// broken target and one merely-flaky-but-fine target would have its failure
    /// count reset every time the flaky target's routine reconnects happened, and
    /// the broken target would never actually reach the auto-disable threshold for
    /// good.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reconnect_only_reenables_for_the_agent_that_caused_the_disable(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let broken_agent =
            db::insert_agent(&pool, "scoped-reconnect-broken", None, "hash", None, None)
                .await
                .unwrap();
        let flaky_agent =
            db::insert_agent(&pool, "scoped-reconnect-flaky", None, "hash", None, None)
                .await
                .unwrap();
        let repo = insert_tick_repo(
            &pool,
            &key,
            "scoped-reconnect",
            "ssh-ed25519 AAAASCOPEDTEST",
        )
        .await;
        let schedule_id = insert_tick_schedule(
            &pool,
            repo.id,
            "scoped-reconnect-sched",
            shared::types::OnFailure::Continue,
            &[(broken_agent.id, 0), (flaky_agent.id, 1)],
        )
        .await;

        record_failures(
            &pool,
            schedule_id,
            broken_agent.id,
            MAX_CONSECUTIVE_FAILURES,
        )
        .await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !enabled && auto_disabled,
            "setup must have auto-disabled it"
        );

        let reenabled_by_flaky = db::reenable_system_disabled_schedules_for_agent(
            &pool,
            flaky_agent.id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        assert_eq!(
            reenabled_by_flaky,
            Vec::<i64>::new(),
            "a different target of the schedule reconnecting must not re-enable it"
        );
        let (consecutive_failures, still_enabled, still_auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(!still_enabled);
        assert!(still_auto_disabled);
        assert_eq!(consecutive_failures, MAX_CONSECUTIVE_FAILURES);

        let reenabled_by_broken = db::reenable_system_disabled_schedules_for_agent(
            &pool,
            broken_agent.id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        assert_eq!(reenabled_by_broken, vec![schedule_id]);
        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(consecutive_failures, 0);
        assert!(enabled);
        assert!(!auto_disabled);
    }

    /// `update_schedule` backs the general edit-schedule form, which resubmits
    /// `enabled` unchanged on every save of any other field. It must preserve the
    /// auto-disable bookkeeping when `enabled` doesn't actually change, or an
    /// unrelated edit (e.g. a retention tweak) made while the agent is still offline
    /// would permanently strand the schedule - the reconnect handler matches on
    /// `auto_disabled_by_agent_id`, which this same edit would otherwise have wiped.
    /// An edit that *does* toggle `enabled` must still clear it, exactly like
    /// `set_schedule_enabled`.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn update_schedule_preserves_auto_disabled_state_unless_enabled_changes(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;

        let unrelated_edit_params = |enabled: bool| ScheduleParams {
            enabled,
            keep_yearly: 0,
            ..ScheduleParams::for_test("tick-sched-renamed", "0 3 * * *")
        };

        record_failures(&pool, schedule_id, agent_id, MAX_CONSECUTIVE_FAILURES).await;
        let (_, enabled, auto_disabled) = schedule_failure_state(&pool, schedule_id).await;
        assert!(
            !enabled && auto_disabled,
            "setup must have auto-disabled it"
        );

        // Edit an unrelated field, resubmitting the current (disabled) `enabled`
        // value unchanged.
        db::update_schedule(&pool, schedule_id, &unrelated_edit_params(false))
            .await
            .unwrap();
        let (consecutive_failures, still_enabled, still_auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(!still_enabled);
        assert!(
            still_auto_disabled,
            "an unrelated edit that leaves `enabled` unchanged must not clear the auto-disabled \
             flag"
        );
        assert_eq!(consecutive_failures, MAX_CONSECUTIVE_FAILURES);

        // Reconnect must still be able to re-enable it after that unrelated edit.
        let reenabled =
            db::reenable_system_disabled_schedules_for_agent(&pool, agent_id, Timestamp::now())
                .await
                .unwrap();
        assert_eq!(reenabled, vec![schedule_id]);

        // Auto-disable it again, then this time actually flip `enabled` through the
        // same edit form - a real transition must still clear the bookkeeping.
        record_failures(&pool, schedule_id, agent_id, MAX_CONSECUTIVE_FAILURES).await;
        db::update_schedule(&pool, schedule_id, &unrelated_edit_params(true))
            .await
            .unwrap();
        let (consecutive_failures, enabled, auto_disabled) =
            schedule_failure_state(&pool, schedule_id).await;
        assert!(enabled);
        assert!(
            !auto_disabled,
            "an edit that actually toggles `enabled` must still clear the flag"
        );
        assert_eq!(consecutive_failures, 0);
    }

    /// Like `setup_due_schedule`, but with two targets so `tick()` dispatches
    /// through `run_sequential_schedule` for more than a single agent.
    async fn setup_due_sequential_schedule(pool: &sqlx::PgPool, key: &[u8; 32]) -> (i64, i64, i64) {
        let agent1 = db::insert_agent(pool, "tick-test-agent-1", None, "hash", None, None)
            .await
            .unwrap();
        let agent2 = db::insert_agent(pool, "tick-test-agent-2", None, "hash", None, None)
            .await
            .unwrap();
        let repo = insert_tick_repo(pool, key, "tick-sequential", "ssh-ed25519 AAAATICKTEST").await;
        let schedule_id = insert_tick_schedule(
            pool,
            repo.id,
            "tick-sequential-sched",
            shared::types::OnFailure::Stop,
            &[(agent1.id, 0), (agent2.id, 1)],
        )
        .await;
        make_due(pool, schedule_id).await;
        (repo.id, agent1.id, agent2.id)
    }

    /// Regression test for the untracked `tokio::spawn(run_sequential_schedule)` in
    /// `tick()`: without a `background_task_tracker` guard claimed before the spawn,
    /// whether `await_target_completion` finishes before e2e teardown polls
    /// `background_ops_in_flight` is a scheduling race - which is what produced the
    /// non-deterministic coverage on this function described in #366/#378.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_tracks_sequential_schedule_via_background_task_tracker(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, agent1_id, agent2_id) = setup_due_sequential_schedule(&pool, &key).await;

        let fixture = TickFixture::new(&pool);
        let (tx1, mut rx1) = mpsc::channel(32);
        fixture
            .registry
            .register(agent1_id, tx1, false, None, None)
            .await;
        let (tx2, mut rx2) = mpsc::channel(32);
        fixture
            .registry
            .register(agent2_id, tx2, false, None, None)
            .await;

        fixture.run(&pool).await;

        assert!(
            fixture.background_task_tracker.any_active(),
            "the spawned sequential-schedule task must be tracked immediately after tick() \
             returns, not only once it gets its first poll"
        );

        // Each target gets a ConfigUpdate before its trigger message; skip past it to
        // the actual RunBackupNow so the first target can be reported complete.
        let first_trigger = loop {
            match rx1
                .recv()
                .await
                .expect("expected messages for first target")
            {
                shared::protocol::ServerToAgent::ConfigUpdate(_) => {}
                other => break other,
            }
        };
        assert!(
            matches!(
                first_trigger,
                shared::protocol::ServerToAgent::RunBackupNow { .. }
            ),
            "expected RunBackupNow for the first target, got: {first_trigger:?}"
        );
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id: agent1_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });

        let second_trigger = loop {
            match rx2
                .recv()
                .await
                .expect("expected messages for second target")
            {
                shared::protocol::ServerToAgent::ConfigUpdate(_) => {}
                other => break other,
            }
        };
        assert!(
            matches!(
                second_trigger,
                shared::protocol::ServerToAgent::RunBackupNow { .. }
            ),
            "expected RunBackupNow for the second target, got: {second_trigger:?}"
        );
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id: agent2_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });

        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "background_task_tracker must go idle once both targets have completed"
        );
    }

    /// Runs a due schedule with two required targets whose first one reports
    /// that its backup failed. Returns the fixture, the repository, and the
    /// second target's agent with what it is sent.
    async fn run_whose_first_target_reports_failure(
        pool: &sqlx::PgPool,
        on_failure: shared::types::OnFailure,
    ) -> (
        TickFixture,
        i64,
        i64,
        mpsc::Receiver<shared::protocol::ServerToAgent>,
    ) {
        let fixture = TickFixture::new(pool);
        let first_id = db::insert_agent(pool, "reported-first", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let second_id = db::insert_agent(pool, "reported-second", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let repo = insert_tick_repo(
            pool,
            &fixture.key,
            "reported-failure",
            "ssh-ed25519 AAAAREPORTEDFAILURETEST",
        )
        .await;
        let schedule_id = insert_tick_schedule(
            pool,
            repo.id,
            "reported-failure-sched",
            on_failure,
            &[(first_id, 0), (second_id, 1)],
        )
        .await;
        make_due(pool, schedule_id).await;
        let mut first_rx = register_fake_agent(&fixture.registry, first_id).await;
        let second_rx = register_fake_agent(&fixture.registry, second_id).await;

        fixture.run(pool).await;
        assert!(matches!(
            trigger_after_config(&mut first_rx).await,
            shared::protocol::ServerToAgent::RunBackupNow { .. }
        ));
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id: first_id,
            repo_id: repo.id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: false,
        });
        (fixture, repo.id, second_id, second_rx)
    }

    /// With `on_failure = stop`, a required target that reports a failed backup
    /// ends the run: the next target is never told to start.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_failure_stops_the_remaining_targets(pool: sqlx::PgPool) {
        let (fixture, _, _, mut second_rx) =
            run_whose_first_target_reports_failure(&pool, shared::types::OnFailure::Stop).await;

        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the run must end without waiting for the second target"
        );
        assert!(
            second_rx.try_recv().is_err(),
            "the second target must not be sent anything"
        );
    }

    /// With `on_failure = continue`, the same report leaves the rest of the run
    /// alone: the next target still gets its backup.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_failure_leaves_the_rest_of_a_continuing_run_alone(pool: sqlx::PgPool) {
        let (fixture, repo_id, second_id, mut second_rx) =
            run_whose_first_target_reports_failure(&pool, shared::types::OnFailure::Continue).await;

        assert!(matches!(
            trigger_after_config(&mut second_rx).await,
            shared::protocol::ServerToAgent::RunBackupNow { .. }
        ));
        fixture.bus.publish(completion_bus::OperationOutcome {
            agent_id: second_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: None,
            success: true,
        });
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await,
            "the run must finish once the second target has"
        );
    }

    /// A due backup schedule on its own repository and agent, named `stem`,
    /// with that agent connected to `fixture`. Returns `(schedule_id, repo_id,
    /// agent_id, what the agent is sent)`.
    async fn due_schedule_with_connected_agent(
        pool: &sqlx::PgPool,
        fixture: &TickFixture,
        stem: &str,
    ) -> (
        i64,
        i64,
        i64,
        mpsc::Receiver<shared::protocol::ServerToAgent>,
    ) {
        let agent = db::insert_agent(pool, &format!("{stem}-agent"), None, "hash", None, None)
            .await
            .unwrap();
        let repo = insert_tick_repo(pool, &fixture.key, stem, "ssh-ed25519 AAAASTALLTEST").await;
        let schedule_id = insert_tick_schedule(
            pool,
            repo.id,
            &format!("{stem}-sched"),
            shared::types::OnFailure::Stop,
            &[(agent.id, 0)],
        )
        .await;
        make_due(pool, schedule_id).await;
        let rx = register_fake_agent(&fixture.registry, agent.id).await;
        (schedule_id, repo.id, agent.id, rx)
    }

    /// The first message `rx` is sent after its pre-run config push.
    async fn trigger_after_config(
        rx: &mut mpsc::Receiver<shared::protocol::ServerToAgent>,
    ) -> shared::protocol::ServerToAgent {
        loop {
            match rx.recv().await.expect("expected messages for the target") {
                shared::protocol::ServerToAgent::ConfigUpdate(_) => {}
                other => break other,
            }
        }
    }

    /// One schedule waiting for its repository's lock - held here, as a long
    /// run of another schedule on that repository would hold it - must not
    /// keep the tick from starting a schedule on an unrelated repository, nor
    /// keep the next tick from running at all (#752). Bounded by a timeout only
    /// so a regression fails rather than hangs: nothing here waits for time to
    /// pass.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_waiting_for_its_repository_lock_does_not_stall_the_others(
        pool: sqlx::PgPool,
    ) {
        let fixture = TickFixture::new(&pool);
        let (stalled_id, stalled_repo, stalled_agent, mut stalled_rx) =
            due_schedule_with_connected_agent(&pool, &fixture, "stalled").await;
        let (other_id, other_repo, other_agent, mut other_rx) =
            due_schedule_with_connected_agent(&pool, &fixture, "other").await;
        let lock_held_by_another_run = fixture.repo_lock.acquire(stalled_repo).await;

        tokio::time::timeout(Duration::from_secs(30), async {
            let mut dispatched = dispatch_due_schedules(&fixture.deps(&pool)).await.unwrap();
            assert_eq!(dispatched.len(), 2, "both due schedules are started");
            let stalled_attempted = dispatched.remove(0);
            dispatched.remove(0).await.unwrap();
            let other_trigger = trigger_after_config(&mut other_rx).await;
            assert!(
                matches!(other_trigger, ServerToAgent::RunBackupNow { .. }),
                "the unrelated schedule must run while the other waits for its lock"
            );
            assert!(
                stalled_rx.try_recv().is_err(),
                "the stalled schedule must not reach its agent while the lock is held"
            );

            // Still due - its run has not moved `next_run_at` on - but already
            // running, so the next tick must neither wait for it nor start it again.
            assert!(fixture.in_flight.is_claimed(stalled_id));
            assert!(
                due_now(&pool)
                    .await
                    .iter()
                    .any(|row| row.schedule_id == stalled_id)
            );
            assert!(
                dispatch_due_schedules(&fixture.deps(&pool))
                    .await
                    .unwrap()
                    .is_empty(),
                "a schedule whose run is waiting for its first target must not be started twice"
            );

            drop(lock_held_by_another_run);
            stalled_attempted.await.unwrap();
            assert!(matches!(
                trigger_after_config(&mut stalled_rx).await,
                ServerToAgent::RunBackupNow { .. }
            ));
        })
        .await
        .unwrap();

        assert!(!fixture.in_flight.is_claimed(stalled_id));
        assert!(
            due_now(&pool).await.is_empty(),
            "both runs moved their schedule's next run on"
        );
        for (agent_id, repo_id) in [(stalled_agent, stalled_repo), (other_agent, other_repo)] {
            fixture.bus.publish(completion_bus::OperationOutcome {
                agent_id,
                repo_id,
                kind: shared::types::ScheduleType::Backup,
                run_id: None,
                success: true,
            });
        }
        assert!(
            fixture
                .background_task_tracker
                .wait_until_idle(Duration::from_secs(5))
                .await,
            "both runs must finish"
        );
        assert!(!fixture.in_flight.is_claimed(other_id));
    }

    /// Regression test: `teardown_power_for_target` must act on the agent's
    /// *current* `shutdown_after_backup` setting, not the snapshot fetched
    /// before the (possibly hours-long) backup ran. Simulates an admin
    /// flipping the setting on mid-run by passing a stale, pre-change row
    /// alongside a DB that already has the new value.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn teardown_power_for_target_uses_current_settings_not_the_pre_run_snapshot(
        pool: sqlx::PgPool,
    ) {
        let inserted = db::insert_agent(&pool, "power-refetch-host", None, "hash", None, None)
            .await
            .unwrap();
        let passphrase_encrypted = shared::crypto::encrypt_passphrase(
            "test-pass",
            &shared::crypto::derive_key(b"test-secret-key-for-scheduler").unwrap(),
        )
        .unwrap();
        let repo = db::insert_repo(
            &pool,
            &InsertRepoParams {
                name: "power-refetch-repo",
                repo_path: "/backup/test",
                ssh_user: "borg",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();

        // The row fetched before the backup ran: shutdown_after_backup off.
        let stale_agent = crate::test_support::update_agent_power(
            &pool,
            inserted.id,
            crate::test_support::unanswered_shutdown_power(false),
        )
        .await
        .unwrap();
        // An admin enables it while the backup is still running.
        crate::test_support::update_agent_power(
            &pool,
            inserted.id,
            crate::test_support::unanswered_shutdown_power(true),
        )
        .await
        .unwrap();

        let registry = AgentRegistry::new();
        let sessions = crate::power::PowerSessionTracker::default();
        let bus = UiBroadcast::new();
        sessions
            .reserve(
                crate::power::PowerHostKey::Agent(stale_agent.id),
                crate::power::TEST_HOLD,
            )
            .await;
        sessions
            .record_outcome(
                crate::power::PowerHostKey::Agent(stale_agent.id),
                true,
                false,
            )
            .await;

        teardown_power_for_target(TargetPowerState {
            ctx: crate::power::PowerCtx {
                pool: &pool,
                registry: &registry,
                ui_broadcast: &bus,
                power_sessions: &sessions,
            },
            agent: Some(&stale_agent),
            repo: None,
            agent_id: stale_agent.id,
            repo_id: repo.id,
            run_id: "run-1",
            hostname: "power-refetch-host",
            dependencies: crate::dependencies::DependencyCheck::default(),
        })
        .await;

        // Shutdown must have been attempted -- proving the fresh re-fetch's
        // shutdown_after_backup=true was used, not the stale snapshot's
        // false, which would have made teardown a no-op instead.
        let events = db::run_events::list_run_events(&pool, "run-1", stale_agent.id, repo.id)
            .await
            .unwrap();
        let event_types: Vec<shared::types::RunEventType> =
            events.iter().map(|e| e.event_type).collect();
        assert_eq!(event_types, vec![shared::types::RunEventType::ShutdownSent]);
    }

    /// A dependency the due schedule's target needs, listening or not, for the
    /// tick tests below. A port bound and then released answers nothing,
    /// immediately, so a test that wants it down never waits out a probe.
    async fn require_dependency(
        pool: &sqlx::PgPool,
        schedule_id: i64,
        agent_id: i64,
        port: u16,
        intermittent: bool,
    ) -> i64 {
        let dependency = db::dependency_hosts::insert_dependency_host(
            pool,
            &db::dependency_hosts::NewDependencyHost {
                name: "nas-media",
                address: "127.0.0.1",
                port: i32::from(port),
                description: "",
                repo_host_id: None,
            },
        )
        .await
        .unwrap();
        crate::test_support::update_dependency_host_availability(
            pool,
            dependency.id,
            crate::test_support::DependencyAvailability {
                intermittent,
                recheck_minutes: 15,
                give_up_minutes: 0,
            },
        )
        .await
        .unwrap();
        db::dependency_hosts::replace_schedule_dependencies(
            pool,
            schedule_id,
            &[(agent_id, dependency.id)],
        )
        .await
        .unwrap();
        dependency.id
    }

    async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn tick_once(pool: &sqlx::PgPool, registry: &AgentRegistry, key: &[u8; 32]) {
        let fixture = TickFixture::new(pool);
        tick(&TickDeps {
            registry,
            encryption_key: key,
            ..fixture.deps(pool)
        })
        .await
        .unwrap();
    }

    /// Runs one tick with `agent_id` connected, returning the registry it is
    /// connected through and what it was sent.
    async fn tick_with_connected_agent(
        pool: &sqlx::PgPool,
        key: &[u8; 32],
        agent_id: i64,
    ) -> (
        AgentRegistry,
        mpsc::Receiver<shared::protocol::ServerToAgent>,
    ) {
        let registry = AgentRegistry::new();
        let rx = register_fake_agent(&registry, agent_id).await;
        tick_once(pool, &registry, key).await;
        (registry, rx)
    }

    /// The status of the backup report the schedule's run left.
    async fn report_status(pool: &sqlx::PgPool, schedule_id: i64) -> String {
        sqlx::query_scalar!(
            "SELECT status FROM backup_reports WHERE schedule_id = $1",
            schedule_id,
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// The type of every backup-related system event.
    async fn backup_event_types(pool: &sqlx::PgPool) -> Vec<String> {
        sqlx::query_scalar!("SELECT event_type FROM system_events WHERE event_type LIKE 'backup_%'")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// Every run event, oldest first, as who it was about and what happened.
    async fn run_timeline(
        pool: &sqlx::PgPool,
    ) -> Vec<(shared::types::RunEventTarget, shared::types::RunEventType)> {
        sqlx::query!(
            "SELECT target AS \"target: shared::types::RunEventTarget\", event_type AS \
             \"event_type: shared::types::RunEventType\" FROM backup_run_events ORDER BY id"
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.target, e.event_type))
        .collect()
    }

    /// Sets `schedule_id` to wait for `machine_id` without waking it.
    async fn wait_for_machine(pool: &sqlx::PgPool, schedule_id: i64, machine_id: i64) {
        db::machines::replace_schedule_machine_wake(
            pool,
            schedule_id,
            &[db::machines::ScheduleMachineWake {
                machine_id,
                mode: shared::types::MachineWakeMode::Wait,
            }],
        )
        .await
        .unwrap();
    }

    /// Marks `machine_id` as not always online, rechecked every quarter hour.
    async fn mark_machine_intermittent(pool: &sqlx::PgPool, machine_id: i64) {
        db::machines::update_machine_availability(
            pool,
            machine_id,
            db::machines::MachineAvailabilityPatch {
                intermittent: true,
                catch_up_recheck_minutes: 15,
                catch_up_give_up_minutes: 0,
            },
        )
        .await
        .unwrap();
    }

    /// The point of the feature: a dependency marked as not always online that
    /// does not answer keeps the backup from starting at all - nothing reaches
    /// the agent, so its pre-backup commands never try to mount a share that is
    /// not there - and the run is recorded as skipped, with a catch-up waiting.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_a_target_whose_dependency_does_not_answer(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let dependency_id =
            require_dependency(&pool, schedule_id, agent_id, closed_port().await, true).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(
            rx.try_recv().is_err(),
            "nothing may be sent to the agent when a dependency is away"
        );
        let report = sqlx::query!(
            "SELECT status, error_message FROM backup_reports WHERE schedule_id = $1",
            schedule_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(report.status, "skipped");
        assert!(
            report
                .error_message
                .unwrap_or_default()
                .contains("dependency 'nas-media' did not answer")
        );
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_skipped_dependency_offline".to_owned()]);
        let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert_eq!(waiting.len(), 1);
        let wait = waiting.first().unwrap();
        assert_eq!(wait.dependency_host_id, dependency_id);
        assert_eq!(wait.agent_id, agent_id);
        let consecutive_failures: i32 = sqlx::query_scalar!(
            "SELECT consecutive_failures FROM schedules WHERE id = $1",
            schedule_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            consecutive_failures, 1,
            "a skip counts once toward the missed-backup threshold"
        );
        let timeline: Vec<shared::types::RunEventTarget> = sqlx::query_scalar!(
            "SELECT target AS \"target: shared::types::RunEventTarget\" FROM backup_run_events"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(
            timeline
                .iter()
                .all(|t| *t == shared::types::RunEventTarget::Dependency)
                && !timeline.is_empty(),
            "the check is on the run's timeline"
        );
    }

    /// One that should always be there and does not answer is a failure, with
    /// nothing to catch up.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_fails_a_target_whose_always_online_dependency_does_not_answer(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        require_dependency(&pool, schedule_id, agent_id, closed_port().await, false).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(rx.try_recv().is_err());
        let status = report_status(&pool, schedule_id).await;
        assert_eq!(status, "failed");
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_failed_dependency_offline".to_owned()]);
        let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert_eq!(
            waiting.len(),
            0,
            "an always-online dependency is not waited for"
        );
    }

    /// A dependency that answers changes nothing about the run.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_runs_a_target_whose_dependency_answers(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        require_dependency(&pool, schedule_id, agent_id, port, true).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(_))
        ));
        match rx.try_recv() {
            Ok(shared::protocol::ServerToAgent::RunBackupNow { repo_id: rid, .. }) => {
                assert_eq!(rid.0, repo_id);
            }
            other => panic!("expected RunBackupNow, got: {other:?}"),
        }
        let hosts = db::dependency_hosts::list_dependency_hosts(&pool)
            .await
            .unwrap();
        let reachable = hosts.first().unwrap().host.last_check_reachable;
        assert_eq!(reachable, Some(true), "the run's check is remembered");
    }

    /// A schedule set to wait for a dependency that is expected to be online
    /// skips the target and catches it up, with an event of its own, rather
    /// than failing the run.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_waits_for_a_dependency_the_schedule_is_set_to_wait_for(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (_, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let dependency_id =
            require_dependency(&pool, schedule_id, agent_id, closed_port().await, false).await;
        let machine_id = db::dependency_hosts::get_dependency_host(&pool, dependency_id)
            .await
            .unwrap()
            .machine_id;
        wait_for_machine(&pool, schedule_id, machine_id).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(rx.try_recv().is_err());
        let status = report_status(&pool, schedule_id).await;
        assert_eq!(status, "skipped");
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_waiting_for_host".to_owned()]);
        let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert_eq!(waiting.len(), 1);
        assert!(waiting.first().unwrap().waits);
    }

    /// Points a repository's host at a port nothing listens on, so a probe of
    /// it is refused at once, and returns the host's machine.
    async fn put_repo_host_out_of_reach(pool: &sqlx::PgPool, repo_id: i64) -> i64 {
        let repo = db::get_repo_by_id(pool, repo_id).await.unwrap();
        db::repo_hosts::update_repo_host_address(
            pool,
            repo.repo_host_id,
            "127.0.0.1",
            i32::from(closed_port().await),
        )
        .await
        .unwrap();
        repo.machine_id
    }

    /// The point of waiting for a repository host: one this schedule waits for
    /// and never wakes is asked before anything else, and when it is not there
    /// nothing is woken at all - not even the agent - and the run is recorded
    /// as skipped with a catch-up waiting and its own event.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_a_target_whose_waited_repo_host_is_down_without_waking_anything(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let repo_machine = put_repo_host_out_of_reach(&pool, repo_id).await;
        wait_for_machine(&pool, schedule_id, repo_machine).await;
        // The agent would be woken if the run got that far.
        crate::test_support::update_agent_power(
            &pool,
            agent_id,
            crate::test_support::AgentPowerPatch {
                wake: db::machines::MachinePowerPatch {
                    wake_enabled: true,
                    wake_mac_address: Some("3C:97:0E:2B:9A:44"),
                    wake_broadcast_address: Some("127.0.0.1"),
                    wake_timeout_seconds: 1,
                    shutdown_after_backup: false,
                },
                process: db::AgentProcessPatch {
                    start_agent_enabled: false,
                    stop_agent_after_backup: false,
                    ssh_host: None,
                    ssh_port: 22,
                    agent_service_name: "assimilate-agent",
                },
            },
        )
        .await
        .unwrap();
        tick_once(&pool, &AgentRegistry::new(), &key).await;

        let timeline = run_timeline(&pool).await;
        assert_eq!(
            timeline,
            vec![(
                shared::types::RunEventTarget::Repository,
                shared::types::RunEventType::HostUnreachable
            )],
            "only the repository host was asked; the agent was never woken"
        );
        let report = sqlx::query!(
            "SELECT status, error_message FROM backup_reports WHERE schedule_id = $1",
            schedule_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(report.status, "skipped");
        assert!(
            report
                .error_message
                .unwrap_or_default()
                .contains("which this schedule never wakes")
        );
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_waiting_for_host".to_owned()]);
        let waiting = db::catch_up::list_repo_catch_up_candidates(
            &pool,
            db::catch_up::RepoCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert_eq!(waiting.len(), 1, "the repository is caught up later");
        assert!(waiting.first().unwrap().waits);
        let host_check = db::machines::get_machine(&pool, repo_machine)
            .await
            .unwrap()
            .last_check_reachable;
        assert_eq!(host_check, Some(false), "the check is remembered");
    }

    /// A repository host marked as not always online with waking off is
    /// waited for by every schedule, and reported the way such a host always
    /// was - before the agent is woken, now.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_a_target_whose_intermittent_repo_host_is_down(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &key).await;
        let repo_machine = put_repo_host_out_of_reach(&pool, repo_id).await;
        mark_machine_intermittent(&pool, repo_machine).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(
            rx.try_recv().is_err(),
            "nothing may be sent to the agent for a repository that is not there"
        );
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_skipped_repo_offline".to_owned()]);
    }

    /// A repository host the schedule does not wait for is never asked
    /// before the run: an always-online host that does not answer fails the
    /// way borg reports it, and is not caught up.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_does_not_ask_a_repo_host_it_does_not_wait_for(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, _, agent_id) = setup_due_schedule(&pool, &key).await;
        put_repo_host_out_of_reach(&pool, repo_id).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(_))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::RunBackupNow { .. })
        ));
    }

    /// What can be written is written first: a target whose repository host
    /// the schedule waits for and finds down moves to the end of the run,
    /// behind one that comes later in the schedule's own order.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_writes_reachable_repositories_before_a_waited_one(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (waited_repo, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let passphrase_enc = shared::crypto::encrypt_passphrase("test-pass", &key).unwrap();
        let online_repo = db::insert_repo(
            &pool,
            &InsertRepoParams {
                name: "tick-online-repo",
                repo_path: "/backup/online",
                ssh_user: "borg",
                ssh_host: "online.local",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_enc,
                compression: "lz4",
                encryption: "none",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::update_repo_ssh_host_key(&pool, online_repo.id, "ssh-ed25519 AAAAONLINE")
            .await
            .unwrap();
        db::replace_schedule_repos(
            &pool,
            schedule_id,
            &[(waited_repo, true), (online_repo.id, true)],
        )
        .await
        .unwrap();
        let waited_machine = put_repo_host_out_of_reach(&pool, waited_repo).await;
        wait_for_machine(&pool, schedule_id, waited_machine).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(_))
        ));
        match rx.try_recv() {
            Ok(shared::protocol::ServerToAgent::RunBackupNow { repo_id, .. }) => {
                assert_eq!(
                    repo_id.0, online_repo.id,
                    "the repository that answers is written first"
                );
            }
            other => panic!("expected RunBackupNow, got: {other:?}"),
        }
    }

    /// A repository host the run waits for and also wakes is asked after its
    /// wake: one that still does not answer skips the target before anything
    /// is sent to the agent, and is caught up later, the same as one it never
    /// wakes.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_skips_a_target_whose_woken_and_waited_repo_host_stays_down(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        let repo_machine = put_repo_host_out_of_reach(&pool, repo_id).await;
        mark_machine_intermittent(&pool, repo_machine).await;
        db::machines::update_machine_power(
            &pool,
            repo_machine,
            &db::machines::MachinePowerPatch {
                wake_enabled: true,
                wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
                wake_broadcast_address: Some("127.0.0.1"),
                wake_timeout_seconds: 1,
                shutdown_after_backup: false,
            },
        )
        .await
        .unwrap();
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(
            rx.try_recv().is_err(),
            "nothing may be sent to the agent for a repository that did not come up"
        );
        let timeline = run_timeline(&pool).await;
        assert!(
            timeline.contains(&(
                shared::types::RunEventTarget::Repository,
                shared::types::RunEventType::WakeSent
            )),
            "the host was woken before it was given up on: {timeline:?}"
        );
        let status = report_status(&pool, schedule_id).await;
        assert_eq!(status, "skipped");
        let events = backup_event_types(&pool).await;
        assert_eq!(events, vec!["backup_skipped_repo_offline".to_owned()]);
        let waiting = db::catch_up::list_repo_catch_up_candidates(
            &pool,
            db::catch_up::RepoCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert_eq!(waiting.len(), 1, "the repository is caught up later");
    }

    /// A check reads the repository, not the backup source, so it is not held
    /// back by a dependency the agent's pre-backup commands would mount.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_runs_a_check_whose_agent_needs_a_dependency_that_does_not_answer(
        pool: sqlx::PgPool,
    ) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        sqlx::query!(
            "UPDATE schedules SET schedule_type = 'check' WHERE id = $1",
            schedule_id
        )
        .execute(&pool)
        .await
        .unwrap();
        require_dependency(&pool, schedule_id, agent_id, closed_port().await, true).await;
        let (_registry, mut rx) = tick_with_connected_agent(&pool, &key, agent_id).await;

        assert!(matches!(
            rx.try_recv(),
            Ok(shared::protocol::ServerToAgent::ConfigUpdate(_))
        ));
        match rx.try_recv() {
            Ok(shared::protocol::ServerToAgent::RunCheckNow { repo_id: rid, .. }) => {
                assert_eq!(rid.0, repo_id);
            }
            other => panic!("expected RunCheckNow, got: {other:?}"),
        }
        let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::All,
        )
        .await
        .unwrap();
        assert!(waiting.is_empty(), "nothing waits on the dependency");
    }

    /// A check is no backup: it leaves no report that would never finish, and
    /// that the next backup would fail. It counts as open until its result.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn tick_records_no_backup_for_a_check_or_verify(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, schedule_id, agent_id) = setup_due_schedule(&pool, &key).await;
        for (schedule_type, connected) in [("check", true), ("verify", true), ("check", false)] {
            sqlx::query!(
                "UPDATE schedules SET schedule_type = $1 WHERE id = $2",
                schedule_type,
                schedule_id,
            )
            .execute(&pool)
            .await
            .unwrap();
            make_due(&pool, schedule_id).await;
            if connected {
                let _sent_to = tick_with_connected_agent(&pool, &key, agent_id).await;
            } else {
                let fixture = TickFixture::new(&pool);
                fixture.run(&pool).await;
                fixture
                    .background_task_tracker
                    .assert_idle(std::time::Duration::from_secs(10))
                    .await;
            }

            assert_eq!(settled_reports(&pool, repo_id).await, vec![]);
            let open = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM open_check_runs",)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(open, i64::from(connected), "{schedule_type}");
            db::open_checks::close_reported(&pool, agent_id, repo_id)
                .await
                .unwrap();
        }
    }

    /// Two schedules of one host and repository that come due together each
    /// have a report. The one without would have its result refused.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn two_schedules_due_in_one_pass_each_have_their_own_report(pool: sqlx::PgPool) {
        let key = tick_test_key();
        let (repo_id, first, agent_id) = setup_due_schedule(&pool, &key).await;
        let second = insert_tick_schedule(
            &pool,
            repo_id,
            "second",
            shared::types::OnFailure::Stop,
            &[(agent_id, 0)],
        )
        .await;
        make_due(&pool, second).await;

        let fixture = TickFixture::new(&pool);
        let mut rx = register_fake_agent(&fixture.registry, agent_id).await;
        // The second waits for the repository until the first has reported.
        let agent = async {
            let mut ran = Vec::new();
            while ran.len() < 2 {
                let message = rx.recv().await.expect("the agent stays connected");
                if let shared::protocol::ServerToAgent::RunBackupNow { run_id, .. } = message {
                    ran.push(run_id.clone());
                    fixture.bus.publish(completion_bus::OperationOutcome {
                        agent_id,
                        repo_id,
                        kind: ScheduleType::Backup,
                        run_id,
                        success: true,
                    });
                }
            }
            ran
        };
        let ((), mut ran) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(fixture.run(&pool), agent)
        })
        .await
        .expect("both run");

        let reports = sqlx::query!(
            "SELECT schedule_id AS \"schedule_id!\", run_id FROM backup_reports ORDER BY \
             schedule_id"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let of: Vec<i64> = reports.iter().map(|r| r.schedule_id).collect();
        assert_eq!(of, [first, second]);
        let mut reported: Vec<_> = reports.into_iter().map(|r| r.run_id).collect();
        reported.sort_unstable();
        ran.sort_unstable();
        assert_eq!(reported, ran);
    }

    /// Every offline host of a run is told about, once even if it would have
    /// written two repositories. The run still counts as one miss.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn every_offline_host_of_a_run_is_reported_once(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let mut targets = Vec::new();
        for (order, name) in (0..).zip(["away-1", "away-2"]) {
            let agent = db::insert_agent(&pool, name, None, "hash", None, None)
                .await
                .unwrap();
            targets.push((agent.id, order));
        }
        let mut repos = Vec::new();
        for stem in ["first", "second"] {
            let repo = insert_tick_repo(&pool, &fixture.key, stem, "ssh-ed25519 AAAATICK").await;
            repos.push((repo.id, true));
        }
        let schedule_id = insert_tick_schedule(
            &pool,
            repos.first().unwrap().0,
            "fleet",
            shared::types::OnFailure::Continue,
            &targets,
        )
        .await;
        db::replace_schedule_repos(&pool, schedule_id, &repos)
            .await
            .unwrap();
        make_due(&pool, schedule_id).await;
        let channel_id = webhook_channel(&pool, &["backup_failed"]).await;

        fixture.run(&pool).await;
        fixture
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(10))
            .await;
        assert_eq!(fixture.outstanding_deliveries().await, 0);

        let mut told = sqlx::query_scalar!(
            "SELECT payload->>'hostname' AS \"hostname!\" FROM notification_deliveries WHERE \
             channel_id = $1",
            channel_id,
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        told.sort_unstable();
        assert_eq!(told, ["away-1", "away-2"]);
        assert_eq!(
            system_event_count(&pool, "backup_failed_agent_offline").await,
            2
        );
        let (misses, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(misses, 1, "one run, one miss");
    }

    /// The same for hosts whose configuration cannot be put together: each has
    /// its report settled, and the run counts as one miss.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn several_failed_targets_of_a_run_are_one_miss(pool: sqlx::PgPool) {
        let fixture = TickFixture::new(&pool);
        let repo = insert_tick_repo(&pool, &fixture.key, "broken", "ssh-ed25519 AAAATICK").await;
        let mut targets = Vec::new();
        let mut inboxes = Vec::new();
        for (order, name) in (0..).zip(["here-1", "here-2"]) {
            let agent = db::insert_agent(&pool, name, None, "hash", None, None)
                .await
                .unwrap();
            inboxes.push(register_fake_agent(&fixture.registry, agent.id).await);
            targets.push((agent.id, order));
        }
        let schedule_id = insert_tick_schedule(
            &pool,
            repo.id,
            "fleet",
            shared::types::OnFailure::Continue,
            &targets,
        )
        .await;
        make_due(&pool, schedule_id).await;

        tick(&TickDeps {
            // Not the key the passphrase was encrypted with.
            encryption_key: &[7u8; 32],
            ..fixture.deps(&pool)
        })
        .await
        .unwrap();
        fixture
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(10))
            .await;

        let settled: Vec<_> = settled_reports(&pool, repo.id)
            .await
            .into_iter()
            .map(|(agent_id, status, _)| (agent_id, status))
            .collect();
        let failed: Vec<_> = targets
            .iter()
            .map(|&(agent_id, _)| (agent_id, ReportStatus::Failed))
            .collect();
        assert_eq!(settled, failed);
        let (misses, _, _) = schedule_failure_state(&pool, schedule_id).await;
        assert_eq!(misses, 1, "one run, one miss");
    }

    /// Runs one pass of the scheduler's index eviction, returning the entries
    /// it logged at `min_level` or above whose message contains `message`.
    async fn index_eviction_logs(
        pool: &sqlx::PgPool,
        min_level: &str,
        message: &str,
    ) -> Vec<crate::log_buffer::LogEntry> {
        use tracing_subscriber::layer::SubscriberExt;

        let logs = crate::log_buffer::LogBuffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(crate::log_buffer::LogBufferLayer::new(logs.clone()));
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        run_index_eviction(pool, &RepoLock::default()).await;
        logs.entries(usize::MAX, Some(min_level), Some(message))
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn maintenance_ticks_report_what_was_noticed_until_the_server_stops(pool: sqlx::PgPool) {
        let (repo_id, _, _) = setup_due_schedule(&pool, &tick_test_key()).await;
        db::append_only::mark_vanished(&pool, repo_id, &["daily-1".to_owned()])
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"maintenance-ticks");
        let stop = tokio_util::sync::CancellationToken::new();
        let ticks = tokio::spawn(run_maintenance_ticks(state.clone(), stop.clone()));

        let started = tokio::time::Instant::now();
        while !db::undo_deletes::list_unreported(&state.pool)
            .await
            .unwrap()
            .is_empty()
        {
            assert!(started.elapsed() < Duration::from_secs(20), "not reported");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop.cancel();
        ticks.await.unwrap();
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn index_eviction_pass_evicts_a_stale_index_and_logs_what_it_removed(pool: sqlx::PgPool) {
        let (repo_id, _, _) = setup_due_schedule(&pool, &tick_test_key()).await;
        sqlx::query!(
            "WITH archive AS (INSERT INTO archives (repo_id, name) VALUES ($1, 'daily-1') \
             RETURNING id) INSERT INTO archive_index_jobs (archive_id, status, started_at, \
             finished_at) SELECT id, 'done', NOW() - INTERVAL '40 days', NOW() - INTERVAL '40 \
             days' FROM archive",
            repo_id,
        )
        .execute(&pool)
        .await
        .unwrap();
        db::set_setting(
            &pool,
            crate::archive_index::eviction::RETENTION_SETTING,
            "30",
        )
        .await
        .unwrap();

        let logged =
            index_eviction_logs(&pool, "info", "evicted stale archive content indexes").await;

        assert_eq!(logged.len(), 1, "one summary line per pass, got {logged:?}");
        assert_eq!(logged.first().unwrap().level, "INFO");
        assert_eq!(
            crate::archive_index::get_index_status(&pool, repo_id, "daily-1")
                .await
                .unwrap(),
            None,
            "the stale index is gone"
        );
    }

    /// A pass that fails is logged rather than propagated, so the eviction
    /// loop carries on and the next interval tries again.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn index_eviction_pass_logs_a_database_failure(pool: sqlx::PgPool) {
        pool.close().await;

        let logged =
            index_eviction_logs(&pool, "error", "archive content-index eviction failed").await;

        assert_eq!(
            logged.len(),
            1,
            "the failure is logged once, got {logged:?}"
        );
        assert_eq!(logged.first().unwrap().level, "ERROR");
    }

    /// A tick that fails is logged and the loop carries on, without the
    /// failed tick counting as a finished one for the scheduler metric.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_schedule_tick_is_logged_and_not_recorded_as_finished(pool: sqlx::PgPool) {
        use tracing_subscriber::layer::SubscriberExt;

        let state = crate::test_support::build_test_state(pool.clone(), TICK_TEST_KEY_MATERIAL);
        pool.close().await;
        let logs = crate::log_buffer::LogBuffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(crate::log_buffer::LogBufferLayer::new(logs.clone()));
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let failures = || logs.entries(usize::MAX, Some("error"), Some("scheduler tick failed"));
        let stop_once_a_tick_failed = async {
            while failures().is_empty() {
                tokio::task::yield_now().await;
            }
            shutdown.cancel();
        };

        tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(
                run_schedule_ticks(state.clone(), shutdown.clone()),
                stop_once_a_tick_failed
            )
        })
        .await
        .unwrap();

        assert_eq!(failures().first().map(|e| e.level.as_str()), Some("ERROR"));
        assert_eq!(state.metrics.scheduler_last_tick(), None);
    }

    /// Finished restores are pruned with the system events; one still
    /// waiting for its agent is kept however old it is.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retention_prunes_finished_restores_with_the_events(pool: PgPool) {
        let agent = db::insert_agent(&pool, "prune-host", None, "hash", None, None)
            .await
            .unwrap();
        let repo = db::insert_repo(
            &pool,
            &InsertRepoParams {
                name: "prune-repo",
                repo_path: "/backup/prune",
                ssh_user: "borg",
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
        .unwrap();
        let restore = db::restore_runs::NewRestoreRun {
            agent_id: agent.id,
            repo_id: repo.id,
            archive_name: "nightly",
            paths: &[],
            target_path: "/",
            requested_by: "admin",
        };
        let finished = db::restore_runs::insert_restore_run(&pool, &restore)
            .await
            .unwrap();
        let waiting = db::restore_runs::insert_restore_run(&pool, &restore)
            .await
            .unwrap();
        db::restore_runs::cancel_restore_run(&pool, finished)
            .await
            .unwrap();
        sqlx::query!(
            "UPDATE restore_runs SET created_at = NOW() - INTERVAL '200 days', finished_at = CASE \
             WHEN finished_at IS NULL THEN NULL ELSE NOW() - INTERVAL '200 days' END"
        )
        .execute(&pool)
        .await
        .unwrap();

        run_retention_cleanup(&pool).await.unwrap();

        assert!(
            db::restore_runs::get_restore_run(&pool, finished)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db::restore_runs::get_restore_run(&pool, waiting)
                .await
                .unwrap()
                .is_some()
        );
    }

    /// `0` keeps forever and an ordinary window yields its cutoff. One that
    /// reaches back past the earliest representable instant is covered by
    /// the database test below, which also checks its warning: hitting that
    /// log line here, without a subscriber, could race the test that does.
    #[test]
    fn retention_cutoff_skips_a_disabled_window() {
        let now = Timestamp::now();
        assert_eq!(retention_cutoff("report_retention_days", 0, now), None);
        assert_eq!(
            retention_cutoff("report_retention_days", 2, now),
            now.checked_sub(shared::time::days(2))
        );
    }

    /// An absurd retention stored before the API capped it (here on the two
    /// report settings, which run first) is logged and skipped; the cleanups
    /// after it still run, and the pass succeeds.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn retention_pass_skips_an_out_of_range_setting_and_runs_the_rest(pool: sqlx::PgPool) {
        use tracing_subscriber::layer::SubscriberExt;

        for (key, value) in [
            ("report_retention_days", "999999999999"),
            ("failed_report_retention_days", &i64::MAX.to_string()),
            ("system_event_retention_days", "1"),
            ("notification_delivery_retention_days", "1"),
            ("run_event_retention_days", "1"),
        ] {
            db::set_setting(&pool, key, value).await.unwrap();
        }
        sqlx::query!(
            "INSERT INTO system_events (created_at, event_type, message) VALUES (NOW() - INTERVAL \
             '2 days', 'repo_sync', 'old')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let logs = crate::log_buffer::LogBuffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(crate::log_buffer::LogBufferLayer::new(logs.clone()));
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);

        run_retention_cleanup(&pool).await.unwrap();

        let remaining = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM system_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0, "the system-event cleanup still ran");
        let skipped = logs.entries(
            usize::MAX,
            Some("warn"),
            Some("retention setting out of range"),
        );
        assert_eq!(skipped.len(), 2, "{skipped:?}");

        for key in ["report_retention_days", "failed_report_retention_days"] {
            db::set_setting(&pool, key, "1").await.unwrap();
        }
        run_retention_cleanup(&pool).await.unwrap();
    }
}
