// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Building a restored domain with the libvirt doubles, from files their
//! owner may have tampered with.

use shared::{task_registry::TaskRegistry, vm::VmSnapshotConfig};

use super::*;
use crate::{
    tests::files::{count, exists, mode, set_mode, trusted_dir},
    vm::MockVmTools,
};

/// A qcow2 header of `version`, with a backing file or not, and with the
/// given incompatible features.
fn qcow2(version: u32, backing_file: u64, features: u64) -> Vec<u8> {
    let mut image = b"QFI\xfb".to_vec();
    image.extend(version.to_be_bytes());
    image.extend(backing_file.to_be_bytes());
    image.extend([0; 56]);
    image.extend(features.to_be_bytes());
    image.extend([0; 32]);
    image
}

const DEFINITION: &str = "<domain type='kvm'>
  <name>web01</name>
  <uuid>4dea22b3-1d52-d8f3-2516-782e98ab3fa0</uuid>
  <os><nvram>/var/lib/libvirt/qemu/nvram/web01.fd</nvram></os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/var/lib/libvirt/images/web01.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
  </devices>
</domain>
";

/// A host with a restored domain: a full image and one increment.
struct Host {
    dir: tempfile::TempDir,
}

impl Host {
    async fn new() -> Self {
        let dir = trusted_dir().await;
        for folder in ["state", "restored"] {
            tokio::fs::create_dir(dir.path().join(folder))
                .await
                .unwrap();
        }
        let host = Self { dir };
        host.restore("domain.xml", DEFINITION).await;
        host.restore("chain.txt", "vda vda.full.qcow2\nvda vda.1.qcow2\n")
            .await;
        host.restore("vda.full.qcow2", qcow2(3, 0, 0)).await;
        host.restore("vda.1.qcow2", qcow2(3, 512, 0)).await;
        host.restore("nvram.fd", "variables").await;
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn restored(&self, name: &str) -> PathBuf {
        self.path("restored").join(name)
    }

    async fn restore(&self, name: &str, content: impl AsRef<[u8]>) {
        tokio::fs::write(self.restored(name), content)
            .await
            .unwrap();
    }

    fn image(&self, name: &str) -> PathBuf {
        self.path("images").join(name)
    }

    fn request(&self, action: VmBuildAction) -> VmBuildRequest {
        VmBuildRequest {
            source_dir: self.path("restored").display().to_string(),
            name: "web02".to_owned(),
            image_dir: self.path("images").display().to_string(),
            action,
        }
    }

    /// Runs the command as root with `answer` typed at its question, or with
    /// `--yes` without one. Returns what it did and what it showed.
    async fn build(
        &self,
        request: &VmBuildRequest,
        answer: Option<&str>,
    ) -> (Result<Option<VmBuildOutcome>, BuildError>, String) {
        let stager = MockVmTools {
            state: self.path("state"),
        }
        .stager(VmSnapshotConfig::default(), TaskRegistry::default());
        let mut out = Vec::new();
        let result = LocalBuild {
            request,
            stager: &stager,
            root: true,
            owner: TrustedOwner::current(),
            anchor: self.dir.path(),
        }
        .run(
            answer.is_none(),
            &mut answer.unwrap_or_default().as_bytes(),
            &mut out,
        )
        .await;
        (result, String::from_utf8(out).unwrap())
    }

    /// The reason the build is refused.
    async fn refusal(&self) -> String {
        let request = self.request(VmBuildAction::Define);
        let (result, _) = self.build(&request, None).await;
        assert!(!self.calls().await.contains("virsh define"));
        result.unwrap_err().to_string()
    }

    async fn calls(&self) -> String {
        tokio::fs::read_to_string(self.path("state/calls.log"))
            .await
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn a_restored_domain_is_shown_merged_and_defined_as_shown() {
    let host = Host::new().await;
    let request = host.request(VmBuildAction::DefineAndStart);

    let (built, shown) = host.build(&request, Some("yes\n")).await;

    let outcome = built.unwrap().unwrap();
    assert_eq!(outcome.merged_increments, 1);
    assert!(outcome.defined && outcome.started);
    let image = host.image("web02-vda.qcow2");
    assert_eq!(outcome.images, [image.display().to_string()]);
    assert!(exists(&image).await);
    assert!(exists(&host.image("web02-nvram.fd")).await);
    // The image, the variables, and nothing of the working folder.
    assert_eq!(count(&host.path("images")).await, 2);

    assert!(
        shown.contains(&format!("source file={:?}", image.display().to_string())),
        "{shown}"
    );
    assert!(!shown.contains('!'), "{shown}");
    assert!(shown.contains("Build it?"), "{shown}");
    let defined = tokio::fs::read_to_string(host.path("state/last-defined.xml"))
        .await
        .unwrap();
    assert!(defined.contains("<name>web02</name>"), "{defined}");
    assert!(!defined.contains("4dea22b3"), "{defined}");
    assert!(defined.contains(&image.display().to_string()), "{defined}");
    assert!(
        host.calls().await.contains("virsh start web02"),
        "{}",
        host.calls().await
    );
    // The restored files are only read: their owner could change them while
    // they are merged.
    assert!(!host.calls().await.contains("/restored/"));
}

#[tokio::test]
async fn an_admin_who_does_not_say_yes_builds_nothing() {
    let host = Host::new().await;
    for answer in ["", "\n", "n\n", "yes please\n"] {
        let request = host.request(VmBuildAction::Define);
        let (built, shown) = host.build(&request, Some(answer)).await;

        assert_eq!(built.unwrap(), None, "{answer:?}");
        assert!(shown.contains("Nothing was built"), "{shown}");
    }
    assert!(!exists(&host.path("images")).await);
}

#[tokio::test]
async fn files_only_places_the_images_without_libvirt() {
    let host = Host::new().await;
    let request = host.request(VmBuildAction::FilesOnly);

    let (built, _) = host.build(&request, None).await;

    let outcome = built.unwrap().unwrap();
    assert!(!outcome.defined && !outcome.started);
    assert!(exists(&host.image("web02-vda.qcow2")).await);
    assert!(!host.calls().await.contains("virsh"));
    assert_eq!(mode(&host.image("web02-vda.qcow2")).await, 0o600);
}

#[tokio::test]
async fn a_device_of_the_host_is_pointed_out() {
    let host = Host::new().await;
    let definition = DEFINITION.replace(
        "</devices>",
        "<disk type='block' device='disk'><source dev='/dev/sda'/><target \
         dev='vdb'/></disk></devices>",
    );
    host.restore("domain.xml", definition).await;

    let request = host.request(VmBuildAction::Define);
    let (built, shown) = host.build(&request, Some("n")).await;

    assert_eq!(built.unwrap(), None);
    assert!(shown.contains("\n! disk type=\"block\""), "{shown}");
    assert!(shown.contains("not from the backup"), "{shown}");
}

#[tokio::test]
async fn an_image_that_reads_another_file_is_refused() {
    let host = Host::new().await;
    for (name, image, named) in [
        ("vda.full.qcow2", qcow2(3, 512, 0), "reads from another"),
        ("vda.full.qcow2", qcow2(3, 0, 4), "reads from another"),
        ("vda.1.qcow2", qcow2(3, 512, 4), "reads from another"),
        ("vda.1.qcow2", b"raw disk".to_vec(), "should be a qcow2"),
        ("vda.full.qcow2", vec![0; 512], "should be a qcow2"),
    ] {
        let good = tokio::fs::read(host.restored(name)).await.unwrap();
        host.restore(name, image).await;
        let error = host.refusal().await;
        assert!(error.contains(named) && error.contains(name), "{error}");
        host.restore(name, good).await;
        // Nothing is left of the attempt.
        assert_eq!(count(&host.path("images")).await, 0);
    }
    // Version 2 has no features to check.
    host.restore("vda.full.qcow2", qcow2(2, 0, u64::MAX)).await;
    let request = host.request(VmBuildAction::Define);
    assert!(host.build(&request, None).await.0.is_ok());
}

#[tokio::test]
async fn only_raw_and_qcow2_disks_are_built() {
    let host = Host::new().await;
    host.restore("domain.xml", DEFINITION.replace("'qcow2'", "'vmdk'"))
        .await;
    let error = host.refusal().await;
    assert!(error.contains("vmdk image"), "{error}");

    // A raw disk is its bytes, whatever they look like, and has no chain.
    host.restore("domain.xml", DEFINITION.replace("'qcow2'", "'raw'"))
        .await;
    host.restore("chain.txt", "vda vda.img\n").await;
    host.restore("vda.img", qcow2(3, 512, 4)).await;
    let request = host.request(VmBuildAction::Define);
    let (built, _) = host.build(&request, None).await;
    assert_eq!(
        built.unwrap().unwrap().images,
        [host.image("web02-vda.img").display().to_string()]
    );
}

#[tokio::test]
async fn a_link_or_folder_among_the_restored_files_is_refused() {
    let host = Host::new().await;
    tokio::fs::remove_file(host.restored("vda.full.qcow2"))
        .await
        .unwrap();
    tokio::fs::symlink("/etc/passwd", host.restored("vda.full.qcow2"))
        .await
        .unwrap();
    let error = host.refusal().await;
    assert!(error.contains("vda.full.qcow2"), "{error}");

    tokio::fs::remove_file(host.restored("nvram.fd"))
        .await
        .unwrap();
    tokio::fs::create_dir(host.restored("nvram.fd"))
        .await
        .unwrap();
    let error = host.refusal().await;
    assert!(error.contains("not a regular file"), "{error}");

    let linked = host.path("linked");
    tokio::fs::symlink(host.path("restored"), &linked)
        .await
        .unwrap();
    let request = VmBuildRequest {
        source_dir: linked.display().to_string(),
        ..host.request(VmBuildAction::Define)
    };
    let (built, _) = host.build(&request, None).await;
    assert!(matches!(
        built,
        Err(BuildError::Source(SourceError::Read { .. }))
    ));
}

#[tokio::test]
async fn a_chain_that_names_anything_but_plain_files_is_refused() {
    let host = Host::new().await;
    for chain in [
        "vda ../../etc/shadow\n",
        "vda /etc/shadow\n",
        "vda .hidden\n",
        "../x vda.img\n",
        "vda -o\n",
    ] {
        host.restore("chain.txt", chain).await;
        let error = host.refusal().await;
        assert!(error.contains("not a plain"), "{chain:?}: {error}");
    }
    host.restore("chain.txt", "\n").await;
    assert!(host.refusal().await.contains("holds no virtual machine"));
    host.restore("chain.txt", "vdz vda.full.qcow2\n").await;
    assert!(host.refusal().await.contains("has no disk vdz"));
    host.restore("chain.txt", [0xFF, 0xFE]).await;
    assert!(host.refusal().await.contains("is not text"));
    host.restore("chain.txt", vec![b' '; 4 * 1024 * 1024 + 1])
        .await;
    assert!(host.refusal().await.contains("too large"));
}

#[tokio::test]
async fn nothing_that_is_there_is_replaced() {
    let host = Host::new().await;
    let request = host.request(VmBuildAction::FilesOnly);
    host.build(&request, None).await.0.unwrap();
    let image = host.image("web02-vda.qcow2");
    tokio::fs::write(&image, "in use").await.unwrap();

    let error = host.refusal().await;

    assert!(error.contains("already there"), "{error}");
    assert_eq!(tokio::fs::read(&image).await.unwrap(), b"in use");

    tokio::fs::write(host.path("state/domains"), "web02\n")
        .await
        .unwrap();
    assert!(host.refusal().await.contains("already exists"));
}

#[tokio::test]
async fn an_image_folder_others_can_change_is_refused() {
    let host = Host::new().await;
    tokio::fs::create_dir(host.path("images")).await.unwrap();
    set_mode(&host.path("images"), 0o777).await;
    assert!(host.refusal().await.contains("image folder is not safe"));

    tokio::fs::remove_dir(host.path("images")).await.unwrap();
    tokio::fs::symlink(host.path("restored"), host.path("images"))
        .await
        .unwrap();
    assert!(host.refusal().await.contains("symbolic link"));
}

#[tokio::test]
async fn a_folder_that_cannot_be_created_or_written_is_an_error() {
    let host = Host::new().await;
    let missing = host.path("missing");
    let error = private_dir(&missing).await.unwrap_err();
    assert!(error.to_string().contains("create"), "{error}");
    let error = place(&missing, &host.path("to")).await.unwrap_err();
    assert!(error.to_string().contains("place"), "{error}");

    let build = VmBuildRequest {
        image_dir: host
            .restored("domain.xml")
            .join("images")
            .display()
            .to_string(),
        ..host.request(VmBuildAction::FilesOnly)
    };
    let (built, _) = host.build(&build, None).await;
    assert!(
        matches!(
            &built,
            Err(BuildError::UntrustedDir(_) | BuildError::Io { .. })
        ),
        "{built:?}"
    );
}

#[tokio::test]
async fn only_root_builds_and_only_what_is_named_plainly() {
    let host = Host::new().await;
    for (name, source_dir, image_dir) in [
        ("-x", "/srv/a", "/srv/b"),
        ("web02", "srv/a", "/srv/b"),
        ("web02", "/srv/a", "/srv/../b"),
    ] {
        let request = VmBuildRequest {
            source_dir: source_dir.to_owned(),
            name: name.to_owned(),
            image_dir: image_dir.to_owned(),
            action: VmBuildAction::Define,
        };
        let (built, _) = host.build(&request, None).await;
        assert!(
            matches!(&built, Err(BuildError::BadName(_) | BuildError::BadPath(_))),
            "{built:?}"
        );
    }

    let request = host.request(VmBuildAction::Define);
    let stager = VmStager::new(VmSnapshotConfig::default(), TaskRegistry::default());
    let as_user = LocalBuild {
        request: &request,
        stager: &stager,
        root: false,
        owner: TrustedOwner::ROOT,
        anchor: Path::new("/"),
    };
    let built = as_user.run(true, &mut "".as_bytes(), &mut Vec::new()).await;
    assert!(matches!(built, Err(BuildError::NotRoot)), "{built:?}");
}

#[tokio::test]
async fn a_definition_that_hides_something_is_not_built() {
    let host = Host::new().await;
    host.restore(
        "domain.xml",
        DEFINITION.replace("<devices>", "<!-- --><devices>"),
    )
    .await;
    assert!(host.refusal().await.contains("not building this machine"));
}

#[test]
fn the_switches_say_what_to_do_with_the_images() {
    assert_eq!(action_of(true, false), VmBuildAction::FilesOnly);
    assert_eq!(action_of(false, false), VmBuildAction::Define);
    assert_eq!(action_of(false, true), VmBuildAction::DefineAndStart);
}

#[tokio::test]
async fn the_command_succeeds_unless_the_admin_declines() {
    let host = Host::new().await;
    let request = host.request(VmBuildAction::FilesOnly);
    let stager = MockVmTools {
        state: host.path("state"),
    }
    .stager(VmSnapshotConfig::default(), TaskRegistry::default());
    let build = LocalBuild {
        request: &request,
        stager: &stager,
        root: true,
        owner: TrustedOwner::current(),
        anchor: host.dir.path(),
    };

    for (answer, code) in [("n\n", ExitCode::FAILURE), ("y\n", ExitCode::SUCCESS)] {
        let ended = build
            .run_command(false, &mut answer.as_bytes(), &mut Vec::new())
            .await
            .unwrap();
        assert_eq!(format!("{ended:?}"), format!("{code:?}"), "{answer}");
    }
}

#[tokio::test]
async fn a_domain_without_firmware_variables_is_built_without_them() {
    let host = Host::new().await;
    let definition = DEFINITION.replace(
        "<os><nvram>/var/lib/libvirt/qemu/nvram/web01.fd</nvram></os>",
        "<os/>",
    );
    host.restore("domain.xml", definition).await;
    tokio::fs::remove_file(host.restored("nvram.fd"))
        .await
        .unwrap();

    let request = host.request(VmBuildAction::Define);
    let (built, _) = host.build(&request, None).await;

    assert!(built.unwrap().is_some());
    assert!(exists(&host.image("web02-vda.qcow2")).await);
    assert!(!exists(&host.image("web02-nvram.fd")).await);
}

#[tokio::test]
async fn a_folder_name_the_host_does_not_take_is_an_error() {
    let host = Host::new().await;
    let request = VmBuildRequest {
        image_dir: host.path(&"x".repeat(300)).display().to_string(),
        ..host.request(VmBuildAction::FilesOnly)
    };

    let (built, _) = host.build(&request, None).await;

    let error = built.unwrap_err().to_string();
    assert!(error.contains("create"), "{error}");
}

#[tokio::test]
async fn a_working_folder_that_is_gone_is_no_error() {
    let host = Host::new().await;
    let work = host.path("work");
    remove_work(&work).await;
    assert!(!exists(&work).await);
}

/// What the server may ask for on a host that lets it restore anywhere: no
/// question is asked, but the files are checked the same.
#[tokio::test]
async fn an_unattended_build_checks_the_files_and_replaces_nothing() {
    let host = Host::new().await;
    let stager = MockVmTools {
        state: host.path("state"),
    }
    .stager(VmSnapshotConfig::default(), TaskRegistry::default());
    let build = async |request: &VmBuildRequest| {
        let stager = &stager;
        Builder { request, stager }.run_unattended().await
    };

    let mut named = host.request(VmBuildAction::Define);
    named.name = "../../etc/x".to_owned();
    assert!(matches!(build(&named).await, Err(BuildError::BadName(_))));

    let request = host.request(VmBuildAction::Define);
    host.restore("vda.full.qcow2", qcow2(3, 512, 0)).await;
    let refused = build(&request).await.unwrap_err().to_string();
    assert!(refused.contains("reads from another file"), "{refused}");
    host.restore("vda.full.qcow2", qcow2(3, 0, 0)).await;

    let built = build(&request).await.unwrap();
    assert!(built.defined && !built.started);
    assert_eq!(built.merged_increments, 1);

    let again = host.request(VmBuildAction::FilesOnly);
    let refused = build(&again).await.unwrap_err().to_string();
    assert!(refused.contains("is already there"), "{refused}");

    tokio::fs::write(host.path("file"), "").await.unwrap();
    let mut blocked = host.request(VmBuildAction::FilesOnly);
    blocked.image_dir = host.path("file/images").display().to_string();
    let refused = build(&blocked).await.unwrap_err().to_string();
    assert!(refused.starts_with("create "), "{refused}");
}
