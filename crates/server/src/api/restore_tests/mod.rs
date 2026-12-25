// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where the restore tests of each schedule target stand, and starting one
//! now.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{restore_test::RestoreTestTarget, time::Timestamp};

use super::{
    auth::AuthUser,
    permissions::{administers_every_repo, check_repo_permission},
    read_scope::{readable_repos, visible_agents},
    schedules::schedule_the_caller_may_run,
};
use crate::{
    AppState, borg_failure,
    db::{
        self,
        restore_tests::{TargetTests, Wanted},
    },
    error::ApiError,
    restore_tests,
};

/// The restore tests of every schedule target `auth` may see. Why one did not
/// pass can name files of the archive and repository addresses, so whoever
/// does not administer the repositories gets the known cause at most.
pub(super) async fn visible_targets(
    state: &AppState,
    auth: &AuthUser,
) -> Result<Vec<TargetTests>, ApiError> {
    let (targets, repos, agents, sees_detail) = tokio::try_join!(
        db::restore_tests::list_targets(&state.pool),
        readable_repos(&state.pool, auth.principal()),
        visible_agents(&state.pool, auth.principal()),
        administers_every_repo(&state.pool, auth),
    )?;
    Ok(targets
        .into_iter()
        .filter(|t| repos.allows(t.repo_id) && agents.allows(t.agent_id))
        .map(|t| TargetTests {
            last_error: t
                .last_error
                .map(|error| borg_failure::for_reader(error, sees_detail)),
            ..t
        })
        .collect())
}

#[utoipa::path(
    get,
    path = "/api/restore-tests",
    tag = "Restore tests",
    operation_id = "listRestoreTests",
    description = "Where the restore tests stand, one entry per host and repository of every \
                   backup schedule that runs them.",
    responses(
        (status = 200, description = "The targets that are tested", body = Vec<RestoreTestTarget>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn list_restore_tests(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<RestoreTestTarget>>, ApiError> {
    let now = Timestamp::now();
    let targets = visible_targets(&state, &auth).await?;
    Ok(Json(
        targets
            .into_iter()
            .map(|tests| restore_tests::describe(tests, now))
            .collect(),
    ))
}

#[utoipa::path(
    post,
    path = "/api/schedules/{id}/restore-test",
    tag = "Restore tests",
    operation_id = "runRestoreTestNow",
    description = "Tests the newest archive of every host and repository of the schedule now, \
                   without waiting for the interval. Each test waits for its repository to be \
                   free.",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 202, description = "The tests were started"),
        (status = 400, description = "The schedule does not test its archives"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "There is no archive to test, or its test is under way"),
    )
)]
/// # Errors
///
/// Returns an error if the caller may not run the schedule, or there is
/// nothing to test.
pub async fn run_restore_test_now(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let schedule = schedule_the_caller_may_run(&state.pool, &auth, id).await?;
    if schedule.restore_test_interval_days == 0 {
        return Err(ApiError::BadRequest(
            "restore tests are off for this schedule: set how often they run first".into(),
        ));
    }
    let targets = db::restore_tests::testable_targets(&state.pool, Wanted::Schedule(id)).await?;
    // Like a manual run, a test works on each of the repositories.
    for target in &targets {
        check_repo_permission(&state.pool, &auth, target.repo_id, |p| {
            p.can_modify_schedules
        })
        .await?;
    }
    let mut started = false;
    for target in targets {
        started |= restore_tests::start(&state, target).await?;
    }
    if started {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError::Conflict(
            "there is no archive of this schedule to test, or its test is already under way".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use shared::restore_test::RestoreTestState;
    use sqlx::PgPool;

    use super::*;
    use crate::{
        restore_tests::tests::{Fixture, set_interval},
        test_support::{grant_repo_view, insert_auth_user, make_admin},
    };

    async fn listed(fixture: &Fixture, auth: &AuthUser) -> Vec<RestoreTestTarget> {
        list_restore_tests(State(fixture.state.clone()), auth.clone())
            .await
            .unwrap()
            .0
    }

    async fn run(fixture: &Fixture, auth: &AuthUser) -> Result<StatusCode, ApiError> {
        run_restore_test_now(
            State(fixture.state.clone()),
            auth.clone(),
            Path(fixture.schedule_id),
        )
        .await
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_the_tests_of_readable_repositories_are_listed(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
        let pool = &fixture.state.pool;
        let reader = insert_auth_user(pool, "reader").await;
        assert_eq!(listed(&fixture, &reader).await.len(), 0);
        grant_repo_view(pool, reader.user_id, fixture.repo_id).await;
        let shown = listed(&fixture, &reader).await;
        let states: Vec<_> = shown.iter().map(|t| (&*t.hostname, t.state)).collect();
        assert_eq!(states, [("web-01", RestoreTestState::Pending)]);

        // Reading does not let anyone start one.
        assert!(run(&fixture, &reader).await.is_err());

        set_interval(pool, fixture.schedule_id, 0).await;
        assert_eq!(listed(&fixture, &reader).await.len(), 0);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_list_that_cannot_be_read_is_an_error(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
        let reader = insert_auth_user(&fixture.state.pool, "reader").await;
        fixture.state.pool.close().await;
        let listed = list_restore_tests(State(fixture.state.clone()), reader).await;
        assert!(matches!(listed, Err(ApiError::Database(_))));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_test_starts_on_request_while_there_is_something_to_test(pool: PgPool) {
        let fixture = Fixture::indexed(pool).await;
        let pool = &fixture.state.pool;
        let admin = insert_auth_user(pool, "admin").await;
        make_admin(pool, admin.user_id).await;

        assert_eq!(run(&fixture, &admin).await.unwrap(), StatusCode::ACCEPTED);
        assert!(listed(&fixture, &admin).await.iter().any(|t| t.running));
        let error = run(&fixture, &admin).await.unwrap_err();
        assert!(matches!(error, ApiError::Conflict(_)), "{error}");

        set_interval(pool, fixture.schedule_id, 0).await;
        let error = run(&fixture, &admin).await.unwrap_err();
        assert!(matches!(error, ApiError::BadRequest(_)), "{error}");
        fixture.state.shutdown_token.cancel();
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_an_admin_reads_what_exactly_failed(pool: PgPool) {
        let mut fixture = Fixture::indexed(pool).await;
        let pool = &fixture.state.pool.clone();
        let admin = insert_auth_user(pool, "admin").await;
        make_admin(pool, admin.user_id).await;
        let reader = insert_auth_user(pool, "reader").await;
        grant_repo_view(pool, reader.user_id, fixture.repo_id).await;
        fixture.fail("etc/shadow: size differs").await;

        let error = |mut shown: Vec<RestoreTestTarget>| shown.remove(0).last_error.unwrap();
        assert_eq!(
            error(listed(&fixture, &admin).await),
            "etc/shadow: size differs"
        );
        let masked = error(listed(&fixture, &reader).await);
        assert!(!masked.contains("shadow"), "{masked}");
    }

    /// Whoever may change the schedule through one of its repositories may
    /// not use another one they have no say in.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_test_needs_a_say_in_every_repository(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
        let pool = &fixture.state.pool;
        let user = insert_auth_user(pool, "manager").await;
        let other = crate::test_support::insert_test_repo(&fixture.state, "offsite").await;
        fixture.back_up_to(other).await;
        crate::db::upsert_repo_permission(
            pool,
            &crate::db::UpsertRepoPermissionParams {
                user_id: user.user_id,
                repo_id: fixture.repo_id,
                can_view: true,
                can_backup: true,
                can_modify_schedules: true,
                can_extract: false,
                can_delete: false,
            },
        )
        .await
        .unwrap();
        assert!(run(&fixture, &user).await.is_err());
        assert!(!fixture.tests().await.running);
    }
}
