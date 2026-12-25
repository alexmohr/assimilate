// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The stored end of the pause over every schedule; see
//! [`crate::schedule_pause`] for what it means.

use shared::time::Timestamp;
use sqlx::PgPool;

use super::settings::{get_parsed_setting, set_setting};
use crate::error::ApiError;

/// The `system_settings` key holding when the pause ends, as RFC 3339.
const KEY: &str = "schedules_paused_until";

/// A schedule whose time came while schedules were paused.
#[derive(Debug, Clone)]
pub struct HeldSchedule {
    /// The schedule.
    pub schedule_id: i64,
    /// Its cron expression.
    pub cron_expression: String,
    /// How much time must be left before its next run for a missed one to
    /// still be caught up.
    pub min_lead_minutes: i32,
}

/// When the stored pause ends; it may be over already.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get(pool: &PgPool) -> Result<Option<Timestamp>, ApiError> {
    get_parsed_setting(pool, KEY).await
}

/// Stores when the pause ends.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn set(pool: &PgPool, until: Timestamp) -> Result<(), ApiError> {
    set_setting(pool, KEY, &until.to_rfc3339()).await
}

/// Forgets the pause that ended at `until` and moves on each schedule it held
/// back for which `move_to` names a later run; the others stay due. Returns
/// `false`, having changed nothing, when another pause has replaced it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn end(
    pool: &PgPool,
    until: Timestamp,
    move_to: impl Fn(&HeldSchedule) -> Option<Timestamp>,
) -> Result<bool, ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    let deleted = sqlx::query!(
        "DELETE FROM system_settings WHERE key = $1 AND value = $2",
        KEY,
        until.to_rfc3339(),
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    if deleted.rows_affected() == 0 {
        return Ok(false);
    }
    let held = sqlx::query_as!(
        HeldSchedule,
        "SELECT id AS schedule_id, cron_expression, catch_up_min_lead_minutes AS min_lead_minutes \
         FROM schedules WHERE enabled = true AND next_run_at < $1 ORDER BY id FOR UPDATE",
        until,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    let (ids, next_runs): (Vec<i64>, Vec<Timestamp>) = held
        .iter()
        .filter_map(|schedule| move_to(schedule).map(|next| (schedule.schedule_id, next)))
        .unzip();
    sqlx::query!(
        "UPDATE schedules s SET next_run_at = moved.next_run_at FROM UNNEST($1::BIGINT[], \
         $2::TIMESTAMPTZ[]) AS moved(id, next_run_at) WHERE s.id = moved.id",
        &ids,
        &next_runs as &[Timestamp],
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    tx.commit().await.map_err(ApiError::Database)?;
    Ok(true)
}

/// Makes `schedule_id` due at `now`, unless it already is, so it runs as soon
/// as the pause ends.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn make_due(pool: &PgPool, schedule_id: i64, now: Timestamp) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE schedules SET next_run_at = LEAST(next_run_at, $2) WHERE id = $1",
        schedule_id,
        now,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_pause_replaced_in_the_meantime_is_not_ended(pool: PgPool) {
        let old = Timestamp::utc(2026, 9, 6, 9, 0, 0).unwrap();
        let new = Timestamp::utc(2026, 9, 7, 9, 0, 0).unwrap();
        set(&pool, new).await.unwrap();

        assert!(!end(&pool, old, |_| None).await.unwrap());

        assert_eq!(get(&pool).await.unwrap(), Some(new));
    }
}
