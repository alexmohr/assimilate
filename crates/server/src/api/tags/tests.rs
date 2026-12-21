// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Every tag change is recorded in the audit log, from the caller's address.

use shared::audit::AuditEvent;
use sqlx::PgPool;

use super::*;
use crate::{
    api::audit_trail::AuditTarget,
    test_support::{
        TEST_CLIENT_IP, assert_audited, build_test_state, grant_repo_view, insert_auth_user,
        insert_test_repo,
    },
};

/// An administrator, who may manage every tag and read every repository.
async fn insert_admin(state: &AppState) -> AuthUser {
    let auth = insert_auth_user(&state.pool, "tag-admin").await;
    let roles = db::list_roles(&state.pool).await.unwrap();
    let role = roles.iter().find(|role| role.name == "admin").unwrap();
    db::set_user_roles(&state.pool, auth.user_id, &[role.id])
        .await
        .unwrap();
    auth
}

async fn create(state: &AppState, admin: &AuthUser, name: &str, scope: &str) -> TagResponse {
    let (_, Json(tag)) = create_tag(
        State(state.clone()),
        RequireAdmin(admin.clone()),
        TEST_CLIENT_IP,
        ApiJson(CreateTagRequest {
            name: name.to_owned(),
            color: None,
            scope: scope.to_owned(),
        }),
    )
    .await
    .unwrap();
    tag
}

/// Records a successful backup to `repo_id` that created `archive_name`, so
/// the server knows the archive without having indexed it.
async fn report_archive(state: &AppState, repo_id: i64, archive_name: &str) {
    let agent = db::insert_agent(
        &state.pool,
        &format!("{archive_name}-{repo_id}"),
        None,
        "hash",
        None,
        None,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched, \
         archive_name) VALUES ($1, $2, NOW(), NOW(), 'success', true, $3)",
    )
    .bind(agent.id)
    .bind(repo_id)
    .bind(archive_name)
    .execute(&state.pool)
    .await
    .unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn creating_a_tag_is_audited(pool: PgPool) {
    let state = build_test_state(pool, b"audit-create-tag");
    let admin = insert_admin(&state).await;

    let tag = create(&state, &admin, "critical", "repo").await;

    let entry = assert_audited(&state.pool, "create_tag", Some(AuditTarget::Tag(tag.id))).await;
    assert_eq!(
        entry.event,
        AuditEvent::CreateTag {
            name: "critical".to_owned(),
            scope: "repo".to_owned(),
        }
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_tag_is_audited_by_its_name(pool: PgPool) {
    let state = build_test_state(pool, b"audit-delete-tag");
    let admin = insert_admin(&state).await;
    let tag = create(&state, &admin, "retired", "agent").await;

    delete_tag(
        State(state.clone()),
        RequireAdmin(admin),
        TEST_CLIENT_IP,
        Path(tag.id),
    )
    .await
    .unwrap();

    let entry = assert_audited(&state.pool, "delete_tag", Some(AuditTarget::Tag(tag.id))).await;
    assert_eq!(
        entry.event,
        AuditEvent::DeleteTag {
            name: "retired".to_owned()
        }
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn setting_a_repositorys_tags_is_audited_by_their_names(pool: PgPool) {
    let state = build_test_state(pool, b"audit-repo-tags");
    let admin = insert_admin(&state).await;
    let repo_id = insert_test_repo(&state, "tagged-repo").await;
    let tag = create(&state, &admin, "archival", "repo").await;

    set_repo_tags(
        State(state.clone()),
        RequireAdmin(admin),
        TEST_CLIENT_IP,
        Path(repo_id),
        ApiJson(SetTagsRequest {
            tag_ids: vec![tag.id],
        }),
    )
    .await
    .unwrap();

    let target = Some(AuditTarget::Repo(repo_id));
    let entry = assert_audited(&state.pool, "set_repo_tags", target).await;
    assert_eq!(
        entry.event,
        AuditEvent::SetRepoTags {
            tags: vec!["archival".to_owned()]
        }
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn setting_a_hosts_tags_is_audited_by_their_names(pool: PgPool) {
    let state = build_test_state(pool, b"audit-agent-tags");
    let admin = insert_admin(&state).await;
    let agent = db::insert_agent(&state.pool, "tagged-host", None, "hash", None, None)
        .await
        .unwrap();
    let tag = create(&state, &admin, "production", "agent").await;

    set_agent_tags(
        State(state.clone()),
        RequireAdmin(admin),
        TEST_CLIENT_IP,
        Path("tagged-host".to_owned()),
        Query(DomainQuery { domain: None }),
        ApiJson(SetTagsRequest {
            tag_ids: vec![tag.id],
        }),
    )
    .await
    .unwrap();

    let target = Some(AuditTarget::Agent(agent.id));
    let entry = assert_audited(&state.pool, "set_agent_tags", target).await;
    assert_eq!(
        entry.event,
        AuditEvent::SetAgentTags {
            hostname: "tagged-host".to_owned(),
            domain: None,
            tags: vec!["production".to_owned()],
        }
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn adding_and_removing_an_archive_tag_are_audited(pool: PgPool) {
    let state = build_test_state(pool, b"audit-archive-tags");
    let admin = insert_admin(&state).await;
    let repo_id = insert_test_repo(&state, "archive-tag-repo").await;
    report_archive(&state, repo_id, "nightly").await;
    let target = Some(AuditTarget::Repo(repo_id));

    let (_, Json(_)) = add_archive_tag(
        State(state.clone()),
        admin.clone(),
        TEST_CLIENT_IP,
        Path((repo_id, "nightly".to_owned())),
        ApiJson(ArchiveTagRequest {
            tag: "baseline".to_owned(),
        }),
    )
    .await
    .unwrap();
    let added = assert_audited(&state.pool, "add_archive_tag", target).await;

    remove_archive_tag(
        State(state.clone()),
        admin,
        TEST_CLIENT_IP,
        Path((repo_id, "nightly".to_owned(), "baseline".to_owned())),
    )
    .await
    .unwrap();
    let removed = assert_audited(&state.pool, "remove_archive_tag", target).await;

    assert_eq!(
        added.event,
        AuditEvent::AddArchiveTag {
            archive: "nightly".to_owned(),
            tag: "baseline".to_owned(),
        }
    );
    assert_eq!(
        removed.event,
        AuditEvent::RemoveArchiveTag {
            archive: "nightly".to_owned(),
            tag: "baseline".to_owned(),
        }
    );
}

/// A user whose only role grants **Manage Tags**, and no repository.
async fn insert_tag_manager(state: &AppState, username: &str) -> AuthUser {
    let auth = insert_auth_user(&state.pool, username).await;
    let role_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, can_manage_tags) VALUES ($1, true) RETURNING id",
    )
    .bind(username)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    db::set_user_roles(&state.pool, auth.user_id, &[role_id])
        .await
        .unwrap();
    auth
}

async fn list_as(
    state: &AppState,
    auth: &AuthUser,
    repo_id: i64,
    archive: &str,
) -> Result<Vec<String>, ApiError> {
    let Json(tags) = list_archive_tags(
        State(state.clone()),
        auth.clone(),
        Path((repo_id, archive.to_owned())),
    )
    .await?;
    Ok(tags.into_iter().map(|tag| tag.tag).collect())
}

async fn add_as(
    state: &AppState,
    auth: &AuthUser,
    repo_id: i64,
    archive: &str,
    tag: &str,
) -> Result<ArchiveTagResponse, ApiError> {
    let (_, Json(created)) = add_archive_tag(
        State(state.clone()),
        auth.clone(),
        TEST_CLIENT_IP,
        Path((repo_id, archive.to_owned())),
        ApiJson(ArchiveTagRequest {
            tag: tag.to_owned(),
        }),
    )
    .await?;
    Ok(created)
}

async fn remove_as(
    state: &AppState,
    auth: &AuthUser,
    repo_id: i64,
    archive: &str,
    tag: &str,
) -> Result<StatusCode, ApiError> {
    remove_archive_tag(
        State(state.clone()),
        auth.clone(),
        TEST_CLIENT_IP,
        Path((repo_id, archive.to_owned(), tag.to_owned())),
    )
    .await
}

/// How many `archives` rows `repo_id` has under `archive_name`.
async fn archive_rows(state: &AppState, repo_id: i64, archive_name: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM archives WHERE repo_id = $1 AND name = $2")
        .bind(repo_id)
        .bind(archive_name)
        .fetch_one(&state.pool)
        .await
        .unwrap()
}

/// **Manage Tags** alone opens no repository: listing, adding and removing
/// tags on a known archive in a repository the caller may not read are each
/// refused exactly as for a repository that does not exist, even for an
/// archive name too long to be valid, and the archive's tags are untouched.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_tag_manager_without_repository_access_is_refused(pool: PgPool) {
    let state = build_test_state(pool, b"archive-tags-no-access");
    let admin = insert_admin(&state).await;
    let tagger = insert_tag_manager(&state, "tag-manager").await;
    let hidden = insert_test_repo(&state, "tags-hidden-repo").await;
    report_archive(&state, hidden, "nightly").await;
    add_as(&state, &admin, hidden, "nightly", "baseline")
        .await
        .unwrap();

    let long_name = "n".repeat(MaxLen::Name.chars() + 1);
    for archive in ["nightly", long_name.as_str()] {
        assert!(matches!(
            list_as(&state, &tagger, hidden, archive).await,
            Err(ApiError::NotFound(_))
        ));
        assert!(matches!(
            add_as(&state, &tagger, hidden, archive, "planted").await,
            Err(ApiError::NotFound(_))
        ));
        assert!(matches!(
            remove_as(&state, &tagger, hidden, archive, "baseline").await,
            Err(ApiError::NotFound(_))
        ));
    }
    assert_eq!(
        list_as(&state, &admin, hidden, "nightly").await.unwrap(),
        vec!["baseline".to_owned()],
        "the refused calls neither add nor remove a tag"
    );
}

/// A **Manage Tags** holder who may read the repository lists, adds and
/// removes tags there, including on an archive a backup report names but the
/// index has not reached yet, which gets its archive row on the first tag.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_tag_manager_who_may_read_the_repository_manages_its_tags(pool: PgPool) {
    let state = build_test_state(pool, b"archive-tags-readable");
    let tagger = insert_tag_manager(&state, "tag-reader").await;
    let repo_id = insert_test_repo(&state, "tags-readable-repo").await;
    grant_repo_view(&state.pool, tagger.user_id, repo_id).await;
    report_archive(&state, repo_id, "nightly").await;
    assert_eq!(archive_rows(&state, repo_id, "nightly").await, 0);

    let created = add_as(&state, &tagger, repo_id, "nightly", "baseline")
        .await
        .unwrap();
    assert_eq!(created.archive_name, "nightly");
    assert_eq!(archive_rows(&state, repo_id, "nightly").await, 1);
    add_as(&state, &tagger, repo_id, "nightly", "pre-upgrade")
        .await
        .unwrap();
    assert_eq!(
        list_as(&state, &tagger, repo_id, "nightly").await.unwrap(),
        vec!["baseline".to_owned(), "pre-upgrade".to_owned()]
    );
    assert_eq!(
        remove_as(&state, &tagger, repo_id, "nightly", "baseline")
            .await
            .unwrap(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        list_as(&state, &tagger, repo_id, "nightly").await.unwrap(),
        vec!["pre-upgrade".to_owned()]
    );
}

/// Only an archive the server knows in that repository can be tagged: a name
/// no backup report or index entry has is a 404, also when another
/// repository has an archive of that name, and creates no archive row. A
/// name longer than any valid one is a 400.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn only_a_known_archive_can_be_tagged(pool: PgPool) {
    let state = build_test_state(pool, b"archive-tags-known");
    let admin = insert_admin(&state).await;
    let repo_id = insert_test_repo(&state, "tags-known-repo").await;
    let other = insert_test_repo(&state, "tags-other-repo").await;
    report_archive(&state, other, "elsewhere").await;

    for archive in ["ghost", "elsewhere"] {
        assert!(matches!(
            add_as(&state, &admin, repo_id, archive, "baseline").await,
            Err(ApiError::NotFound(_))
        ));
        assert_eq!(archive_rows(&state, repo_id, archive).await, 0);
    }

    let long_name = "n".repeat(MaxLen::Name.chars() + 1);
    assert!(matches!(
        add_as(&state, &admin, repo_id, &long_name, "baseline").await,
        Err(ApiError::BadRequest(_))
    ));
    assert!(matches!(
        list_as(&state, &admin, repo_id, &long_name).await,
        Err(ApiError::BadRequest(_))
    ));
}

/// An admin reads every repository id, yet one that does not exist is still
/// a 404 on every archive tag endpoint.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn archive_tags_in_a_missing_repository_are_not_found(pool: PgPool) {
    let state = build_test_state(pool, b"archive-tags-missing-repo");
    let admin = insert_admin(&state).await;
    let missing = insert_test_repo(&state, "tags-neighbour-repo").await + 1000;

    assert!(matches!(
        list_as(&state, &admin, missing, "nightly").await,
        Err(ApiError::NotFound(_))
    ));
    assert!(matches!(
        add_as(&state, &admin, missing, "nightly", "baseline").await,
        Err(ApiError::NotFound(_))
    ));
    assert!(matches!(
        remove_as(&state, &admin, missing, "nightly", "baseline").await,
        Err(ApiError::NotFound(_))
    ));
}
