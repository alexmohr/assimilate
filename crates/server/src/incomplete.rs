// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What follows a backup whose source was missing, or went away while borg was
//! reading it.
//!
//! Its archive lacks files the source holds, so no prune may keep it in place
//! of a complete one. The agent renames ("sets aside") the archive to a name
//! no prune of complete archives matches, right after `borg create`. Where
//! that failed, the server does it here, and until it has, nothing in the
//! repository is pruned: not by an agent, which is told so with its
//! configuration right before each run, and not by maintenance.
//!
//! The run itself is tried once more. The source had answered before the run,
//! so there is nothing to wait for but time; a dependency that is still away
//! when the catch-up starts is waited for by [`crate::dependencies`], as in
//! any other catch-up.

use shared::{
    archive_names,
    time::Timestamp,
    types::{IncompleteArchives, SystemEventType},
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    AppState,
    api::archives::{LOCK_WAIT_SECS, classify_borg_error, get_repo_env},
    borg::{Borg, command_line},
    catch_up::{CatchUpRun, has_room_before_next_run, record_system_event, spawn_catch_up_run},
    db::{self, incomplete_archives::IncompleteCatchUp},
    error::ApiError,
};

/// How long after an incomplete run its catch-up starts: a rebooting file
/// server is back by then, and a longer outage is the dependency wait's.
pub const CATCH_UP_DELAY_MINUTES: i64 = 30;

/// Which incomplete archives the repository holds.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn archives_of(pool: &PgPool, repo_id: i64) -> Result<IncompleteArchives, ApiError> {
    let names = db::incomplete_archives::list_incomplete_archives(pool, repo_id).await?;
    Ok(if names.is_empty() {
        IncompleteArchives::None
    } else if names.iter().all(|name| archive_names::is_set_aside(name)) {
        IncompleteArchives::SetAside
    } else {
        IncompleteArchives::Unmarked
    })
}

/// Sets aside every incomplete archive of the repository that its agent could
/// not, and returns their new names. The caller holds the repository lock.
/// What fails is tried again the next time a backup has finished.
pub(crate) async fn set_aside_unmarked(state: &AppState, repo_id: i64) -> Vec<String> {
    let names = match db::incomplete_archives::list_incomplete_archives(&state.pool, repo_id).await
    {
        Ok(names) => names,
        Err(e) => {
            tracing::error!(repo_id, error = %e, "failed to look up incomplete archives");
            return Vec::new();
        }
    };
    let mut renamed = Vec::new();
    for name in names.iter().filter(|n| !archive_names::is_set_aside(n)) {
        let set_aside = archive_names::set_aside_name(name);
        match set_archive_aside(state, repo_id, name, &set_aside).await {
            Ok(()) => {
                tracing::info!(repo_id, archive = %set_aside, "set an incomplete archive aside");
                renamed.push(set_aside);
            }
            Err(e) => tracing::error!(
                repo_id,
                archive = %name,
                error = %e,
                "could not set an incomplete archive aside; the repository is not pruned until \
                 it is"
            ),
        }
    }
    renamed
}

async fn set_archive_aside(
    state: &AppState,
    repo_id: i64,
    name: &str,
    set_aside: &str,
) -> Result<(), ApiError> {
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
    let borg = Borg::new().with_registry(state.task_registry.clone());
    let line = command_line(&env);
    let run = async |args: &[&str]| {
        borg.run(&line.args(args), &env)
            .await
            .map_err(|e| ApiError::Internal(format!("failed to execute borg: {e}")))
    };
    let archive = line.archive(&borg_repo, name);
    let output = run(&["rename", "--lock-wait", LOCK_WAIT_SECS, &archive, set_aside]).await?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        // An agent that lost its connection while it renamed the archive
        // cannot tell that borg went through with it.
        let there = line.archive(&borg_repo, set_aside);
        let info = run(&["info", "--lock-wait", LOCK_WAIT_SECS, &there]).await?;
        if !info.status.success() {
            return Err(classify_borg_error(
                output.status.code().unwrap_or(1),
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
    }
    db::incomplete_archives::record_set_aside(&state.pool, repo_id, name, set_aside).await
}

/// The target of one finished backup run of a schedule.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FinishedTarget {
    pub(crate) schedule_id: i64,
    pub(crate) agent_id: i64,
    pub(crate) repo_id: i64,
    pub(crate) started_at: Timestamp,
}

/// Queues the catch-up of a run that left an incomplete archive, or, after
/// one that left a complete archive, forgets the one still queued.
pub(crate) async fn settle_run(pool: &PgPool, target: FinishedTarget, incomplete: bool) {
    let FinishedTarget {
        schedule_id,
        agent_id,
        repo_id,
        started_at,
    } = target;
    let settled = if incomplete {
        let now = Timestamp::now();
        let not_before = now
            .checked_add(shared::time::minutes(CATCH_UP_DELAY_MINUTES))
            .unwrap_or(now);
        db::incomplete_archives::queue_catch_up(
            pool,
            schedule_id,
            agent_id,
            repo_id,
            started_at,
            not_before,
        )
        .await
        .map(|queued| {
            tracing::info!(
                schedule_id,
                agent_id,
                repo_id,
                queued,
                "backup is incomplete"
            );
        })
    } else {
        db::incomplete_archives::settle_catch_up(pool, schedule_id, agent_id, repo_id).await
    };
    if let Err(e) = settled {
        tracing::error!(
            schedule_id,
            agent_id,
            repo_id,
            error = %e,
            "failed to update the catch-up of an incomplete backup"
        );
    }
}

/// Starts the catch-ups due at `now`, one run per schedule and agent for all
/// the repositories it left an incomplete archive in. One whose agent is away
/// waits for a later pass, until the schedule's next regular run takes over.
pub async fn run_due_catch_ups(state: &AppState, now: Timestamp) {
    let due = match db::incomplete_archives::list_due_catch_ups(&state.pool, now).await {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "failed to look up catch-ups of incomplete backups");
            return;
        }
    };
    let groups = due.chunk_by(|a, b| (a.schedule_id, a.agent_id) == (b.schedule_id, b.agent_id));
    for group in groups {
        if let Some(first) = group.first()
            && state.registry.is_connected(first.agent_id).await
        {
            run_catch_up(state, first, group, now).await;
        }
    }
}

async fn run_catch_up(
    state: &AppState,
    first: &IncompleteCatchUp,
    group: &[IncompleteCatchUp],
    now: Timestamp,
) {
    let mut repo_ids = Vec::with_capacity(group.len());
    for catch_up in group {
        match db::incomplete_archives::take_catch_up(&state.pool, catch_up, now).await {
            Ok(true) => repo_ids.push(catch_up.repo_id),
            // A complete backup, or another pass, got there first.
            Ok(false) => {}
            Err(e) => tracing::error!(
                schedule_id = catch_up.schedule_id,
                error = %e,
                "failed to take the catch-up of an incomplete backup; leaving it for the next pass"
            ),
        }
    }
    if repo_ids.is_empty() {
        return;
    }
    if !has_room_before_next_run(first.next_run_at, first.min_lead_minutes, now) {
        tracing::info!(
            schedule_id = first.schedule_id,
            hostname = %first.hostname,
            "catch-up of an incomplete backup: skipped, the next scheduled run is too close"
        );
        return;
    }
    record_system_event(
        state,
        SystemEventType::ScheduleCatchUp,
        &first.hostname,
        &format!(
            "Running schedule '{}' on '{}' once more: a backup source was missing or went away \
             during its run of {}",
            first.schedule_name, first.hostname, first.run_started_at
        ),
    )
    .await;
    spawn_catch_up_run(
        state,
        CatchUpRun {
            schedule_id: first.schedule_id,
            schedule_type: first.schedule_type,
            cron_expression: first.cron_expression.clone(),
            targets: vec![db::ScheduleRunTarget {
                agent_id: first.agent_id,
                hostname: first.hostname.clone(),
            }],
            repo_ids,
            now,
            run_id: Uuid::new_v4().to_string(),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    fn catch_up() -> IncompleteCatchUp {
        IncompleteCatchUp {
            schedule_id: 1,
            schedule_name: "nightly".to_owned(),
            schedule_type: shared::types::ScheduleType::Backup,
            cron_expression: "0 2 * * *".to_owned(),
            next_run_at: None,
            min_lead_minutes: 120,
            agent_id: 1,
            hostname: "db-1".to_owned(),
            repo_id: 1,
            run_started_at: Timestamp::now(),
        }
    }

    async fn catch_ups_recorded(pool: &PgPool) -> i64 {
        sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM system_events")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A complete backup may finish between the lookup and the start.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_settled_since_it_was_looked_up_is_not_started(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool, b"incomplete-key");
        run_catch_up(&state, &catch_up(), &[catch_up()], Timestamp::now()).await;
        assert_eq!(catch_ups_recorded(&state.pool).await, 0);
    }

    /// A database that is away is logged each time, and starts no backup.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_database_that_is_away_is_logged(pool: PgPool) {
        pool.close().await;
        let state = crate::test_support::build_test_state(pool, b"incomplete-key");
        let now = Timestamp::now();
        let logged = crate::test_support::warnings_while(async {
            assert_eq!(set_aside_unmarked(&state, 1).await, Vec::<String>::new());
            run_due_catch_ups(&state, now).await;
            run_catch_up(&state, &catch_up(), &[catch_up()], now).await;
            let target = FinishedTarget {
                schedule_id: 1,
                agent_id: 1,
                repo_id: 1,
                started_at: now,
            };
            settle_run(&state.pool, target, true).await;
        })
        .await;
        for message in [
            "failed to look up incomplete archives",
            "failed to look up catch-ups of incomplete backups",
            "failed to take the catch-up of an incomplete backup; leaving it for the next pass",
            "failed to update the catch-up of an incomplete backup",
        ] {
            assert!(
                crate::test_support::logged(&logged, message),
                "{message}: {logged:?}"
            );
        }
    }
}
