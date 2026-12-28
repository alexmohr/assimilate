// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use shared::{
    mounts::AgentMount,
    task_registry::TaskRegistry,
    types::{AgentConfig, RepoId},
};

use super::*;
use crate::{
    borg::Borg,
    executor::ExecutorCommand,
    host_policy::RestoreRules,
    tests::files::{exists, write},
};

mod real_borg;

/// A stand-in for borg: `mount` adds the mount to a mount table of its own
/// and serves it until interrupted, holding the FUSE device open. The mount
/// may be ended as soon as it shows up, so it shows up only after `INT` and
/// `TERM` are handled.
const FAKE_BORG: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo "$*" >> "$dir/calls"
printf '%s' "$BORG_PASSPHRASE" > "$dir/passphrase"
for arg; do
  last=$arg
  case $arg in fsname=*) source=${arg#fsname=} ;; esac
done
if [ "$1" = umount ]; then
  [ "$FAKE_MODE" = stuck ] || : > "$dir/mountinfo"
  exit 0
fi
case $FAKE_MODE in
  fail) echo "Archive nope does not exist" >&2; exit 2 ;;
  hang) exec sleep 600 ;;
esac
exec 9< "$dir/fuse"
show() { echo "9 0 0:9 / $last ro - fuse $source ro" > "$dir/mountinfo"; }
if [ "$FAKE_MODE" = ended ]; then show; sleep 1; exit 0; fi
sleep 600 9<&- > /dev/null 2>&1 &
trap 'kill $!; [ -n "$FAKE_MODE" ] || : > "$dir/mountinfo"; exit 0' INT TERM
show
wait
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    mounts: Mounts,
    tx: mpsc::Sender<AgentToServer>,
    rx: mpsc::Receiver<AgentToServer>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = tokio::fs::canonicalize(dir.path()).await.unwrap();
        write(&root.join("borg"), FAKE_BORG, 0o755).await;
        write(&root.join("fuse"), "", 0o600).await;
        write(&root.join("mountinfo"), "", 0o600).await;
        let (tx, rx) = mpsc::channel(8);
        Self {
            _dir: dir,
            root,
            mounts: Mounts::default(),
            tx,
            rx,
        }
    }

    fn host(&self) -> MountHost {
        MountHost::for_tests(&self.root)
    }

    fn request(archive: Option<&str>) -> MountRequest {
        MountRequest {
            request_id: "m-1".to_owned(),
            repo_id: RepoId(1),
            archive_name: archive.map(str::to_owned),
            mount_point: None,
            idle_timeout_minutes: 30,
        }
    }

    /// A job with the fake borg behaving as `mode` says.
    fn job(&self, mode: &str) -> MountJob {
        MountJob {
            request: Self::request(Some("web-01")),
            idle: Duration::from_mins(5),
            target: BackupTarget {
                passphrase: "hunter2".to_owned(),
                ..BackupTarget::default()
            },
            hostname: "web-01".to_owned(),
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            borg: Borg::with_extra_env(
                self.root.join("borg"),
                vec![("FAKE_MODE".to_owned(), mode.to_owned())],
            ),
            rules: RestoreRules::Anywhere,
            host: self.host(),
            timing: Timing {
                poll: Duration::from_millis(10),
                start: Duration::from_secs(20),
                watch: Duration::from_millis(50),
                stop: Duration::from_secs(5),
            },
            link: None,
            outbound: self.tx.clone(),
        }
    }

    fn start(&self, job: MountJob) -> tokio::task::JoinHandle<()> {
        let ticket = self.mounts.begin(&job.request).unwrap();
        tokio::spawn(job.run(ticket))
    }

    async fn next(&mut self) -> serde_json::Value {
        let message = tokio::time::timeout(Duration::from_secs(30), self.rx.recv())
            .await
            .unwrap()
            .unwrap();
        serde_json::to_value(message).unwrap()
    }

    async fn calls(&self) -> String {
        tokio::fs::read_to_string(self.root.join("calls"))
            .await
            .unwrap()
    }
}

fn mounted_at(point: &Path) -> serde_json::Value {
    serde_json::json!({
        "type": "ArchiveMounted",
        "payload": { "request_id": "m-1", "mount_point": point },
    })
}

fn unmounted(reason: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "ArchiveUnmounted",
        "payload": { "request_id": "m-1", "reason": reason },
    })
}

fn failed(message: &serde_json::Value) -> &str {
    message.pointer("/payload/error").unwrap().as_str().unwrap()
}

#[tokio::test]
async fn an_archive_is_mounted_until_it_is_asked_to_go() {
    let mut fixture = Fixture::new().await;
    let point = fixture.root.join("mounts/1/web-01");
    let running = fixture.start(fixture.job(""));

    assert_eq!(fixture.next().await, mounted_at(&point));
    assert!(exists(&point).await);
    assert_eq!(
        fixture.mounts.list(),
        [AgentMount {
            request_id: "m-1".to_owned(),
            repo_id: RepoId(1),
            archive_name: Some("web-01".to_owned()),
            mount_point: Some(point.display().to_string()),
            idle_timeout_minutes: 30,
        }]
    );

    assert!(fixture.mounts.stop("m-1", UnmountReason::Requested));
    assert_eq!(fixture.next().await, unmounted("requested"));
    running.await.unwrap();
    assert_eq!(fixture.mounts.list(), Vec::new());
    assert!(!exists(&fixture.root.join("mounts/1")).await);

    // Nobody else may read the files, and the passphrase shows up nowhere.
    assert_eq!(
        fixture.calls().await,
        format!(
            "mount --foreground --lock-wait 60 -o fsname=assimilate-mount-{} -- ::web-01 {}\n",
            std::process::id(),
            point.display()
        )
    );
    let passphrase = fixture.root.join("passphrase");
    assert_eq!(
        tokio::fs::read_to_string(passphrase).await.unwrap(),
        "hunter2"
    );
}

#[tokio::test]
async fn an_unused_mount_ends_by_itself() {
    let mut fixture = Fixture::new().await;
    let mut job = fixture.job("");
    job.idle = Duration::from_millis(200);
    job.request.archive_name = None;
    let (_reporter, link) = crate::link::channel();
    job.link = Some(link);
    let running = fixture.start(job);

    let point = fixture.root.join("mounts/1/all-archives");
    assert_eq!(fixture.next().await, mounted_at(&point));
    assert_eq!(fixture.next().await, unmounted("idle"));
    running.await.unwrap();
    assert!(fixture.calls().await.contains(" -- :: "));
}

/// `borg umount` typed on the host ends borg, and with it the mount.
#[tokio::test]
async fn a_mount_ended_on_the_host_is_reported() {
    let mut fixture = Fixture::new().await;
    let running = fixture.start(fixture.job("ended"));
    fixture.next().await;

    assert_eq!(fixture.next().await, unmounted("ended"));
    running.await.unwrap();
    // borg went without cleaning up, so the mount was removed for it.
    assert!(fixture.calls().await.contains("\numount -- "));
}

/// A mount that even `borg umount` leaves is detached by the agent; this one
/// is only in the fake mount table, so that fails, and is no reason to hang.
#[tokio::test]
async fn a_mount_borg_leaves_behind_does_not_hold_the_agent_up() {
    let mut fixture = Fixture::new().await;
    let running = fixture.start(fixture.job("stuck"));
    fixture.next().await;

    fixture.mounts.stop_all(UnmountReason::AgentStopped);

    assert_eq!(fixture.next().await, unmounted("agent_stopped"));
    running.await.unwrap();
}

#[tokio::test]
async fn borgs_own_words_say_why_a_mount_failed() {
    let mut fixture = Fixture::new().await;
    fixture.start(fixture.job("fail")).await.unwrap();

    assert_eq!(
        failed(&fixture.next().await),
        "borg could not mount it: Archive nope does not exist"
    );
    assert!(!exists(&fixture.root.join("mounts")).await);
}

#[tokio::test]
async fn a_mount_that_never_comes_up_is_given_up_or_cancelled() {
    let mut fixture = Fixture::new().await;
    let mut job = fixture.job("hang");
    job.timing.start = Duration::from_millis(100);
    fixture.start(job).await.unwrap();
    assert_eq!(
        failed(&fixture.next().await),
        "borg did not mount it within 0 minutes"
    );

    let running = fixture.start(fixture.job("hang"));
    assert!(fixture.mounts.stop("m-1", UnmountReason::Requested));
    assert_eq!(fixture.next().await, unmounted("requested"));
    running.await.unwrap();
}

#[tokio::test]
async fn a_host_that_cannot_mount_says_so() {
    let mut fixture = Fixture::new().await;
    let mut no_borg = fixture.job("");
    no_borg.borg = Borg::with_extra_env(PathBuf::from("/no/such/borg"), Vec::new());
    fixture.start(no_borg).await.unwrap();
    assert!(failed(&fixture.next().await).starts_with("could not start borg"));

    let mut off = fixture.job("");
    off.rules = RestoreRules::Off;
    fixture.start(off).await.unwrap();
    assert!(failed(&fixture.next().await).contains("turns file restores off"));

    tokio::fs::remove_file(fixture.root.join("fuse"))
        .await
        .unwrap();
    fixture.start(fixture.job("")).await.unwrap();
    assert!(failed(&fixture.next().await).starts_with("this host has no FUSE"));

    // Told to nobody once the server connection is gone for good.
    let job = fixture.job("");
    fixture.rx.close();
    fixture.start(job).await.unwrap();
}

/// An executor that mounts with the fixture's host and knows repository 1.
async fn executor(fixture: &Fixture, registry: &TaskRegistry) -> Executor {
    let config = serde_json::json!({
        "agent_hostname": "web-01",
        "skip_targets": [],
        "repos": [{
            "repo_id": 1,
            "name": "daily",
            "repo_path": "/backup/daily",
            "ssh_user": "borg",
            "ssh_host": "nas",
            "ssh_port": 22,
            "ssh_host_key": "",
            "passphrase": "hunter2",
            "compression": "lz4",
            "enabled": true,
            "schedules": [],
        }],
    });
    let mut executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        registry.clone(),
    );
    executor.mounted.host = fixture.host();
    let config: AgentConfig = serde_json::from_value(config).unwrap();
    *executor.current_config.lock().await = Some(config);
    executor
}

#[tokio::test]
async fn a_request_that_cannot_be_admitted_is_answered() {
    let mut fixture = Fixture::new().await;
    let registry = TaskRegistry::default();
    let executor = executor(&fixture, &registry).await;
    let tx = fixture.tx.clone();

    let mut unknown = Fixture::request(None);
    unknown.repo_id = RepoId(99);
    mount(&executor, unknown, &tx).await;
    assert_eq!(
        failed(&fixture.next().await),
        "repo not found in agent config"
    );

    let mut forever = Fixture::request(None);
    forever.idle_timeout_minutes = 0;
    mount(&executor, forever, &tx).await;
    assert_eq!(
        failed(&fixture.next().await),
        "the idle timeout must be from 5 to 240 minutes"
    );

    let _ticket = executor
        .mounted
        .mounts
        .begin(&Fixture::request(None))
        .unwrap();
    mount(&executor, Fixture::request(None), &tx).await;
    assert_eq!(
        failed(&fixture.next().await),
        "this mount was already asked for"
    );

    // The live mount reports its own end; one that is unknown is answered.
    unmount(&executor, "m-1".to_owned(), &tx).await;
    unmount(&executor, "other".to_owned(), &tx).await;
    let gone = fixture.next().await;
    assert_eq!(gone.pointer("/payload/request_id").unwrap(), "other");
    assert_eq!(gone.pointer("/payload/reason").unwrap(), "ended");
    assert_eq!(registry.pending_count(), 0);
}

/// A dry run lists what the backup would hold, so no mounted archive.
#[tokio::test]
async fn a_dry_run_leaves_out_mounted_archives() {
    let fixture = Fixture::new().await;
    let executor = executor(&fixture, &TaskRegistry::default()).await;
    let schedule = crate::executor::tests::make_schedule(10, vec!["/"]);
    let config = executor.current_config.lock().await.clone().unwrap();
    let mut repo = config.repos.first().unwrap().clone();
    repo.schedules = vec![schedule.clone()];

    let params = executor
        .dry_run_params(&config, &repo, &schedule, "dry".to_owned())
        .await;

    let expected = [
        schedule.exclude_patterns,
        executor.mounted.mounts.exclude_patterns(),
    ]
    .concat();
    assert_eq!(params.exclude_patterns, expected);
    assert!(expected.contains(&format!("pp:{}", shared::mounts::DEFAULT_MOUNT_BASE)));
}

/// Reporting ends with the connection for good.
#[tokio::test]
async fn mounts_are_reported_until_the_client_is_gone() {
    let mut fixture = Fixture::new().await;
    let (reporter, link) = crate::link::channel();
    reporter.report(crate::link::LinkState::Up);
    drop(reporter);
    report_mounts(link, &fixture.mounts, &fixture.tx).await;
    assert_eq!(
        fixture.next().await.pointer("/type").unwrap(),
        "ActiveMounts"
    );
}

/// Through the running executor: the request fails on a host without FUSE,
/// and every connection is told what is mounted.
#[tokio::test]
async fn the_executor_mounts_and_reports_on_each_connection() {
    let mut fixture = Fixture::new().await;
    tokio::fs::remove_file(fixture.root.join("fuse"))
        .await
        .unwrap();
    let registry = TaskRegistry::default();
    let (reporter, link) = crate::link::channel();
    let executor = executor(&fixture, &registry).await.with_server_link(link);
    let (commands, received) = mpsc::channel(4);
    let running = tokio::spawn(executor.run(received, fixture.tx.clone()));

    reporter.report(crate::link::LinkState::Up);
    assert_eq!(
        fixture.next().await,
        serde_json::json!({ "type": "ActiveMounts", "payload": { "mounts": [] } })
    );

    let request = Fixture::request(Some("web-01"));
    commands
        .send(ExecutorCommand::MountArchive(request))
        .await
        .unwrap();
    assert!(failed(&fixture.next().await).starts_with("this host has no FUSE"));

    commands
        .send(ExecutorCommand::UnmountArchive("gone".to_owned()))
        .await
        .unwrap();
    let gone = fixture.next().await;
    assert_eq!(gone.pointer("/payload/request_id").unwrap(), "gone");

    drop(commands);
    running.await.unwrap();
    assert_eq!(registry.shutdown(Duration::from_secs(10)).await, 0);
}
