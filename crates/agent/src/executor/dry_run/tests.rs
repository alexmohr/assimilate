// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::Path;

use shared::types::RepoId;

use super::*;
use crate::{
    backup::{BackupTarget, tests::include_descent::RealBorg},
    endpoint::test_support::endpoint,
};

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

async fn write(path: &Path, text: &str) {
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, text).await.unwrap();
}

#[test]
fn a_file_borg_leaves_out_or_cannot_read_is_not_listed() {
    let listing = ["-", "x", "E", "+", "s"]
        .map(|status| {
            format!(r#"{{"type": "file_status", "status": "{status}", "path": "/{status}"}}"#)
        })
        .join("\n");
    let (files, _) = parse_dry_run_output(&listing);
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["/-", "/+", "/s"]);
}

/// Against the real borg, which `BORG_BINARY` picks: only it says what a
/// dry run prints.
#[tokio::test]
async fn a_dry_run_lists_what_a_backup_takes_with_its_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let source = tokio::fs::canonicalize(dir.path())
        .await
        .unwrap()
        .join("srv");
    write(&source.join("docs/a"), "12345").await;
    write(&source.join("b"), "123").await;
    write(&source.join("skipped.tmp"), "excluded").await;
    write(&source.join("private/.nobackup"), "").await;
    write(&source.join("private/key"), "secret").await;
    write(
        &source.join("cache/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55",
    )
    .await;
    tokio::fs::symlink("b", source.join("link")).await.unwrap();
    let env = [("BORG_REPO", "repo"), ("BORG_BASE_DIR", "base")]
        .map(|(key, name)| (key.to_owned(), dir.path().join(name).display().to_string()))
        .to_vec();
    let borg = Borg::with_extra_env(crate::borg::test_binary(), env);
    let init = ["init", "--encryption", "none"];
    assert!(borg.run(&init, &[]).await.unwrap().status.success());
    let (tx, mut rx) = mpsc::channel(4);

    run_dry_run_task(
        DryRunTaskParams {
            repo_id: RepoId(1),
            target: BackupTarget::default(),
            backup_sources: vec![source.display().to_string()],
            exclude_patterns: vec!["*.tmp".to_owned()],
            include_patterns: Vec::new(),
            request_id: "dry".to_owned(),
        },
        FreeTaskContext {
            hostname: "hostname",
            server: &endpoint("ws://127.0.0.1:9"),
            outbound_tx: &tx,
        },
        &borg,
    )
    .await;

    let mut reply = serde_json::to_value(rx.recv().await).unwrap();
    let total_size = reply.pointer("/payload/total_size").cloned();
    assert_eq!(total_size, Some(8.into()), "{reply}");
    let files = reply.pointer_mut("/payload/files").unwrap().take();
    let mut listed: Vec<(String, i64)> = serde_json::from_value::<Vec<DryRunFile>>(files)
        .unwrap()
        .into_iter()
        .map(|file| {
            let path = Path::new(&file.path).strip_prefix(&source).unwrap();
            (path.display().to_string(), file.size)
        })
        .collect();
    listed.sort();
    let expected = [("", 0), ("b", 3), ("docs", 0), ("docs/a", 5), ("link", 0)];
    assert_eq!(listed, expected.map(|(path, size)| (path.to_owned(), size)));
}
