// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether the staging folder is one the helper can write to as root: every
//! folder on the way to it belongs to root and nobody else can write there,
//! so nobody can put a link where the helper is about to write.

use std::path::{Path, PathBuf};

use crate::host_policy::{Expect, TrustError, TrustedOwner, check_path};

/// Why the helper does not use a staging folder.
#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    #[error(
        "the staging folder is not safe to write to as root: {0}; it and every folder above it \
         must belong to root and be writable by root only"
    )]
    Untrusted(TrustError),
    #[error("{} is a symbolic link, and the staging folder must not hold any", .0.display())]
    Link(PathBuf),
    #[error("could not read {}: {error}", path.display())]
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
}

/// Checks the staging folder `dir`, every folder from `anchor` down to it,
/// and the folders in it of `domains`. What does not exist yet is fine: the
/// helper creates it, in a folder that passed.
pub async fn check(
    dir: &Path,
    domains: &[String],
    anchor: &Path,
    owner: TrustedOwner,
) -> Result<(), StagingError> {
    let mut above: Vec<&Path> = dir
        .ancestors()
        .take_while(|folder| folder.starts_with(anchor))
        .collect();
    above.reverse();
    for folder in above {
        if !check_folder(folder, owner).await? {
            return Ok(());
        }
    }
    for domain in domains {
        let folder = dir.join(domain);
        if check_folder(&folder, owner).await? {
            refuse_links(&folder).await?;
        }
    }
    Ok(())
}

/// Checks one folder. Returns whether it exists.
async fn check_folder(folder: &Path, owner: TrustedOwner) -> Result<bool, StagingError> {
    match check_path(folder, Expect::Directory, owner).await {
        Ok(()) => Ok(true),
        Err(e) if e.is_not_found() => Ok(false),
        Err(e) => Err(StagingError::Untrusted(e)),
    }
}

/// Refuses a folder with a symbolic link among its files, which writing an
/// image would follow.
async fn refuse_links(folder: &Path) -> Result<(), StagingError> {
    let unreadable = |error| StagingError::Read {
        path: folder.to_owned(),
        error,
    };
    let mut entries = tokio::fs::read_dir(folder).await.map_err(unreadable)?;
    while let Some(entry) = entries.next_entry().await.map_err(unreadable)? {
        if entry.file_type().await.map_err(unreadable)?.is_symlink() {
            return Err(StagingError::Link(entry.path()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::files::{set_mode, trusted_dir};

    async fn check_in(root: &Path, domains: &[&str]) -> Result<(), StagingError> {
        let domains: Vec<String> = domains.iter().map(|name| (*name).to_owned()).collect();
        check(
            &root.join("srv/staging"),
            &domains,
            root,
            TrustedOwner::current(),
        )
        .await
    }

    async fn folder(path: &Path) {
        tokio::fs::create_dir_all(path).await.unwrap();
        set_mode(path, 0o755).await;
    }

    #[tokio::test]
    async fn a_folder_only_its_owner_can_write_is_used_whether_or_not_it_exists() {
        let root = trusted_dir().await;
        check_in(root.path(), &["web01"]).await.unwrap();

        folder(&root.path().join("srv")).await;
        folder(&root.path().join("srv/staging")).await;
        folder(&root.path().join("srv/staging/web01")).await;
        tokio::fs::write(root.path().join("srv/staging/web01/vda.img"), "")
            .await
            .unwrap();
        check_in(root.path(), &["web01", "build01"]).await.unwrap();
    }

    #[tokio::test]
    async fn a_folder_somebody_else_can_write_above_or_at_the_staging_folder_is_refused() {
        let root = trusted_dir().await;
        for path in ["srv", "srv/staging", "srv/staging/web01"] {
            folder(&root.path().join(path)).await;
        }
        for path in ["srv", "srv/staging", "srv/staging/web01"] {
            let path = root.path().join(path);
            set_mode(&path, 0o775).await;
            let error = check_in(root.path(), &["web01"]).await.unwrap_err();
            assert!(
                error.to_string().contains(&path.display().to_string()),
                "{error}"
            );
            assert!(error.to_string().contains("writable by"), "{error}");
            set_mode(&path, 0o755).await;
        }
    }

    #[tokio::test]
    async fn a_link_on_the_way_or_among_the_images_is_refused() {
        let root = trusted_dir().await;
        let elsewhere = root.path().join("elsewhere");
        folder(&elsewhere).await;
        folder(&root.path().join("srv")).await;
        let staging = root.path().join("srv/staging");
        tokio::fs::symlink(&elsewhere, &staging).await.unwrap();
        let error = check_in(root.path(), &[]).await.unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");

        tokio::fs::remove_file(&staging).await.unwrap();
        folder(&staging.join("web01")).await;
        set_mode(&staging, 0o755).await;
        tokio::fs::symlink("/etc/passwd", staging.join("web01/chain.txt"))
            .await
            .unwrap();
        let error = check_in(root.path(), &["web01"]).await.unwrap_err();
        assert!(matches!(&error, StagingError::Link(_)), "{error}");
    }

    #[tokio::test]
    async fn a_folder_that_cannot_be_listed_is_refused() {
        let error = refuse_links(Path::new("/nonexistent/web01"))
            .await
            .unwrap_err();
        assert!(matches!(error, StagingError::Read { .. }), "{error}");
    }
}
