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
        // Written and dropped again within one backup, as borg does with its
        // checkpoints; an archive whose deletion was asked for; and one that
        // nobody asked for.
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

    let found = deletes_after(&store, &layout, 1, &HashSet::from([object(2)]))
        .await
        .unwrap();
    assert_eq!(
        found,
        Deletes {
            first_transaction: Some(5),
            objects: 1,
        }
    );
    let nothing = deletes_after(&store, &layout, 5, &HashSet::new()).await;
    assert_eq!(nothing.unwrap(), Deletes::default());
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
