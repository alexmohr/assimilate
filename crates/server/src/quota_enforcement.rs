// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Applies a [`QuotaAction`] once a repo or server quota threshold is breached.
//! `NotifyOnly` is a no-op here since the caller already dispatches a
//! notification for every breach regardless of the configured action.
//!
//! How far an action reaches depends on who vouches for the size that breached
//! the quota ([`QuotaEvidence`]): a size only an agent reported can stop that
//! agent's own schedules, never another host's.

use std::collections::HashSet;

use shared::types::QuotaAction;

use crate::{AppState, config_assembler, db};

/// Who vouches for the size that breached a quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaEvidence {
    /// The server's own `borg info` measurement shows the breach: the action
    /// reaches every schedule in scope.
    Measured,
    /// Only the reporting agent's own figure shows it. An agent can claim any
    /// size, so the action reaches only the schedules that run on it.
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

/// Shared `block_backups`/`disable_schedule` branching for both repo- and server-scoped quota
/// actions. `all_schedule_ids` is every schedule in the breached scope (a repo, or every repo on
/// a shared SSH host) the action may reach; `triggering_schedule_id` is the schedule that ran
/// the backup which crossed the threshold, when known.
///
/// `disable_schedule` falls back to disabling every schedule in scope when
/// `triggering_schedule_id` is `None` (a manual/ad-hoc "run now" backup has no schedule id):
/// otherwise the configured action would silently never fire for manually triggered backups.
async fn enforce_quota_action(
    state: &AppState,
    all_schedule_ids: &[i64],
    triggering_schedule_id: Option<i64>,
    action: QuotaAction,
) {
    match action {
        QuotaAction::NotifyOnly => {}
        QuotaAction::BlockBackups => {
            for &schedule_id in all_schedule_ids {
                disable_schedule_and_push(state, schedule_id).await;
            }
        }
        QuotaAction::DisableSchedule => {
            if let Some(schedule_id) = triggering_schedule_id {
                disable_schedule_and_push(state, schedule_id).await;
            } else {
                tracing::warn!(
                    "quota action disable_schedule has no triggering schedule (manual/ad-hoc \
                     backup); disabling every schedule in scope as a fallback"
                );
                for &schedule_id in all_schedule_ids {
                    disable_schedule_and_push(state, schedule_id).await;
                }
            }
        }
    }
}

async fn schedules_in_scope(state: &AppState, scope: QuotaScope<'_>) -> Option<Vec<i64>> {
    match scope {
        QuotaScope::Repo(repo_id) => {
            match db::list_schedules_for_repo(&state.pool, repo_id).await {
                Ok(schedules) => Some(schedules.into_iter().map(|s| s.id).collect()),
                Err(e) => {
                    tracing::error!(repo_id, error = %e, "failed to list schedules for quota action");
                    None
                }
            }
        }
        QuotaScope::SshHost(ssh_host) => {
            match db::list_schedule_ids_for_ssh_host(&state.pool, ssh_host).await {
                Ok(ids) => Some(ids),
                Err(e) => {
                    tracing::error!(
                        ssh_host,
                        error = %e,
                        "failed to list schedules for server quota action"
                    );
                    None
                }
            }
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
    if matches!(action, QuotaAction::NotifyOnly) {
        return;
    }
    let Some(all_schedule_ids) = schedules_in_scope(state, scope).await else {
        return;
    };
    match evidence {
        QuotaEvidence::Measured => {
            enforce_quota_action(state, &all_schedule_ids, triggering_schedule_id, action).await;
        }
        QuotaEvidence::ReportedBy { agent_id } => {
            let own: HashSet<i64> =
                match db::list_schedule_ids_targeting_agent(&state.pool, agent_id).await {
                    Ok(ids) => ids.into_iter().collect(),
                    Err(e) => {
                        tracing::error!(
                            agent_id,
                            error = %e,
                            "failed to list the agent's schedules for quota action"
                        );
                        return;
                    }
                };
            let reachable: Vec<i64> = all_schedule_ids
                .into_iter()
                .filter(|id| own.contains(id))
                .collect();
            let triggering_schedule_id = triggering_schedule_id.filter(|id| own.contains(id));
            enforce_quota_action(state, &reachable, triggering_schedule_id, action).await;
        }
    }
}

/// Acts on a breach a backup report showed. What the server's own measurement
/// confirms reaches every schedule in scope; what only the agent's figure
/// shows reaches just that agent's schedules.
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
    use crate::db::{InsertRepoParams, ScheduleParams};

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

    async fn insert_test_schedule(pool: &PgPool, repo_id: i64, agent_id: i64, name: &str) -> i64 {
        let schedule = db::insert_schedule(
            pool,
            repo_id,
            &ScheduleParams::for_test(name, "0 3 * * *"),
            None,
        )
        .await
        .unwrap();
        db::insert_schedule_targets(pool, schedule.id, &[(agent_id, 0)])
            .await
            .unwrap();
        schedule.id
    }

    async fn schedule_enabled(pool: &PgPool, schedule_id: i64) -> bool {
        db::get_schedule_by_id(pool, schedule_id)
            .await
            .unwrap()
            .enabled
    }

    /// Shared test setup: build test state and insert an agent, a repo, and one schedule.
    async fn setup_one_schedule(pool: &PgPool) -> (AppState, i64, i64) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = insert_test_repo(pool, "repo-a", "storage.local").await;
        let schedule_id = insert_test_schedule(pool, repo_id, agent.id, "sched-a").await;
        (state, repo_id, schedule_id)
    }

    /// Shared test setup: build test state and insert an agent, a repo, and two schedules.
    async fn setup_two_schedules(pool: &PgPool) -> (AppState, i64, i64, i64) {
        let state = build_test_state(pool.clone());
        let agent = db::insert_agent(pool, "host-a", None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = insert_test_repo(pool, "repo-a", "storage.local").await;
        let schedule_a = insert_test_schedule(pool, repo_id, agent.id, "sched-a").await;
        let schedule_b = insert_test_schedule(pool, repo_id, agent.id, "sched-b").await;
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
        let schedule_a = insert_test_schedule(&pool, repo_a, agent.id, "sched-a").await;
        let schedule_b = insert_test_schedule(&pool, repo_b, agent.id, "sched-b").await;
        let other_schedule = insert_test_schedule(&pool, other_repo, agent.id, "sched-c").await;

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
        let schedule_a = insert_test_schedule(&pool, repo_a, agent.id, "sched-a").await;
        let schedule_b = insert_test_schedule(&pool, repo_b, agent.id, "sched-b").await;

        enforce_server_quota_action(&state, "shared.local", None, QuotaAction::DisableSchedule)
            .await;

        assert!(!schedule_enabled(&pool, schedule_a).await);
        assert!(!schedule_enabled(&pool, schedule_b).await);
    }
}
