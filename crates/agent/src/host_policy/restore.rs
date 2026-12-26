// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a host lets the agent restore files.

use std::path::{Path, PathBuf};

use shared::{
    host_policy::{RESTORE_STAGING_DIR, RestorePolicy},
    restore::RestoreDestination,
};

use super::PolicyRefusal;

/// Where the agent restores files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreRules {
    Anywhere,
    /// Only into this directory.
    Staging(PathBuf),
    Off,
}

impl RestoreRules {
    pub fn new(policy: RestorePolicy) -> Self {
        match policy {
            RestorePolicy::Anywhere => Self::Anywhere,
            RestorePolicy::Staging => Self::Staging(PathBuf::from(RESTORE_STAGING_DIR)),
            RestorePolicy::Off => Self::Off,
        }
    }

    /// The directory `borg extract` runs in for a restore to `destination`,
    /// created if it is missing, or why the host refuses it.
    pub async fn prepare(&self, destination: &RestoreDestination) -> Result<PathBuf, RestoreError> {
        let path = PathBuf::from(destination.as_str());
        match self {
            Self::Anywhere => {
                tokio::fs::create_dir_all(&path)
                    .await
                    .map_err(RestoreError::Create)?;
                Ok(path)
            }
            Self::Off => Err(RestoreError::Refused(PolicyRefusal::RestoreOff)),
            Self::Staging(staging) => prepare_staged(staging, &path).await,
        }
    }
}

/// Why a restore cannot run in its destination.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error(transparent)]
    Refused(PolicyRefusal),
    #[error("failed to create restore directory: {0}")]
    Create(std::io::Error),
}

/// The checks of a restore into `staging`. The destination was parsed into
/// an absolute path without `.` or `..`, so its place below `staging` is
/// known lexically. Links are what can move it: the directories below
/// `staging` are created one at a time, and each is resolved before the
/// next, so none is ever created through a link out of `staging`.
async fn prepare_staged(staging: &Path, path: &Path) -> Result<PathBuf, RestoreError> {
    let outside = || {
        RestoreError::Refused(PolicyRefusal::RestoreOutsideStaging {
            destination: path.display().to_string(),
            staging: staging.to_owned(),
        })
    };
    let Ok(below) = path.strip_prefix(staging) else {
        return Err(outside());
    };
    create_private_dir(staging)
        .await
        .map_err(RestoreError::Create)?;
    let resolved_staging = tokio::fs::canonicalize(staging)
        .await
        .map_err(RestoreError::Create)?;
    let mut resolved = resolved_staging.clone();
    for part in below.components() {
        let next = resolved.join(part);
        create_one_private_dir(&next).await?;
        resolved = tokio::fs::canonicalize(&next)
            .await
            .map_err(|_| outside())?;
        if !resolved.starts_with(&resolved_staging) {
            return Err(outside());
        }
    }
    Ok(resolved)
}

/// Creates the directory `path`, whose parent exists, readable by the
/// agent's user only; whatever is there already is left for the caller to
/// resolve. Never follows a link: one in its place counts as already there.
async fn create_one_private_dir(path: &Path) -> Result<(), RestoreError> {
    let mut builder = tokio::fs::DirBuilder::new();
    // Never its parents: those were each resolved before this one.
    builder.recursive(false);
    #[cfg(unix)]
    builder.mode(0o700);
    match builder.create(path).await {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(RestoreError::Create(e)),
        _ => Ok(()),
    }
}

/// Creates `path` and its missing parents readable by the agent's user only:
/// restored files are whatever the archive held, secrets included.
pub(crate) async fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(path: &Path) -> RestoreDestination {
        RestoreDestination::try_from(path.to_str().unwrap()).unwrap()
    }

    fn staging() -> (tempfile::TempDir, RestoreRules, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("restore");
        (dir, RestoreRules::Staging(staging.clone()), staging)
    }

    #[tokio::test]
    async fn a_restore_inside_the_staging_directory_runs_there() {
        let (_dir, rules, staging) = staging();

        let prepared = rules.prepare(&destination(&staging.join("job-1"))).await;

        let canonical = tokio::fs::canonicalize(&staging).await.unwrap();
        assert_eq!(prepared.unwrap(), canonical.join("job-1"));
        #[cfg(unix)]
        assert_eq!(crate::tests::files::mode(&staging).await, 0o700);
        assert!(rules.prepare(&destination(&staging)).await.is_ok());
    }

    #[tokio::test]
    async fn a_restore_outside_the_staging_directory_is_refused() {
        let (dir, rules, staging) = staging();
        let sibling = dir.path().join("restore-other");

        for path in [Path::new("/"), sibling.as_path(), dir.path()] {
            let refused = rules.prepare(&destination(path)).await.unwrap_err();
            // `Refused` shows the refusal itself, and nothing else reads like
            // it, so this names both the variant and what it says.
            let expected = PolicyRefusal::RestoreOutsideStaging {
                destination: path.display().to_string(),
                staging: staging.clone(),
            };
            assert_eq!(refused.to_string(), expected.to_string(), "{path:?}");
        }
        // `..` never gets this far: the destination refuses it.
        let escape = format!("{}/../etc", staging.display());
        assert!(RestoreDestination::try_from(escape.as_str()).is_err());
        assert!(!tokio::fs::try_exists(&sibling).await.unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_out_of_the_staging_directory_is_refused() {
        let (dir, rules, staging) = staging();
        let outside = dir.path().join("outside");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();
        tokio::fs::symlink(&outside, staging.join("escape"))
            .await
            .unwrap();

        let refused = rules.prepare(&destination(&staging.join("escape"))).await;

        assert!(matches!(
            refused,
            Err(RestoreError::Refused(
                PolicyRefusal::RestoreOutsideStaging { .. }
            ))
        ));
    }

    /// A link out of the staging directory that an earlier restore left
    /// behind cannot be walked through: a destination below it is refused
    /// before anything is created on the far side.
    #[cfg(unix)]
    #[tokio::test]
    async fn nothing_is_created_through_a_link_out_of_the_staging_directory() {
        let (dir, rules, staging) = staging();
        let outside = dir.path().join("outside");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();
        tokio::fs::symlink(&outside, staging.join("escape"))
            .await
            .unwrap();
        let deeper = staging.join("escape").join("job-1").join("files");

        let refused = rules.prepare(&destination(&deeper)).await.unwrap_err();

        let expected = PolicyRefusal::RestoreOutsideStaging {
            destination: deeper.display().to_string(),
            staging: staging.clone(),
        };
        assert_eq!(refused.to_string(), expected.to_string());
        assert!(!tokio::fs::try_exists(outside.join("job-1")).await.unwrap());
    }

    /// A link that leads nowhere is refused, not created through.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dangling_link_in_the_staging_directory_is_refused() {
        let (dir, rules, staging) = staging();
        let gone = dir.path().join("gone");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::symlink(&gone, staging.join("dangling"))
            .await
            .unwrap();

        let through = staging.join("dangling").join("job-1");

        let refused = rules.prepare(&destination(&through)).await.unwrap_err();

        let expected = PolicyRefusal::RestoreOutsideStaging {
            destination: through.display().to_string(),
            staging: staging.clone(),
        };
        assert_eq!(refused.to_string(), expected.to_string());
        assert!(!tokio::fs::try_exists(&gone).await.unwrap());
    }

    /// A file where a directory of the destination should be fails the
    /// restore with the reason it could not be created.
    #[tokio::test]
    async fn a_file_in_the_way_of_the_destination_fails_to_create_it() {
        let (_dir, rules, staging) = staging();
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::write(staging.join("job-1"), b"").await.unwrap();

        let failed = rules
            .prepare(&destination(&staging.join("job-1").join("files")))
            .await
            .unwrap_err()
            .to_string();

        assert!(
            failed.starts_with("failed to create restore directory: "),
            "{failed}"
        );
    }

    #[tokio::test]
    async fn restores_can_be_off() {
        let refused = RestoreRules::Off
            .prepare(&RestoreDestination::original())
            .await;

        assert!(matches!(
            refused,
            Err(RestoreError::Refused(PolicyRefusal::RestoreOff))
        ));
    }

    #[test]
    fn each_policy_has_its_rules() {
        assert_eq!(
            RestoreRules::new(RestorePolicy::Anywhere),
            RestoreRules::Anywhere
        );
        assert_eq!(
            RestoreRules::new(RestorePolicy::Staging),
            RestoreRules::Staging(PathBuf::from(RESTORE_STAGING_DIR))
        );
        assert_eq!(RestoreRules::new(RestorePolicy::Off), RestoreRules::Off);
    }
}
