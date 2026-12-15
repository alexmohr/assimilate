// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Every tag change is recorded in the audit log, from the caller's address.

use shared::audit::AuditEvent;
use sqlx::PgPool;

use super::*;
use crate::{
    api::audit_trail::AuditTarget,
    test_support::{
        TEST_CLIENT_IP, assert_audited, build_test_state, insert_auth_user, insert_test_repo,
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
