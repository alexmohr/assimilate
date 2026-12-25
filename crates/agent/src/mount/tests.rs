// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::types::RepoId;

use super::*;

fn request(id: &str) -> MountRequest {
    MountRequest {
        request_id: id.to_owned(),
        repo_id: RepoId(3),
        archive_name: Some("web-01".to_owned()),
        mount_point: None,
        idle_timeout_minutes: 30,
    }
}

#[tokio::test]
async fn a_mount_is_listed_from_its_request_to_its_end() {
    let mounts = Mounts::default();
    let ticket = mounts.begin(&request("a")).unwrap();
    assert!(mounts.begin(&request("a")).is_none());
    let making = AgentMount {
        request_id: "a".to_owned(),
        repo_id: RepoId(3),
        archive_name: Some("web-01".to_owned()),
        mount_point: None,
        idle_timeout_minutes: 30,
    };
    assert_eq!(mounts.list(), std::slice::from_ref(&making));

    ticket.mounted_at("/mnt/archive");
    let mounted = AgentMount {
        mount_point: Some("/mnt/archive".to_owned()),
        ..making
    };
    assert_eq!(mounts.list(), [mounted]);

    drop(ticket);
    assert_eq!(mounts.list(), Vec::new());
}

#[tokio::test]
async fn the_first_reason_to_end_is_the_one_kept() {
    let mounts = Mounts::default();
    let mut asked = mounts.begin(&request("a")).unwrap();
    let mut other = mounts.begin(&request("b")).unwrap();

    assert!(mounts.stop("a", UnmountReason::Requested));
    mounts.stop_all(UnmountReason::AgentStopped);

    assert_eq!(asked.stopped().await, UnmountReason::Requested);
    assert_eq!(other.stopped().await, UnmountReason::AgentStopped);
    assert!(!mounts.stop("c", UnmountReason::Requested));
}

#[test]
fn backups_leave_out_every_mounted_archive() {
    let mounts = Mounts::default();
    let own = mounts.begin(&request("a")).unwrap();
    own.mounted_at("/run/assimilate/mounts/3/web-01");
    let named = mounts.begin(&request("b")).unwrap();
    named.mounted_at("/mnt/archive");

    assert_eq!(
        mounts.exclude_patterns(),
        ["pp:/run/assimilate/mounts", "pp:/mnt/archive"]
    );
}

#[test]
fn an_agent_can_be_told_where_to_mount() {
    let home = base_dir(Some("/home/ada/.local/share/assimilate/mounts".into()));
    assert_eq!(
        home,
        PathBuf::from("/home/ada/.local/share/assimilate/mounts")
    );
    for unusable in [None, Some("mounts".into()), Some(OsString::new())] {
        assert_eq!(base_dir(unusable), PathBuf::from(DEFAULT_MOUNT_BASE));
    }

    let mounts = Mounts::default();
    let own = mounts.begin(&request("a")).unwrap();
    own.mounted_at("/home/ada/.local/share/assimilate/mounts/3/web-01");
    assert_eq!(
        mounts.exclude_patterns_with(&home),
        ["pp:/home/ada/.local/share/assimilate/mounts"]
    );
}
