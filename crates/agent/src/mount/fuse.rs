// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the kernel says about FUSE mounts: whether the host can make any,
//! which ones are the agent's, and whether anyone reads from them.

use std::{
    io,
    path::{Path, PathBuf},
};

use nix::{
    errno::Errno,
    mount::{MntFlags, umount2},
};

use super::MountHost;
use crate::{
    backup::watchdog::{open_files, process_tree},
    snapshot::{MountTable, ToolError, run_tool},
};

/// What the kernel's mount table names as the source of the agent's mounts,
/// followed by the agent's process id.
const SOURCE_PREFIX: &str = "assimilate-mount-";

/// Why the host cannot mount archives.
#[derive(Debug, thiserror::Error)]
pub enum NoFuse {
    #[error(
        "this host has no FUSE ({}): load the kernel module with `modprobe fuse`, or, for an \
         agent in a container, give the container the device and the SYS_ADMIN capability",
        .0.display()
    )]
    Missing(PathBuf),
    #[error("the agent may not use FUSE: opening {} failed: {error}", device.display())]
    Unusable { device: PathBuf, error: io::Error },
}

/// The source this agent's mounts are named.
pub fn source_name() -> String {
    format!("{SOURCE_PREFIX}{}", std::process::id())
}

impl MountHost {
    /// Checks that the host has FUSE and lets the agent use it.
    pub async fn check_fuse(&self) -> Result<(), NoFuse> {
        let opened = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.device)
            .await;
        match opened {
            Ok(_) => Ok(()),
            // The device node is there but the module behind it is not.
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(nix::libc::ENODEV) =>
            {
                Err(NoFuse::Missing(self.device.clone()))
            }
            Err(error) => Err(NoFuse::Unusable {
                device: self.device.clone(),
                error,
            }),
        }
    }

    /// The host's mounts now.
    pub async fn table(&self) -> io::Result<MountTable> {
        let text = tokio::fs::read_to_string(&self.mountinfo).await?;
        Ok(MountTable::parse(&text))
    }

    /// Whether an archive is mounted on `point`, dead or alive.
    pub async fn is_mounted(&self, point: &Path) -> bool {
        self.table().await.is_ok_and(|table| {
            table
                .mount_of(point)
                .is_some_and(|mount| mount.point == point && is_ours(&mount.source))
        })
    }
}

fn is_ours(source: &str) -> bool {
    source.starts_with(SOURCE_PREFIX)
}

/// FUSE's own helper for unmounting without root, by the name FUSE 3 and FUSE
/// 2 give it.
const FUSERMOUNT: [&str; 2] = ["fusermount3", "fusermount"];

/// Why a mount could not be detached.
#[derive(Debug, thiserror::Error)]
pub enum DetachError {
    #[error("unmounting it failed: {0}")]
    Unmount(#[from] Errno),
    #[error(transparent)]
    Helper(#[from] ToolError),
}

/// Takes the mount on `point` out of the host's file tree at once, even
/// while something still has a file on it open.
pub async fn detach(point: &Path) -> Result<(), DetachError> {
    let answer = umount2(point, MntFlags::MNT_DETACH | MntFlags::UMOUNT_NOFOLLOW);
    detach_as_allowed(answer, &FUSERMOUNT, point).await
}

/// Goes by the kernel's `answer` to detaching the mount on `point`, unless
/// that is that the agent may not: only root may, so the first of `helpers`
/// the host has is asked instead. It is setuid, and unmounts for whoever made
/// the mount.
async fn detach_as_allowed(
    answer: nix::Result<()>,
    helpers: &[&str],
    point: &Path,
) -> Result<(), DetachError> {
    if answer != Err(Errno::EPERM) {
        return Ok(answer?);
    }
    let args = [
        "-u".as_ref(),
        "-z".as_ref(),
        "--".as_ref(),
        point.as_os_str(),
    ];
    let mut detached = Err(DetachError::Unmount(Errno::EPERM));
    for helper in helpers {
        detached = run_tool(Path::new(helper), &args)
            .await
            .map(drop)
            .map_err(DetachError::from);
        if !matches!(
            &detached,
            Err(DetachError::Helper(ToolError::Spawn { error, .. }))
                if error.kind() == io::ErrorKind::NotFound
        ) {
            break;
        }
    }
    detached
}

/// How many requests the processes below `roots` that serve a mount have read
/// from the kernel so far. It grows with anything that touches the mount and
/// stands still otherwise. `None` when no process has `device`, the FUSE
/// device, open.
pub async fn requests_served(roots: impl IntoIterator<Item = u32>, device: &Path) -> Option<u64> {
    let mut processes = Vec::new();
    for root in roots {
        processes.extend(process_tree(root).await);
    }
    let mut served = None;
    for process in processes {
        if open_files(process).await.iter().any(|file| file == device) {
            let io = tokio::fs::read_to_string(format!("/proc/{process}/io"))
                .await
                .unwrap_or_default();
            let reads = read_calls(&io).unwrap_or_default();
            served = Some(served.unwrap_or(0u64).saturating_add(reads));
        }
    }
    served
}

/// The `syscr` count of a `/proc/<pid>/io` file.
fn read_calls(io: &str) -> Option<u64> {
    io.lines()
        .find_map(|line| line.strip_prefix("syscr:"))
        .and_then(|count| count.trim().parse().ok())
}

/// Unmounts what an earlier run of the agent left mounted when it was killed:
/// a mount whose borg is gone answers nothing, and one whose borg lives on
/// keeps the repository locked.
pub async fn detach_leftovers(host: &MountHost) {
    let Ok(table) = host.table().await else {
        tracing::warn!("could not read the mount table; archives left mounted stay so");
        return;
    };
    for mount in table.mounts_from(is_ours) {
        if is_live_agent(&mount.source).await {
            continue;
        }
        let point = mount.point.display();
        let error = detach(&mount.point).await.err();
        tracing::info!(%point, ?error, "unmounting an archive an earlier run left mounted");
        if mount.point.starts_with(&host.base) {
            // Only ever an empty directory; one still mounted on stays.
            let _ = tokio::fs::remove_dir(&mount.point).await;
        }
    }
}

/// Whether the agent process that named a mount `source` still runs, this
/// one included.
async fn is_live_agent(source: &str) -> bool {
    let Some(pid) = source.strip_prefix(SOURCE_PREFIX) else {
        return false;
    };
    let Ok(theirs) = tokio::fs::read(format!("/proc/{pid}/comm")).await else {
        return false;
    };
    tokio::fs::read("/proc/self/comm")
        .await
        .is_ok_and(|ours| ours == theirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_without_fuse_says_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let host = MountHost::for_tests(dir.path());

        let missing = host.check_fuse().await.unwrap_err().to_string();
        assert!(missing.starts_with("this host has no FUSE"), "{missing}");
        assert!(missing.contains("modprobe fuse"), "{missing}");

        // A directory in place of the device can never be written to.
        tokio::fs::create_dir(&host.device).await.unwrap();
        let unusable = host.check_fuse().await.unwrap_err().to_string();
        assert!(
            unusable.starts_with("the agent may not use FUSE"),
            "{unusable}"
        );

        tokio::fs::remove_dir(&host.device).await.unwrap();
        tokio::fs::write(&host.device, b"").await.unwrap();
        host.check_fuse().await.unwrap();
    }

    #[tokio::test]
    async fn only_the_agents_own_mount_counts_as_mounted() {
        let dir = tempfile::tempdir().unwrap();
        let host = MountHost::for_tests(dir.path());
        assert!(!host.is_mounted(Path::new("/srv/a")).await);

        let ours = source_name();
        tokio::fs::write(
            &host.mountinfo,
            format!(
                "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / /srv/a ro - fuse {ours} ro\n3 1 \
                 0:3 / /srv/b ro - fuse borgfs ro\n"
            ),
        )
        .await
        .unwrap();

        assert!(host.is_mounted(Path::new("/srv/a")).await);
        assert!(!host.is_mounted(Path::new("/srv/a/etc")).await);
        assert!(!host.is_mounted(Path::new("/srv/b")).await);
        assert!(!host.is_mounted(Path::new("/srv")).await);
    }

    #[test]
    fn read_calls_are_taken_from_the_io_file() {
        assert_eq!(
            read_calls("rchar: 10\nwchar: 2\nsyscr: 42\nsyscw: 1\n"),
            Some(42)
        );
        assert_eq!(read_calls("rchar: 10\n"), None);
        assert_eq!(read_calls("syscr: many\n"), None);
    }

    /// The first helper the host has is asked, and its word is final.
    #[tokio::test]
    async fn without_root_the_helper_the_host_has_detaches() {
        let point = Path::new("/srv/a");
        let not_allowed = Err(Errno::EPERM);
        detach_as_allowed(not_allowed, &["/no/such/helper", "true"], point)
            .await
            .unwrap();

        let refused = detach_as_allowed(not_allowed, &["false", "true"], point).await;
        assert_eq!(
            refused.unwrap_err().to_string(),
            "false -u -z -- /srv/a failed: exited with exit status: 1"
        );
        let missing = detach_as_allowed(not_allowed, &["/no/such/helper"], point).await;
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .starts_with("could not start /no/such/helper")
        );
    }

    /// Any other answer of the kernel stands, and no helper is asked.
    #[tokio::test]
    async fn with_root_the_kernels_answer_stands() {
        let point = Path::new("/srv/a");
        detach_as_allowed(Ok(()), &["false"], point).await.unwrap();

        let not_mounted = detach_as_allowed(Err(Errno::EINVAL), &["true"], point).await;
        assert_eq!(
            not_mounted.unwrap_err().to_string(),
            "unmounting it failed: EINVAL: Invalid argument"
        );
    }

    /// Only a process with the device open serves a mount.
    #[tokio::test]
    async fn requests_are_counted_for_whoever_has_the_device_open() {
        let device = tempfile::NamedTempFile::new().unwrap();
        let path = tokio::fs::canonicalize(device.path()).await.unwrap();
        let pid = [std::process::id()];

        assert_eq!(requests_served(pid, Path::new("/no/device")).await, None);
        let first = requests_served(pid, &path).await.unwrap();
        // Counting reads files itself, so this process's count moves on.
        assert!(requests_served(pid, &path).await.unwrap() > first);
    }

    /// The mounts of an agent that still runs are left alone; those of one
    /// that is gone are detached and their mount point removed.
    #[tokio::test]
    async fn only_mounts_of_an_agent_that_is_gone_are_left_over() {
        let dir = tempfile::tempdir().unwrap();
        let host = MountHost::for_tests(dir.path());
        // Without a mount table there is nothing to go by.
        detach_leftovers(&host).await;

        let live = host.base.join("live");
        let gone = host.base.join("gone");
        let elsewhere = dir.path().join("elsewhere");
        for point in [&live, &gone, &elsewhere] {
            tokio::fs::create_dir_all(point).await.unwrap();
        }
        // No process id is this large.
        tokio::fs::write(
            &host.mountinfo,
            format!(
                "1 0 0:1 / {} ro - fuse {} ro\n2 0 0:2 / {} ro - fuse {SOURCE_PREFIX}4194305 \
                 ro\n3 0 0:3 / {} ro - fuse {SOURCE_PREFIX}4194305 ro\n",
                live.display(),
                source_name(),
                gone.display(),
                elsewhere.display(),
            ),
        )
        .await
        .unwrap();

        detach_leftovers(&host).await;

        assert!(tokio::fs::try_exists(&live).await.unwrap());
        assert!(!tokio::fs::try_exists(&gone).await.unwrap());
        assert!(tokio::fs::try_exists(&elsewhere).await.unwrap());
        assert!(!is_live_agent("borgfs").await);
    }
}
