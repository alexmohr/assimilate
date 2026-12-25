// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Volume shadow copies with a service that only pretends: its snapshots are
//! folders of the test.

use shared::{protocol::AgentToServer, types::RepoId};
use tokio::sync::mpsc;

use super::*;

const SET: Uuid = Uuid::from_u128(0x1111);

/// What the fake service does wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Nothing,
    Prepare,
    Take,
    /// It takes the set but forgets a volume.
    Forget,
    Delete,
}

/// A Volume Shadow Copy service.
struct Fake {
    /// Each volume's folder below it, named after the volume.
    disks: PathBuf,
    refused: Vec<(String, String)>,
    fault: Fault,
    /// The volumes prepared, until they are taken.
    prepared: Vec<String>,
    calls: mpsc::UnboundedSender<String>,
    /// Must not exist when the set is deleted.
    stage: PathBuf,
}

impl Fake {
    fn call(&self, call: impl Into<String>) {
        self.calls.send(call.into()).unwrap();
    }

    fn unless(&self, fault: Fault) -> Result<(), String> {
        if self.fault == fault {
            Err(format!("{fault:?} went wrong"))
        } else {
            Ok(())
        }
    }
}

impl ShadowCopies for Fake {
    async fn prepare(&mut self, volumes: Vec<String>) -> Result<Prepared, String> {
        self.call(format!("prepare {}", volumes.join(" ")));
        self.prepared = volumes;
        tokio::task::yield_now().await;
        self.unless(Fault::Prepare)?;
        Ok(Prepared {
            set: SET,
            refused: self.refused.clone(),
        })
    }

    async fn take(&mut self) -> Result<Vec<ShadowCopy>, String> {
        self.call("take");
        tokio::task::yield_now().await;
        self.unless(Fault::Take)?;
        let mut taken: Vec<ShadowCopy> = self
            .prepared
            .drain(..)
            .map(|volume| ShadowCopy {
                root: self.disks.join(&volume),
                volume,
            })
            .collect();
        if self.fault == Fault::Forget {
            taken.pop();
        }
        Ok(taken)
    }

    async fn delete(&mut self, set: Uuid) -> Result<(), String> {
        let staged = tokio::fs::try_exists(&self.stage).await.unwrap();
        self.call(format!("delete {set} staged={staged}"));
        self.unless(Fault::Delete)
    }
}

/// A host with a system drive C (`system`) and a drive D (`data`).
struct Host {
    dir: tempfile::TempDir,
    calls: mpsc::UnboundedReceiver<String>,
    calls_tx: mpsc::UnboundedSender<String>,
    events: mpsc::Receiver<AgentToServer>,
    events_tx: mpsc::Sender<AgentToServer>,
}

impl Host {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["disks/system/Users/me", "disks/data/db", "disks/data/web"] {
            tokio::fs::create_dir_all(dir.path().join(folder))
                .await
                .unwrap();
        }
        tokio::fs::write(dir.path().join("disks/system/Users/me/mail.pst"), "mail")
            .await
            .unwrap();
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::channel(64);
        Self {
            dir,
            calls,
            calls_tx,
            events,
            events_tx,
        }
    }

    fn stage(&self) -> PathBuf {
        self.dir.path().join("vss").join("1")
    }

    fn records(&self) -> PathBuf {
        self.dir.path().join("snapshots")
    }

    fn fake(&self, fault: Fault, refused: &[(&str, &str)]) -> Fake {
        Fake {
            disks: self.dir.path().join("disks"),
            refused: refused
                .iter()
                .map(|&(volume, why)| (volume.to_owned(), why.to_owned()))
                .collect(),
            fault,
            prepared: Vec::new(),
            calls: self.calls_tx.clone(),
            stage: self.stage(),
        }
    }

    fn request(&self, sources: &[&str], mode: FsSnapshotMode) -> Request {
        Request {
            sources: sources.iter().map(|&source| source.to_owned()).collect(),
            mode,
            tag: "manual-1".to_owned(),
            record_dir: self.records(),
            stage: self.stage(),
            events: Some(RunEvents {
                outbound: self.events_tx.clone(),
                run_id: "run-1".to_owned(),
                repo_id: RepoId(3),
            }),
            reap_after: Duration::ZERO,
        }
    }

    async fn take(
        &self,
        sources: &[&str],
        mode: FsSnapshotMode,
        fake: Fake,
    ) -> Result<Snapshots<Fake>, String> {
        take(self.request(sources, mode), Ok((fake, volumes()))).await
    }

    fn calls(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.calls.try_recv().ok()).collect()
    }

    fn events(&mut self) -> Vec<(RunEventType, String)> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .map(|event| match event {
                AgentToServer::RunEvent {
                    event_type,
                    message,
                    ..
                } => (event_type, message),
                other => panic!("not a run event: {other:?}"),
            })
            .collect()
    }

    /// How many records and stages there are.
    async fn left(&self) -> (usize, bool) {
        let mut records = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(self.records()).await {
            while let Some(record) = entries.next_entry().await.unwrap() {
                records.push(record.path());
            }
        }
        (
            records.len(),
            tokio::fs::try_exists(self.stage()).await.unwrap(),
        )
    }
}

fn volumes() -> Vec<Volume> {
    [("system", r"C:\"), ("data", r"D:\")]
        .map(|(name, mount)| Volume {
            name: name.to_owned(),
            mounts: vec![mount.to_owned()],
        })
        .to_vec()
}

fn deleted() -> String {
    format!("delete {SET} staged=false")
}

#[tokio::test]
async fn borg_reads_every_source_below_the_stage_and_nothing_is_left_after() {
    let mut host = Host::new().await;
    let fake = host.fake(Fault::Nothing, &[]);
    let snapshots = host
        .take(&[r"C:\Users\me", r"D:\"], FsSnapshotMode::Required, fake)
        .await
        .unwrap();

    let staged = snapshots.staged().unwrap().clone();
    assert_eq!(staged.dir, host.stage());
    // The root of a drive is named by what it holds: borg would archive the
    // link itself.
    assert_eq!(staged.sources, ["C/Users/me", "D/db", "D/web"]);
    let mail = staged.dir.join("C/Users/me/mail.pst");
    assert_eq!(tokio::fs::read_to_string(mail).await.unwrap(), "mail");
    assert_eq!(snapshots.warnings(), Vec::<String>::new());
    assert_eq!(host.left().await, (1, true));

    assert_eq!(snapshots.remove().await, Vec::<String>::new());
    assert_eq!(host.left().await, (0, false));
    let calls = host.calls();
    assert_eq!(calls, ["prepare system data", "take", &deleted()]);
    assert_eq!(
        host.events(),
        [
            (
                RunEventType::SnapshotCreated,
                "Snapshotted drive C: (volume shadow copy)"
            ),
            (
                RunEventType::SnapshotCreated,
                "Snapshotted drive D: (volume shadow copy)"
            ),
            (
                RunEventType::SnapshotRemoved,
                "Volume shadow copy of drive C:"
            ),
            (
                RunEventType::SnapshotRemoved,
                "Volume shadow copy of drive D:"
            ),
        ]
        .map(|(kind, message)| (kind, message.to_owned()))
    );
    // What the snapshots held is untouched.
    let file = host.dir.path().join("disks/system/Users/me/mail.pst");
    assert!(tokio::fs::try_exists(file).await.unwrap());
}

#[tokio::test]
async fn a_required_source_on_no_drive_fails_before_anything_is_taken() {
    let mut host = Host::new().await;
    let fake = host.fake(Fault::Nothing, &[]);
    let error = host
        .take(&[r"C:\Users", r"\\nas\x"], FsSnapshotMode::Required, fake)
        .await
        .err()
        .unwrap();
    assert_eq!(
        error,
        r"\\nas\x cannot be snapshotted: it is not on a drive of this host"
    );
    assert_eq!(host.calls(), Vec::<String>::new());
    assert_eq!(host.events(), [(RunEventType::SnapshotFailed, error)]);
}

#[tokio::test]
async fn if_possible_reads_the_drives_that_have_none_live() {
    let mut host = Host::new().await;
    let refused = [("data", "it is FAT32")];
    let fake = host.fake(Fault::Nothing, &refused);
    let snapshots = host
        .take(&[r"C:\Users", r"D:\db"], FsSnapshotMode::BestEffort, fake)
        .await
        .unwrap();
    assert_eq!(
        snapshots.staged().unwrap().sources,
        ["C/Users", r"D:\db"],
        "the live source keeps its path"
    );
    assert_eq!(
        snapshots.warnings(),
        ["drive D: cannot be snapshotted: it is FAT32; it was backed up live"]
    );
    snapshots.remove().await;

    // Required gives the set up instead of taking it.
    let calls_before = host.calls().len();
    assert_eq!(calls_before, 3);
    let fake = host.fake(Fault::Nothing, &refused);
    let error = host
        .take(&[r"C:\Users", r"D:\db"], FsSnapshotMode::Required, fake)
        .await
        .err()
        .unwrap();
    assert_eq!(error, "drive D: cannot be snapshotted: it is FAT32");
    assert_eq!(host.calls(), ["prepare system data"]);
    assert_eq!(host.left().await, (0, false));
}

/// Whatever goes wrong, a required run fails, one that may read live does,
/// and neither leaves a snapshot, a stage or a record.
#[tokio::test]
async fn a_set_that_cannot_be_used_is_removed_again() {
    for (fault, why) in [
        (Fault::Prepare, "Prepare went wrong"),
        (Fault::Take, "Take went wrong"),
        (Fault::Forget, "Windows took no snapshot of drive C:"),
    ] {
        let mut host = Host::new().await;
        let expected = format!("could not snapshot the sources: {why}");
        let sources = [r"C:\Users"];

        let fake = host.fake(fault, &[]);
        let error = host
            .take(&sources, FsSnapshotMode::Required, fake)
            .await
            .err();
        assert_eq!(error.as_ref(), Some(&expected));
        assert_eq!(host.left().await, (0, false), "{fault:?}");
        let calls = host.calls();
        assert_eq!(calls.contains(&deleted()), fault != Fault::Prepare);
        assert!(
            host.events()
                .contains(&(RunEventType::SnapshotFailed, expected.clone()))
        );

        let fake = host.fake(fault, &[]);
        let snapshots = host
            .take(&sources, FsSnapshotMode::BestEffort, fake)
            .await
            .unwrap();
        assert_eq!(snapshots.staged(), None);
        assert_eq!(
            snapshots.warnings(),
            [format!("{expected}; they were backed up live")]
        );
        assert_eq!(snapshots.remove().await, Vec::<String>::new());
        assert_eq!(host.left().await, (0, false), "{fault:?}");
    }
}

#[tokio::test]
async fn an_agent_that_may_not_take_snapshots_says_so() {
    let host = Host::new().await;
    let denied = || Err::<(Fake, Vec<Volume>), _>("the account may not".to_owned());
    let required = host.request(&[r"C:\x"], FsSnapshotMode::Required);
    let error = take(required, denied()).await.err();
    assert_eq!(
        error.as_deref(),
        Some("could not snapshot the sources: the account may not")
    );
    let best_effort = host.request(&[r"C:\x"], FsSnapshotMode::BestEffort);
    let snapshots = take(best_effort, denied()).await.unwrap();
    assert_eq!(snapshots.warnings().len(), 1);
}

/// What cannot be named, or not all of it, fails the set rather than being
/// left out of the archive.
#[tokio::test]
async fn a_drive_whose_root_cannot_be_named_to_borg_is_not_staged() {
    let host = Host::new().await;
    let root = host.dir.path().join("disks/data");
    for index in 0..100 {
        let name = format!("{index}-{}", "x".repeat(200));
        tokio::fs::write(root.join(name), "").await.unwrap();
    }
    let fake = host.fake(Fault::Nothing, &[]);
    let error = host
        .take(&[r"D:\"], FsSnapshotMode::Required, fake)
        .await
        .err()
        .unwrap();
    assert!(error.contains("too many files"), "{error}");
    assert_eq!(host.left().await, (0, false));

    let missing = root_entries(&root, "nothing").await.unwrap_err();
    assert!(missing.contains("could not list the root"), "{missing}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_name_that_is_not_unicode_is_reported() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().unwrap();
    let name = std::ffi::OsStr::from_bytes(b"\xff");
    tokio::fs::create_dir_all(dir.path().join("C").join(name))
        .await
        .unwrap();
    let error = root_entries(dir.path(), "C").await.unwrap_err();
    assert!(error.contains("not valid Unicode"), "{error}");
}

#[tokio::test]
async fn a_set_that_is_not_deleted_keeps_its_record_for_the_next_start() {
    let mut host = Host::new().await;
    let fake = host.fake(Fault::Delete, &[]);
    let snapshots = host
        .take(&[r"C:\Users"], FsSnapshotMode::Required, fake)
        .await
        .unwrap();
    let failure = "could not remove the snapshot of drive C:: Delete went wrong".to_owned();
    assert_eq!(snapshots.remove().await, std::slice::from_ref(&failure));
    assert_eq!(host.left().await, (1, false));
    assert!(
        host.events()
            .contains(&(RunEventType::SnapshotFailed, failure))
    );
    host.calls();

    // Still stuck, or nothing to remove it with: the record stays.
    let fake = host.fake(Fault::Delete, &[]);
    let failures = remove_leftovers(&host.records(), async || Ok(fake)).await;
    assert_eq!(
        failures,
        ["could not remove a leftover snapshot: Delete went wrong"]
    );
    let denied = async || Err::<Fake, _>("no".to_owned());
    let failures = remove_leftovers(&host.records(), denied).await;
    assert_eq!(failures, ["could not remove leftover snapshots: no"]);
    assert_eq!(host.left().await, (1, false));
    host.calls();

    let fake = host.fake(Fault::Nothing, &[]);
    let failures = remove_leftovers(&host.records(), async || Ok(fake)).await;
    assert_eq!(failures, Vec::<String>::new());
    // Only the set the record names is deleted.
    assert_eq!(host.calls(), [deleted()]);
    assert_eq!(host.left().await, (0, false));

    // Without a record, the service is not even asked for.
    let denied = async || Err::<Fake, _>("no".to_owned());
    let failures = remove_leftovers(&host.records(), denied).await;
    assert_eq!(failures, Vec::<String>::new());
}

/// Such as a stage in which a stopped agent, or somebody else, left a folder.
#[tokio::test]
async fn a_stage_that_holds_more_than_links_is_not_touched() {
    let mut host = Host::new().await;
    let own = host.stage().join("C").join("file");
    tokio::fs::create_dir_all(&own).await.unwrap();
    let fake = host.fake(Fault::Nothing, &[]);
    let error = host
        .take(&[r"C:\Users"], FsSnapshotMode::Required, fake)
        .await
        .err()
        .unwrap();
    assert!(error.contains("could not set up"), "{error}");
    assert!(tokio::fs::try_exists(&own).await.unwrap());
    // Taking it down fails too, so its record stays.
    assert_eq!(host.left().await, (1, true));
    assert_eq!(host.calls(), ["prepare system", "take"]);

    // A stage that is no folder cannot be taken down either.
    let file = host.dir.path().join("a-file");
    tokio::fs::write(&file, "").await.unwrap();
    assert!(clear(&file).await.is_err());
}

#[tokio::test]
async fn a_set_that_cannot_be_recorded_is_not_taken() {
    let mut host = Host::new().await;
    tokio::fs::write(host.records(), "a file").await.unwrap();
    let fake = host.fake(Fault::Nothing, &[]);
    let error = host
        .take(&[r"C:\Users"], FsSnapshotMode::Required, fake)
        .await
        .err()
        .unwrap();
    assert!(error.contains("could not record the snapshot"), "{error}");
    assert_eq!(host.calls(), ["prepare system"]);
}

/// A cancelled run is dropped. Its snapshots go once borg has had time to
/// stop, and until then the next run to the repository waits for the stage.
#[tokio::test(start_paused = true)]
async fn a_dropped_run_is_removed_later_and_the_next_one_waits_for_it() {
    let mut host = Host::new().await;
    let fake = host.fake(Fault::Delete, &[]);
    let mut request = host.request(&[r"C:\Users"], FsSnapshotMode::Required);
    request.reap_after = Duration::from_secs(30);
    let started = tokio::time::Instant::now();
    drop(take(request, Ok((fake, volumes()))).await.unwrap());
    assert_eq!(host.left().await, (1, true));

    let fake = host.fake(Fault::Nothing, &[]);
    let next = host
        .take(&[r"C:\Users"], FsSnapshotMode::Required, fake)
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(30));
    assert_eq!(
        host.calls(),
        [
            "prepare system",
            "take",
            "prepare system",
            &deleted(),
            "take"
        ]
    );
    assert!(next.staged().is_some());
    next.remove().await;
}

/// Outside a runtime nothing can be removed any more: the record is left.
#[test]
fn a_run_dropped_after_the_runtime_leaves_its_record() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (host, snapshots) = runtime.block_on(async {
        let host = Host::new().await;
        let fake = host.fake(Fault::Nothing, &[]);
        let snapshots = host
            .take(&[r"C:\Users"], FsSnapshotMode::Required, fake)
            .await
            .unwrap();
        (host, snapshots)
    });
    drop(snapshots);
    assert_eq!(runtime.block_on(host.left()), (1, true));
}

/// borg finds a file it backed up before by its path, stage included.
#[test]
fn a_repository_always_gets_the_same_short_stage() {
    let root = Path::new("vss");
    let first = stage_for(root, "ssh://borg@nas:22/./one");
    assert_eq!(first, stage_for(root, "ssh://borg@nas:22/./one"));
    assert_ne!(first, stage_for(root, "ssh://borg@nas:22/./two"));
    assert_eq!(stage_for(root, ""), root.join("811c9dc5"));
}
