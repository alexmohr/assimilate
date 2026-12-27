// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::types::RepoId;

use super::*;
use crate::{backup::tests::include_descent::RealBorg, endpoint::test_support::endpoint};

/// A dry run with a real borg lists what the backup would hold.
#[tokio::test]
async fn a_dry_run_lists_an_included_folder_of_an_excluded_one() {
    let host = RealBorg::with_files(&["home/keep/a", "home/bob/b"]).await;
    let target = host.target(&["~/home", "~/.*"], &["~/home/keep"]);
    let server = endpoint("ws://127.0.0.1:1");
    let (outbound_tx, mut outbound_rx) = mpsc::channel(4);

    run_dry_run_task(
        DryRunTaskParams {
            repo_id: RepoId(1),
            backup_sources: target.backup_sources.clone(),
            exclude_patterns: target.exclude_patterns.clone(),
            include_patterns: target.include_patterns.clone(),
            target,
            request_id: "req-1".to_owned(),
        },
        FreeTaskContext {
            hostname: "host",
            server: &server,
            outbound_tx: &outbound_tx,
        },
        &host.borg(),
    )
    .await;

    let AgentToServer::DryRunResult { files, .. } = outbound_rx.recv().await.unwrap() else {
        panic!("the dry run failed");
    };
    let listed: Vec<String> = files
        .iter()
        .map(|file| host.shortened(&file.path))
        .collect();
    assert!(listed.contains(&"~/home/keep/a".to_owned()), "{listed:?}");
    assert!(!listed.contains(&"~/home/bob/b".to_owned()), "{listed:?}");
}

#[tokio::test]
async fn a_pattern_file_that_cannot_be_written_is_reported() {
    let (outbound_tx, mut outbound_rx) = mpsc::channel(4);
    let full = std::io::Error::from(std::io::ErrorKind::StorageFull);

    let written =
        written_or_reported::<()>(Err(full), "include patterns", "req-1", &outbound_tx).await;

    assert!(written.is_none());
    let AgentToServer::OperationFailed {
        request_id, error, ..
    } = outbound_rx.recv().await.unwrap()
    else {
        panic!("no failure was reported");
    };
    assert_eq!(request_id, "req-1");
    assert!(
        error.starts_with("failed to write include patterns file: "),
        "{error}"
    );
}
