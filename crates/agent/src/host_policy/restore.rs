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
/// an absolute path without `.` or `..`, so a lexical prefix check is sound
/// until links come in; those are caught by resolving both once the
/// directory exists.
async fn prepare_staged(staging: &Path, path: &Path) -> Result<PathBuf, RestoreError> {
    let outside = || {
        RestoreError::Refused(PolicyRefusal::RestoreOutsideStaging {
            destination: path.display().to_string(),
            staging: staging.to_owned(),
        })
    };
    if !path.starts_with(staging) {
        return Err(outside());
    }
    create_private_dir(staging).await?;
    create_private_dir(path).await?;
    match (
        tokio::fs::canonicalize(staging).await,
        tokio::fs::canonicalize(path).await,
    ) {
        (Ok(resolved_staging), Ok(resolved)) if resolved.starts_with(&resolved_staging) => {
            Ok(resolved)
        }
        _ => Err(outside()),
    }
}

/// Creates `path` and its missing parents readable by the agent's user only:
/// restored files are whatever the archive held, secrets included.
async fn create_private_dir(path: &Path) -> Result<(), RestoreError> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path).await.map_err(RestoreError::Create)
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
