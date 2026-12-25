// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Reading a repository directory on its host over SFTP.

use std::{collections::BTreeMap, time::Duration};

use russh_sftp::{
    client::{
        SftpSession,
        error::Error as SftpError,
        fs::{File, Metadata, ReadDir},
    },
    protocol::StatusCode,
};
use tokio::task::JoinSet;

use super::{
    CopyError,
    layout::{CONFIG, DATA, FileStamp, Listing, RepoFile},
};
use crate::ssh::{self, SshClientHandler, SshError};

/// How often the SSH connection is kept alive: it is closed after 30 seconds
/// without traffic, and uploading what was read can take longer than that.
const KEEP_ALIVE: Duration = Duration::from_secs(10);

/// Where a repository's directory is and how to log in there.
pub(super) struct SourceHost<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) user: &'a str,
    pub(super) host_key: Option<String>,
    pub(super) repo_path: &'a str,
}

/// A repository's directory, opened over SFTP.
pub(super) struct Source {
    sftp: SftpSession,
    root: String,
    /// Holds the login open; dropping it ends the task and closes both.
    _login: JoinSet<()>,
}

/// The repository path as SFTP takes it. Borg reads `/./x` and `/~/x` as
/// relative to the login's home directory, which is where SFTP starts, and
/// every other path as absolute.
fn sftp_path(repo_path: &str) -> String {
    let path = repo_path.trim_matches('/');
    path.strip_prefix("./")
        .or_else(|| path.strip_prefix("~/"))
        .map_or_else(|| format!("/{path}"), ToOwned::to_owned)
}

fn sftp_failed(what: &str, error: impl std::fmt::Display) -> CopyError {
    CopyError::Ssh(SshError::Sftp(format!("failed to {what}: {error}")))
}

impl Source {
    /// Logs in to the repository host with the key the server uses there and
    /// opens SFTP.
    pub(super) async fn open(host: SourceHost<'_>) -> Result<Self, CopyError> {
        let session = ssh::connect_with_key(host.host, host.user, host.port, host.host_key).await?;
        let sftp = ssh::open_sftp(&session)
            .await
            .map_err(CopyError::NoFileAccess)?;
        let mut login = JoinSet::new();
        login.spawn(keep_alive(session));
        Ok(Self {
            sftp,
            root: sftp_path(host.repo_path),
            _login: login,
        })
    }

    fn path(&self, file: &str) -> String {
        format!("{}/{file}", self.root.trim_end_matches('/'))
    }

    /// The repository's files as they are now.
    pub(super) async fn list(&self) -> Result<Listing, CopyError> {
        let mut files = BTreeMap::new();
        let mut locked = false;
        for entry in self.read_dir(&self.root).await? {
            let name = entry.file_name();
            locked |= name.parse::<Lock>().is_ok();
            insert(&mut files, &name, &entry.metadata())?;
        }
        let data = self.path(DATA);
        for dir in self.read_dir(&data).await? {
            let dir = dir.file_name();
            if dir.parse::<u64>().is_err() {
                continue;
            }
            for segment in self.read_dir(&format!("{data}/{dir}")).await? {
                let path = format!("{DATA}/{dir}/{}", segment.file_name());
                insert(&mut files, &path, &segment.metadata())?;
            }
        }
        Ok(Listing { files, locked })
    }

    async fn read_dir(&self, path: &str) -> Result<ReadDir, CopyError> {
        self.sftp.read_dir(path).await.map_err(|e| match e {
            SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile => {
                CopyError::NotARepository(format!("{path} does not exist"))
            }
            e => sftp_failed(&format!("list {path}"), e),
        })
    }

    /// The text of borg's `config`.
    pub(super) async fn config(&self) -> Result<String, CopyError> {
        let path = self.path(CONFIG);
        self.sftp
            .read(path.as_str())
            .await
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|e| sftp_failed(&format!("read {path}"), e))
    }

    pub(super) async fn read(&self, file: RepoFile) -> Result<File, CopyError> {
        self.sftp
            .open(self.path(&file.to_string()))
            .await
            .map_err(|e| sftp_failed(&format!("open {file}"), e))
    }
}

/// Keeps the connection from going idle until it breaks.
async fn keep_alive(session: russh::client::Handle<SshClientHandler>) {
    let mut interval = tokio::time::interval(KEEP_ALIVE);
    while session.send_keepalive(true).await.is_ok() {
        interval.tick().await;
    }
}

/// Borg's lock on the repository, as it shows in a listing.
#[derive(strum_macros::EnumString)]
enum Lock {
    /// Held while borg writes. Readers only show in `lock.roster`.
    #[strum(serialize = "lock.exclusive")]
    Exclusive,
}

/// Adds a listed file if it belongs to the repository.
fn insert(
    files: &mut BTreeMap<RepoFile, FileStamp>,
    path: &str,
    metadata: &Metadata,
) -> Result<(), CopyError> {
    let Ok(file) = path.parse::<RepoFile>() else {
        return Ok(());
    };
    let (Some(size), Some(mtime)) = (metadata.size, metadata.mtime) else {
        return Err(sftp_failed(
            &format!("list {path}"),
            "the host reports no size or modification time",
        ));
    };
    files.insert(file, FileStamp { size, mtime });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::append_only_tests::{Fixture, HostOptions};

    #[test]
    fn repository_paths_are_read_the_way_borg_reads_them() {
        for (path, sftp) in [
            ("/srv/borg/web", "/srv/borg/web"),
            ("/srv/borg/web/", "/srv/borg/web"),
            ("./backups/web", "backups/web"),
            ("/./backups/web", "backups/web"),
            ("/~/web", "web"),
            ("srv/borg", "/srv/borg"),
            ("/", "/"),
        ] {
            assert_eq!(sftp_path(path), sftp, "{path}");
        }
    }

    #[test]
    fn a_file_without_size_or_time_is_an_error_not_a_guess() {
        let metadata = Metadata {
            mtime: None,
            ..<_>::default()
        };
        let mut files = BTreeMap::new();
        let error = insert(&mut files, "config", &metadata).unwrap_err();
        assert!(error.to_string().contains("no size"), "{error}");
        insert(&mut files, "lost+found", &metadata).unwrap();
        assert!(files.is_empty());
    }

    #[tokio::test]
    async fn keeping_a_login_alive_ends_with_the_connection() {
        let host = Fixture::start(HostOptions::default()).await;
        let session = host
            .scoped(ssh::connect_with_key("127.0.0.1", "borg", host.port, None))
            .await
            .unwrap();
        session
            .disconnect(russh::Disconnect::ByApplication, "", "")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(25), keep_alive(session))
            .await
            .unwrap();
    }
}
