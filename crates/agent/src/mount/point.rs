// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where on the host an archive may be mounted.
//!
//! The agent usually runs as root, and the mount point is the one input of a
//! mount that names a place on the host. A mount hides whatever is below it,
//! so it only ever goes on an empty directory outside the system's own
//! trees. Every directory on the way there has to belong to root or the
//! agent's user, with nobody else able to write to it: then nobody can swap
//! a part of the path for a link between the checks and the mount.

use std::{
    io,
    path::{Path, PathBuf},
};

use shared::{
    host_policy::POLICY_FILE,
    mounts::{DEFAULT_MOUNT_BASE, MountRequest},
    restore::{InvalidDestination, RestoreDestination},
};

use super::MountHost;
use crate::host_policy::{Expect, RestoreRules, TrustError, TrustedOwner, check_path};

/// Directory trees that belong to the system; nothing is mounted in them,
/// except below [`DEFAULT_MOUNT_BASE`].
const SYSTEM_TREES: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/run",
    "/sbin", "/sys", "/usr", "/var",
];

/// The longest directory name made out of an archive's name.
const MAX_NAME_LEN: usize = 128;

/// Why an archive cannot be mounted where it should be.
#[derive(Debug, thiserror::Error)]
pub enum PointError {
    #[error("this host's policy ({POLICY_FILE}) turns file restores off, mounting included")]
    RestoreOff,
    #[error(
        "this host's policy ({POLICY_FILE}) limits where files are restored, so archives are only \
         mounted below {DEFAULT_MOUNT_BASE}: leave the mount point empty"
    )]
    DefaultOnly,
    #[error("invalid mount point: {0}")]
    Invalid(#[from] InvalidDestination),
    #[error(
        "{} is not a place to mount an archive on: name an empty or new directory below another \
         one, outside the system's directories, such as /mnt/archive",
        .0.display()
    )]
    System(PathBuf),
    #[error("the mount point is not safe to use: {0}")]
    Untrusted(#[from] TrustError),
    #[error("{} is not empty; nothing was mounted over it", .0.display())]
    NotEmpty(PathBuf),
    #[error("something is already mounted on {}", .0.display())]
    Occupied(PathBuf),
    #[error("could not prepare the mount point {}: {error}", path.display())]
    Io { path: PathBuf, error: io::Error },
}

impl PointError {
    fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |error| Self::Io {
            path: path.to_owned(),
            error,
        }
    }
}

/// A directory ready to mount an archive on.
#[derive(Debug, PartialEq, Eq)]
pub struct MountPoint {
    pub path: PathBuf,
    /// The directories made for it, outermost first.
    made: Vec<PathBuf>,
}

impl MountPoint {
    /// Removes the directories made for the mount, once it is gone. Only
    /// empty ones go, so another mount's stay.
    pub async fn remove(self) {
        for dir in self.made.iter().rev() {
            if let Err(error) = tokio::fs::remove_dir(dir).await {
                tracing::debug!(dir = %dir.display(), %error, "mount point kept");
                return;
            }
        }
    }
}

impl MountHost {
    /// The directory `request` is mounted on, made if it is missing, or why
    /// nothing may be mounted there.
    pub async fn prepare(
        &self,
        request: &MountRequest,
        rules: &RestoreRules,
    ) -> Result<MountPoint, PointError> {
        let path = self.choose(request, rules)?;
        let mut point = MountPoint {
            path,
            made: Vec::new(),
        };
        match self.make(&mut point).await {
            Ok(()) => Ok(point),
            Err(error) => {
                point.remove().await;
                Err(error)
            }
        }
    }

    fn choose(&self, request: &MountRequest, rules: &RestoreRules) -> Result<PathBuf, PointError> {
        match (rules, request.mount_point.as_deref()) {
            (RestoreRules::Off, _) => Err(PointError::RestoreOff),
            (RestoreRules::Staging(_), Some(_)) => Err(PointError::DefaultOnly),
            (RestoreRules::Anywhere, Some(asked)) => {
                let path = PathBuf::from(RestoreDestination::try_from(asked)?.as_str());
                if is_mountable(&path) {
                    Ok(path)
                } else {
                    Err(PointError::System(path))
                }
            }
            (RestoreRules::Anywhere | RestoreRules::Staging(_), None) => Ok(self
                .base
                .join(request.repo_id.0.to_string())
                .join(directory_name(request.archive_name.as_deref()))),
        }
    }

    /// Checks every directory on the way to `point` and makes the missing
    /// ones, one at a time and for the agent's user only.
    async fn make(&self, point: &mut MountPoint) -> Result<(), PointError> {
        let path = point.path.clone();
        let mut dirs: Vec<&Path> = path
            .ancestors()
            .take_while(|dir| *dir != self.trusted_root)
            .collect();
        dirs.reverse();
        for dir in dirs {
            match tokio::fs::DirBuilder::new().mode(0o700).create(dir).await {
                Ok(()) => point.made.push(dir.to_owned()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => check_owned(dir).await?,
                Err(e) => return Err(PointError::io(dir)(e)),
            }
        }
        if point.made.contains(&path) {
            return Ok(());
        }
        let table = self.table().await.map_err(PointError::io(&path))?;
        if table.mount_of(&path).is_some_and(|m| m.point == path) {
            return Err(PointError::Occupied(path));
        }
        let mut entries = tokio::fs::read_dir(&path)
            .await
            .map_err(PointError::io(&path))?;
        if entries
            .next_entry()
            .await
            .map_err(PointError::io(&path))?
            .is_some()
        {
            return Err(PointError::NotEmpty(path));
        }
        Ok(())
    }
}

/// Checks that `dir` is a directory, not a link to one, that belongs to root
/// or the agent's user and that nobody else can write to.
async fn check_owned(dir: &Path) -> Result<(), TrustError> {
    if check_path(dir, Expect::Directory, TrustedOwner::ROOT)
        .await
        .is_ok()
    {
        return Ok(());
    }
    check_path(dir, Expect::Directory, TrustedOwner::current()).await
}

/// Whether an admin may name `path`: below another directory, so never `/`
/// or one of its own, and in no system tree.
fn is_mountable(path: &Path) -> bool {
    path.components().count() > 2 && !SYSTEM_TREES.iter().any(|tree| path.starts_with(tree))
}

/// A directory name for `archive`, or for the whole repository: its letters,
/// digits, dots, dashes and underscores, anything else replaced.
fn directory_name(archive: Option<&str>) -> String {
    let Some(archive) = archive else {
        return "all-archives".to_owned();
    };
    let safe: String = archive
        .chars()
        .take(MAX_NAME_LEN)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c,
            _ => '_',
        })
        .collect();
    // Never `.`, `..`, or a hidden directory.
    if safe.starts_with('.') || safe.is_empty() {
        format!("archive{safe}")
    } else {
        safe
    }
}

#[cfg(test)]
mod tests {
    use shared::types::RepoId;

    use super::*;
    use crate::tests::files::{mode, set_mode};

    /// A host whose own directories start at a scratch directory.
    async fn host() -> (tempfile::TempDir, MountHost) {
        let dir = tempfile::tempdir().unwrap();
        let root = tokio::fs::canonicalize(dir.path()).await.unwrap();
        let host = MountHost::for_tests(&root);
        tokio::fs::write(&host.mountinfo, b"").await.unwrap();
        (dir, host)
    }

    fn request(archive: Option<&str>, mount_point: Option<&Path>) -> MountRequest {
        MountRequest {
            request_id: "m-1".to_owned(),
            repo_id: RepoId(7),
            archive_name: archive.map(str::to_owned),
            mount_point: mount_point.map(|p| p.to_str().unwrap().to_owned()),
            idle_timeout_minutes: 30,
        }
    }

    async fn refusal(host: &MountHost, mount_point: &Path) -> String {
        host.prepare(
            &request(Some("a"), Some(mount_point)),
            &RestoreRules::Anywhere,
        )
        .await
        .unwrap_err()
        .to_string()
    }

    #[tokio::test]
    async fn a_mount_without_a_place_gets_a_private_directory_of_its_own() {
        let (_dir, host) = host().await;

        let point = host
            .prepare(
                &request(Some("web-01-2026-12-01T03:00"), None),
                &RestoreRules::Staging(PathBuf::from("/srv/restore")),
            )
            .await
            .unwrap();

        assert_eq!(point.path, host.base.join("7/web-01-2026-12-01T03_00"));
        for dir in [&host.base, &host.base.join("7"), &point.path] {
            assert_eq!(mode(dir).await, 0o700, "{dir:?}");
        }

        // Another mount's directory next to it keeps what both share.
        let other = host.base.join("8");
        tokio::fs::create_dir(&other).await.unwrap();
        point.remove().await;
        assert!(!tokio::fs::try_exists(host.base.join("7")).await.unwrap());
        assert!(tokio::fs::try_exists(&other).await.unwrap());
    }

    #[test]
    fn an_archive_name_never_leaves_its_directory() {
        assert_eq!(directory_name(None), "all-archives");
        assert_eq!(directory_name(Some("a/../../etc")), "a_.._.._etc");
        assert_eq!(directory_name(Some("..")), "archive..");
        assert_eq!(directory_name(Some(".hidden")), "archive.hidden");
        assert_eq!(directory_name(Some("")), "archive");
        assert_eq!(directory_name(Some(&"x".repeat(500))).len(), MAX_NAME_LEN);
    }

    #[tokio::test]
    async fn system_directories_are_never_mounted_on() {
        let (_dir, host) = host().await;
        for place in [
            "/",
            "/mnt",
            "/etc/archive",
            "/usr/local/archive",
            "/var/lib/x",
            "/run/x",
            "/dev/shm/x",
        ] {
            let refused = refusal(&host, Path::new(place)).await;
            assert!(
                refused.contains("not a place to mount an archive on"),
                "{place}: {refused}"
            );
        }
        for place in ["mnt/archive", "/mnt/../etc/archive", "C:\\archive"] {
            let refused = host
                .prepare(
                    &request(None, Some(Path::new(place))),
                    &RestoreRules::Anywhere,
                )
                .await;
            assert!(refused.is_err(), "{place}");
        }
        assert!(is_mountable(Path::new("/mnt/archive")));
        assert!(is_mountable(Path::new("/srv/old/monday")));
        // `/library` is no part of `/lib`.
        assert!(is_mountable(Path::new("/library/archive")));
    }

    #[tokio::test]
    async fn an_empty_directory_is_used_and_kept() {
        let (_dir, host) = host().await;
        let place = host.trusted_root.join("archive");
        tokio::fs::create_dir(&place).await.unwrap();
        set_mode(&place, 0o755).await;

        let point = host
            .prepare(&request(Some("a"), Some(&place)), &RestoreRules::Anywhere)
            .await
            .unwrap();
        assert_eq!(point.path, place);
        point.remove().await;
        assert!(tokio::fs::try_exists(&place).await.unwrap());
    }

    #[tokio::test]
    async fn a_directory_in_use_is_never_mounted_over() {
        let (_dir, host) = host().await;
        let place = host.trusted_root.join("archive");
        tokio::fs::create_dir(&place).await.unwrap();
        set_mode(&place, 0o755).await;
        tokio::fs::write(place.join("notes"), b"").await.unwrap();
        assert!(refusal(&host, &place).await.ends_with("mounted over it"));

        tokio::fs::write(
            &host.mountinfo,
            format!("1 0 0:1 / {} rw - ext4 /dev/sdb1 rw\n", place.display()),
        )
        .await
        .unwrap();
        assert!(
            refusal(&host, &place)
                .await
                .starts_with("something is already mounted on")
        );
    }

    #[tokio::test]
    async fn a_path_someone_else_could_swap_is_refused() {
        let (_dir, host) = host().await;
        let shared = host.trusted_root.join("shared");
        tokio::fs::create_dir(&shared).await.unwrap();
        set_mode(&shared, 0o1777).await;
        let refused = refusal(&host, &shared.join("archive")).await;
        assert!(refused.contains("writable by its group"), "{refused}");
        assert!(!tokio::fs::try_exists(shared.join("archive")).await.unwrap());

        let target = host.trusted_root.join("target");
        let link = host.trusted_root.join("link");
        tokio::fs::create_dir(&target).await.unwrap();
        tokio::fs::symlink(&target, &link).await.unwrap();
        for place in [link.clone(), link.join("archive")] {
            let refused = refusal(&host, &place).await;
            assert!(refused.contains("symbolic link"), "{refused}");
        }
        assert!(!tokio::fs::try_exists(target.join("archive")).await.unwrap());
    }

    /// Most mount points lie below directories of the system, which belong to
    /// root whoever the agent runs as.
    #[tokio::test]
    async fn a_directory_of_root_is_trusted_on_the_way() {
        check_owned(Path::new("/usr")).await.unwrap();
    }

    #[tokio::test]
    async fn a_file_in_the_way_leaves_nothing_behind() {
        let (_dir, host) = host().await;
        let too_long = host
            .trusted_root
            .join("new")
            .join("x".repeat(300))
            .join("archive");
        let refused = refusal(&host, &too_long).await;
        assert!(
            refused.starts_with("could not prepare the mount point"),
            "{refused}"
        );
        assert!(
            !tokio::fs::try_exists(host.trusted_root.join("new"))
                .await
                .unwrap()
        );

        let file = host.trusted_root.join("file");
        tokio::fs::write(&file, b"").await.unwrap();
        let refused = refusal(&host, &file).await;
        assert!(refused.contains("not a directory"), "{refused}");
    }

    #[tokio::test]
    async fn the_hosts_restore_policy_covers_mounts() {
        let (_dir, host) = host().await;
        let staging = RestoreRules::Staging(PathBuf::from("/srv/restore"));
        let place = host.trusted_root.join("archive");

        let off = host
            .prepare(&request(Some("a"), None), &RestoreRules::Off)
            .await;
        assert!(matches!(off, Err(PointError::RestoreOff)));
        let elsewhere = host
            .prepare(&request(Some("a"), Some(&place)), &staging)
            .await;
        assert!(matches!(elsewhere, Err(PointError::DefaultOnly)));
    }
}
