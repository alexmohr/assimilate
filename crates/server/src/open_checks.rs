// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps the record of open checks and verifies ([`crate::db::open_checks`]) in step
//! with what becomes of them. A failure is logged and never keeps one from
//! running.

use sqlx::PgPool;

use crate::{
    db::open_checks::{self, QueuedCheck},
    error::ApiError,
    power::RunEventSite,
};

fn logged<T: Default>(what: &str, outcome: Result<T, ApiError>) -> T {
    outcome.unwrap_or_else(|e| {
        tracing::error!(error = %e, "failed to {what}");
        T::default()
    })
}

/// Records whether `site`'s check went to its agent.
pub(crate) async fn set_sent(pool: &PgPool, site: RunEventSite<'_>, sent: bool) {
    let marked = open_checks::set_sent(pool, site.run_id, site.agent_id, site.repo_id, sent).await;
    logged("record that a check was sent", marked);
}

/// Calls off the checks of `schedule_id` that wait for `agent_id`.
pub(crate) async fn cancel_unsent(pool: &PgPool, agent_id: i64, repo_id: i64, schedule_id: i64) {
    let cancelled = open_checks::cancel_unsent(pool, agent_id, repo_id, schedule_id).await;
    logged("cancel queued checks", cancelled);
}

/// The checks a person asked for that wait for `agent_id`.
pub(crate) async fn queued_for_agent(pool: &PgPool, agent_id: i64) -> Vec<QueuedCheck> {
    let queued = open_checks::queued_for_agent(pool, agent_id).await;
    logged("look up the checks queued for an agent", queued)
}

/// Closes what `agent_id` was checking on `repo_id`, now that it has reported.
pub(crate) async fn close_reported(pool: &PgPool, agent_id: i64, repo_id: i64) {
    let closed = open_checks::close_reported(pool, agent_id, repo_id).await;
    logged("close a finished check", closed);
}

/// Closes a run whose dispatch is over.
pub(crate) async fn close_run(pool: &PgPool, run_id: &str) {
    logged(
        "close a check run",
        open_checks::close_run(pool, run_id).await,
    );
}

/// Drops the checks a previous server process left open.
pub(crate) async fn drop_interrupted(pool: &PgPool) {
    logged(
        "drop interrupted checks",
        open_checks::drop_interrupted(pool).await,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database that cannot be reached is logged and stops nothing.
    #[tokio::test]
    async fn a_failing_database_is_logged() {
        let pool = PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        pool.close().await;

        let (queued, logs) = crate::test_support::formatted_logs_while(async {
            cancel_unsent(&pool, 1, 1, 1).await;
            queued_for_agent(&pool, 1).await
        })
        .await;

        assert_eq!(queued, []);
        for expected in [
            "failed to cancel queued checks",
            "failed to look up the checks queued for an agent",
        ] {
            assert!(logs.contains(expected), "{expected}: {logs}");
        }
    }
}
