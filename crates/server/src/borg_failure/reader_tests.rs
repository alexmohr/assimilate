// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What each reader is told of a failure whose stored text is borg's output.

use axum::{
    Json,
    extract::{Path, Query, State},
};
use shared::types::{AcknowledgedFilter, FindingKind, SystemEventType};
use sqlx::PgPool;

use super::BorgFailure;
use crate::{
    AppState,
    api::{
        archive_growth::{get_archive_growth, recompute_archive_growth},
        archives::get_archive_index_status,
        auth::{AuthUser, RequireAdmin},
        diff::{DiffQuery, diff_archives},
        dryrun::{DryRunRequest, dry_run},
        repos::{destroy_repo, get_repo, list_repos_with_stats},
        stats::{ActivityQuery, dashboard_overview, system_events},
    },
    archive_index::get_or_create_archive_id,
    db,
    error::{ApiError, ApiJson},
    pending::Claim,
    test_support::{
        TEST_CLIENT_IP, build_test_state, grant_repo_view, insert_agent_schedule, insert_auth_user,
        insert_test_repo, install_fake_borg, make_admin,
    },
};

const STORED: &str = "internal error: borg command failed (exit 2): Repository \
                      ssh://backup@storage.local/backups/nightly does not exist.";

struct Readers {
    state: AppState,
    admin: AuthUser,
    viewer: AuthUser,
    repo_id: i64,
}

/// A repository, an admin, and a user who may only view it.
async fn readers(pool: PgPool) -> Readers {
    let state = build_test_state(pool, b"failure-reader-test-key");
    let repo_id = insert_test_repo(&state, "nightly").await;
    let admin = insert_auth_user(&state.pool, "failure-admin").await;
    make_admin(&state.pool, admin.user_id).await;
    let viewer = insert_auth_user(&state.pool, "failure-viewer").await;
    grant_repo_view(&state.pool, viewer.user_id, repo_id).await;
    Readers {
        state,
        admin,
        viewer,
        repo_id,
    }
}

fn safe() -> String {
    BorgFailure::RepositoryMissing.to_string()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_index_shows_borgs_output_to_an_admin_only(pool: PgPool) {
    let fx = readers(pool).await;
    let archive_id = get_or_create_archive_id(&fx.state.pool, fx.repo_id, "daily-1")
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO archive_index_jobs (archive_id, status, error_message) VALUES ($1, $2, $3)",
        archive_id,
        "failed",
        STORED,
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();

    for (user, expected) in [(fx.admin, STORED.to_owned()), (fx.viewer, safe())] {
        let Json(status) = get_archive_index_status(
            State(fx.state.clone()),
            user,
            Path((fx.repo_id, "daily-1".to_owned())),
        )
        .await
        .unwrap();
        assert_eq!(status.error, Some(expected));
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_growth_breakdown_shows_borgs_output_to_an_admin_only(pool: PgPool) {
    let fx = readers(pool).await;
    let archive_id = get_or_create_archive_id(&fx.state.pool, fx.repo_id, "daily-1")
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO archive_growth (archive_id, status) VALUES ($1, 'computing')",
        archive_id,
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();
    sqlx::query!(
        "UPDATE archive_growth SET status = 'failed', finished_at = NOW(), error_message = $2 \
         WHERE archive_id = $1 AND status IN ('pending', 'computing')",
        archive_id,
        STORED,
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();
    let archive = || Path((fx.repo_id, "daily-1".to_owned()));

    for (user, expected) in [(fx.admin, STORED.to_owned()), (fx.viewer.clone(), safe())] {
        let Json(growth) = get_archive_growth(State(fx.state.clone()), user, archive())
            .await
            .unwrap();
        assert_eq!(growth.error, Some(expected));
    }

    // Starting over clears the failure, for a viewer as for anyone.
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg("#!/bin/sh\nexit 0\n").await;
    let _held = fx.state.repo_lock.acquire(fx.repo_id).await;
    let (_, Json(again)) = recompute_archive_growth(State(fx.state.clone()), fx.viewer, archive())
        .await
        .unwrap();
    assert_eq!(again.error, None);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_import_shows_borgs_output_to_an_admin_only(pool: PgPool) {
    let fx = readers(pool).await;
    db::set_repo_import_error(&fx.state.pool, fx.repo_id, Some(STORED))
        .await
        .unwrap();

    for (user, expected) in [(fx.admin, STORED.to_owned()), (fx.viewer, safe())] {
        let state = || State(fx.state.clone());
        let Json(repo) = get_repo(state(), user.clone(), Path(fx.repo_id))
            .await
            .unwrap();
        assert_eq!(repo.import_error.as_ref(), Some(&expected));

        let Json(repos) = list_repos_with_stats(state(), user.clone()).await.unwrap();
        let listed: Vec<_> = repos.into_iter().map(|repo| repo.import_error).collect();
        assert_eq!(listed, [Some(expected.clone())]);

        let Json(overview) = dashboard_overview(state(), user).await.unwrap();
        let reasons: Vec<_> = overview
            .findings
            .into_iter()
            .filter(|finding| finding.kind == FindingKind::RepositoryImportFailed)
            .map(|finding| finding.reason)
            .collect();
        assert_eq!(reasons, [expected]);
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_sync_event_shows_borgs_output_to_an_admin_only(pool: PgPool) {
    let fx = readers(pool).await;
    let message = format!("repo sync failed for 'nightly' after 1.0s: {STORED}");
    db::insert_repo_system_event(
        &fx.state.pool,
        SystemEventType::RepoSyncFailed,
        fx.repo_id,
        &message,
    )
    .await
    .unwrap();

    let limited = format!("repo sync failed for 'nightly' after 1.0s: {}", safe());
    for (user, expected) in [(fx.admin, message), (fx.viewer, limited)] {
        let query = ActivityQuery {
            limit: None,
            days: None,
            limit_per_schedule: None,
            category: None,
            repo_id: None,
            hostname: None,
            schedule_id: None,
            run_id: None,
            acknowledged: AcknowledgedFilter::All,
            report_id: None,
        };
        let Json(events) = system_events(State(fx.state.clone()), user, Query(query))
            .await
            .unwrap();
        let messages: Vec<_> = events.into_iter().map(|event| event.message).collect();
        assert_eq!(messages, [expected]);
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_diff_that_borg_refuses_names_the_cause(pool: PgPool) {
    let fx = readers(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg(
        "#!/bin/sh\necho 'passphrase supplied in BORG_PASSPHRASE is incorrect' >&2\nexit 2\n",
    )
    .await;

    let error = diff_archives(
        State(fx.state),
        fx.viewer,
        Path(fx.repo_id),
        Query(DiffQuery {
            archive1: "monday".to_owned(),
            archive2: "tuesday".to_owned(),
            limit: None,
            offset: None,
        }),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(&error, ApiError::BadGateway(m) if *m == BorgFailure::WrongPassphrase.to_string()),
        "{error:?}"
    );
}

/// The errors of two dry runs the agent answers with `reasons`.
async fn dry_run_errors(fx: &Readers, reasons: [&'static str; 2]) -> Vec<ApiError> {
    let agent = db::insert_agent(&fx.state.pool, "web", None, "hash", None, None)
        .await
        .unwrap();
    let schedule_id =
        insert_agent_schedule(&fx.state.pool, fx.repo_id, agent.id, "nightly run").await;
    let (tx, mut requests) = tokio::sync::mpsc::channel(4);
    fx.state
        .registry
        .register(agent.id, tx, false, None, None)
        .await;
    let mut errors = Vec::new();
    for reason in reasons {
        let answer = async {
            let request = serde_json::to_value(requests.recv().await.unwrap()).unwrap();
            let id = request.pointer("/payload/request_id").unwrap();
            let id = id.as_str().unwrap();
            let claim = fx.state.pending_dryruns.claim(id, agent.id).await;
            assert!(matches!(&claim, Claim::Claimed(_)));
            if let Claim::Claimed(tx) = claim {
                tx.send((Vec::new(), 0, Some(reason.to_owned()))).unwrap();
            }
        };
        let run = dry_run(
            State(fx.state.clone()),
            fx.viewer.clone(),
            Path(fx.repo_id),
            ApiJson(DryRunRequest { schedule_id }),
        );
        let (result, ()) = tokio::join!(run, answer);
        errors.push(result.unwrap_err());
    }
    errors
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_dry_run_names_a_known_cause(pool: PgPool) {
    let fx = readers(pool).await;

    let errors = dry_run_errors(&fx, ["Connection refused", "borg is not installed"]).await;

    assert!(
        matches!(
            errors.as_slice(),
            [ApiError::BadGateway(known), ApiError::Internal(other)]
                if *known == BorgFailure::HostUnreachable.to_string()
                    && other.contains("borg is not installed")
        ),
        "{errors:?}"
    );
}

/// Deleting a repository from disk is an admin's action, so the admin is told
/// what the host answered.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn an_admin_is_told_why_a_repository_could_not_be_deleted_from_disk(pool: PgPool) {
    let fx = readers(pool).await;
    let repo = db::get_repo_by_id(&fx.state.pool, fx.repo_id)
        .await
        .unwrap();
    // Nothing listens on this port.
    db::repo_hosts::update_repo_host_address(&fx.state.pool, repo.repo_host_id, "127.0.0.1", 1)
        .await
        .unwrap();

    let error = destroy_repo(
        State(fx.state),
        RequireAdmin(fx.admin),
        TEST_CLIENT_IP,
        Path(fx.repo_id),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(&error, ApiError::AdminActionFailed(m) if m.starts_with("failed to delete repository from disk: ")),
        "{error:?}"
    );
}
