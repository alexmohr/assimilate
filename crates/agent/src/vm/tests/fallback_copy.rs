// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The fallback copy of a running domain: the domain always gets off its
//! temporary snapshot, whatever ends the run, and what is staged is the whole
//! disk.

use super::*;

/// An overlay as an older agent left it: named by libvirt, which replaces the
/// extension of the image.
const OLD_OVERLAY: &str = "build01.assimilate-tmp-20260914T104620633Z";

impl FakeHost {
    fn image(&self, name: &str) -> PathBuf {
        self.root.path().join("images").join(name)
    }

    /// The image `build01`'s disks run on now, one per disk.
    async fn sources(&self) -> Vec<PathBuf> {
        self.stager(self.config())
            .domain_disks("build01")
            .await
            .unwrap()
            .into_iter()
            .map(|disk| disk.source)
            .collect()
    }

    /// Records that `image` has the backing file `backing`.
    async fn back(&self, image: &Path, backing: &Path) {
        append(
            &self.state().join("backing"),
            &format!("{}\t{}\n", image.display(), backing.display()),
        )
        .await;
    }

    /// Defines `build01` on a raw disk and leaves it on an overlay of an
    /// earlier run, in the given state. Returns the image and the overlay.
    async fn strand(&self, state: &str) -> (PathBuf, PathBuf) {
        let overlay = self.define("build01", state, OLD_OVERLAY, 0).await;
        tokio::fs::write(&overlay, b"overlay").await.unwrap();
        let image = self.image("build01.raw");
        tokio::fs::write(&image, b"whole disk").await.unwrap();
        self.back(&overlay, &image).await;
        (image, overlay)
    }

    /// Every snapshot overlay that is still a file in the images directory.
    async fn overlays(&self) -> Vec<String> {
        let mut entries = tokio::fs::read_dir(self.root.path().join("images"))
            .await
            .unwrap();
        let mut names = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            if overlay::is_overlay(&entry.path()) {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names
    }

    /// Waits for the clean-up of a dropped run: every disk back on `images`,
    /// no overlay and no partial copy left.
    async fn settled(&self, images: &[PathBuf]) {
        let partial = async || {
            let mut staged = staged_names(self, "build01").await;
            staged.retain(|name| Path::new(name).extension().is_some_and(|ext| ext == "part"));
            staged
        };
        // A clean-up that does not happen within the bound fails the checks
        // below, which name what is left.
        let _ = tokio::time::timeout(Duration::from_secs(20), async {
            while self.sources().await != images
                || !self.overlays().await.is_empty()
                || !partial().await.is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert_eq!(self.sources().await, images);
        assert_eq!(self.overlays().await, Vec::<String>::new());
        assert_eq!(partial().await, Vec::<String>::new());
    }

    /// Starts a run of `build01` with `env` and drops it once the doubles
    /// have received a call containing `call`.
    async fn cancel_at(&self, env: &[(&str, &str)], call: &str) {
        let stager = self.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 60,
                ..self.config()
            },
            env.iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        );
        let running = tokio::spawn(async move { stager.stage_all().await });
        let reached = async {
            while !self.calls().await.contains(call) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), reached)
            .await
            .expect("the run never got that far");
        running.abort();
        let _ = running.await;
    }
}

#[tokio::test]
async fn cancelling_a_copy_moves_the_domain_back_to_its_images() {
    let host = FakeHost::new().await;
    let vda = host.define("build01", "running", "build01.raw", 16).await;
    host.add_disk("build01", "vdb", "data.raw", 16).await;
    let images = [vda, host.image("data.raw")];

    host.cancel_at(&[("MOCK_VIRT_HANG_COPY", "30")], "qemu-img convert")
        .await;
    host.settled(&images).await;

    // Straight to the domain: the cancelled run keeps the staging directory
    // held for the kill escalation window.
    let next = host.stager(host.config()).stage_domain("build01").await;
    assert_eq!(next.error, None);
    assert_eq!(next.action, VmRunAction::Copy);
}

/// Killing the `virsh` that waits for a snapshot does not stop libvirt from
/// taking it, so a run cancelled at that point has to see it through.
#[tokio::test]
async fn cancelling_while_the_snapshot_is_taken_still_merges_it() {
    let host = FakeHost::new().await;
    let image = host.define("build01", "running", "build01.raw", 16).await;

    host.cancel_at(&[("MOCK_VIRT_HANG_SNAPSHOT", "1")], "snapshot-create-as")
        .await;
    let merged = async {
        while !host.calls().await.contains("blockcommit build01 vda") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), merged)
        .await
        .expect("the snapshot was never merged");
    host.settled(&[image]).await;
    assert!(!host.calls().await.contains("qemu-img convert"));
}

/// With the run gone, a snapshot the guest agent refused to freeze for is not
/// tried again without the freeze.
#[tokio::test]
async fn cancelling_while_a_refused_snapshot_is_taken_does_not_take_another() {
    let host = FakeHost::new().await;
    let image = host.define("build01", "running", "build01.raw", 16).await;
    let refusing = [
        ("MOCK_VIRT_HANG_SNAPSHOT", "1"),
        ("MOCK_VIRT_NO_QUIESCE", "1"),
    ];
    host.cancel_at(&refusing, "snapshot-create-as").await;

    // The clean-up holds the domain until it is done.
    let lock = staging_lock(&host.staged("build01")).await;
    let done = tokio::time::timeout(Duration::from_secs(20), lock.lock()).await;
    assert!(done.is_ok(), "the clean-up never ended");
    let calls = host.calls().await;
    assert_eq!(calls.matches("snapshot-create-as").count(), 1, "{calls}");
    assert_eq!(host.sources().await, [image]);
}

/// Both failures are reported: the first explains the run, the second is the
/// one the operator has to act on.
#[tokio::test]
async fn a_failed_copy_whose_overlay_cannot_be_merged_reports_both() {
    let host = FakeHost::new().await;
    host.define("build01", "running", "build01.raw", 16).await;

    let outcomes = host
        .stage_with(&[
            ("MOCK_VIRT_FAIL_MERGE", "convert"),
            ("MOCK_VIRT_FAIL_COMMIT", "1"),
        ])
        .await;

    let error = only(&outcomes).error.as_deref().expect("must fail");
    assert!(error.contains("convert failed"), "{error}");
    assert!(error.contains("still runs on"), "{error}");
    assert_eq!(host.overlays().await.len(), 1, "the overlay is kept");
}

#[tokio::test]
async fn a_copy_that_times_out_moves_the_domain_back_to_its_image() {
    let host = FakeHost::new().await;
    let image = host.define("build01", "running", "build01.raw", 16).await;
    let stager = host.stager_with_env(
        VmSnapshotConfig {
            timeout_seconds: 1,
            ..host.config()
        },
        vec![("MOCK_VIRT_HANG_COPY".to_owned(), "30".to_owned())],
    );

    let outcomes = stager.stage_all().await.unwrap();

    let error = only(&outcomes).error.as_deref().expect("must time out");
    assert!(error.contains("timed out"), "{error}");
    host.settled(&[image]).await;
}

#[tokio::test]
async fn a_failed_copy_merges_every_disk_and_keeps_the_previous_copies() {
    let host = FakeHost::new().await;
    let vda = host.define("build01", "running", "build01.raw", 16).await;
    host.add_disk("build01", "vdb", "data.raw", 16).await;
    host.stage_with(&[]).await;
    let before = staged_names(&host, "build01").await;

    let outcomes = host
        .stage_with(&[("MOCK_VIRT_FAIL_MERGE", "convert")])
        .await;

    let error = only(&outcomes).error.as_deref().expect("must fail");
    assert!(error.contains("convert failed"), "{error}");
    host.settled(&[vda, host.image("data.raw")]).await;
    assert_eq!(staged_names(&host, "build01").await, before);
}

/// `virsh` can lose its connection after libvirt took the snapshot, so a
/// failed `snapshot-create-as` does not prove that there is none.
#[tokio::test]
async fn a_snapshot_taken_by_a_failing_virsh_is_merged() {
    let host = FakeHost::new().await;
    let image = host.define("build01", "running", "build01.raw", 16).await;

    let outcomes = host.stage_with(&[("MOCK_VIRT_LOST_SNAPSHOT", "1")]).await;

    assert!(only(&outcomes).error.is_some());
    assert_eq!(host.sources().await, [image]);
}

/// Without a definition of its next start, the one the domain runs with is
/// what a restore can be built from.
#[tokio::test]
async fn a_domain_without_an_inactive_definition_is_staged_with_its_live_one() {
    let host = FakeHost::new().await;
    host.define("build01", "running", "build01.raw", 16).await;

    let outcomes = host.stage_with(&[("MOCK_VIRT_NO_INACTIVE_XML", "1")]).await;

    assert_staged(&outcomes, VmRunAction::Copy);
    assert!(host.calls().await.contains("virsh dumpxml build01\n"));
    let definition = tokio::fs::read_to_string(host.staged("build01").join("domain.xml"))
        .await
        .unwrap();
    assert!(definition.contains("<name>build01</name>"), "{definition}");
}

/// What an older agent left behind. On the overlay the domain even looks like
/// it could be backed up incrementally, because an overlay is always qcow2.
#[tokio::test]
async fn a_domain_stranded_by_an_earlier_run_is_moved_back_before_it_is_staged() {
    let host = FakeHost::new().await;
    let (image, overlay) = host.strand("running").await;

    let outcomes = host.stage_with(&[]).await;

    assert_staged(&outcomes, VmRunAction::Copy);
    assert_eq!(host.sources().await, std::slice::from_ref(&image));
    assert!(!is_file(&overlay).await, "the merged overlay is deleted");
    let staged = host.staged("build01");
    assert_eq!(
        tokio::fs::read(staged.join("vda.img")).await.unwrap(),
        b"whole disk"
    );
    let definition = tokio::fs::read_to_string(staged.join("domain.xml"))
        .await
        .unwrap();
    assert!(
        definition.contains(&*image.to_string_lossy()) && !definition.contains(OLD_OVERLAY),
        "the staged definition must be the domain's own: {definition}"
    );
}

/// A run killed several times over leaves one overlay on top of the other.
#[tokio::test]
async fn overlays_stacked_by_several_runs_are_all_merged() {
    let host = FakeHost::new().await;
    let (image, first) = host.strand("running").await;
    let second = host.image("build01.assimilate-tmp-20260915T104620633Z");
    tokio::fs::write(&second, b"overlay").await.unwrap();
    host.back(&second, &first).await;
    tokio::fs::write(
        host.state().join("disks-build01"),
        format!("file disk vda {}\n", second.display()),
    )
    .await
    .unwrap();

    let outcomes = host.stage_with(&[]).await;

    assert_staged(&outcomes, VmRunAction::Copy);
    assert_eq!(host.sources().await, [image]);
    assert_eq!(host.overlays().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_stranded_domain_that_cannot_be_moved_back_is_refused() {
    let host = FakeHost::new().await;
    let (_, overlay) = host.strand("running").await;

    let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_COMMIT", "1")]).await;

    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("still runs on"), "{error}");
    assert!(error.contains(OLD_OVERLAY), "{error}");
    assert!(error.contains("block commit failed"), "{error}");
    assert!(
        is_file(&overlay).await,
        "the overlay holds the guest's writes"
    );
    assert_eq!(staged_names(&host, "build01").await, Vec::<String>::new());
    assert!(!host.calls().await.contains("snapshot-create-as"));
}

/// An agent killed during `blockcommit` leaves libvirt's job behind, and it
/// blocks the next one.
#[tokio::test]
async fn a_commit_job_left_behind_is_aborted_and_started_again() {
    let host = FakeHost::new().await;
    let (image, overlay) = host.strand("running").await;
    let job = host.state().join("blockjob-build01-vda");
    tokio::fs::write(&job, "Active Block Commit").await.unwrap();

    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);

    assert_eq!(host.sources().await, [image]);
    assert!(!is_file(&overlay).await);
}

/// Aborting the old job does not help when the merge itself fails.
#[tokio::test]
async fn a_restarted_commit_that_fails_as_well_is_refused() {
    let host = FakeHost::new().await;
    let (_, overlay) = host.strand("running").await;
    let job = host.state().join("blockjob-build01-vda");
    tokio::fs::write(&job, "Active Block Commit").await.unwrap();

    let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_COMMIT", "1")]).await;

    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("block commit failed"), "{error}");
    assert!(!is_file(&job).await && is_file(&overlay).await);
}

/// The domain is off the overlay, so a file that cannot be deleted costs only
/// its space.
#[tokio::test]
async fn a_merged_overlay_that_cannot_be_deleted_does_not_fail_the_run() {
    let host = FakeHost::new().await;
    let (image, overlay) = host.strand("running").await;
    tokio::fs::remove_file(&overlay).await.unwrap();
    tokio::fs::create_dir(&overlay).await.unwrap();

    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);
    assert_eq!(host.sources().await, [image]);
}

#[tokio::test]
async fn another_kind_of_block_job_is_left_alone() {
    let host = FakeHost::new().await;
    let (_, overlay) = host.strand("running").await;
    let job = host.state().join("blockjob-build01-vda");
    tokio::fs::write(&job, "Block Copy").await.unwrap();

    let outcomes = host.stage_with(&[]).await;

    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("already in active block job"), "{error}");
    assert!(is_file(&job).await && is_file(&overlay).await);
}

/// The overlay may hold the only copy of what the guest wrote, so its file
/// goes only once libvirt says that nothing uses it.
#[tokio::test]
async fn an_overlay_the_domain_still_uses_is_never_deleted() {
    let host = FakeHost::new().await;
    let (_, overlay) = host.strand("running").await;

    let outcomes = host
        .stage_with(&[("MOCK_VIRT_COMMIT_WITHOUT_PIVOT", "1")])
        .await;
    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("still uses it"), "{error}");
    assert!(is_file(&overlay).await);

    // The running domain moves back, but would start from the overlay.
    tokio::fs::write(
        host.state().join("persistent-build01"),
        format!("file disk vda {}\n", overlay.display()),
    )
    .await
    .unwrap();
    let outcomes = host.stage_with(&[]).await;
    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("still uses it"), "{error}");
    assert!(is_file(&overlay).await);
}

/// The clean-up of an interrupted run holds the domain until it is done, and
/// a run that cannot get hold of it says what it waited for.
#[tokio::test]
async fn a_run_waits_for_the_clean_up_of_the_one_before_it() {
    let host = FakeHost::new().await;
    host.define("build01", "running", "build01.raw", 16).await;
    let lock = staging_lock(&host.staged("build01")).await;
    let _cleaning_up = lock.lock_owned().await;
    let config = VmSnapshotConfig {
        timeout_seconds: 0,
        ..host.config()
    };

    let outcome = host.stager(config).stage_domain("build01").await;

    let error = outcome.error.expect("must not start");
    assert!(error.contains("of an earlier run"), "{error}");
    assert!(!host.calls().await.contains("snapshot-create-as"));
}

/// Merging past the overlay would write the clone into its template and leave
/// the domain running on that.
#[tokio::test]
async fn a_linked_clone_is_flattened_and_goes_back_to_its_own_image() {
    let host = FakeHost::new().await;
    let clone = host.define("build01", "running", "clone.qcow2", 0).await;
    let template = host.image("template.qcow2");
    tokio::fs::write(&clone, b"clone").await.unwrap();
    tokio::fs::write(&template, b"template").await.unwrap();
    host.back(&clone, &template).await;

    let outcomes = host.stage_with(&[("MOCK_VIRT_NO_BACKUP_BEGIN", "1")]).await;

    assert_staged(&outcomes, VmRunAction::Copy);
    assert_eq!(
        tokio::fs::read(host.staged("build01").join("vda.img"))
            .await
            .unwrap(),
        b"clonetemplate",
        "the copy must hold the backing file's contents too"
    );
    assert!(host.calls().await.contains("convert -U -f qcow2 -O qcow2"));
    assert_eq!(host.sources().await, [clone]);
}

/// libvirt merges only a running domain, so one that was shut down on an
/// overlay is copied whole instead. The thin copy an older agent made of it is
/// replaced even though the disk did not change since.
#[tokio::test]
async fn a_shut_off_domain_with_a_backing_file_is_copied_whole() {
    let host = FakeHost::new().await;
    let (_, overlay) = host.strand("shut off").await;
    let staged = host.staged("build01");
    let copy = staged.join("vda.img");
    tokio::fs::create_dir_all(&staged).await.unwrap();
    tokio::fs::write(&copy, b"overlay").await.unwrap();
    host.back(&copy, &host.image("build01.raw")).await;

    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);
    assert_eq!(tokio::fs::read(&copy).await.unwrap(), b"overlaywhole disk");
    assert!(is_file(&overlay).await);
    assert!(!host.calls().await.contains("blockcommit"));

    tokio::fs::remove_file(host.state().join("backing"))
        .await
        .unwrap();
    assert_staged(&host.stage_with(&[]).await, VmRunAction::Unchanged);
}

#[tokio::test]
async fn devices_that_are_not_written_are_left_out_of_the_snapshot() {
    let host = FakeHost::new().await;
    let vda = host.define("build01", "running", "build01.raw", 16).await;
    host.add_disk("build01", "vdb", "shared.raw", 16).await;
    append(&host.state().join("readonly-build01"), "vdb\n").await;
    append(
        &host.state().join("disks-build01"),
        "file cdrom sda -\nblock lun sdb /dev/sdx\n",
    )
    .await;

    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);

    let calls = host.calls().await;
    let snapshot = calls
        .lines()
        .find(|line| line.contains("snapshot-create-as"))
        .unwrap();
    assert!(
        snapshot.contains(&format!(
            "--diskspec vda,snapshot=external,file={}.assimilate-tmp-",
            vda.display()
        )),
        "{snapshot}"
    );
    for target in ["vdb", "sda", "sdb"] {
        assert!(
            snapshot.contains(&format!("--diskspec {target},snapshot=no")),
            "{snapshot}"
        );
    }
    assert!(is_file(&host.staged("build01").join("vdb.img")).await);

    // With nothing left to write to, there is nothing to snapshot.
    append(&host.state().join("readonly-build01"), "vda\n").await;
    tokio::fs::remove_file(host.state().join("calls.log"))
        .await
        .unwrap();
    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);
    assert!(!host.calls().await.contains("snapshot-create-as"));
}

#[tokio::test]
async fn a_copy_that_cannot_work_is_refused_before_the_snapshot() {
    let host = FakeHost::new().await;
    host.define("build01", "running", "build01.raw", 16).await;

    let mut stager = host.stager(host.config());
    stager.qemu_img = host.state().join("no-such-qemu-img");
    let error = stager.stage_domain("build01").await.error.unwrap();
    assert!(error.contains("QEMU_IMG_BINARY"), "{error}");

    // An image that is neither a file nor a block device, and one that is not
    // on this host at all, as with a network disk.
    host.add_disk("build01", "vdb", "gone.raw", 16).await;
    let gone = host.image("gone.raw");
    tokio::fs::remove_file(&gone).await.unwrap();
    let stager = host.stager(host.config());
    let error = stager.stage_domain("build01").await.error.unwrap();
    assert!(error.contains("gone.raw"), "{error}");
    tokio::fs::create_dir(&gone).await.unwrap();
    let error = stager.stage_domain("build01").await.error.unwrap();
    assert!(error.contains("neither a file nor a block"), "{error}");

    assert!(!host.calls().await.contains("snapshot-create-as"));
}

#[tokio::test]
async fn a_disk_that_cannot_be_examined_is_refused_before_the_snapshot() {
    let host = FakeHost::new().await;
    let source = host.define("build01", "running", "build01.raw", 16).await;

    let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_MERGE", "info")]).await;
    let error = only(&outcomes).error.as_deref().expect("must be refused");
    assert!(error.contains("Could not open"), "{error}");
    assert!(!host.calls().await.contains("snapshot-create-as"));

    let undefined = DomainXml::new("<domain></domain>".to_owned());
    let disk = Disk {
        target: "vda".to_owned(),
        source,
    };
    let error = host
        .stager(host.config())
        .inspect_disks(&undefined, &[disk])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no disk vda"), "{error}");
}

#[tokio::test]
async fn a_copy_that_cannot_be_created_names_the_file() {
    let host = FakeHost::new().await;
    let source = host.define("build01", "running", "build01.raw", 16).await;
    let stager = host.stager(host.config());
    let image = stager
        .inspect_image(&source, &ImageFormat::Raw)
        .await
        .unwrap();

    let part = host.staged("missing").join("vda.1.img.part");
    let error = stager.copy_image(&image, &part).await.unwrap_err();
    assert!(error.to_string().contains("vda.1.img.part"), "{error}");
}

/// `/dev` is in memory, so nothing may be written beside a block device.
#[test]
fn the_overlay_of_a_block_device_goes_into_the_staging_directory() {
    let overlay = |source: &str, on_block_device| {
        let disk = Disk {
            target: "vda".to_owned(),
            source: PathBuf::from(source),
        };
        VmStager::overlay_beside(&disk, Path::new("/stage/web01"), "snap", on_block_device)
    };
    assert_eq!(
        overlay("/dev/mapper/vg-web", true),
        Path::new("/stage/web01/vda.snap")
    );
    assert_eq!(
        overlay("/img/web.raw", false),
        Path::new("/img/web.raw.snap")
    );
}

/// A copy is as private as the image it was made from. `qemu-img` on its own
/// would make it readable to everyone on the host.
#[tokio::test]
async fn a_copy_has_the_permissions_of_its_source() {
    use std::os::unix::fs::PermissionsExt as _;

    let host = FakeHost::new().await;
    let image = host.define("build01", "running", "build01.raw", 16).await;
    tokio::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o640))
        .await
        .unwrap();

    assert_staged(&host.stage_with(&[]).await, VmRunAction::Copy);

    let copy = tokio::fs::metadata(host.staged("build01").join("vda.img"))
        .await
        .unwrap();
    assert_eq!(copy.permissions().mode() & 0o777, 0o640);
}

/// The staged image holds the whole disk. With the clone's backing chain still
/// in the definition, libvirt would read what the image leaves unallocated
/// from the original host's template.
#[cfg(target_os = "linux")]
#[test]
fn a_restored_disk_loses_its_recorded_backing_chain() {
    let disk = |target: &str| {
        format!(
            "<disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source \
             file='/img/{target}.qcow2'/><backingStore type='file'><format type='qcow2'/><source \
             file='/img/base.qcow2'/><backingStore type='file'><source \
             file='/img/root.raw'/></backingStore></backingStore><target dev='{target}'/></disk>"
        )
    };
    let mut xml = DomainXml::new(format!("{}{}", disk("vda"), disk("vdb")));

    xml.remove_backing_store("vdb");
    xml.remove_backing_store("vdc");

    assert_eq!(
        xml.into_text(),
        format!(
            "{}<disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source \
             file='/img/vdb.qcow2'/><target dev='vdb'/></disk>",
            disk("vda")
        )
    );
}
