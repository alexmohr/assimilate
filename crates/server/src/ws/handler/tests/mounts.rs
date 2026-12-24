// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What an agent says about the archives it has mounted reaches the list of
//! mounts, and an agent that cannot mount any fails the request.

use shared::mounts::{AgentMount, ArchiveMount, MountStatus, UnmountReason};

use super::*;
use crate::mounts::tests::Fixture;

async fn say(fixture: &Fixture, message: &AgentToServer) {
    handle_agent_message(&wire(message), "web-01", fixture.agent_id, &fixture.state).await;
}

fn shown(fixture: &Fixture) -> Vec<ArchiveMount> {
    fixture.state.registry.mounts().list()
}

/// The one mount there is.
fn only(fixture: &Fixture) -> ArchiveMount {
    shown(fixture).pop().unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agents_messages_carry_a_mount_from_start_to_end(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let request_id = fixture.start().await.unwrap().id;

    let mounted = AgentToServer::ArchiveMounted {
        request_id: request_id.clone(),
        mount_point: "/run/mnt".to_owned(),
    };
    say(&fixture, &mounted).await;
    assert_eq!(only(&fixture).status, MountStatus::Mounted);

    let listed = AgentMount {
        request_id: request_id.clone(),
        repo_id: RepoId(fixture.repo_id),
        archive_name: None,
        mount_point: Some("/mnt".to_owned()),
        idle_timeout_minutes: 30,
    };
    let mounts = vec![listed];
    say(&fixture, &AgentToServer::ActiveMounts { mounts }).await;
    assert_eq!(only(&fixture).mount_point.as_deref(), Some("/mnt"));

    let reason = UnmountReason::Ended;
    say(
        &fixture,
        &AgentToServer::ArchiveUnmounted { request_id, reason },
    )
    .await;
    assert_eq!(shown(&fixture), []);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_without_fuse_or_too_old_fails_the_mount(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let failed = AgentToServer::OperationFailed {
        request_id: fixture.start().await.unwrap().id,
        error: "FUSE is not available".to_owned(),
    };
    say(&fixture, &failed).await;
    assert_eq!(
        only(&fixture).error_message.as_deref(),
        Some("FUSE is not available")
    );
    let first = only(&fixture);
    crate::mounts::stop(&fixture.state, &first).await.unwrap();

    // An agent from before mounts answers with the message's name.
    fixture.start().await.unwrap();
    let sent = fixture.sent().pop().unwrap();
    let field = |path: &str| sent.pointer(path).unwrap().as_str().unwrap().to_owned();
    let unsupported = AgentToServer::UnsupportedMessage {
        request_id: field("/payload/request_id"),
        message_type: field("/type"),
    };
    say(&fixture, &unsupported).await;
    let error = only(&fixture).error_message.unwrap();
    assert!(error.contains("update the agent"), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_is_unseen_once_its_agent_is_gone(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.mount().await;
    // The agent says it has none, first on the connection the mount was made
    // on, where that is only an old answer, then after losing it.
    let none = AgentToServer::ActiveMounts { mounts: Vec::new() };
    say(&fixture, &none).await;
    assert_eq!(shown(&fixture).len(), 1);
    fixture
        .state
        .registry
        .mounts()
        .lose_sight_of(fixture.agent_id);
    say(&fixture, &none).await;
    assert_eq!(shown(&fixture), []);
}
