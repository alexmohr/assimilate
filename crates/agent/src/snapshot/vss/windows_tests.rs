// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Volume shadow copies from Windows itself, read by a Windows borg
//! (`BORG_BINARY`). They need an administrator, as CI's runners are.

use std::process::Output;

use super::{host, *};
use crate::backup::{BackupEngine, BackupTarget};

const PASSPHRASE: &str = "ci-vss-test";
const LOCKED: &str = "what another program is writing";

fn borg_binary() -> PathBuf {
    std::env::var_os("BORG_BINARY").unwrap().into()
}

async fn borg(dir: &Path, args: &[&str]) -> Output {
    let output = tokio::process::Command::new(borg_binary())
        .args(args)
        .env("BORG_PASSPHRASE", PASSPHRASE)
        .current_dir(dir)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "borg {args:?}: {output:?}");
    output
}

/// The paths in the only archive of `repo`, which is extracted into `dir`.
///
/// On Windows borg ends each line it lists with `\r\r\n`: its line separator is
/// `\r\n` already, and writing it as text turns the `\n` into another one.
async fn archived(dir: &Path, repo: &str) -> Vec<String> {
    let archives = borg(dir, &["list", "--short", repo]).await;
    let archive = String::from_utf8(archives.stdout).unwrap();
    let archive = format!("{repo}::{}", archive.trim());
    let paths = borg(dir, &["list", "--short", &archive]).await;
    borg(dir, &["extract", &archive]).await;
    String::from_utf8(paths.stdout)
        .unwrap()
        .lines()
        .map(|path| path.trim_end_matches('\r').to_owned())
        .collect()
}

/// A file another program holds open for itself alone is backed up from the
/// snapshot, and everything has the path a live backup gives it.
#[tokio::test]
#[ignore = "requires BORG_BINARY, a Windows borg, and an administrator"]
async fn a_file_locked_by_another_program_is_backed_up_under_its_live_path() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    for folder in ["docs", "skipped"] {
        tokio::fs::create_dir_all(source.join(folder))
            .await
            .unwrap();
        tokio::fs::write(source.join(folder).join("file.txt"), "text")
            .await
            .unwrap();
    }
    let locked = source.join("locked.db");
    tokio::fs::write(&locked, LOCKED).await.unwrap();

    let mut listed = Vec::new();
    let mut holder = None;
    for mode in [FsSnapshotMode::Off, FsSnapshotMode::Required] {
        if mode.is_on() {
            holder = Some(
                tokio::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(&locked)
                    .await
                    .unwrap(),
            );
            assert!(tokio::fs::read(&locked).await.is_err(), "it is not locked");
        }
        let out = dir.path().join(format!("{mode:?}"));
        tokio::fs::create_dir(&out).await.unwrap();
        let repo = out.join("repo").to_string_lossy().into_owned();
        borg(&out, &["init", "--encryption=repokey", &repo]).await;
        let target = BackupTarget {
            passphrase: PASSPHRASE.to_owned(),
            hostname: "vss".to_owned(),
            backup_sources: vec![source.to_string_lossy().into_owned()],
            exclude_patterns: vec![source.join("skipped").to_string_lossy().into_owned()],
            fs_snapshot: mode,
            keep_daily: 1,
            ..BackupTarget::default()
        };
        // In place of the SSH repository a target names.
        let env = vec![("BORG_REPO".to_owned(), repo.clone())];
        let result = BackupEngine::with_config(borg_binary(), env)
            .run_backup(&target, None, None)
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: the backup failed: {e}"));
        let mut paths = archived(&out, &repo).await;
        paths.sort_unstable();
        let run = format!(
            "{mode:?}: listed {paths:?}, warnings {:?}, ran {:?}",
            result.warnings, result.borg_command
        );
        let locked = paths
            .iter()
            .find(|path| path.ends_with("source/locked.db"))
            .unwrap_or_else(|| panic!("the locked file is not archived; {run}"));
        let restored = tokio::fs::read_to_string(out.join(locked))
            .await
            .unwrap_or_else(|e| panic!("{locked} was not restored: {e}; {run}"));
        assert_eq!(restored, LOCKED, "{run}");
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("source/docs/file.txt")),
            "{run}"
        );
        assert!(!paths.iter().any(|path| path.contains("skipped")), "{run}");
        listed.push(paths);
    }
    drop(holder);
    assert_eq!(listed.len(), 2);
    assert_eq!(
        listed.first(),
        listed.last(),
        "live and snapshot paths differ"
    );
}

/// Neither the snapshot nor the record of a run is left, and a record whose
/// snapshot is already gone does not stay for ever.
#[tokio::test]
#[ignore = "requires an administrator"]
async fn a_removed_snapshot_is_gone_from_windows() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().to_string_lossy().into_owned();
    let snapshots = host::take(
        vec![source],
        FsSnapshotMode::Required,
        "vss-test".to_owned(),
        "vss-test",
        None,
    )
    .await
    .unwrap();
    let staged = snapshots.staged().unwrap().clone();
    let mut links = tokio::fs::read_dir(&staged.dir).await.unwrap();
    let link = links.next_entry().await.unwrap().unwrap().path();
    drop(links);
    let root = tokio::fs::read_link(&link).await.unwrap();
    assert!(tokio::fs::read_dir(&root).await.is_ok(), "{root:?}");

    assert_eq!(snapshots.remove().await, Vec::<String>::new());
    assert!(tokio::fs::read_dir(&root).await.is_err(), "{root:?}");
    assert!(!tokio::fs::try_exists(&staged.dir).await.unwrap());

    let records = dir.path().join("snapshots");
    let mut record = journal::Record::new(&records, "crashed");
    let set = Uuid::from_u128(0x5EED);
    let stage = dir.path().join("stage");
    record.note(Noted { set, stage }).await.unwrap();
    let failures = remove_leftovers(&records, com::Requester::open_for_leftovers).await;
    assert_eq!(failures, Vec::<String>::new());
    let mut left = tokio::fs::read_dir(&records).await.unwrap();
    assert!(left.next_entry().await.unwrap().is_none());
}
