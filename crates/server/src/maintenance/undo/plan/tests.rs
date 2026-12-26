// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use super::*;
use crate::maintenance::{
    segments::{
        MANIFEST_ID,
        tests::{object, put, segment},
    },
    store::tests::{serve, write_repo},
};

#[test]
fn the_repository_id_is_read_from_borgs_configuration() {
    let config = "[repository]\nversion = 1\nsegments_per_dir = 1000\nid = ab12\nkey = x\n";
    assert_eq!(repository_id(config), Some("ab12".to_owned()));
    assert_eq!(repository_id("[repository]\nidle = 5\n"), None);
    assert_eq!(repository_id(""), None);
}

#[tokio::test]
#[ignore = "requires OpenSSH's sftp-server"]
async fn the_manifest_is_the_last_one_up_to_the_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let data = Some(vec![put(object(1), b"data")]);
    let manifest = put(MANIFEST_ID, b"first");
    let segments = [
        data.clone(),
        None,
        Some(vec![manifest.clone()]),
        None,
        data,
        None,
    ];
    write_repo(dir.path(), &segments, &[]).await;
    let store = serve(dir.path()).await;
    let layout = store.layout().await.unwrap();

    let found = latest_manifest(&store, &layout, 5).await.unwrap();
    assert_eq!(found, manifest);
    let error = latest_manifest(&store, &layout, 1).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);

    let copy = dir.path().join("copy");
    write_manifest_only(&copy, "[repository]", &manifest)
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read(copy.join("repo/data/0/0")).await.unwrap(),
        segment(&[manifest])
    );
}

#[tokio::test]
async fn the_manifests_time_is_what_borg_remembers() {
    let dir = tempfile::tempdir().unwrap();
    assert!(remembered_timestamp(dir.path()).await.is_err());
    let repository = dir.path().join("ab12");
    tokio::fs::create_dir(&repository).await.unwrap();
    tokio::fs::write(
        repository.join("manifest-timestamp"),
        "2026-12-25T03:00:00.000000\n",
    )
    .await
    .unwrap();
    assert_eq!(
        remembered_timestamp(dir.path()).await.unwrap(),
        "2026-12-25T03:00:00.000000"
    );
}
