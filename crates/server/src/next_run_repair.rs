// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Gives enabled schedules that have no next run one, at startup.
//!
//! The scheduler only looks at schedules with a next run. Creating a schedule
//! and enabling one both set it, but importing a configuration did not, so an
//! imported schedule showed as enabled and never ran. A disabled schedule
//! gets its next run when it is enabled, and one whose cron expression cannot
//! be read has none until it is corrected; both are left alone.

use shared::{schedule::calculate_next_run, time::Timestamp};
use sqlx::PgPool;

use crate::{db, error::ApiError};

/// Schedules the next occurrence of every enabled schedule that has none, and
/// logs what it did. None of them runs before that occurrence.
pub async fn run(pool: PgPool) {
    match repair(&pool).await {
        Ok(0) => {}
        Ok(repaired) => tracing::info!(repaired, "gave enabled schedules their missing next run"),
        Err(e) => tracing::error!(error = %e, "could not give schedules their missing next run"),
    }
}

/// Returns how many schedules were given a next run.
async fn repair(pool: &PgPool) -> Result<usize, ApiError> {
    let missing = db::list_enabled_schedules_without_next_run(pool).await?;
    let timezone = db::get_schedule_timezone(pool).await?;
    let now = Timestamp::now();
    let mut repaired: usize = 0;
    for (schedule_id, cron_expression) in missing {
        match calculate_next_run(&cron_expression, now, &timezone) {
            Ok(next) => {
                db::set_missing_next_run_at(pool, schedule_id, next).await?;
                repaired = repaired.saturating_add(1);
            }
            Err(e) => {
                tracing::warn!(schedule_id, error = %e, "schedule has no next run and cannot run");
            }
        }
    }
    Ok(repaired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{build_test_state, insert_test_repo, logged, warnings_while};

    async fn next_run(pool: &PgPool, id: i64) -> Option<Timestamp> {
        db::get_schedule_by_id(pool, id).await.unwrap().next_run_at
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_enabled_schedule_without_a_next_run_gets_one(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"next-run-repair-test-key");
        let repo_id = insert_test_repo(&state, "repair-repo").await;
        let mut ids = Vec::new();
        for (name, cron_expression, enabled) in [
            ("enabled", "0 3 * * *", true),
            ("disabled", "0 3 * * *", false),
            ("unreadable", "every now and then", true),
        ] {
            let params = db::ScheduleParams {
                enabled,
                ..db::ScheduleParams::for_test(name, cron_expression)
            };
            let schedule = db::insert_schedule(&pool, repo_id, &params, None)
                .await
                .unwrap();
            ids.push(schedule.id);
        }
        let [enabled, disabled, unreadable] = ids.as_slice() else {
            panic!("three schedules")
        };

        let warnings = warnings_while(run(pool.clone())).await;

        let repaired = next_run(&pool, *enabled).await.unwrap();
        assert!(repaired > Timestamp::now());
        assert_eq!(next_run(&pool, *disabled).await, None);
        assert_eq!(next_run(&pool, *unreadable).await, None);
        assert!(logged(&warnings, "schedule has no next run and cannot run"));

        // A second start finds nothing left to do.
        run(pool.clone()).await;
        assert_eq!(next_run(&pool, *enabled).await, Some(repaired));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_repair_is_logged(pool: PgPool) {
        pool.close().await;
        let warnings = warnings_while(run(pool)).await;
        assert!(logged(
            &warnings,
            "could not give schedules their missing next run"
        ));
    }
}
