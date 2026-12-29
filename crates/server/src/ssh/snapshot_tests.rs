// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Asking a stand-in storage for a snapshot, see [`Fixture`].

use super::*;
use crate::ssh::{
    append_only_tests::{Fixture, HostOptions, Unreported},
    authorized_keys, host_keys, keys,
};

/// A storage that lets the maintenance key in.
async fn storage() -> (Fixture, SnapshotLogin) {
    let host = Fixture::start(HostOptions::default()).await;
    let key = host.scoped(keys::ensure_maintenance_key()).await.unwrap();
    host.set_authorized_keys(&authorized_keys::maintenance_line(key.public_key()));
    let login = SnapshotLogin {
        ssh_host: "127.0.0.1".to_owned(),
        ssh_port: host.port,
        ssh_user: "snap".to_owned(),
    };
    (host, login)
}

#[tokio::test]
async fn a_snapshot_is_asked_for_with_the_maintenance_key() {
    let (host, login) = storage().await;

    assert_eq!(host.scoped(take(&login)).await.unwrap(), "");
    assert_eq!(host.commands(), [REQUEST]);

    // The agents' key is not on the storage, and neither is it tried.
    host.set_authorized_keys("");
    let refused = host.scoped(take(&login)).await.unwrap_err();
    assert!(
        matches!(refused, SnapshotError::Ssh(SshError::Auth(_))),
        "{refused}"
    );
}

#[tokio::test]
async fn a_command_that_fails_took_no_snapshot() {
    let (host, login) = storage().await;
    host.fault(|faults| faults.exit_status = 127);

    let failed = host.scoped(take(&login)).await.unwrap_err();

    assert!(failed.to_string().contains("exit code 127"), "{failed}");
}

/// A connection that breaks off while the command runs says nothing about
/// whether there is a snapshot.
#[tokio::test]
async fn a_command_that_does_not_report_back_is_not_taken_for_a_snapshot() {
    let (host, login) = storage().await;
    host.fault(|faults| faults.exit_unreported = Some(Unreported));

    let unknown = host.scoped(take(&login)).await.unwrap_err();

    assert!(matches!(unknown, SnapshotError::NoAnswer), "{unknown}");
}

#[tokio::test]
async fn a_storage_that_does_not_finish_is_given_up() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let (host, login) = storage().await;
    let host_key = host_keys::pinned("127.0.0.1", host.port).unwrap();
    host_keys::remember("127.0.0.1", port, &host_key);
    let login = SnapshotLogin {
        ssh_port: port,
        ..login
    };

    let given_up = host
        .scoped(take_within(&login, Duration::from_millis(50)))
        .await
        .unwrap_err();

    assert!(matches!(given_up, SnapshotError::Timeout), "{given_up}");
    assert!(matches!(
        given_up.unless_refused(),
        Ok(SnapshotError::Timeout)
    ));
}

#[tokio::test]
async fn a_storage_whose_key_is_not_confirmed_is_not_asked() {
    let (host, login) = storage().await;
    host_keys::forget("127.0.0.1", host.port);

    let refused = host.scoped(take(&login)).await.unwrap_err();

    let scan = refused.unless_refused().unwrap_err();
    assert_eq!(scan.ssh_port, host.port);
    assert_eq!(host.commands(), Vec::<String>::new());
}
