// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The canary file is written as root into a directory an ordinary user may
//! control, so it must never be written through, or over, anything already
//! there, and two runs sharing a directory must not see each other's file.

use super::*;
use crate::backup::canary::{CANARY_FILE_PREFIX, create_canary_file, remove_leftovers};

#[tokio::test]
async fn write_canary_names_the_file_after_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    assert_eq!(
        canary.canary_path,
        dir.path()
            .join(format!("{CANARY_FILE_PREFIX}{}", canary.nonce))
    );
}

#[tokio::test]
async fn concurrent_canaries_in_one_directory_do_not_collide() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let (first, second) = tokio::join!(
        BackupEngine::write_canary(&sources),
        BackupEngine::write_canary(&sources)
    );
    let (first, second) = (first.unwrap(), second.unwrap());

    assert_ne!(first.canary_path, second.canary_path);
    assert_ne!(first.nonce, second.nonce);
    for canary in [&first, &second] {
        let content = tokio::fs::read_to_string(&canary.canary_path)
            .await
            .unwrap();
        assert_eq!(content, canary.expected_content);
    }
}

#[tokio::test]
async fn create_canary_file_refuses_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("canary");
    tokio::fs::write(&path, "someone else's").await.unwrap();

    let err = create_canary_file(&path).await.unwrap_err();

    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        tokio::fs::read_to_string(&path).await.unwrap(),
        "someone else's"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn write_canary_creates_the_file_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];

    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    let mode = tokio::fs::metadata(&canary.canary_path)
        .await
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[tokio::test]
async fn create_canary_file_does_not_follow_a_planted_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("shadow");
    tokio::fs::write(&victim, "root:secret").await.unwrap();
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();

    assert!(create_canary_file(&path).await.is_err());

    assert_eq!(
        tokio::fs::read_to_string(&victim).await.unwrap(),
        "root:secret"
    );
    assert!(
        tokio::fs::symlink_metadata(&path)
            .await
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn create_canary_file_does_not_follow_a_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("not-yet-there");
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();

    assert!(create_canary_file(&path).await.is_err());

    assert!(!victim.exists());
}

#[tokio::test]
async fn cleanup_canary_removes_the_file_write_canary_created() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![dir.path().to_string_lossy().into_owned()];
    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    BackupEngine::cleanup_canary(&canary).await;

    assert!(!canary.canary_path.exists());
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_canary_leaves_a_symlink_and_its_target_alone() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("shadow");
    tokio::fs::write(&victim, "root:secret").await.unwrap();
    let path = dir.path().join("canary");
    tokio::fs::symlink(&victim, &path).await.unwrap();
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;

    assert!(
        tokio::fs::symlink_metadata(&path)
            .await
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        tokio::fs::read_to_string(&victim).await.unwrap(),
        "root:secret"
    );
}

#[tokio::test]
async fn a_failed_canary_write_removes_the_file_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{CANARY_FILE_PREFIX}nonce"));
    drop(create_canary_file(&path).await.unwrap());
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };
    // A pipe whose reading end is gone rejects every write.
    let (unreadable, reader) = tokio::io::duplex(64);
    drop(reader);

    let err = BackupEngine::fill_canary(unreadable, token)
        .await
        .unwrap_err();

    assert!(
        matches!(&err, BackupError::Io(e) if e.kind() == std::io::ErrorKind::BrokenPipe),
        "unexpected error: {err:?}"
    );
    assert!(!path.exists());
}

/// procfs reports its entries as regular files but refuses to unlink them,
/// even for root: cleanup must log the failure rather than give up loudly.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn cleanup_canary_survives_a_file_it_cannot_remove() {
    let path = std::path::PathBuf::from("/proc/self/status");
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: path.clone(),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;

    assert!(path.exists());
}

/// The canary files in `dir`.
async fn canaries_in(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await.unwrap();
    while let Some(entry) = entries.next_entry().await.unwrap() {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.retain(|name| name.starts_with(CANARY_FILE_PREFIX));
    names.sort();
    names
}

/// A repository of the real borg, which `BORG_BINARY` picks, and the folder
/// `srv/data` to back up into it.
#[cfg(unix)]
struct RealRepo {
    dir: tempfile::TempDir,
    engine: BackupEngine,
}

#[cfg(unix)]
impl RealRepo {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(dir.path().join("srv/data"))
            .await
            .unwrap();
        let env = ["repo", "base"].map(|name| dir.path().join(name).display().to_string());
        let env = ["BORG_REPO", "BORG_BASE_DIR"]
            .map(str::to_owned)
            .into_iter()
            .zip(env)
            .collect();
        let engine = BackupEngine::with_config(crate::borg::test_binary(), env);
        let init = ["init", "--encryption", "repokey"];
        let target = test_target();
        let output = engine
            .run_borg_command(&target, &init, &borg_env(&target))
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { dir, engine }
    }

    /// The canary check of a backup of `target`.
    async fn checked(&self, target: &BackupTarget) -> CanaryResult {
        let mut canary = RunCanary::new(TaskRegistry::default());
        self.engine
            .run_backup_with_dumps::<crate::database::RuntimeClients>(
                target,
                Some(&mut canary),
                None,
                None,
            )
            .await
            .unwrap()
            .canary_result
            .expect("the canary is checked")
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_canary_is_found_however_its_source_is_written() {
    let repo = RealRepo::new().await;
    let root = repo.dir.path().display();
    let sources = [
        format!("{root}/srv/data"),
        format!("{root}/srv/data/."),
        format!("{root}//srv//data/"),
        format!("{root}/srv/../srv/data"),
        // borg archives what follows the first `/./`.
        format!("{root}/srv/./data"),
        format!("{root}/srv/data/./"),
        format!("{root}/srv/data/./."),
        format!("{root}/./srv/./data"),
        format!("{root}/srv/data/../.././srv/data"),
    ];
    for (number, source) in sources.into_iter().enumerate() {
        let target = BackupTarget {
            hostname: format!("host{number}"),
            backup_sources: vec![source.clone()],
            ..test_target()
        };
        let checked = repo.checked(&target).await;
        assert!(checked.success, "{source}: {:?}", checked.error_message);
    }
}

/// The hidden file under a mount point, and the check that failed because the
/// file was not on what was mounted.
#[cfg(unix)]
#[tokio::test]
async fn the_canary_is_in_the_source_only_between_the_backup_commands() {
    let repo = RealRepo::new().await;
    let source = repo.dir.path().join("srv/data/mounted");
    let left = repo.dir.path().join("left");
    let (shown, listing) = (source.display(), left.display());
    let mut target = BackupTarget {
        backup_sources: vec![source.display().to_string()],
        ..test_target()
    };
    target.pre_backup_commands = vec![HookCommand::new(format!("mkdir '{shown}'"))];
    target.post_backup_commands = vec![HookCommand::new(format!(
        "ls -A '{shown}' > '{listing}' && rmdir '{shown}'"
    ))];

    let checked = repo.checked(&target).await;

    assert!(checked.success, "{:?}", checked.error_message);
    assert_eq!(tokio::fs::read_to_string(&left).await.unwrap(), "");
}

#[cfg(unix)]
#[tokio::test]
async fn a_canary_that_cannot_be_written_leaves_the_backup_without_one() {
    let mut canary = RunCanary::new(TaskRegistry::default());
    // procfs has directories no file can be created in, even by root.
    let ((), logs) = crate::tests::logs::logs_while(canary.write(&["/proc/self".to_owned()])).await;

    assert!(canary.token().is_none());
    assert!(logs.contains("proceeding without"), "{logs}");
    // Nothing to remove, and nothing reported about it.
    let ((), logs) = crate::tests::logs::logs_while(canary.remove()).await;
    assert_eq!(logs, "");
}

/// Creates the file `name` in `dir`, last changed `hours` ago.
fn aged(dir: &Path, name: &str, hours: u64) {
    let file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(dir.join(name))
        .unwrap();
    let then = std::time::SystemTime::now()
        .checked_sub(Duration::from_hours(hours))
        .unwrap();
    file.set_modified(then).unwrap();
}

#[tokio::test]
async fn only_old_canary_files_of_no_running_backup_are_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let sources = [dir.path().to_string_lossy().into_owned()];
    let mut parallel = RunCanary::new(TaskRegistry::default());
    parallel.write(&sources).await;
    let parallel_name = format!(
        "{CANARY_FILE_PREFIX}{}",
        parallel.token().expect("it was written").nonce
    );
    // A run that takes days is still a run.
    tokio::fs::remove_file(dir.path().join(&parallel_name))
        .await
        .unwrap();
    aged(dir.path(), &parallel_name, 72);
    let named = |nonce: &str| format!("{CANARY_FILE_PREFIX}{nonce}");
    let left_behind = named("0b7e0f6c-3a52-4b8e-9a53-0d6a2a7c1f10");
    let kept = [
        // Written by another host backing up the same share just now.
        (named("1b7e0f6c-3a52-4b8e-9a53-0d6a2a7c1f10"), 1),
        // Not names a run gives its canary.
        (named("notes"), 72),
        (named("2B7E0F6C-3A52-4B8E-9A53-0D6A2A7C1F10"), 72),
        (named("0b7e0f6c3a524b8e9a530d6a2a7c1f10"), 72),
        (format!("{left_behind}.bak"), 72),
    ];
    aged(dir.path(), &left_behind, 72);
    for (name, hours) in &kept {
        aged(dir.path(), name, *hours);
    }

    let mut canary = RunCanary::new(TaskRegistry::default());
    canary.write(&sources).await;
    canary.remove().await;

    let mut expected: Vec<String> = kept.into_iter().map(|(name, _)| name).collect();
    expected.push(parallel_name);
    expected.sort();
    assert_eq!(canaries_in(dir.path()).await, expected);
}

/// Looking for old canary files is a clean-up: a folder that cannot be listed
/// does not end the run.
#[tokio::test]
async fn a_folder_that_cannot_be_listed_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-folder");
    tokio::fs::write(&file, "keep").await.unwrap();

    remove_leftovers(&file).await;

    assert_eq!(tokio::fs::read_to_string(&file).await.unwrap(), "keep");
}
