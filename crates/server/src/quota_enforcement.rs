// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Applies a [`QuotaAction`] once a repo or server quota threshold is breached.
//! `NotifyOnly` is a no-op here since the caller already dispatches a
//! notification for every breach regardless of the configured action.
//!
//! How far an action reaches depends on who vouches for the size that breached
//! the quota ([`QuotaEvidence`]): a size only an agent reported can stop the
//! schedules that run on that agent alone, never another host's backups.

use std::collections::HashSet;

use shared::types::QuotaAction;

use crate::{AppState, config_assembler, db, error::ApiError};

/// Who vouches for the size that breached a quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaEvidence {
    /// The server's own `borg info` measurement shows the breach: the action
    /// reaches every schedule in scope.
    Measured,
    /// Only the reporting agent's own figure shows it. An agent can claim any
    /// size, so the action reaches only the schedules that run on it and on
    /// no other host. One it shares with others waits for the server's own
    /// measurement.
    ReportedBy {
        /// The agent whose report showed the breach.
        agent_id: i64,
    },
}

/// The schedules a quota covers.
#[derive(Debug, Clone, Copy)]
pub enum QuotaScope<'a> {
    /// Every schedule writing into one repository.
    Repo(i64),
    /// Every schedule for a repository on one shared SSH host.
    SshHost(&'a str),
}

/// A quota breach a backup report showed: the action the reported size calls
/// for, and the one the server's own measurement confirms, if any.
#[derive(Debug, Clone, Copy)]
pub struct QuotaBreach<'a> {
    /// The schedules the quota covers.
    pub scope: QuotaScope<'a>,
    /// The agent whose backup report showed the breach.
    pub agent_id: i64,
    /// The schedule that ran that backup, already checked to run on the agent.
    pub triggering_schedule_id: Option<i64>,
    /// The action for the size the agent reported.
    pub reported_action: QuotaAction,
    /// The action for the size the server's own measurement agrees with, when
    /// that is a breach too.
    pub confirmed_action: Option<QuotaAction>,
}

async fn disable_schedule_and_push(state: &AppState, schedule_id: i64) {
    if let Err(e) = db::set_schedule_enabled(&state.pool, schedule_id, false).await {
        tracing::error!(schedule_id, error = %e, "failed to disable schedule for quota action");
        return;
    }
    config_assembler::push_config_to_all_schedule_targets(state, schedule_id).await;
}

/// Disables what `action` disables of `reachable`.
async fn enforce_quota_action(
    state: &AppState,
    reachable: &ReachableSchedules,
    action: QuotaAction,
) {
    let schedule_ids: &[i64] = match action {
        QuotaAction::NotifyOnly => &[],
        QuotaAction::BlockBackups => &reachable.all,
        QuotaAction::DisableSchedule => &reachable.triggering,
    };
    for &schedule_id in schedule_ids {
        disable_schedule_and_push(state, schedule_id).await;
    }
}

/// The schedules an action may disable.
#[derive(Debug)]
struct ReachableSchedules {
    /// Every schedule in scope it may reach.
    all: Vec<i64>,
    /// What `disable_schedule` disables: the triggering schedule if the action
    /// may reach it, nothing if it may not, and all of them if there is none.
    triggering: Vec<i64>,
}

/// The schedules in `scope` an action `evidence` vouches for may reach.
async fn reachable_schedules(
    state: &AppState,
    scope: QuotaScope<'_>,
    triggering_schedule_id: Option<i64>,
    evidence: QuotaEvidence,
) -> Result<ReachableSchedules, ApiError> {
    let in_scope = match scope {
        QuotaScope::Repo(repo_id) => db::list_schedules_for_repo(&state.pool, repo_id)
            .await?
            .into_iter()
            .map(|s| s.id)
            .collect(),
        QuotaScope::SshHost(ssh_host) => {
            db::list_schedule_ids_for_ssh_host(&state.pool, ssh_host).await?
        }
    };
    match evidence {
        QuotaEvidence::Measured => Ok(ReachableSchedules {
            triggering: triggering_schedule_id.map_or_else(|| in_scope.clone(), |id| vec![id]),
            all: in_scope,
        }),
        QuotaEvidence::ReportedBy { agent_id } => {
            let own: HashSet<i64> = db::list_schedule_ids_only_on_agent(&state.pool, agent_id)
                .await?
                .into_iter()
                .collect();
            let all: Vec<i64> = in_scope.into_iter().filter(|id| own.contains(id)).collect();
            let triggering = triggering_schedule_id.map_or_else(
                || all.clone(),
                |id| own.contains(&id).then_some(id).into_iter().collect(),
            );
            Ok(ReachableSchedules { all, triggering })
        }
    }
}

/// Applies `action` to the schedules in `scope` that `evidence` lets it reach.
pub async fn enforce_quota_action_in_scope(
    state: &AppState,
    scope: QuotaScope<'_>,
    triggering_schedule_id: Option<i64>,
    action: QuotaAction,
    evidence: QuotaEvidence,
) {
    match reachable_schedules(state, scope, triggering_schedule_id, evidence).await {
        Ok(reachable) => {
            if matches!(action, QuotaAction::DisableSchedule) && triggering_schedule_id.is_none() {
                tracing::warn!(
                    "quota action disable_schedule has no triggering schedule (manual/ad-hoc \
                     backup); disabling every schedule in scope as a fallback"
                );
            }
            enforce_quota_action(state, &reachable, action).await;
        }
        Err(e) => {
            tracing::error!(
                ?scope,
                ?evidence,
                error = %e,
                "failed to list the schedules a quota action may reach"
            );
        }
    }
}

/// Acts on a breach a backup report showed. What the server's own measurement
/// confirms reaches every schedule in scope; what only the agent's figure
/// shows reaches just the schedules that run on that agent alone.
pub async fn enforce_quota_breach(state: &AppState, breach: QuotaBreach<'_>) {
    let QuotaBreach {
        scope,
        agent_id,
        triggering_schedule_id,
        reported_action,
        confirmed_action,
    } = breach;
    if let Some(action) = confirmed_action {
        enforce_quota_action_in_scope(
            state,
            scope,
            triggering_schedule_id,
            action,
            QuotaEvidence::Measured,
        )
        .await;
    }
    if confirmed_action != Some(reported_action) {
        enforce_quota_action_in_scope(
            state,
            scope,
            triggering_schedule_id,
            reported_action,
            QuotaEvidence::ReportedBy { agent_id },
        )
        .await;
    }
}

/// Enforces a repo-level quota action the server's own measurement shows: `block_backups`
/// disables every schedule for the repo, `disable_schedule` disables `triggering_schedule_id`
/// (falling back to every schedule for the repo when the breaching backup was manually
/// triggered and has no schedule id).
pub async fn enforce_repo_quota_action(
    state: &AppState,
    repo_id: i64,
    triggering_schedule_id: Option<i64>,
    action: QuotaAction,
) {
    enforce_quota_action_in_scope(
        state,
        QuotaScope::Repo(repo_id),
        triggering_schedule_id,
        action,
        QuotaEvidence::Measured,
    )
    .await;
}

/// Enforces a server-level (shared SSH host) quota action the server's own measurement shows:
/// `block_backups` disables every schedule for every repo on `ssh_host`, `disable_schedule`
/// disables `triggering_schedule_id` (falling back to every schedule on the host when the
/// breaching backup was manually triggered and has no schedule id).
pub async fn enforce_server_quota_action(
    state: &AppState,
    ssh_host: &str,
    triggering_schedule_id: Option<i64>,
    action: QuotaAction,
) {
    enforce_quota_action_in_scope(
        state,
        QuotaScope::SshHost(ssh_host),
        triggering_schedule_id,
        action,
        QuotaEvidence::Measured,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::{
        db::InsertRepoParams,
        test_support::{insert_agent_schedule, schedule_enabled},
    };

    fn build_test_state(pool: PgPool) -> AppState {
        crate::test_support::build_test_state(pool, b"quota-enforcement-test-secret-key")
    }

    async fn insert_test_repo(pool: &PgPool, name: &str, ssh_host: &str) -> i64 {
        db::insert_repo(
            pool,
            &InsertRepoParams {
                name,
                repo_path: "/backups/test",
                ssh_user: "backup",
                ssh_host,
                ssh_port: 22,
                passphrase_encrypted: b"encrypted",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap()
        .id
    }

    /// Shared test setup: build test state and insert an agent, a repo, and one schedule.
    async fn setup_one_schedule(pool: &PgPool) -> (AppState, i64, i64) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = insert_test_repo(pool, "repo-a", "storage.local").await;
        let schedule_id = insert_agent_schedule(pool, repo_id, agent.id, "sched-a").await;
        (state, repo_id, schedule_id)
    }

    /// Shared test setup: build test state and insert an agent, a repo, and two schedules.
    async fn setup_two_schedules(pool: &PgPool) -> (AppState, i64, i64, i64) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = insert_test_repo(pool, "repo-a", "storage.local").await;
        let schedule_a = insert_agent_schedule(pool, repo_id, agent.id, "sched-a").await;
        let schedule_b = insert_agent_schedule(pool, repo_id, agent.id, "sched-b").await;
        (state, repo_id, schedule_a, schedule_b)
    }
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repo_notify_only_leaves_schedules_enabled(pool: PgPool) {
        let (state, repo_id, schedule_id) = setup_one_schedule(&pool).await;

        enforce_repo_quota_action(&state, repo_id, Some(schedule_id), QuotaAction::NotifyOnly)
            .await;

        assert!(schedule_enabled(&pool, schedule_id).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repo_block_backups_disables_every_schedule_for_repo(pool: PgPool) {
        let (state, repo_id, schedule_a, schedule_b) = setup_two_schedules(&pool).await;

        enforce_repo_quota_action(&state, repo_id, Some(schedule_a), QuotaAction::BlockBackups)
            .await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(!schedule_enabled(&pool, schedule_b).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repo_disable_schedule_only_disables_triggering_schedule(pool: PgPool) {
        let (state, repo_id, schedule_a, schedule_b) = setup_two_schedules(&pool).await;

        enforce_repo_quota_action(
            &state,
            repo_id,
            Some(schedule_a),
            QuotaAction::DisableSchedule,
        )
        .await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(schedule_enabled(&pool, schedule_b).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repo_disable_schedule_without_trigger_falls_back_to_every_schedule(pool: PgPool) {
        let (state, repo_id, schedule_a, schedule_b) = setup_two_schedules(&pool).await;

        // `triggering_schedule_id: None` mirrors a manual "run now" backup, which has no
        // schedule id.
        enforce_repo_quota_action(&state, repo_id, None, QuotaAction::DisableSchedule).await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(!schedule_enabled(&pool, schedule_b).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn server_block_backups_disables_schedules_across_every_repo_on_host(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(&pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_a = insert_test_repo(&pool, "repo-a", "shared.local").await;
        let repo_b = insert_test_repo(&pool, "repo-b", "shared.local").await;
        let other_repo = insert_test_repo(&pool, "repo-c", "other.local").await;
        let schedule_a = insert_agent_schedule(&pool, repo_a, agent.id, "sched-a").await;
        let schedule_b = insert_agent_schedule(&pool, repo_b, agent.id, "sched-b").await;
        let other_schedule = insert_agent_schedule(&pool, other_repo, agent.id, "sched-c").await;

        enforce_server_quota_action(
            &state,
            "shared.local",
            Some(schedule_a),
            QuotaAction::BlockBackups,
        )
        .await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(!schedule_enabled(&pool, schedule_b).await);
        assert!(schedule_enabled(&pool, other_schedule).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn server_disable_schedule_without_trigger_falls_back_to_every_schedule_on_host(
        pool: PgPool,
    ) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(&pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_a = insert_test_repo(&pool, "repo-a", "shared.local").await;
        let repo_b = insert_test_repo(&pool, "repo-b", "shared.local").await;
        let schedule_a = insert_agent_schedule(&pool, repo_a, agent.id, "sched-a").await;
        let schedule_b = insert_agent_schedule(&pool, repo_b, agent.id, "sched-b").await;

        enforce_server_quota_action(&state, "shared.local", None, QuotaAction::DisableSchedule)
            .await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(!schedule_enabled(&pool, schedule_b).await);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn unreadable_schedules_are_logged_and_left_alone(pool: PgPool) {
        let (state, repo_id, schedule_id) = setup_one_schedule(&pool).await;
        pool.close().await;

        let warnings = crate::test_support::warnings_while(enforce_quota_action_in_scope(
            &state,
            QuotaScope::Repo(repo_id),
            Some(schedule_id),
            QuotaAction::BlockBackups,
            QuotaEvidence::Measured,
        ))
        .await;

        assert!(crate::test_support::logged(
            &warnings,
            "failed to list the schedules a quota action may reach"
        ));
    }
    /// A schedule that cannot be disabled is logged, and its agents are not
    /// sent a configuration that still assumes it was.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_that_cannot_be_disabled_is_logged(pool: PgPool) {
        let (state, _repo_id, schedule_id) = setup_one_schedule(&pool).await;
        pool.close().await;

        let errors =
            crate::test_support::warnings_while(disable_schedule_and_push(&state, schedule_id))
                .await;

        assert!(crate::test_support::logged(
            &errors,
            "failed to disable schedule for quota action"
        ));
    }

    /// A size only an agent reported says nothing about the other hosts of a
    /// schedule it shares, so that schedule waits for the server's own
    /// measurement whatever the action is.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_breach_leaves_a_schedule_shared_with_other_hosts_alone(pool: PgPool) {
        let (state, repo_id, shared, own) = setup_two_schedules(&pool).await;
        let agent_id = db::get_agent_by_hostname(&pool, "host-a", None)
            .await
            .unwrap()
            .id;
        let other = db::insert_agent(&pool, "host-b", None, "hash", None, None)
            .await
            .unwrap();
        sqlx::query!(
            "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) VALUES ($1, \
             $2, 1)",
            shared,
            other.id
        )
        .execute(&pool)
        .await
        .unwrap();
        let breach = |reported_action, confirmed_action| QuotaBreach {
            scope: QuotaScope::Repo(repo_id),
            agent_id,
            triggering_schedule_id: Some(shared),
            reported_action,
            confirmed_action,
        };

        enforce_quota_breach(&state, breach(QuotaAction::DisableSchedule, None)).await;
        assert!(schedule_enabled(&pool, shared).await);
        assert!(schedule_enabled(&pool, own).await);

        enforce_quota_breach(&state, breach(QuotaAction::BlockBackups, None)).await;
        assert!(schedule_enabled(&pool, shared).await);
        assert!(!schedule_enabled(&pool, own).await);

        let measured = Some(QuotaAction::DisableSchedule);
        enforce_quota_breach(&state, breach(QuotaAction::DisableSchedule, measured)).await;
        assert!(!schedule_enabled(&pool, shared).await);
    }

    /// A manual backup names no schedule, so a size only its agent reported
    /// falls back to the schedules that run on that agent alone.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_breach_without_a_schedule_stops_the_agents_own(pool: PgPool) {
        let (state, repo_id, schedule_id) = setup_one_schedule(&pool).await;
        let agent_id = db::get_agent_by_hostname(&pool, "host-a", None)
            .await
            .unwrap()
            .id;

        enforce_quota_action_in_scope(
            &state,
            QuotaScope::Repo(repo_id),
            None,
            QuotaAction::DisableSchedule,
            QuotaEvidence::ReportedBy { agent_id },
        )
        .await;

        assert!(!schedule_enabled(&pool, schedule_id).await);
    }
}
