// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A borg 1.x repository's files on its host, over SFTP with the server's
//! maintenance key. SFTP rather than a shell, because hosted storage often
//! offers nothing else.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Error, ErrorKind},
    time::Duration,
};

use russh::client::Handle;
use russh_sftp::client::SftpSession;

use super::segments::{COMMIT_SEGMENT_LEN, SegmentReader};
use crate::{
    AppState,
    api::append_only::ssh_port,
    db,
    error::ApiError,
    ssh::{KeyRole, SshClientHandler, SshError, connect_as, open_sftp, write_and_close},
};

/// How long logging in to the host may take.
const CONNECT_TIMEOUT: Duration = Duration::from_mins(1);

/// How often a repository locked by borg is looked at again.
const LOCK_POLL: Duration = Duration::from_secs(1);

/// borg's log of the transactions written over append-only connections.
const TRANSACTIONS: &str = "transactions";

const LOCK_DIR: &str = "lock.exclusive";

/// Named the way borg names the holder of a lock (host, process and thread),
/// so that borg elsewhere respects it, and never takes it for a stale one of
/// its own.
const LOCK_FILE: &str = "lock.exclusive/assimilate-undo@server.1-1";

/// borg's files besides the segments, each numbered with the transaction it
/// belongs to. borg builds missing ones anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::EnumString)]
#[strum(serialize_all = "lowercase")]
enum IndexFile {
    Index,
    Hints,
    Integrity,
}

impl IndexFile {
    /// The transaction the index file `name` belongs to; `None` for any
    /// other file.
    fn transaction(name: &str) -> Option<u64> {
        let (kind, number) = name.split_once('.')?;
        kind.parse::<Self>().ok()?;
        number.parse().ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SegmentFile {
    /// The directory under `data` it is in.
    dir: u64,
    len: u64,
}

/// The segments and transactions of a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    segments: BTreeMap<u64, SegmentFile>,
    /// The transactions written over append-only connections.
    logged: BTreeSet<u64>,
}

impl Layout {
    /// The complete transactions, newest first.
    pub fn transactions(&self) -> impl Iterator<Item = u64> {
        self.segments
            .iter()
            .rev()
            .filter(|(_, file)| file.len == COMMIT_SEGMENT_LEN)
            .map(|(number, _)| *number)
    }

    /// The latest complete transaction.
    #[must_use]
    pub fn last_transaction(&self) -> Option<u64> {
        self.transactions().next()
    }

    /// Whether the transaction was written over an append-only connection.
    #[must_use]
    pub fn is_append_only(&self, transaction: u64) -> bool {
        self.logged.contains(&transaction)
    }

    /// Whether segments were written after `transaction`.
    #[must_use]
    pub fn has_segments_after(&self, transaction: u64) -> bool {
        self.segments
            .last_key_value()
            .is_some_and(|(number, _)| *number > transaction)
    }

    /// The segments with data up to `transaction`, newest first.
    pub fn data_up_to(&self, transaction: u64) -> impl Iterator<Item = u64> {
        self.segments
            .range(..=transaction)
            .rev()
            .filter(|(_, file)| file.len != COMMIT_SEGMENT_LEN)
            .map(|(number, _)| *number)
    }

    /// The segments with data that append-only connections wrote after the
    /// transaction `after`, oldest first, each with the transaction it is
    /// part of.
    #[must_use]
    pub fn append_only_data(&self, after: u64) -> Vec<(u64, u64)> {
        let ends: BTreeSet<u64> = self.transactions().chain(self.logged.clone()).collect();
        self.segments
            .iter()
            .filter(|(number, file)| **number > after && file.len != COMMIT_SEGMENT_LEN)
            .filter_map(|(number, _)| Some((*number, *ends.range(number..).next()?)))
            .filter(|(_, transaction)| self.is_append_only(*transaction))
            .collect()
    }

    fn path(&self, segment: u64) -> Option<String> {
        self.segments
            .get(&segment)
            .map(|file| format!("data/{}/{segment}", file.dir))
    }
}

/// The transactions in borg's log. A number that comes after a larger one
/// means the repository was rolled back by hand in between, and what the log
/// says of the numbers from there on is out of date.
fn logged_transactions(log: &str) -> BTreeSet<u64> {
    log.lines()
        .filter_map(logged_transaction)
        .fold(BTreeSet::new(), |mut logged, transaction| {
            logged.split_off(&transaction);
            logged.insert(transaction);
            logged
        })
}

/// The transaction a line of borg's log is about.
fn logged_transaction(line: &str) -> Option<u64> {
    let (number, _) = line.strip_prefix("transaction ")?.split_once(',')?;
    number.trim().parse().ok()
}

/// The path of a repository for SFTP. borg takes every path as an absolute
/// one, except that `/./` and `/~/` at its start mean the login's home
/// directory, which is where SFTP starts for a relative path.
fn sftp_path(repo_path: &str) -> String {
    let absolute = format!("/{}", repo_path.trim_matches('/'));
    absolute
        .strip_prefix("/./")
        .or_else(|| absolute.strip_prefix("/~/"))
        .unwrap_or(&absolute)
        .to_owned()
}

/// A repository's files on its host.
pub struct Store {
    sftp: SftpSession,
    root: String,
    /// Dropping it would close the connection.
    _session: Option<Handle<SshClientHandler>>,
}

impl Store {
    /// Logs in to the repository's host with the maintenance key.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository is not known or its host cannot be
    /// reached over SFTP.
    pub async fn connect(state: &AppState, repo_id: i64) -> Result<Self, ApiError> {
        let repo = db::get_repo_by_id(&state.pool, repo_id).await?;
        let host = db::repo_hosts::get_repo_host(&state.pool, repo.repo_host_id).await?;
        let port = ssh_port(host.ssh_port)?;
        let (session, sftp) = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let session = connect_as(
                KeyRole::Maintenance,
                &host.ssh_host,
                &repo.ssh_user,
                port,
                host.ssh_host_key,
            )
            .await?;
            let sftp = open_sftp(&session).await?;
            Ok((session, sftp))
        })
        .await
        .unwrap_or(Err(SshError::Io(ErrorKind::TimedOut.into())))
        .map_err(|e| {
            ApiError::BadGateway(format!(
                "cannot reach the repository's files over SFTP: {e}"
            ))
        })?;
        Ok(Self {
            sftp,
            root: sftp_path(&repo.repo_path),
            _session: Some(session),
        })
    }

    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.root)
    }

    async fn read_dir(&self, path: &str) -> std::io::Result<Vec<Listed>> {
        let entries = self
            .sftp
            .read_dir(self.at(path))
            .await
            .map_err(failed("read the directory", path))?;
        Ok(entries
            .map(|entry| Listed {
                name: entry.file_name().clone(),
                is_dir: entry.file_type().is_dir(),
                len: entry.metadata().len(),
            })
            .collect())
    }

    /// Reads a text file of the repository, or `None` if it has none of that
    /// name.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read.
    pub async fn read_text(&self, path: &str) -> std::io::Result<Option<String>> {
        let full = self.at(path);
        if !self
            .sftp
            .try_exists(full.clone())
            .await
            .map_err(failed("look for", path))?
        {
            return Ok(None);
        }
        let bytes = self.sftp.read(full).await.map_err(failed("read", path))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn write_text(&self, path: &str, text: &str) -> std::io::Result<()> {
        let file = self
            .sftp
            .create(self.at(path))
            .await
            .map_err(failed("create", path))?;
        write_and_close(file, text.as_bytes())
            .await
            .map_err(|e| Error::other(format!("cannot write {path}: {e}")))
    }

    /// Finds the repository's segments and transactions.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository's directories cannot be read.
    pub async fn layout(&self) -> std::io::Result<Layout> {
        let mut segments = BTreeMap::new();
        for dir in self.read_dir("data").await? {
            let Ok(number) = dir.name.parse::<u64>() else {
                continue;
            };
            let files = self.read_dir(&format!("data/{number}")).await?;
            segments.extend(files.iter().filter_map(|file| {
                let segment = file.name.parse().ok()?;
                Some((
                    segment,
                    SegmentFile {
                        dir: number,
                        len: file.len,
                    },
                ))
            }));
        }
        let log = self.read_text(TRANSACTIONS).await?.unwrap_or_default();
        Ok(Layout {
            segments,
            logged: logged_transactions(&log),
        })
    }

    /// Opens a segment of `layout`.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no such segment or it cannot be read.
    pub async fn segment(
        &self,
        layout: &Layout,
        segment: u64,
    ) -> std::io::Result<SegmentReader<russh_sftp::client::fs::File>> {
        let path = layout
            .path(segment)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("no segment {segment}")))?;
        let len = layout.segments.get(&segment).map_or(0, |file| file.len);
        let file = self
            .sftp
            .open(self.at(&path))
            .await
            .map_err(failed("open", &path))?;
        SegmentReader::open(file, len).await
    }

    /// Takes borg's exclusive lock on the repository, waiting up to `wait`
    /// for whoever holds it. A lock left by an earlier undo is taken over.
    ///
    /// # Errors
    ///
    /// Returns an error of the kind [`ErrorKind::ResourceBusy`] if someone
    /// else keeps the lock, or another one if it cannot be taken.
    pub async fn lock(&self, wait: Duration) -> std::io::Result<()> {
        let give_up = tokio::time::Instant::now()
            .checked_add(wait)
            .unwrap_or_else(tokio::time::Instant::now);
        loop {
            if self.try_lock().await? {
                return Ok(());
            }
            if tokio::time::Instant::now() >= give_up {
                return Err(Error::new(
                    ErrorKind::ResourceBusy,
                    "borg is using the repository",
                ));
            }
            tokio::time::sleep(LOCK_POLL).await;
        }
    }

    async fn try_lock(&self) -> std::io::Result<bool> {
        let created = self.sftp.create_dir(self.at(LOCK_DIR)).await;
        if self
            .lock_is_held_by_others()
            .await
            .map_err(|e| created.err().map_or(e, |e| failed("create", LOCK_DIR)(e)))?
        {
            return Ok(false);
        }
        self.write_text(LOCK_FILE, "").await?;
        // borg may have taken the lock at the same moment, and a borg that
        // only reads holds the lock's roster instead.
        if self.lock_is_held_by_others().await? || self.has_readers().await? {
            self.unlock().await?;
            return Ok(false);
        }
        Ok(true)
    }

    async fn lock_is_held_by_others(&self) -> std::io::Result<bool> {
        Ok(self
            .read_dir(LOCK_DIR)
            .await?
            .iter()
            .any(|entry| !LOCK_FILE.ends_with(&entry.name)))
    }

    async fn has_readers(&self) -> std::io::Result<bool> {
        let roster = self.read_text("lock.roster").await?.unwrap_or_default();
        let holders: BTreeMap<String, Vec<serde_json::Value>> =
            serde_json::from_str(&roster).unwrap_or_default();
        Ok(holders.values().any(|holders| !holders.is_empty()))
    }

    /// Releases the lock [`Self::lock`] took.
    ///
    /// # Errors
    ///
    /// Returns an error if the lock cannot be removed.
    pub async fn unlock(&self) -> std::io::Result<()> {
        self.sftp
            .remove_file(self.at(LOCK_FILE))
            .await
            .map_err(failed("remove", LOCK_FILE))?;
        // Not removed when borg waits for the lock right now; it takes an
        // empty one over.
        if let Err(e) = self.sftp.remove_dir(self.at(LOCK_DIR)).await {
            tracing::debug!(error = %e, "borg's lock directory stays");
        }
        Ok(())
    }

    /// Moves everything written after `transaction` into `folder`, next to
    /// the repository's own files. The newest goes first, so the repository
    /// is a complete one at every step. borg's index is moved along, since it
    /// describes the latest transaction only; borg builds a new one.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be moved. What was moved before
    /// stays moved.
    pub async fn set_aside(
        &self,
        layout: &Layout,
        transaction: u64,
        folder: &str,
    ) -> std::io::Result<()> {
        self.create_dir(folder).await?;
        for name in self.index_files(".").await? {
            self.rename(&name, &format!("{folder}/{name}")).await?;
        }
        self.create_dir(&format!("{folder}/data")).await?;
        let newer: Vec<(&u64, &SegmentFile)> = layout
            .segments
            .iter()
            .rev()
            .filter(|(segment, _)| **segment > transaction)
            .collect();
        for dir in newer
            .iter()
            .map(|(_, file)| file.dir)
            .collect::<BTreeSet<_>>()
        {
            self.create_dir(&format!("{folder}/data/{dir}")).await?;
        }
        for (segment, file) in newer {
            let path = format!("data/{}/{segment}", file.dir);
            self.rename(&path, &format!("{folder}/{path}")).await?;
        }
        if let Some(log) = self.read_text(TRANSACTIONS).await? {
            self.rename(TRANSACTIONS, &format!("{folder}/{TRANSACTIONS}"))
                .await?;
            let kept: String = log
                .lines()
                .filter(|line| logged_transaction(line).is_none_or(|t| t <= transaction))
                .flat_map(|line| [line, "\n"])
                .collect();
            self.write_text(TRANSACTIONS, &kept).await?;
        }
        Ok(())
    }

    /// Whether `layout` holds a segment of the same number as one that
    /// [`Self::set_aside`] moved into `folder`: borg gives new backups the
    /// numbers that became free.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder cannot be read.
    pub async fn would_overwrite(&self, layout: &Layout, folder: &str) -> std::io::Result<bool> {
        for dir in self.read_dir(&format!("{folder}/data")).await? {
            let files = self
                .read_dir(&format!("{folder}/data/{}", dir.name))
                .await?;
            if files
                .iter()
                .filter_map(|file| file.name.parse().ok())
                .any(|segment: u64| layout.segments.contains_key(&segment))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Moves what [`Self::set_aside`] moved into `folder` back to where it
    /// was, and removes the folder. Can be repeated if it fails part way.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be moved.
    pub async fn put_back(&self, transaction: u64, folder: &str) -> std::io::Result<()> {
        // borg built these for the repository as it is now.
        for name in self.index_files(".").await? {
            if IndexFile::transaction(&name) == Some(transaction) {
                self.remove_file(&name).await?;
            }
        }
        for dir in self.read_dir(&format!("{folder}/data")).await? {
            let dir = format!("data/{}", dir.name);
            let mut segments: Vec<(Option<u64>, String)> = self
                .read_dir(&format!("{folder}/{dir}"))
                .await?
                .into_iter()
                .map(|file| (file.name.parse().ok(), file.name))
                .collect();
            segments.sort();
            for (_, name) in segments {
                let path = format!("{dir}/{name}");
                self.rename(&format!("{folder}/{path}"), &path).await?;
            }
        }
        for name in self.index_files(folder).await? {
            self.rename(&format!("{folder}/{name}"), &name).await?;
        }
        let log = format!("{folder}/{TRANSACTIONS}");
        if self.read_text(&log).await?.is_some() {
            if self.read_text(TRANSACTIONS).await?.is_some() {
                self.remove_file(TRANSACTIONS).await?;
            }
            self.rename(&log, TRANSACTIONS).await?;
        }
        self.remove_folder(folder).await
    }

    /// Whether `folder` is there.
    ///
    /// # Errors
    ///
    /// Returns an error if the host does not say.
    pub async fn has_folder(&self, folder: &str) -> std::io::Result<bool> {
        self.sftp
            .try_exists(self.at(folder))
            .await
            .map_err(failed("look for", folder))
    }

    /// Removes `folder` and everything in it.
    ///
    /// # Errors
    ///
    /// Returns an error if something cannot be removed.
    pub async fn remove_folder(&self, folder: &str) -> std::io::Result<()> {
        let mut found = vec![folder.to_owned()];
        let mut dirs = Vec::new();
        while let Some(dir) = found.pop() {
            for entry in self.read_dir(&dir).await? {
                let path = format!("{dir}/{}", entry.name);
                if entry.is_dir {
                    found.push(path);
                } else {
                    self.remove_file(&path).await?;
                }
            }
            dirs.push(dir);
        }
        // A directory was found after the one it is in.
        for dir in dirs.iter().rev() {
            self.sftp
                .remove_dir(self.at(dir))
                .await
                .map_err(failed("remove", dir))?;
        }
        Ok(())
    }

    async fn index_files(&self, folder: &str) -> std::io::Result<Vec<String>> {
        Ok(self
            .read_dir(folder)
            .await?
            .into_iter()
            .map(|entry| entry.name)
            .filter(|name| IndexFile::transaction(name).is_some())
            .collect())
    }

    async fn create_dir(&self, path: &str) -> std::io::Result<()> {
        self.sftp
            .create_dir(self.at(path))
            .await
            .map_err(failed("create", path))
    }

    async fn remove_file(&self, path: &str) -> std::io::Result<()> {
        self.sftp
            .remove_file(self.at(path))
            .await
            .map_err(failed("remove", path))
    }

    async fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        self.sftp
            .rename(self.at(from), self.at(to))
            .await
            .map_err(failed("move", from))
    }
}

/// A failure to read or change the repository's files, as an API error.
#[must_use]
pub fn unreachable_files(error: &Error) -> ApiError {
    ApiError::BadGateway(format!(
        "the repository's files could not be read or changed: {error}"
    ))
}

struct Listed {
    name: String,
    is_dir: bool,
    len: u64,
}

fn failed(what: &str, path: &str) -> impl FnOnce(russh_sftp::client::error::Error) -> Error {
    let what = format!("cannot {what} {path}");
    move |e| Error::other(format!("{what}: {e}"))
}

#[cfg(test)]
pub(super) mod tests;
