// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The helper and the agent's side of it, over a real socket, with the
//! libvirt doubles under `tests/mock-virt` as the host.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use shared::vm::{VmDomainConfig, VmRunAction, VmSnapshotConfig, VmSnapshotMode, VmState};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{UnixListener, UnixStream},
    sync::oneshot,
    task::JoinHandle,
};

use super::{
    Helper, HelperHost, SnapshotLock,
    client::{VmHelperClient, VmHelperError},
    protocol::{Hello, MAX_FRAME_BYTES, Reply, Request, StageSettings, read_frame, write_frame},
};
use crate::{
    host_policy::TrustedOwner,
    tests::files::{exists, set_mode, trusted_dir, write},
    vm::MockVmTools,
};

const VERSION: &str = "1.2.3";

/// How long anything a test waits for may take.
const PATIENCE: Duration = Duration::from_secs(40);

/// A host with a helper: `web01` runs on a qcow2 image and `build01` on a raw
/// one, and the policy lists both. `secret01` is not listed.
pub(crate) struct Host {
    dir: tempfile::TempDir,
}

/// A running helper.
struct Running {
    task: JoinHandle<()>,
    stop: oneshot::Sender<()>,
}

/// Waits for a helper to exit.
async fn exit_of(task: JoinHandle<()>) {
    tokio::time::timeout(PATIENCE, task)
        .await
        .expect("the helper exits")
        .unwrap();
}

impl Running {
    /// Stops the helper the way systemd does, and waits for it to exit.
    async fn stop(self) {
        let _ = self.stop.send(());
        exit_of(self.task).await;
    }

    async fn exited(self) {
        exit_of(self.task).await;
    }
}

impl Host {
    pub(crate) async fn new() -> Self {
        let dir = trusted_dir().await;
        for folder in ["state", "images", "srv"] {
            tokio::fs::create_dir(dir.path().join(folder))
                .await
                .unwrap();
            set_mode(&dir.path().join(folder), 0o755).await;
        }
        let host = Self { dir };
        host.state("domains", "web01\nbuild01\nsecret01\n").await;
        host.state(
            "states",
            "web01 running\nbuild01 running\nsecret01 running\n",
        )
        .await;
        for image in ["web01.qcow2", "build01.raw", "secret01.qcow2"] {
            let path = host.path("images").join(image);
            write(&path, vec![0; 8192], 0o644).await;
            let name = image.split_once('.').unwrap().0;
            host.state(
                &format!("disks-{name}"),
                &format!("file disk vda {}\n", path.display()),
            )
            .await;
        }
        host.state("space", "100000000000 200000000000\n").await;
        host.policy(r#""web01", "build01""#).await;
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) async fn state(&self, name: &str, content: &str) {
        tokio::fs::write(self.path("state").join(name), content)
            .await
            .unwrap();
    }

    async fn read_state(&self, name: &str) -> String {
        tokio::fs::read_to_string(self.path("state").join(name))
            .await
            .unwrap_or_default()
    }

    /// Writes the policy, listing `domains`.
    async fn policy(&self, domains: &str) {
        self.raw_policy(&format!(
            "vm_staging_dir = {:?}\nvm_domains = [{domains}]\n",
            self.staging()
        ))
        .await;
    }

    async fn raw_policy(&self, text: &str) {
        write(&self.path("policy.toml"), text, 0o644).await;
    }

    pub(crate) fn staging(&self) -> String {
        self.path("srv/staging").to_string_lossy().into_owned()
    }

    fn staged(&self, name: &str) -> PathBuf {
        Path::new(&self.staging()).join(name)
    }

    pub(crate) fn config(&self) -> VmSnapshotConfig {
        VmSnapshotConfig {
            enabled: true,
            staging_dir: self.staging(),
            timeout_seconds: 60,
            ..VmSnapshotConfig::default()
        }
    }

    fn helper_host(&self) -> HelperHost {
        HelperHost {
            policy_file: self.path("policy.toml"),
            lock_file: self.path("vm.lock"),
            owner: TrustedOwner::current(),
            anchor: self.dir.path().to_owned(),
            agent_uid: nix::unistd::geteuid().as_raw(),
            tools: MockVmTools {
                state: self.path("state"),
            },
        }
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.path("vm.sock")
    }

    fn listen(&self) -> std::os::unix::net::UnixListener {
        let listener = std::os::unix::net::UnixListener::bind(self.socket()).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    fn serve(&self, helper: Helper) -> Running {
        serve_on(self.listen(), helper)
    }

    fn start(&self) -> Running {
        self.serve(Helper::new(self.helper_host(), VERSION.to_owned()))
    }

    /// Starts a helper of the agent's own version.
    pub(crate) fn start_for_agent(&self) -> oneshot::Sender<()> {
        self.serve(Helper::new(
            self.helper_host(),
            crate::agent_version_string().to_owned(),
        ))
        .stop
    }

    /// Whether a helper of this host still guards a run.
    pub(crate) async fn is_guarded(&self) -> bool {
        // Dropped at once: only whether another run could start matters.
        let client = VmHelperClient::new(self.socket());
        let config = self.config();
        tokio::time::timeout(
            Duration::from_millis(500),
            client.stage_one(&config, "web01"),
        )
        .await
        .is_err()
    }

    fn client(&self) -> VmHelperClient {
        VmHelperClient::new(self.socket()).of_version(VERSION)
    }

    /// Waits until the doubles have been called with `call`.
    async fn called(&self, call: &str) {
        eventually(async || self.read_state("calls.log").await.contains(call)).await;
    }
}

fn serve_on(listener: std::os::unix::net::UnixListener, helper: Helper) -> Running {
    let listener = UnixListener::from_std(listener).unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(helper.serve(listener, async {
        // A dropped sender never stops the helper.
        if stopped.await.is_err() {
            std::future::pending::<()>().await;
        }
    }));
    Running { task, stop }
}

pub(crate) async fn eventually(condition: impl AsyncFn() -> bool) {
    tokio::time::timeout(PATIENCE, async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("what the test waits for happens");
}

pub(crate) fn selecting(config: VmSnapshotConfig, name: &str, included: bool) -> VmSnapshotConfig {
    VmSnapshotConfig {
        domains: vec![VmDomainConfig {
            name: name.to_owned(),
            included: Some(included),
            limit_bytes: None,
        }],
        ..config
    }
}

/// The reason the helper gives for refusing to stage `config`.
async fn refusal(host: &Host, config: &VmSnapshotConfig) -> String {
    match host.client().stage_all(config).await {
        Err(VmHelperError::Refused(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_scan_lists_every_domain_and_marks_what_is_left_out() {
    let host = Host::new().await;
    let helper = host.start();

    let vms = host
        .client()
        .scan(&selecting(host.config(), "build01", false))
        .await
        .unwrap();

    let shown: Vec<_> = vms
        .iter()
        .map(|vm| (vm.name.as_str(), vm.state, vm.mode))
        .collect();
    assert_eq!(
        shown,
        [
            ("web01", VmState::Running, VmSnapshotMode::Incremental),
            ("build01", VmState::Running, VmSnapshotMode::Excluded),
            ("secret01", VmState::Running, VmSnapshotMode::Excluded),
        ]
    );
    helper.stop().await;
}

/// Full image first, increment next, a fallback copy for the raw disk, and
/// nothing of the domain the policy does not list.
#[tokio::test]
async fn staging_is_incremental_and_leaves_an_unlisted_domain_alone() {
    let host = Host::new().await;
    let helper = host.start();
    let actions = async || {
        let (outcomes, _images) = host.client().stage_all(&host.config()).await.unwrap();
        outcomes
            .into_iter()
            .map(|outcome| {
                assert_eq!(outcome.error, None);
                (outcome.name, outcome.action, outcome.mode)
            })
            .collect::<Vec<_>>()
    };

    let expected = |web01| {
        [
            ("web01".to_owned(), web01, VmSnapshotMode::Incremental),
            (
                "build01".to_owned(),
                VmRunAction::Copy,
                VmSnapshotMode::FullCopy,
            ),
            (
                "secret01".to_owned(),
                VmRunAction::Skipped,
                VmSnapshotMode::Excluded,
            ),
        ]
    };
    assert_eq!(actions().await, expected(VmRunAction::FullImage));
    assert_eq!(actions().await, expected(VmRunAction::Increment));
    assert!(exists(&host.staged("web01").join("chain.txt")).await);
    assert!(!exists(&host.staged("secret01")).await);
    helper.stop().await;
}

/// A domain somebody turned on by name has to be backed up, so a run without
/// it must not pass.
#[tokio::test]
async fn a_domain_selected_by_name_but_not_listed_fails() {
    let host = Host::new().await;
    let helper = host.start();
    let config = selecting(host.config(), "secret01", true);

    let (outcomes, _images) = host.client().stage_all(&config).await.unwrap();

    let secret = outcomes
        .iter()
        .find(|outcome| outcome.name == "secret01")
        .unwrap();
    let error = secret.error.as_deref().unwrap();
    assert!(error.contains("does not list"), "{error}");
    assert!(!exists(&host.staged("secret01")).await);
    helper.stop().await;
}

#[tokio::test]
async fn one_domain_is_staged_only_if_it_is_listed_and_there() {
    let host = Host::new().await;
    host.policy(r#""web01", "gone01""#).await;
    let helper = host.start();
    let stage = async |name: &str| {
        host.client()
            .stage_one(&host.config(), name)
            .await
            .unwrap()
            .error
    };

    assert_eq!(stage("web01").await, None);
    for name in ["secret01", "-web01", "../web01", "web01/..", ""] {
        let error = stage(name).await.unwrap();
        assert!(error.contains("does not list"), "{name:?}: {error}");
    }
    let error = stage("gone01").await.unwrap();
    assert!(error.contains("no virtual machine named gone01"), "{error}");
    let calls = host.read_state("calls.log").await;
    assert!(!calls.contains("secret01"), "{calls}");
    assert!(!calls.contains("-web01"), "{calls}");
    assert!(!calls.contains(".."), "{calls}");
    helper.stop().await;
}

#[tokio::test]
async fn another_staging_folder_than_the_policys_is_refused_naming_both() {
    let host = Host::new().await;
    let helper = host.start();
    let config = VmSnapshotConfig {
        staging_dir: "/etc/cron.d".to_owned(),
        ..host.config()
    };

    let reason = refusal(&host, &config).await;

    assert!(reason.contains("/etc/cron.d"), "{reason}");
    assert!(reason.contains(&host.staging()), "{reason}");
    // The same folder spelled another way is the same folder.
    let config = VmSnapshotConfig {
        staging_dir: format!("{}/", host.staging()),
        ..host.config()
    };
    assert!(host.client().stage_all(&config).await.is_ok());
    helper.stop().await;
}

#[tokio::test]
async fn a_staging_folder_somebody_else_can_write_or_link_in_is_refused() {
    let host = Host::new().await;
    let helper = host.start();
    let staging = PathBuf::from(host.staging());
    tokio::fs::create_dir_all(staging.join("web01"))
        .await
        .unwrap();
    set_mode(&staging, 0o777).await;
    set_mode(&staging.join("web01"), 0o755).await;

    let reason = refusal(&host, &host.config()).await;
    assert!(reason.contains("writable by"), "{reason}");

    set_mode(&staging, 0o755).await;
    let target = host.path("target");
    tokio::fs::write(&target, "kept").await.unwrap();
    tokio::fs::symlink(&target, staging.join("web01/domain.xml"))
        .await
        .unwrap();
    let reason = refusal(&host, &host.config()).await;
    assert!(reason.contains("symbolic link"), "{reason}");
    assert_eq!(tokio::fs::read(&target).await.unwrap(), b"kept");
    helper.stop().await;
}

/// The policy is read for every request, and nothing is done without one
/// that says both the folder and the domains.
#[tokio::test]
async fn a_host_whose_policy_does_not_say_what_is_allowed_refuses() {
    let host = Host::new().await;
    let helper = host.start();
    let staging = format!("vm_staging_dir = {:?}\n", host.staging());
    let off = format!("vms = false\n{staging}vm_domains = []\n");
    for (policy, named) in [
        ("", "vm_staging_dir"),
        (staging.as_str(), "vm_domains"),
        ("vm_domains = [\"web01\"]\n", "vm_staging_dir"),
        (off.as_str(), "turns virtual machine backups off"),
        ("vm_domains = [\"-x\"]\n", "not a usable"),
    ] {
        host.raw_policy(policy).await;
        let reason = refusal(&host, &host.config()).await;
        assert!(reason.contains(named), "{policy:?}: {reason}");
        let scan = host.client().scan(&host.config()).await;
        assert!(matches!(scan, Err(VmHelperError::Refused(_))), "{scan:?}");
    }
    host.raw_policy("").await;
    set_mode(&host.path("policy.toml"), 0o666).await;
    let reason = refusal(&host, &host.config()).await;
    assert!(reason.contains("not trusted"), "{reason}");
    assert!(!exists(Path::new(&host.staging())).await);
    helper.stop().await;
}

#[tokio::test]
async fn numbers_out_of_bounds_are_refused() {
    let host = Host::new().await;
    let helper = host.start();
    let config = VmSnapshotConfig {
        full_interval: 0,
        ..host.config()
    };

    let reason = refusal(&host, &config).await;

    assert!(reason.contains("interval"), "{reason}");
    helper.stop().await;
}

/// "No limit" on the server must not let a run fill the host's disk, nor
/// must a disk that cannot be measured.
#[tokio::test]
async fn a_full_or_unmeasurable_filesystem_stops_the_run() {
    let host = Host::new().await;
    let helper = host.start();

    host.state("space", "4096 200000000000\n").await;
    let outcome = host.client().stage_one(&host.config(), "web01").await;
    let error = outcome.unwrap().error.unwrap();
    assert!(error.contains("not enough free space"), "{error}");

    tokio::fs::remove_file(host.path("state/space"))
        .await
        .unwrap();
    let outcome = host.client().stage_one(&host.config(), "web01").await;
    let error = outcome.unwrap().error.unwrap();
    assert!(error.contains("could not measure"), "{error}");
    helper.stop().await;
}

#[tokio::test]
async fn a_host_whose_libvirt_does_not_answer_says_so() {
    let host = Host::new().await;
    let helper = host.start();
    host.state("switches", "echo 'libvirtd is down' >&2; exit 1\n")
        .await;

    let scan = host.client().scan(&host.config()).await.unwrap_err();
    assert!(matches!(scan, VmHelperError::Failed(_)), "{scan}");
    let staged = host.client().stage_all(&host.config()).await.unwrap_err();
    assert!(staged.to_string().contains("libvirtd is down"), "{staged}");
    let one = host.client().stage_one(&host.config(), "web01").await;
    assert!(one.unwrap().error.unwrap().contains("libvirtd is down"));
    helper.stop().await;
}

#[tokio::test]
async fn a_lock_file_that_cannot_be_locked_stops_the_run() {
    let host = Host::new().await;
    let helper = host.start();
    tokio::fs::create_dir(host.path("vm.lock")).await.unwrap();

    let error = host
        .client()
        .stage_one(&host.config(), "web01")
        .await
        .unwrap_err();

    assert!(error.to_string().contains("could not lock"), "{error}");
    helper.stop().await;
}

/// While borg reads the images nothing changes them: another run waits, and
/// the updater is kept away. Closing the connection lets both go on.
#[tokio::test]
async fn the_images_are_held_until_the_agent_lets_go() {
    let host = Host::new().await;
    let helper = host.start();
    let (_, images) = host.client().stage_all(&host.config()).await.unwrap();
    assert!(SnapshotLock::is_held(&host.path("vm.lock")).await.unwrap());

    let client = host.client();
    let config = host.config();
    let mut next =
        tokio::spawn(async move { client.stage_one(&config, "web01").await.unwrap().action });
    let waited = tokio::time::timeout(Duration::from_millis(500), &mut next).await;
    assert!(waited.is_err(), "the second run must wait");

    drop(images);
    let action = tokio::time::timeout(PATIENCE, next).await.unwrap().unwrap();
    assert_eq!(action, VmRunAction::Increment);
    helper.stop().await;
    assert!(!SnapshotLock::is_held(&host.path("vm.lock")).await.unwrap());
}

/// An agent that dies while its snapshot is being taken closes the
/// connection. The domain goes back to its own disk and the next run works.
#[tokio::test]
async fn an_agent_that_dies_while_staging_leaves_no_overlay_behind() {
    let host = Host::new().await;
    host.policy(r#""build01""#).await;
    host.state("switches", "MOCK_VIRT_HANG_COPY=30\n").await;
    let helper = host.start();
    let before = host.read_state("disks-build01").await;

    let client = host.client();
    let config = host.config();
    let agent = tokio::spawn(async move { client.stage_all(&config).await.map(drop) });
    host.called("qemu-img convert").await;
    assert_ne!(host.read_state("disks-build01").await, before);
    agent.abort();

    eventually(async || host.read_state("disks-build01").await == before).await;
    host.state("switches", "").await;
    let (outcomes, _images) = host.client().stage_all(&host.config()).await.unwrap();
    let copied = outcomes
        .iter()
        .find(|outcome| outcome.name == "build01")
        .unwrap();
    assert_eq!(copied.error, None);
    assert_eq!(copied.action, VmRunAction::Copy);
    helper.stop().await;
}

/// A helper that is told to stop in the middle of a copy puts the domain
/// back on its own disk before it exits.
#[tokio::test]
async fn a_stopping_helper_merges_before_it_exits() {
    let host = Host::new().await;
    host.policy(r#""build01""#).await;
    host.state("switches", "MOCK_VIRT_HANG_COPY=30\n").await;
    let helper = host.start();
    let before = host.read_state("disks-build01").await;

    let client = host.client();
    let config = host.config();
    let agent = tokio::spawn(async move { client.stage_all(&config).await.map(drop) });
    host.called("qemu-img convert").await;
    helper.stop().await;

    assert_eq!(host.read_state("disks-build01").await, before);
    let ended = agent.await.unwrap();
    assert!(
        matches!(ended, Err(VmHelperError::Connection(_))),
        "{ended:?}"
    );
}

/// A connection that got past its greeting.
async fn greeted(host: &Host) -> UnixStream {
    let mut connection = UnixStream::connect(host.socket()).await.unwrap();
    let hello = Hello {
        version: VERSION.to_owned(),
    };
    write_frame(&mut connection, &hello).await.unwrap();
    let reply: Reply = read_frame(&mut connection).await.unwrap();
    assert_eq!(reply, Reply::Welcome);
    connection
}

#[tokio::test]
async fn a_cancel_stops_the_run_and_closes_the_connection() {
    let host = Host::new().await;
    host.policy(r#""build01""#).await;
    host.state("switches", "MOCK_VIRT_HANG_COPY=30\n").await;
    let helper = host.start();
    let before = host.read_state("disks-build01").await;

    let mut connection = greeted(&host).await;
    let request = Request::StageAll {
        settings: StageSettings::from(&host.config()),
    };
    write_frame(&mut connection, &request).await.unwrap();
    host.called("qemu-img convert").await;
    write_frame(&mut connection, &Request::Cancel)
        .await
        .unwrap();

    assert_eq!(connection.read(&mut [0; 1]).await.unwrap(), 0);
    eventually(async || host.read_state("disks-build01").await == before).await;
    helper.stop().await;
}

#[tokio::test]
async fn a_request_that_makes_no_sense_is_refused() {
    let host = Host::new().await;
    let helper = host.start();
    let answer = async |bytes: &[u8]| {
        let mut connection = greeted(&host).await;
        connection.write_all(bytes).await.unwrap();
        read_frame::<Reply>(&mut connection).await.unwrap()
    };
    let frame = |body: &str| {
        let mut bytes = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend(body.as_bytes());
        bytes
    };

    let mut too_large = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
    too_large.extend(b"{");
    for (bytes, named) in [
        (too_large, "larger than"),
        (frame(r#"{"build":{"source_dir":"/tmp"}}"#), "unknown"),
        (frame(r#"{"scan":null,"path":"/etc"}"#), "could not be read"),
        (frame(r#""cancel""#), "nothing to cancel"),
    ] {
        match answer(&bytes).await {
            Reply::Refused { reason } => assert!(reason.contains(named), "{reason}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
    // A connection that ends before it asks for anything is no more than
    // that.
    drop(greeted(&host).await);
    assert!(host.client().scan(&host.config()).await.is_ok());
    helper.stop().await;
}

#[tokio::test]
async fn another_user_than_the_agents_is_refused() {
    let host = Host::new().await;
    let helper = host.serve(Helper::new(
        HelperHost {
            agent_uid: nix::unistd::geteuid().as_raw().wrapping_add(1),
            ..host.helper_host()
        },
        VERSION.to_owned(),
    ));

    let error = host.client().scan(&host.config()).await.unwrap_err();

    assert!(error.to_string().contains("does not answer uid"), "{error}");
    assert_eq!(host.read_state("calls.log").await, "");
    helper.stop().await;
}

/// After an update the old helper may still run. It exits when an agent of
/// the new version asks, and the next one, which systemd starts on the same
/// socket, answers.
#[tokio::test]
async fn a_helper_of_another_version_makes_way() {
    let host = Host::new().await;
    let listener = host.listen();
    let old = serve_on(
        listener.try_clone().unwrap(),
        Helper::new(host.helper_host(), "1.2.2".to_owned()),
    );
    let client = host.client();
    let config = host.config();
    let agent = tokio::spawn(async move { client.scan(&config).await.map(|vms| vms.len()) });

    old.exited().await;
    let new = serve_on(
        listener,
        Helper::new(host.helper_host(), VERSION.to_owned()),
    );

    let found = tokio::time::timeout(PATIENCE, agent).await.unwrap();
    assert_eq!(found.unwrap().unwrap(), 3);
    new.stop().await;
}

/// The old helper lets a run finish before it makes way.
#[tokio::test]
async fn making_way_waits_for_what_still_runs() {
    let host = Host::new().await;
    let helper = host.start();
    let (_, images) = host.client().stage_all(&host.config()).await.unwrap();

    let mut newer = UnixStream::connect(host.socket()).await.unwrap();
    let hello = Hello {
        version: "9.9.9".to_owned(),
    };
    write_frame(&mut newer, &hello).await.unwrap();
    let reply: Reply = read_frame(&mut newer).await.unwrap();
    let version = VERSION.to_owned();
    assert_eq!(reply, Reply::OutOfDate { version });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!helper.task.is_finished());

    drop(images);
    helper.exited().await;
}

#[tokio::test]
async fn a_helper_that_makes_way_can_still_be_stopped() {
    let host = Host::new().await;
    let helper = host.start();
    let _images = host.client().stage_all(&host.config()).await.unwrap();
    let mut newer = UnixStream::connect(host.socket()).await.unwrap();
    let hello = Hello {
        version: "9.9.9".to_owned(),
    };
    write_frame(&mut newer, &hello).await.unwrap();
    let _: Reply = read_frame(&mut newer).await.unwrap();

    helper.stop().await;
}

#[tokio::test]
async fn a_helper_that_stays_another_version_is_reported() {
    let host = Host::new().await;
    let listener = host.listen();
    let restarted = tokio::spawn(async move {
        loop {
            // The same old binary every time, as an installer that failed
            // half way would leave it.
            let (mut stream, _) = {
                let listener = UnixListener::from_std(listener.try_clone().unwrap()).unwrap();
                listener.accept().await.unwrap()
            };
            let _: Hello = read_frame(&mut stream).await.unwrap();
            let version = "1.2.2".to_owned();
            write_frame(&mut stream, &Reply::OutOfDate { version })
                .await
                .unwrap();
        }
    });

    let error = host.client().scan(&host.config()).await.unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("1.2.2") && message.contains(VERSION),
        "{message}"
    );
    restarted.abort();
}

#[tokio::test]
async fn an_answer_to_another_question_is_an_error() {
    let host = Host::new().await;
    let listener = UnixListener::from_std(host.listen()).unwrap();
    let confused = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _: Hello = read_frame(&mut stream).await.unwrap();
            write_frame(&mut stream, &Reply::Welcome).await.unwrap();
            let _: Request = read_frame(&mut stream).await.unwrap();
            write_frame(&mut stream, &Reply::Welcome).await.unwrap();
        }
    });
    let client = host.client();
    let config = host.config();

    assert!(matches!(
        client.scan(&config).await,
        Err(VmHelperError::Unexpected)
    ));
    assert!(matches!(
        client.stage_all(&config).await,
        Err(VmHelperError::Unexpected)
    ));
    assert!(matches!(
        client.stage_one(&config, "web01").await,
        Err(VmHelperError::Unexpected)
    ));
    confused.abort();
}

#[tokio::test]
async fn a_message_too_large_to_send_is_an_error() {
    let host = Host::new().await;
    let helper = host.start();
    let name = "a".repeat(usize::try_from(MAX_FRAME_BYTES).unwrap());

    let staged = host.client().stage_one(&host.config(), &name).await;

    assert!(
        matches!(staged, Err(VmHelperError::Connection(_))),
        "{staged:?}"
    );
    helper.stop().await;
}

#[tokio::test]
async fn a_socket_nobody_listens_on_names_the_units() {
    let host = Host::new().await;

    let error = host.client().scan(&host.config()).await.unwrap_err();

    assert!(
        error.to_string().contains("assimilate-agent-vm.socket"),
        "{error}"
    );
}

#[tokio::test]
async fn an_idle_helper_exits() {
    let host = Host::new().await;
    let helper = Helper::new(host.helper_host(), VERSION.to_owned())
        .exiting_after(Duration::from_millis(50));

    host.serve(helper).exited().await;
}

#[tokio::test]
async fn more_connections_than_the_agent_needs_are_closed() {
    let host = Host::new().await;
    let helper = host.start();
    let mut held = Vec::new();
    for _ in 0..16 {
        held.push(greeted(&host).await);
    }

    let mut one_more = UnixStream::connect(host.socket()).await.unwrap();

    assert_eq!(one_more.read(&mut [0; 1]).await.unwrap(), 0);
    held.clear();
    eventually(async || host.client().scan(&host.config()).await.is_ok()).await;
    helper.stop().await;
}

/// An agent that connects and says nothing does not keep the helper.
#[tokio::test(start_paused = true)]
async fn a_silent_connection_is_given_up() {
    let (_silent, ours) = tokio::io::duplex(64);
    let mut ours = ours;
    let read = super::server::in_time(read_frame::<Hello>(&mut ours)).await;
    assert!(read.unwrap_err().to_string().contains("timed out"));
}

#[tokio::test]
async fn a_socket_that_takes_no_connections_ends_the_helper() {
    let host = Host::new().await;
    // One end of a pair is a socket nothing can connect to.
    let (end, other) = std::os::unix::net::UnixStream::pair().unwrap();
    drop(other);
    end.set_nonblocking(true).unwrap();
    let listener = std::os::unix::net::UnixListener::from(std::os::fd::OwnedFd::from(end));

    let helper = serve_on(
        listener,
        Helper::new(host.helper_host(), VERSION.to_owned()),
    );

    tokio::time::timeout(PATIENCE, helper.task)
        .await
        .unwrap()
        .unwrap();
}
