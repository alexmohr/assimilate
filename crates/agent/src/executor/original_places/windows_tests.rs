// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restores to the original paths on Windows itself, by a Windows borg
//! (`BORG_BINARY`).

use shared::{protocol::AgentToServer, types::RepoId};
use tokio::{process::Command, sync::mpsc};

use super::*;
use crate::{
    backup::BackupTarget,
    executor::{FreeTaskContext, RestoreTaskParams, archives::run_restore_task},
};

const PASSPHRASE: &str = "ci-restore-test";
/// A second drive letter, given to a folder for the test.
const SECOND_DRIVE: char = 'S';

async fn subst(args: &[&str]) {
    let output = Command::new("subst").args(args).output().await.unwrap();
    assert!(output.status.success(), "subst {args:?}: {output:?}");
}

async fn restore(borg: &Borg, paths: Vec<String>, to: &str) -> AgentToServer {
    let (outbound_tx, mut sent) = mpsc::channel(8);
    run_restore_task(
        RestoreTaskParams {
            rules: RestoreRules::Anywhere,
            repo_id: RepoId(1),
            target: BackupTarget {
                hostname: "restore-test".to_owned(),
                passphrase: PASSPHRASE.to_owned(),
                ..BackupTarget::default()
            },
            archive_name: "monday".to_owned(),
            paths,
            target_path: to.to_owned(),
            request_id: "req-restore".to_owned(),
        },
        FreeTaskContext {
            hostname: "restore-test",
            server: &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            outbound_tx: &outbound_tx,
        },
        borg,
    )
    .await;
    sent.recv().await.unwrap()
}

/// Whether `path`, archived from a drive, exists below the folder a restore
/// that forgets the drives would write to: `C:\C\Users` for `C:\Users`.
async fn is_misplaced(drive: char, archived: &str) -> bool {
    let path = format!("{}{}", windows_root(drive), archived.replace('/', "\\"));
    tokio::fs::try_exists(path).await.unwrap()
}

#[tokio::test]
#[ignore = "requires BORG_BINARY, a Windows borg"]
async fn a_restore_to_the_original_paths_replaces_the_files_on_their_drives() {
    let dir = tempfile::tempdir().unwrap();
    let second = dir.path().join("second");
    tokio::fs::create_dir(&second).await.unwrap();
    let letter = format!("{SECOND_DRIVE}:");
    subst(&[&letter, &second.to_string_lossy()]).await;

    let first = dir.path().join("source").join("docs");
    let second = PathBuf::from(windows_root(SECOND_DRIVE)).join("data");
    let files = [first.join("f.txt"), second.join("g.txt")];
    for folder in [&first, &second] {
        tokio::fs::create_dir_all(folder).await.unwrap();
    }
    for file in &files {
        tokio::fs::write(file, "archived").await.unwrap();
    }

    let repo = dir.path().join("repo").to_string_lossy().into_owned();
    let env = [
        ("BORG_REPO", repo.as_str()),
        ("BORG_PASSPHRASE", PASSPHRASE),
    ];
    let env = env.map(|(key, value)| (key.to_owned(), value.to_owned()));
    let binary = std::env::var_os("BORG_BINARY").unwrap();
    let borg = Borg::with_extra_env(binary.into(), env.to_vec());
    let sources = [first, second].map(|source| source.to_string_lossy().into_owned());
    for args in [
        vec!["init", "--encryption=repokey"],
        vec!["create", "::monday", &sources[0], &sources[1]],
    ] {
        let output = borg.run(&args, &[]).await.unwrap();
        assert!(output.status.success(), "borg {args:?}: {output:?}");
    }
    let archived = sources.map(|source| crate::snapshot::archived_path(&source));

    // The picked paths, then the whole archive.
    for paths in [archived.to_vec(), Vec::new()] {
        for file in &files {
            tokio::fs::write(file, "changed after the backup")
                .await
                .unwrap();
        }
        let answer = restore(&borg, paths, "/").await;
        assert!(
            matches!(
                &answer,
                AgentToServer::RestoreCompleted {
                    success: true,
                    files_restored: 2,
                    ..
                }
            ),
            "{answer:?}"
        );
        for file in &files {
            let text = tokio::fs::read_to_string(file).await.unwrap();
            assert_eq!(text, "archived", "{file:?}");
        }
        for path in &archived {
            let own = drive_of(path).unwrap();
            for drive in [own, 'C', SECOND_DRIVE] {
                assert!(!is_misplaced(drive, path).await, "{path} below {drive}:");
            }
        }
    }

    // With the drive gone, neither drive is written to.
    subst(&[&letter, "/d"]).await;
    let first = &files[0];
    tokio::fs::write(first, "changed after the backup")
        .await
        .unwrap();
    let answer = restore(&borg, archived.to_vec(), "/").await;
    assert!(
        matches!(
            &answer,
            AgentToServer::OperationFailed { error, .. }
                if error.contains("drive S: is not available on this host")
        ),
        "{answer:?}"
    );
    let text = tokio::fs::read_to_string(first).await.unwrap();
    assert_eq!(text, "changed after the backup");
}
