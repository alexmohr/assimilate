// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Mounts an archive with a real borg and the kernel's FUSE, on a host that
//! has both. Elsewhere the same test checks that the agent says what is
//! missing. `ASSIMILATE_TEST_FUSE=1` makes a host without them fail instead,
//! and `BORG_BINARY`, or else `ASSIMILATE_TEST_BORG` as in CI, picks the borg:
//!
//! ```text
//! ASSIMILATE_TEST_FUSE=1 BORG_BINARY=/path/to/borg cargo test -p agent real_borg -- --nocapture
//! ```

use std::path::Path;

use super::*;

/// What the agent says when the host cannot mount archives.
const CANNOT_MOUNT: &[&str] = &[
    "this host has no FUSE",
    "the agent may not use FUSE",
    "could not start borg",
    "borg could not mount it",
];

/// A repository on this host with one archive in it.
struct Repo {
    borg: Borg,
    source: PathBuf,
}

impl Repo {
    async fn create(root: &Path) -> Self {
        let source = root.join("source");
        write_file(&source.join("etc/motd"), "hello from the archive\n").await;
        let binary = std::env::var_os("BORG_BINARY")
            .or_else(|| std::env::var_os("ASSIMILATE_TEST_BORG"))
            .unwrap_or_else(|| "borg".into());
        let env = [
            ("BORG_REPO", root.join("repo")),
            ("BORG_BASE_DIR", root.join("base")),
            ("BORG_PASSPHRASE", PathBuf::from("hunter2")),
        ];
        let env = env
            .map(|(key, value)| (key.to_owned(), value.display().to_string()))
            .to_vec();
        let repo = Self {
            borg: Borg::with_extra_env(PathBuf::from(binary), env),
            source,
        };
        repo.borg(&["init", "--encryption", "repokey"]).await;
        repo.create_archive("monday").await;
        repo
    }

    /// Whether borg ran and succeeded.
    async fn borg(&self, args: &[&str]) -> bool {
        self.borg
            .run(args, &[])
            .await
            .is_ok_and(|output| output.status.success())
    }

    async fn create_archive(&self, name: &str) -> bool {
        let archive = format!("::{name}");
        let source = self.source.display().to_string();
        self.borg(&["create", "--lock-wait", "1", &archive, &source])
            .await
    }
}

async fn write_file(path: &Path, text: &str) {
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, text).await.unwrap();
}

/// A job that mounts `repo`'s archive through the host's own mount table and
/// FUSE device.
fn job(fixture: &Fixture, repo: &Repo, idle: Duration) -> MountJob {
    let mut job = fixture.job("");
    job.request.archive_name = Some("monday".to_owned());
    job.idle = idle;
    job.borg = repo.borg.clone();
    job.host = MountHost::real_below(&fixture.root);
    job
}

async fn kernel_lists(point: &Path) -> bool {
    tokio::fs::read_to_string("/proc/self/mountinfo")
        .await
        .unwrap()
        .contains(&point.display().to_string())
}

#[tokio::test]
async fn a_real_archive_is_mounted_or_the_host_says_why_not() {
    let mut fixture = Fixture::new().await;
    let repo = Repo::create(&fixture.root).await;
    let idle = Duration::from_secs(8);
    let running = fixture.start(job(&fixture, &repo, idle));
    let first = fixture.next().await;
    let point = fixture.root.join("mounts/1/monday");

    if first != mounted_at(&point) {
        let said = failed(&first);
        println!("NOT MOUNTED on this host, so nothing below was checked: {said}");
        assert!(CANNOT_MOUNT.iter().any(|why| said.starts_with(why)));
        assert!(std::env::var_os("ASSIMILATE_TEST_FUSE").is_none(), "{said}");
        return;
    }

    // The archive's files are there under their original path.
    let inside = point
        .join(repo.source.strip_prefix("/").unwrap())
        .join("etc/motd");
    let read = tokio::fs::read_to_string(&inside).await.unwrap();
    assert_eq!(read, "hello from the archive\n");
    let denied = tokio::fs::write(&inside, "changed").await;
    assert!(denied.is_err(), "the mount must be read-only");

    // The mount keeps the repository locked, but it can still be listed.
    assert!(!repo.create_archive("too-early").await);
    assert!(repo.borg(&["list", "--lock-wait", "1"]).await);

    // Looking at it again and again keeps it, for longer than its timeout.
    for _ in 0..40 {
        tokio::fs::metadata(&point).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        nix::sys::statfs::statfs(&point).unwrap();
    }
    assert!(kernel_lists(&point).await);

    // Left alone it goes, and the repository can be written to again.
    assert_eq!(fixture.next().await, unmounted("idle"));
    running.await.unwrap();
    assert!(!kernel_lists(&point).await);
    assert!(!exists(&point).await);
    assert!(repo.create_archive("tuesday").await);

    // A file someone still has open does not keep it either.
    let running = fixture.start(job(&fixture, &repo, Duration::from_mins(5)));
    assert_eq!(fixture.next().await, mounted_at(&point));
    let open = tokio::fs::File::open(&inside).await.unwrap();
    assert!(fixture.mounts.stop("m-1", UnmountReason::Requested));
    assert_eq!(fixture.next().await, unmounted("requested"));
    running.await.unwrap();
    assert!(!kernel_lists(&point).await);
    drop(open);
    assert!(repo.create_archive("wednesday").await);

    // An archive that is not there is named in borg's words.
    let mut missing = job(&fixture, &repo, idle);
    missing.request.archive_name = Some("nope".to_owned());
    fixture.start(missing).await.unwrap();
    assert!(failed(&fixture.next().await).contains("does not exist"));

    // borg stopped from outside, as when the host shuts down, leaves a dead
    // mount, which the agent removes.
    let mut all = job(&fixture, &repo, Duration::from_mins(5));
    all.request.archive_name = None;
    let running = fixture.start(all);
    let point = fixture.root.join("mounts/1/all-archives");
    assert_eq!(fixture.next().await, mounted_at(&point));
    assert!(exists(&point.join("wednesday")).await);
    let serving = crate::backup::watchdog::process_tree(std::process::id()).await;
    for pid in serving {
        let command = tokio::fs::read(format!("/proc/{pid}/cmdline"))
            .await
            .unwrap_or_default();
        if String::from_utf8_lossy(&command).contains(&point.display().to_string()) {
            let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
            nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).ok();
        }
    }
    assert_eq!(fixture.next().await, unmounted("ended"));
    running.await.unwrap();
    assert!(!kernel_lists(&point).await);
    assert!(repo.create_archive("thursday").await);
}
