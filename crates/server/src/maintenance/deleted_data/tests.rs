// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use sqlx::PgPool;

use super::{
    super::{
        segments::tests::{delete, object, put},
        store::tests::{serve, write_repo},
    },
    *,
};
use crate::test_support::build_test_state;

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn only_what_was_there_before_counts_as_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let data = [
        Some(vec![
            put(object(1), b"old"),
            put(object(2), b"old"),
            put(object(3), b"old"),
            put(MANIFEST_ID, b"old"),
        ]),
        None,
        // Written and dropped again within one transaction; an archive whose
        // deletion was asked for; and one that nobody asked for.
        Some(vec![
            put(object(4), b"new"),
            delete(object(4)),
            delete(MANIFEST_ID),
            put(MANIFEST_ID, b"new"),
            delete(object(2)),
        ]),
        None,
        Some(vec![delete(object(1))]),
        None,
        // Full access may delete.
        Some(vec![delete(object(3))]),
        None,
    ];
    write_repo(dir.path(), &data, &[3, 5]).await;
    let store = serve(dir.path()).await;
    let layout = store.layout().await.unwrap();

    let asked_for = HashSet::from([object(2)]);
    let archives = Archives {
        gone: &asked_for,
        listed: &HashSet::new(),
    };
    let found = deletes_after(&store, &layout, 1, archives).await.unwrap();
    assert_eq!(
        found,
        Deletes {
            first_transaction: Some(5),
            objects: 1,
        }
    );
    let nothing = deletes_after(&store, &layout, 5, archives).await;
    assert_eq!(nothing.unwrap(), Deletes::default());
}

/// What a backup wrote is not up for deletion once it is committed, also
/// when maintenance has not run since. Only the description of an archive
/// that borg replaced is.
#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn data_of_a_backup_since_the_last_look_counts_as_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let data = [
        Some(vec![put(MANIFEST_ID, b"old")]),
        None,
        // A backup's checkpoint: data, what describes the archive, manifest.
        Some(vec![
            put(object(1), b"data"),
            put(object(2), b"checkpoint"),
            delete(MANIFEST_ID),
            put(MANIFEST_ID, b"checkpoint"),
        ]),
        None,
        // The rest of the backup, which borg splits over two segments.
        Some(vec![delete(object(2)), put(object(3), b"data")]),
        Some(vec![
            delete(object(3)),
            put(object(3), b"data"),
            put(object(4), b"archive"),
            delete(MANIFEST_ID),
            put(MANIFEST_ID, b"backup"),
        ]),
        None,
        // Someone else with the key: data of either part of the backup, and
        // what describes the archive that stays in the list.
        Some(vec![
            delete(object(1)),
            delete(object(3)),
            delete(object(4)),
        ]),
        None,
    ];
    write_repo(dir.path(), &data, &[3, 6, 8]).await;
    let store = serve(dir.path()).await;
    let layout = store.layout().await.unwrap();

    let listed = HashSet::from([object(4)]);
    let archives = Archives {
        gone: &HashSet::new(),
        listed: &listed,
    };
    let found = deletes_after(&store, &layout, 1, archives).await.unwrap();
    assert_eq!(
        found,
        Deletes {
            first_transaction: Some(8),
            objects: 3,
        }
    );
}

/// Writing an object that is there makes borg log a delete of it first, so
/// nothing is made to look like the description of an archive unnoticed.
#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn an_object_written_again_before_a_manifest_counts_as_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let data = [
        Some(vec![put(object(1), b"data"), put(MANIFEST_ID, b"old")]),
        None,
        Some(vec![
            delete(object(1)),
            put(object(1), b"forged"),
            delete(MANIFEST_ID),
            put(MANIFEST_ID, b"new"),
        ]),
        None,
        Some(vec![delete(object(1))]),
        None,
    ];
    write_repo(dir.path(), &data, &[3, 5]).await;
    let store = serve(dir.path()).await;
    let layout = store.layout().await.unwrap();

    let archives = Archives {
        gone: &HashSet::new(),
        listed: &HashSet::new(),
    };
    let found = deletes_after(&store, &layout, 1, archives).await.unwrap();
    assert_eq!(
        found,
        Deletes {
            first_transaction: Some(3),
            objects: 1,
        }
    );
}

#[ignore = "requires DATABASE_URL and OpenSSH's sftp-server"]
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_without_a_transaction_has_nothing_to_look_through(pool: PgPool) {
    let state = build_test_state(pool, b"deleted-data");
    let dir = tempfile::tempdir().unwrap();
    let store = serve(dir.path()).await;
    let found = look(&state, &store, &Layout::default(), 1, &Listing::default()).await;
    assert_eq!(found.unwrap(), None);
}
