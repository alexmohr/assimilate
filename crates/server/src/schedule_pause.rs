// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Pausing every schedule until a chosen time.
//!
//! The pause is one timestamp in `system_settings`, so it survives a restart
//! and ends without anyone having to end it. While it lasts no scheduled run
//! starts; a run already under way finishes, and a run a person starts goes
//! ahead.
//!
//! Nothing is queued meanwhile. A schedule whose time comes keeps its
//! `next_run_at` in the past and so stays due, and a catch-up that comes up
//! makes its schedule due instead of running. Either way the schedule runs
//! once when the pause ends, however many occurrences it covered.

use shared::time::{SignedDuration, Timestamp};
use sqlx::PgPool;

use crate::{catch_up::has_room_before_next_run, db, error::ApiError};

/// The longest pause: past a long holiday, short of a switch someone forgot.
const MAX_PAUSE: SignedDuration = SignedDuration::from_hours(90 * 24);

/// Why a pause was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidPause {
    /// It would already be over.
    #[error("the pause must end in the future")]
    NotInFuture,
    /// It would last longer than [`MAX_PAUSE`].
    #[error("schedules can be paused for at most {} days", MAX_PAUSE.as_hours() / 24)]
    TooLong,
}

impl From<InvalidPause> for ApiError {
    fn from(e: InvalidPause) -> Self {
        Self::BadRequest(e.to_string())
    }
}

/// When the pause in force at `now` ends, or `None` when there is none.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn paused_until(pool: &PgPool, now: Timestamp) -> Result<Option<Timestamp>, ApiError> {
    Ok(db::schedule_pause::get(pool)
        .await?
        .filter(|until| *until > now))
}

/// Pauses every schedule until `until`, replacing a pause already in force.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if `until` is not in the future or too
/// far in it, and [`ApiError::Database`] if the database query fails.
pub async fn pause(pool: &PgPool, until: Timestamp, now: Timestamp) -> Result<(), ApiError> {
    if until <= now {
        return Err(InvalidPause::NotInFuture.into());
    }
    if until.since(now) > MAX_PAUSE {
        return Err(InvalidPause::TooLong.into());
    }
    db::schedule_pause::set(pool, until).await
}

/// Ends the pause in force, if there is one. The next scheduler tick then
/// treats it like one that ran out.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn resume(pool: &PgPool, now: Timestamp) -> Result<(), ApiError> {
    if paused_until(pool, now).await?.is_some() {
        db::schedule_pause::set(pool, now).await?;
    }
    Ok(())
}

/// Whether a pause keeps the scheduler from starting anything at `now`.
///
/// The first call after a pause ran out settles what it held back, whether
/// or not the server was running at that moment.
///
/// # Errors
///
/// Returns an error if a database query fails or the timezone setting is
/// invalid.
pub(crate) async fn holds_schedules(pool: &PgPool, now: Timestamp) -> Result<bool, ApiError> {
    let Some(until) = db::schedule_pause::get(pool).await? else {
        return Ok(false);
    };
    if until > now {
        return Ok(true);
    }
    let tz = db::get_schedule_timezone(pool).await?;
    let ended = db::schedule_pause::end(pool, until, |held| {
        skipped_to(held, until, now, &tz).inspect(|next| {
            tracing::info!(
                schedule_id = held.schedule_id,
                next_run_at = %next,
                "pause over: not catching up, the next scheduled run is too close"
            );
        })
    })
    .await?;
    // Not ended when a new pause replaced it in between: the next tick looks
    // again.
    tracing::info!(paused_until = %until, ended, "the pause of all schedules ran out");
    Ok(!ended)
}

/// The run a schedule held back by a pause waits for instead of running at
/// once: its next regular one, when that is closer than the schedule's
/// catch-up floor. `None` when it is to run now.
///
/// Counted from the end of the pause, not from `now`: an occurrence since
/// then was not paused, so a schedule must not skip past it.
fn skipped_to(
    held: &db::schedule_pause::HeldSchedule,
    until: Timestamp,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> Option<Timestamp> {
    // An occurrence at the very moment the pause ends is not part of it.
    let from = until.saturating_sub(SignedDuration::from_secs(1));
    // One that cannot be worked out stays due, for the scheduler to report.
    let next = shared::schedule::calculate_next_run(&held.cron_expression, from, tz).ok()?;
    (!has_room_before_next_run(Some(next), held.min_lead_minutes, now)).then_some(next)
}

/// Turns a catch-up of `schedule_id` into a run once the pause ends, if there
/// is a pause. Returns whether it did; the caller then starts nothing.
///
/// A pause that cannot be read holds nothing back: a backup too many is the
/// lesser harm.
pub(crate) async fn defer_catch_up(pool: &PgPool, schedule_id: i64, now: Timestamp) -> bool {
    match try_defer_catch_up(pool, schedule_id, now).await {
        Ok(deferred) => deferred,
        Err(e) => {
            tracing::error!(
                schedule_id,
                error = %e,
                "could not hold a catch-up run back for the pause; running it now"
            );
            false
        }
    }
}

async fn try_defer_catch_up(
    pool: &PgPool,
    schedule_id: i64,
    now: Timestamp,
) -> Result<bool, ApiError> {
    let Some(until) = paused_until(pool, now).await? else {
        return Ok(false);
    };
    db::schedule_pause::make_due(pool, schedule_id, now).await?;
    tracing::info!(
        schedule_id,
        paused_until = %until,
        "catch-up run: schedules are paused, running it when the pause ends"
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use shared::time::hours;

    use super::*;
    use crate::db::schedule_pause::HeldSchedule;

    fn at(hour: i8, minute: i8) -> Timestamp {
        Timestamp::utc(2026, 9, 6, hour, minute, 0).unwrap()
    }

    fn skipped(cron: &str, until: Timestamp, now: Timestamp) -> Option<Timestamp> {
        let held = HeldSchedule {
            schedule_id: 1,
            cron_expression: cron.to_owned(),
            min_lead_minutes: 120,
        };
        skipped_to(&held, until, now, &jiff::tz::TimeZone::UTC)
    }

    #[test]
    fn a_held_run_starts_when_the_next_one_is_far_off() {
        assert_eq!(skipped("0 2 * * *", at(9, 0), at(9, 1)), None);
    }

    #[test]
    fn a_held_run_gives_way_to_the_next_one_when_that_is_close() {
        assert_eq!(skipped("0 10 * * *", at(9, 0), at(9, 1)), Some(at(10, 0)));
    }

    /// The app was off when the pause ended, and an occurrence went by since:
    /// that one was not paused, so the schedule is due for it, not for the
    /// one after.
    #[test]
    fn an_occurrence_since_the_pause_ended_is_not_skipped() {
        assert_eq!(skipped("0 * * * *", at(9, 30), at(12, 5)), Some(at(10, 0)));
        // Nor the one at the moment it ends.
        assert_eq!(skipped("0 * * * *", at(9, 0), at(9, 1)), Some(at(9, 0)));
    }

    #[test]
    fn a_schedule_without_a_next_run_stays_due() {
        assert_eq!(skipped("not a cron", at(9, 0), at(9, 1)), None);
    }

    /// A nightly backup, due `next_run_at`.
    async fn schedule(pool: &PgPool, cron: &str, next_run_at: Timestamp) -> i64 {
        let state = crate::test_support::build_test_state(pool.clone(), b"pause-test-key");
        let repo_id = crate::test_support::insert_test_repo(&state, "pause-repo").await;
        let schedule = db::insert_schedule(
            pool,
            repo_id,
            &db::ScheduleParams::for_test("p", cron),
            None,
        )
        .await
        .unwrap();
        db::set_next_run_at(pool, schedule.id, next_run_at)
            .await
            .unwrap();
        schedule.id
    }

    async fn next_run(pool: &PgPool, schedule_id: i64) -> Option<Timestamp> {
        db::get_schedule_by_id(pool, schedule_id)
            .await
            .unwrap()
            .next_run_at
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_pause_holds_until_its_time_and_then_ends_by_itself(pool: PgPool) {
        let due = at(2, 0);
        let nightly = schedule(&pool, "0 2 * * *", due).await;
        assert!(!holds_schedules(&pool, at(1, 0)).await.unwrap());

        pause(&pool, at(9, 0), at(1, 0)).await.unwrap();

        assert_eq!(
            paused_until(&pool, at(8, 59)).await.unwrap(),
            Some(at(9, 0))
        );
        assert!(holds_schedules(&pool, at(8, 59)).await.unwrap());
        assert_eq!(paused_until(&pool, at(9, 0)).await.unwrap(), None);
        assert!(!holds_schedules(&pool, at(9, 0)).await.unwrap());
        // Held, not lost: still due, once.
        assert_eq!(next_run(&pool, nightly).await, Some(due));
        assert_eq!(db::schedule_pause::get(&pool).await.unwrap(), None);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_held_run_too_close_to_the_next_one_is_left_to_it(pool: PgPool) {
        let morning = schedule(&pool, "0 10 * * *", at(9, 0).saturating_sub(hours(23))).await;
        pause(&pool, at(9, 0), at(1, 0)).await.unwrap();

        assert!(!holds_schedules(&pool, at(9, 1)).await.unwrap());

        assert_eq!(next_run(&pool, morning).await, Some(at(10, 0)));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resuming_ends_the_pause_at_once(pool: PgPool) {
        resume(&pool, at(1, 0)).await.unwrap();
        assert_eq!(db::schedule_pause::get(&pool).await.unwrap(), None);

        pause(&pool, at(9, 0), at(1, 0)).await.unwrap();
        resume(&pool, at(3, 0)).await.unwrap();

        assert_eq!(paused_until(&pool, at(3, 0)).await.unwrap(), None);
        assert!(!holds_schedules(&pool, at(3, 0)).await.unwrap());
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_a_pause_that_ends_in_the_near_future_is_accepted(pool: PgPool) {
        let now = at(9, 0);
        for (until, refusal) in [
            (now, InvalidPause::NotInFuture),
            (
                now.saturating_add(hours(90 * 24 + 1)),
                InvalidPause::TooLong,
            ),
        ] {
            let refused = pause(&pool, until, now).await.unwrap_err();
            assert_eq!(
                refused.to_string(),
                ApiError::from(refusal).to_string(),
                "{until}"
            );
        }
        assert_eq!(
            InvalidPause::TooLong.to_string(),
            "schedules can be paused for at most 90 days"
        );
        assert_eq!(db::schedule_pause::get(&pool).await.unwrap(), None);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_during_a_pause_makes_its_schedule_due(pool: PgPool) {
        let regular = at(20, 0);
        let nightly = schedule(&pool, "0 20 * * *", regular).await;
        assert!(!defer_catch_up(&pool, nightly, at(3, 0)).await);
        assert_eq!(next_run(&pool, nightly).await, Some(regular));

        pause(&pool, at(9, 0), at(1, 0)).await.unwrap();
        assert!(defer_catch_up(&pool, nightly, at(3, 0)).await);
        assert_eq!(next_run(&pool, nightly).await, Some(at(3, 0)));
        // A second one changes nothing: still one run.
        assert!(defer_catch_up(&pool, nightly, at(4, 0)).await);
        assert_eq!(next_run(&pool, nightly).await, Some(at(3, 0)));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_pause_that_cannot_be_read_holds_no_catch_up_back(pool: PgPool) {
        pool.close().await;
        assert!(!defer_catch_up(&pool, 1, at(3, 0)).await);
    }
}
