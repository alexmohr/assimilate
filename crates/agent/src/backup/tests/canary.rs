// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The canary file is written as root into a directory an ordinary user may
//! control, so it must never be written through, or over, anything already
//! there, and two runs sharing a directory must not see each other's file.

use super::*;
use crate::backup::canary::{CANARY_FILE_PREFIX, create_canary_file};

#[tokio::test]
async fn write_canary_names_the_file_after_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    assert_eq!(
        canary.canary_path,
        dir.path()
            .join(format!("{CANARY_FILE_PREFIX}{}", canary.nonce))
    );
}

#[tokio::test]
async fn concurrent_canaries_in_one_directory_do_not_collide() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let (first, second) = tokio::join!(
        BackupEngine::write_canary(&sources),
        BackupEngine::write_canary(&sources)
    );
    let (first, second) = (first.unwrap(), second.unwrap());

    assert_ne!(first.canary_path, second.canary_path);
    assert_ne!(first.nonce, second.nonce);
    for canary in [&first, &second] {
        let content = tokio::fs::read_to_string(&canary.canary_path)
            .await
            .unwrap();
        assert_eq!(content, canary.expected_content);
    }
}

#[tokio::test]
async fn create_canary_file_refuses_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("canary");
    tokio::fs::write(&path, "someone else's").await.unwrap();

    let err = create_canary_file(&path).await.unwrap_err();

    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        tokio::fs::read_to_string(&path).await.unwrap(),
        "someone else's"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn write_canary_creates_the_file_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    let mode = tokio::fs::metadata(&canary.canary_path)
        .await
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[tokio::test]
async fn create_canary_file_does_not_follow_a_planted_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("shadow");
    tokio::fs::write(&victim, "root:secret").await.unwrap();
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();

    assert!(create_canary_file(&path).await.is_err());

    assert_eq!(
        tokio::fs::read_to_string(&victim).await.unwrap(),
        "root:secret"
    );
    assert!(
        tokio::fs::symlink_metadata(&path)
            .await
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn create_canary_file_does_not_follow_a_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("not-yet-there");
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();

    assert!(create_canary_file(&path).await.is_err());

    assert!(!victim.exists());
}

#[tokio::test]
async fn cleanup_canary_removes_the_file_write_canary_created() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];
    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    BackupEngine::cleanup_canary(&canary).await;

    assert!(!canary.canary_path.exists());
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_canary_leaves_a_symlink_and_its_target_alone() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("shadow");
    tokio::fs::write(&victim, "root:secret").await.unwrap();
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;

    assert!(
        tokio::fs::symlink_metadata(&path)
            .await
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        tokio::fs::read_to_string(&victim).await.unwrap(),
        "root:secret"
    );
}

#[tokio::test]
async fn a_failed_canary_write_removes_the_file_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{CANARY_FILE_PREFIX}nonce"));
    drop(create_canary_file(&path).await.unwrap());
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };
    // A pipe whose reading end is gone rejects every write.
    let (unreadable, reader) = tokio::io::duplex(64);
    drop(reader);

    let err = BackupEngine::fill_canary(unreadable, token)
        .await
        .unwrap_err();

    assert!(
        matches!(&err, BackupError::Io(e) if e.kind() == std::io::ErrorKind::BrokenPipe),
        "unexpected error: {err:?}"
    );
    assert!(!path.exists());
}

/// procfs reports its entries as regular files but refuses to unlink them,
/// even for root: cleanup must log the failure rather than give up loudly.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn cleanup_canary_survives_a_file_it_cannot_remove() {
    let path = std::path::PathBuf::from("/proc/self/status");
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;

    assert!(path.exists());
}
