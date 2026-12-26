// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a restore test puts the files it extracts: a new directory only the
//! agent's user can open, which backups leave out and which is removed again
//! however the test ends.

use std::path::{Path, PathBuf};

use shared::host_policy::RESTORE_STAGING_DIR;

use crate::host_policy::{PolicyRefusal, RestoreRules, create_private_dir};

/// What the name of every restore test's directory starts with, so backups
/// can leave them out and a later run of the agent can tell its leftovers.
const PREFIX: &str = "assimilate-restore-test-";

/// Free space a test leaves on the filesystem it extracts to.
const HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

/// The directories restore tests may use.
#[derive(Debug, Clone)]
pub(in crate::executor) struct TestPlaces {
    /// Where the agent restores files to by itself.
    staging: PathBuf,
    /// Used where the agent may not create `staging`, or it has no room.
    temp: PathBuf,
    /// Marks the directories this run of the agent creates, which the
    /// removal of an earlier run's leftovers must not touch.
    run: String,
}

/// Why there is no directory to test in.
#[derive(Debug, thiserror::Error)]
pub(super) enum PlaceError {
    #[error(transparent)]
    Refused(#[from] PolicyRefusal),
    #[error("could not create a private directory in {}: {source}", dir.display())]
    Create {
        dir: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "{} has {available} bytes free, but the test needs {needed}",
        dir.display()
    )]
    Full {
        dir: PathBuf,
        available: u64,
        needed: u64,
    },
}

/// A directory of one restore test. Dropping it removes it as well, for a
/// test that is stopped halfway.
#[derive(Debug)]
pub(super) struct TestDir(tempfile::TempDir);

impl TestDir {
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }

    /// Removes the directory with everything in it. What cannot be removed
    /// is tried again when the agent next starts.
    pub(super) async fn remove(self) {
        let path = self.path().to_path_buf();
        let removed = tokio::task::spawn_blocking(move || self.0.close()).await;
        if let Err(error) = removed.map_err(std::io::Error::other).flatten() {
            let path = path.display();
            tracing::warn!(%path, %error, "could not remove a restore test's files");
        }
    }
}

impl Default for TestPlaces {
    fn default() -> Self {
        Self::new(PathBuf::from(RESTORE_STAGING_DIR), std::env::temp_dir())
    }
}

impl TestPlaces {
    pub(in crate::executor) fn new(staging: PathBuf, temp: PathBuf) -> Self {
        Self {
            staging,
            temp,
            run: uuid::Uuid::new_v4().simple().to_string(),
        }
    }

    /// A new directory with room for `bytes`, in a place `rules` allow.
    pub(super) async fn create(
        &self,
        rules: &RestoreRules,
        bytes: u64,
    ) -> Result<TestDir, PlaceError> {
        self.create_measured(rules, bytes, crate::vm::available_bytes)
            .await
    }

    /// [`Self::create`], with `free` telling the free space at a path.
    async fn create_measured(
        &self,
        rules: &RestoreRules,
        bytes: u64,
        free: impl AsyncFn(&Path) -> Option<u64>,
    ) -> Result<TestDir, PlaceError> {
        let fitting = async |dir: TestDir| {
            ensure_fits(dir.path(), free(dir.path()).await, bytes)?;
            Ok(dir)
        };
        let staged = async |staging: &Path| fitting(self.create_staged(staging).await?).await;
        match rules {
            RestoreRules::Off => return Err(PolicyRefusal::RestoreOff.into()),
            RestoreRules::Staging(staging) => return staged(staging).await,
            // The staging directory is a Unix path.
            RestoreRules::Anywhere if cfg!(windows) => {}
            RestoreRules::Anywhere => match staged(&self.staging).await {
                Ok(dir) => return Ok(dir),
                Err(e) => {
                    tracing::debug!("testing a restore in the temporary directory instead: {e}");
                }
            },
        }
        fitting(self.create_in(&self.temp).await?).await
    }

    async fn create_staged(&self, staging: &Path) -> Result<TestDir, PlaceError> {
        create_private_dir(staging)
            .await
            .map_err(|source| PlaceError::Create {
                dir: staging.to_owned(),
                source,
            })?;
        self.create_in(staging).await
    }

    /// Creates a directory under a random name in `base`, which exists. The
    /// creation fails rather than take over anything already there.
    async fn create_in(&self, base: &Path) -> Result<TestDir, PlaceError> {
        let failed = |source| PlaceError::Create {
            dir: base.to_owned(),
            source,
        };
        let prefix = format!("{PREFIX}{}-", self.run);
        let parent = base.to_owned();
        let dir = tokio::task::spawn_blocking(move || private_dir_in(&prefix, &parent))
            .await
            .map_err(std::io::Error::other)
            .flatten()
            .map_err(failed)?;
        #[cfg(windows)]
        shared::windows_acl::create_private_dir(
            dir.path(),
            shared::windows_acl::Access::SystemAdministratorsAndOwner,
        )
        .await
        .map_err(failed)?;
        Ok(TestDir(dir))
    }

    /// borg patterns that keep the tests' directories out of a backup.
    pub(in crate::executor) async fn exclude_patterns(&self) -> Vec<String> {
        let mut patterns = Vec::new();
        for base in [&self.staging, &self.temp] {
            // borg matches the path it walks, which a link may lead to.
            let resolved = tokio::fs::canonicalize(base).await.ok();
            for base in std::iter::once(base).chain(resolved.as_ref()) {
                let pattern = format!("sh:{}", base.join(format!("{PREFIX}*")).display());
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
        patterns
    }

    /// Removes what tests of an earlier run of the agent left behind, when it
    /// was stopped before it could.
    pub(in crate::executor) async fn remove_leftovers(&self) {
        for base in [&self.staging, &self.temp] {
            let Ok(mut entries) = tokio::fs::read_dir(base).await else {
                continue;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                let left_over = name
                    .strip_prefix(PREFIX)
                    .is_some_and(|rest| !rest.starts_with(&self.run));
                if !left_over {
                    continue;
                }
                let path = entry.path();
                // A link in its place is removed, not followed.
                match tokio::fs::remove_dir_all(&path).await {
                    Ok(()) => tracing::info!(path = %path.display(), "removed an old restore test"),
                    Err(error) => {
                        let path = path.display();
                        tracing::warn!(%path, %error, "could not remove an old restore test");
                    }
                }
            }
        }
    }
}

/// A directory of a random name starting with `prefix` in `parent`, readable
/// by the agent's user only from the moment it exists.
fn private_dir_in(prefix: &str, parent: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent)
}

/// Whether `bytes` fit where `available` are free; a filesystem that cannot
/// be measured is given the benefit of the doubt.
fn ensure_fits(dir: &Path, available: Option<u64>, bytes: u64) -> Result<(), PlaceError> {
    let needed = bytes.saturating_add(HEADROOM_BYTES);
    match available {
        Some(available) if available < needed => Err(PlaceError::Full {
            dir: dir.to_owned(),
            available,
            needed,
        }),
        Some(_) | None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _root: tempfile::TempDir,
        root: PathBuf,
        places: TestPlaces,
    }

    async fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let path = tokio::fs::canonicalize(root.path()).await.unwrap();
        let temp = path.join("tmp");
        tokio::fs::create_dir(&temp).await.unwrap();
        Fixture {
            places: TestPlaces::new(path.join("state/restore"), temp),
            root: path,
            _root: root,
        }
    }

    async fn exists(path: &Path) -> bool {
        tokio::fs::symlink_metadata(path).await.is_ok()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_test_gets_a_private_directory_that_is_removed_again() {
        let fixture = fixture().await;

        let dir = fixture
            .places
            .create(&RestoreRules::Anywhere, 1)
            .await
            .unwrap();
        let path = dir.path().to_path_buf();

        assert!(path.starts_with(fixture.root.join("state/restore")));
        assert_eq!(crate::tests::files::mode(&path).await, 0o700);
        tokio::fs::write(path.join("secret"), "x").await.unwrap();
        dir.remove().await;
        assert!(!exists(&path).await);
    }

    #[tokio::test]
    async fn a_directory_dropped_halfway_is_removed_too() {
        let fixture = fixture().await;
        let rules = RestoreRules::Staging(fixture.root.join("only-here"));
        let dir = fixture.places.create(&rules, 1).await.unwrap();
        let path = dir.path().to_path_buf();
        assert!(path.starts_with(fixture.root.join("only-here")));
        drop(dir);
        assert!(!exists(&path).await);
    }

    #[tokio::test]
    async fn removing_a_directory_that_is_gone_only_warns() {
        let fixture = fixture().await;
        let dir = fixture
            .places
            .create(&RestoreRules::Anywhere, 1)
            .await
            .unwrap();
        tokio::fs::remove_dir_all(dir.path()).await.unwrap();
        dir.remove().await;
    }

    #[tokio::test]
    async fn an_agent_that_cannot_use_the_staging_directory_uses_the_temporary_one() {
        let fixture = fixture().await;
        let blocked = fixture.root.join("file");
        tokio::fs::write(&blocked, "").await.unwrap();
        let temp = fixture.root.join("tmp");
        let places = TestPlaces::new(blocked.join("restore"), temp.clone());

        let dir = places.create(&RestoreRules::Anywhere, 1).await.unwrap();
        assert!(dir.path().starts_with(&temp));

        // A host that restores only into its staging directory never gets
        // files anywhere else.
        let staged = RestoreRules::Staging(blocked.join("restore"));
        let refused = places.create(&staged, 1).await.unwrap_err();
        assert!(matches!(refused, PlaceError::Create { .. }), "{refused}");

        let nowhere = TestPlaces::new(blocked.join("restore"), fixture.root.join("missing"));
        let refused = nowhere
            .create(&RestoreRules::Anywhere, 1)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("missing"), "{refused}");
    }

    #[tokio::test]
    async fn a_full_staging_directory_leaves_the_temporary_one() {
        let fixture = fixture().await;
        let staging = fixture.root.join("state/restore");
        let temp = fixture.root.join("tmp");
        let only_temp_has_room =
            async |path: &Path| Some(if path.starts_with(&temp) { u64::MAX } else { 0 });

        let dir = fixture
            .places
            .create_measured(&RestoreRules::Anywhere, 1, only_temp_has_room)
            .await
            .unwrap();
        assert!(dir.path().starts_with(&temp));

        // A host that restores only into its staging directory never gets
        // files anywhere else.
        let refused = fixture
            .places
            .create_measured(
                &RestoreRules::Staging(staging.clone()),
                1,
                only_temp_has_room,
            )
            .await
            .unwrap_err();
        assert!(matches!(refused, PlaceError::Full { .. }), "{refused}");
        let mut left = tokio::fs::read_dir(&staging).await.unwrap();
        assert!(left.next_entry().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_host_that_turns_restores_off_tests_none() {
        let refused = fixture()
            .await
            .places
            .create(&RestoreRules::Off, 1)
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), PolicyRefusal::RestoreOff.to_string());
    }

    #[test]
    fn a_sample_must_fit_with_room_to_spare() {
        let dir = Path::new("/d");
        assert!(ensure_fits(dir, None, u64::MAX).is_ok());
        assert!(ensure_fits(dir, Some(HEADROOM_BYTES + 10), 10).is_ok());
        let full = ensure_fits(dir, Some(HEADROOM_BYTES + 9), 10).unwrap_err();
        assert_eq!(
            full.to_string(),
            "/d has 67108873 bytes free, but the test needs 67108874"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_test_that_does_not_fit_leaves_nothing_behind() {
        let fixture = fixture().await;
        let full = fixture
            .places
            .create(&RestoreRules::Anywhere, u64::MAX)
            .await
            .unwrap_err();
        assert!(matches!(full, PlaceError::Full { .. }), "{full}");
        let mut left = tokio::fs::read_dir(fixture.root.join("state/restore"))
            .await
            .unwrap();
        assert!(left.next_entry().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn only_leftovers_of_an_earlier_run_are_removed() {
        let fixture = fixture().await;
        let staging = fixture.root.join("state/restore");
        // Where a Windows agent only tests if its rules say so.
        let rules = RestoreRules::Staging(staging.clone());
        let earlier = TestPlaces::new(staging.clone(), fixture.root.join("tmp"));
        let old = earlier.create(&rules, 1).await.unwrap();
        tokio::fs::write(old.path().join("f"), "x").await.unwrap();
        let own = fixture.places.create(&rules, 1).await.unwrap();
        let restored = staging.join("a-restore");
        tokio::fs::create_dir(&restored).await.unwrap();
        // Cannot be removed as the directory it is named like.
        let file = staging.join(format!("{PREFIX}file"));
        tokio::fs::write(&file, "").await.unwrap();

        fixture.places.remove_leftovers().await;

        assert!(!exists(old.path()).await);
        assert!(exists(own.path()).await);
        assert!(exists(&restored).await);
        assert!(exists(&file).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn backups_leave_out_the_directory_and_what_it_really_is() {
        let fixture = fixture().await;
        let real = fixture.root.join("tmp");
        let link = fixture.root.join("link");
        tokio::fs::symlink(&real, &link).await.unwrap();
        let places = TestPlaces::new(PathBuf::from("/nowhere/restore"), link.clone());

        assert_eq!(
            places.exclude_patterns().await,
            [
                format!("sh:/nowhere/restore/{PREFIX}*"),
                format!("sh:{}/{PREFIX}*", link.display()),
                format!("sh:{}/{PREFIX}*", real.display()),
            ]
        );
    }
}
