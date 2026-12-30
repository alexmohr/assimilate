// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Requests about a repository of borg 2, without one: what is refused, and
//! what tells which borg a repository needs.

use shared::{
    borg::{Borg1Feature, CommandLine},
    provider::RemoteBorg,
};

use super::*;

async fn with_borg_2_repo() -> Executor {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://127.0.0.1:1"),
        TaskRegistry::default(),
    );
    let repo = shared::types::RepoConfig {
        remote_borg: Some(RemoteBorg::Borg2),
        ..unreachable_repo()
    };
    configure_single_repo(&executor, &repo).await;
    executor
}

#[tokio::test]
async fn what_borg_2_repositories_lack_is_refused_by_name() {
    let executor = with_borg_2_repo().await;
    let (tx, mut rx) = mpsc::channel(4);

    let found = executor
        .request_target_with(Borg1Feature::DatabaseRestore, RepoId(1), "request", &tx)
        .await;
    assert!(found.is_none());
    let AgentToServer::OperationFailed { request_id, error } = next_reply(&mut rx).await else {
        panic!("a refusal answers the request");
    };
    assert_eq!(request_id, "request");
    assert_eq!(
        error,
        "Restoring a database dump into its database is not available for borg 2 repositories"
    );
}

#[tokio::test]
async fn a_repository_that_has_the_feature_is_looked_up() {
    let executor = with_borg_2_repo().await;
    configure_single_repo(&executor, &unreachable_repo()).await;
    let (tx, _rx) = mpsc::channel(4);

    let (target, _) = executor
        .request_target_with(Borg1Feature::Mount, RepoId(1), "request", &tx)
        .await
        .unwrap();
    assert_eq!(target.borg(), CommandLine::V1);
}

#[tokio::test]
async fn both_borgs_are_reported_after_a_check() {
    let executor = with_borg_2_repo().await;
    let (tx, mut rx) = mpsc::channel(4);

    executor.dispatch(ExecutorCommand::CheckBorg, &tx).await;

    let [first, second] = [next_reply(&mut rx).await, next_reply(&mut rx).await];
    assert!(
        matches!(first, AgentToServer::BorgStatus { .. }),
        "{first:?}"
    );
    assert!(
        matches!(second, AgentToServer::Borg2Status { .. }),
        "{second:?}"
    );
}

#[tokio::test]
async fn the_queue_of_a_borg_2_repository_goes_by_its_own_url() {
    let executor = with_borg_2_repo().await;
    let (target, _) = executor.configured_target(RepoId(1)).await.ok().unwrap();
    let key = RepoOperationKey::from_backup_target(&target);
    assert_eq!(key.repo_url(), "ssh://borg@127.0.0.1:1//backup/test");
}
