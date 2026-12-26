// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A repository's files on a local directory, through OpenSSH's own SFTP
//! server.

use std::{path::Path, process::Stdio};

use super::{
    super::segments::{
        COMMIT_ENTRY, Entry, MANIFEST_ID,
        tests::{delete, object, put, segment},
    },
    *,
};

/// The files in `dir`, served by the program sshd uses for that too.
pub async fn serve(dir: &Path) -> Store {
    let mut server = tokio::process::Command::new("/usr/lib/openssh/sftp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("OpenSSH's SFTP server");
    let stream = tokio::io::join(server.stdout.take().unwrap(), server.stdin.take().unwrap());
    Store {
        sftp: SftpSession::new(stream).await.unwrap(),
        root: dir.to_string_lossy().into_owned(),
        _session: None,
    }
}

/// Writes a repository to `dir`: `segments` in borg's order, each `None` a
/// commit, and `log` as its list of append-only transactions.
pub async fn write_repo(dir: &Path, segments: &[Option<Vec<Vec<u8>>>], log: &[u64]) {
    tokio::fs::create_dir_all(dir.join("data/0")).await.unwrap();
    for (number, entries) in segments.iter().enumerate() {
        let entries = entries.clone().unwrap_or_else(|| vec![COMMIT_ENTRY.into()]);
        tokio::fs::write(dir.join(format!("data/0/{number}")), segment(&entries))
            .await
            .unwrap();
    }
    let log: Vec<String> = log
        .iter()
        .map(|t| format!("transaction {t}, UTC time 2026-12-25T03:00:00.000000\n"))
        .collect();
    tokio::fs::write(dir.join("transactions"), log.concat())
        .await
        .unwrap();
}

fn three_transactions() -> Vec<Option<Vec<Vec<u8>>>> {
    vec![
        Some(vec![put(object(1), b"one"), put(MANIFEST_ID, b"first")]),
        None,
        Some(vec![put(MANIFEST_ID, b"second")]),
        None,
        Some(vec![delete(object(1))]),
        None,
    ]
}

async fn exists(dir: &Path, path: &str) -> bool {
    tokio::fs::try_exists(dir.join(path)).await.unwrap()
}

#[test]
fn paths_are_where_borg_finds_the_repository() {
    for (path, expected) in [
        ("/srv/borg/web/", "/srv/borg/web"),
        ("srv/borg", "/srv/borg"),
        ("./backups/web", "backups/web"),
        ("/./backups/web", "backups/web"),
        ("/~/web", "web"),
    ] {
        assert_eq!(sftp_path(path), expected, "{path}");
    }
}

#[test]
fn the_log_forgets_transactions_from_before_a_rollback() {
    let log = "transaction 5, UTC time a\ntransaction 9, UTC time b\ntransaction 13, UTC time \
               c\nnonsense\ntransaction 9, UTC time d\n";
    assert_eq!(logged_transactions(log), BTreeSet::from([5, 9]));
}

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn the_layout_tells_append_only_transactions_from_others() {
    let dir = tempfile::tempdir().unwrap();
    write_repo(dir.path(), &three_transactions(), &[3]).await;
    tokio::fs::create_dir(dir.path().join("data/lost+found"))
        .await
        .unwrap();
    tokio::fs::write(dir.path().join("data/0/6.tmp"), "")
        .await
        .unwrap();
    let store = serve(dir.path()).await;

    let layout = store.layout().await.unwrap();
    assert_eq!(layout.transactions().collect::<Vec<_>>(), [5, 3, 1]);
    assert_eq!(layout.last_transaction(), Some(5));
    assert!(layout.is_append_only(3) && !layout.is_append_only(5));
    assert_eq!(layout.data_up_to(3).collect::<Vec<_>>(), [2, 0]);
    assert_eq!(layout.append_only_data(0), [(2, 3)]);
    assert!(layout.has_segments_after(4) && !layout.has_segments_after(5));

    let mut last = store.segment(&layout, 4).await.unwrap();
    assert_eq!(
        last.next().await.unwrap(),
        Some(Entry::Delete(object(1))),
        "read over SFTP"
    );
    let error = store.segment(&layout, 77).await.err().unwrap();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    tokio::fs::remove_file(dir.path().join("data/0/4"))
        .await
        .unwrap();
    let error = store.segment(&layout, 4).await.err().unwrap();
    assert!(
        error.to_string().contains("cannot open data/0/4"),
        "{error}"
    );
}

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn a_repository_that_is_not_there_cannot_be_read_or_locked() {
    let dir = tempfile::tempdir().unwrap();
    let store = serve(&dir.path().join("nowhere")).await;

    let error = store.layout().await.unwrap_err();
    assert!(error.to_string().contains("cannot read"), "{error}");
    let error = store.lock(Duration::ZERO).await.unwrap_err();
    assert!(error.to_string().contains("cannot create"), "{error}");
    assert_ne!(error.kind(), ErrorKind::ResourceBusy);
    assert!(!store.has_folder("assimilate-undo-1").await.unwrap());
    assert_eq!(store.read_text("config").await.unwrap(), None);
    assert!(
        unreachable_files(&error)
            .to_string()
            .contains("could not be read or changed")
    );
}

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn a_lock_someone_waits_for_is_released_all_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let store = serve(dir.path()).await;

    store.lock(Duration::ZERO).await.unwrap();
    // Taken over, as after a crash.
    store.lock(Duration::ZERO).await.unwrap();
    assert!(exists(dir.path(), LOCK_FILE).await);
    // borg puts its own file there while it waits.
    let waiting = dir.path().join("lock.exclusive/laptop@1.7-0");
    tokio::fs::write(&waiting, "").await.unwrap();
    store.unlock().await.unwrap();
    assert!(!exists(dir.path(), LOCK_FILE).await);
    assert!(exists(dir.path(), "lock.exclusive").await);

    tokio::fs::remove_file(&waiting).await.unwrap();
    // The lock's file cannot be written.
    tokio::fs::create_dir(dir.path().join(LOCK_FILE))
        .await
        .unwrap();
    let error = store.lock(Duration::ZERO).await.unwrap_err();
    assert!(error.to_string().contains("cannot create"), "{error}");
}

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn what_was_set_aside_goes_back_to_where_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_repo(root, &three_transactions(), &[3, 5]).await;
    for name in ["index.5", "hints.5", "integrity.5", "config", "nonce"] {
        tokio::fs::write(root.join(name), name).await.unwrap();
    }
    let store = serve(root).await;
    let before = store.layout().await.unwrap();

    store.set_aside(&before, 3, "aside").await.unwrap();
    let rolled_back = store.layout().await.unwrap();
    assert_eq!(rolled_back.transactions().collect::<Vec<_>>(), [3, 1]);
    assert!(rolled_back.is_append_only(3) && !rolled_back.is_append_only(5));
    for name in ["aside/index.5", "aside/data/0/4", "aside/transactions"] {
        assert!(exists(root, name).await, "{name}");
    }
    assert!(!exists(root, "index.5").await);
    assert!(exists(root, "config").await && exists(root, "nonce").await);

    // borg gives the next backup the first number that is free.
    assert!(!store.would_overwrite(&rolled_back, "aside").await.unwrap());
    tokio::fs::write(root.join("data/0/4"), "new")
        .await
        .unwrap();
    let written_to = store.layout().await.unwrap();
    assert!(store.would_overwrite(&written_to, "aside").await.unwrap());
    tokio::fs::remove_file(root.join("data/0/4")).await.unwrap();

    // borg indexed the repository as it is now.
    tokio::fs::write(root.join("index.3"), "new").await.unwrap();
    store.put_back(3, "aside").await.unwrap();
    assert_eq!(store.layout().await.unwrap(), before);
    assert!(exists(root, "index.5").await && !exists(root, "index.3").await);
    assert!(!exists(root, "aside").await);

    // Without a log, as a repository that never had an append-only backup.
    tokio::fs::remove_file(root.join("transactions"))
        .await
        .unwrap();
    let before = store.layout().await.unwrap();
    store.set_aside(&before, 3, "aside").await.unwrap();
    // Not borg's index of the repository as it is now, so not in the way.
    tokio::fs::write(root.join("hints.1"), "").await.unwrap();
    store.put_back(3, "aside").await.unwrap();
    assert_eq!(store.layout().await.unwrap(), before);
    assert!(!exists(root, "transactions").await);
    assert!(exists(root, "hints.1").await);

    // The log was moved, but not written anew.
    write_repo(root, &three_transactions(), &[3, 5]).await;
    let before = store.layout().await.unwrap();
    store.set_aside(&before, 3, "aside").await.unwrap();
    tokio::fs::remove_file(root.join("transactions"))
        .await
        .unwrap();
    store.put_back(3, "aside").await.unwrap();
    assert_eq!(store.layout().await.unwrap(), before);
}
