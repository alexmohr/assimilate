// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::offsite::OffsiteCopyOutcome;
use sqlx::PgPool;

use super::*;
use crate::{
    api::offsite::tests::admin,
    test_support::{build_test_state, insert_test_repo},
};

fn request(target_repo_id: i64) -> UpdateRepoCopyRequest {
    UpdateRepoCopyRequest {
        target_repo_id,
        enabled: true,
        after_backup: true,
        cron_expression: "0 5 * * *".to_owned(),
        max_lag_hours: Some(48),
    }
}

async fn save(
    state: &AppState,
    repo_id: i64,
    req: UpdateRepoCopyRequest,
) -> Result<RepoCopyResponse, ApiError> {
    let Json(saved) =
        update_repo_copy(State(state.clone()), admin(), Path(repo_id), ApiJson(req)).await?;
    Ok(saved.unwrap())
}

async fn fetch(state: &AppState, repo_id: i64) -> Result<Option<RepoCopyResponse>, ApiError> {
    let Json(found) = get_repo_copy(State(state.clone()), admin(), Path(repo_id)).await?;
    Ok(found)
}

async fn three_repos(pool: PgPool) -> (AppState, [i64; 3]) {
    let state = build_test_state(pool, b"repo-copies-api-test-key-mat-32b");
    let ids = [
        insert_test_repo(&state, "first").await,
        insert_test_repo(&state, "second").await,
        insert_test_repo(&state, "third").await,
    ];
    (state, ids)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_is_set_up_changed_and_turned_off(pool: PgPool) {
    let (state, [first, second, third]) = three_repos(pool).await;
    assert!(fetch(&state, first).await.unwrap().is_none());

    let saved = save(&state, first, request(second)).await.unwrap();
    assert_eq!(saved.target_repo_name, "second");
    assert!(saved.enabled && saved.after_backup && !saved.behind);
    assert_eq!(saved.activity, RepoCopyActivity::Idle);
    assert!(saved.next_run_at.unwrap() > Timestamp::now());
    assert_eq!((saved.copied_archives, saved.target_bytes), (0, None));

    let long_ago = Timestamp::from_unix_secs(1_700_000_000).unwrap();
    repo_copies::record_success(&state.pool, first, long_ago)
        .await
        .unwrap();
    let mut off = request(second);
    off.enabled = false;
    let changed = save(&state, first, off).await.unwrap();
    assert_eq!(changed.last_outcome, Some(OffsiteCopyOutcome::Ok));
    assert!(changed.lag_secs.unwrap() > 48 * 3600);
    assert!(!changed.behind && changed.next_run_at.is_none());
    assert!(save(&state, first, request(second)).await.unwrap().behind);

    let moved = save(&state, first, request(third)).await.unwrap();
    assert_eq!(moved.last_synced_at, None, "another target starts over");

    let delete = || delete_repo_copy(State(state.clone()), admin(), Path(first));
    assert_eq!(delete().await.unwrap(), StatusCode::NO_CONTENT);
    assert!(matches!(delete().await, Err(ApiError::NotFound(_))));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn settings_that_cannot_work_are_refused(pool: PgPool) {
    let (state, [first, second, third]) = three_repos(pool).await;
    let bad = |result| matches!(result, Err(ApiError::BadRequest(_)));
    assert!(bad(save(&state, first, request(first)).await));
    let mut req = request(second);
    req.max_lag_hours = Some(0);
    assert!(bad(save(&state, first, req).await));
    let mut req = request(second);
    req.cron_expression = "soon".to_owned();
    assert!(bad(save(&state, first, req).await));

    let unknown = |result| matches!(result, Err(ApiError::NotFound(_)));
    assert!(unknown(save(&state, first, request(404)).await));
    assert!(unknown(save(&state, 404, request(first)).await));

    save(&state, first, request(second)).await.unwrap();
    save(&state, second, request(third)).await.unwrap();
    for (from, to) in [(second, first), (third, first)] {
        let circle = save(&state, from, request(to)).await;
        assert!(matches!(circle, Err(ApiError::Conflict(_))), "{from} {to}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn copying_now_needs_a_copy_and_runs_once_at_a_time(pool: PgPool) {
    let (state, [first, second, _]) = three_repos(pool).await;
    let copy = || run_repo_copy(State(state.clone()), admin(), Path(first));
    assert!(matches!(copy().await, Err(ApiError::NotFound(_))));

    save(&state, first, request(second)).await.unwrap();
    // The run waits for this one, so it is still there for the second call.
    let busy = state.repo_lock.acquire(second).await;
    assert_eq!(copy().await.unwrap(), StatusCode::ACCEPTED);
    let shown = fetch(&state, first).await.unwrap().unwrap();
    assert_eq!(shown.activity, RepoCopyActivity::Running);
    assert!(matches!(copy().await, Err(ApiError::Conflict(_))));
    drop(busy);
}
