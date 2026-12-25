// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Stops a `borg create` that has stopped making progress.
//!
//! borg can block for good without failing: reading a FIFO nobody writes to,
//! or a file on a hung network mount. A run like that holds the repository
//! lock until someone cancels it. The watchdog reads the `--log-json` lines
//! borg writes to stderr while it works (`--progress` makes it report every
//! file it reads), and when none of them shows progress for the configured
//! time it gives up on borg. Dropping borg stops it as a cancel does: SIGTERM,
//! which makes borg release its lock, then SIGKILL and `borg break-lock` if it
//! does not exit.

use std::{path::PathBuf, time::Duration};

use serde::Deserialize;
use tokio::sync::mpsc;

use crate::database::RunningDumps;

/// Why the watchdog stopped borg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stalled {
    /// How long borg went without progress.
    pub limit: Duration,
    /// The file borg had open and was reading when it was stopped, when the
    /// host can tell (Linux, from `/proc`).
    pub reading: Option<PathBuf>,
    /// The last file borg reported progress on, as it named it.
    pub last_reported: Option<String>,
}

impl std::fmt::Display for Stalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stuck_on = match (&self.reading, &self.last_reported) {
            (Some(reading), _) => format!("it was stuck reading {}", reading.display()),
            (None, Some(last)) => format!(
                "the last file it reported was /{}, and it was stuck on that one or the one after \
                 it",
                last.trim_start_matches('/')
            ),
            (None, None) => "it had not reported any file yet".to_owned(),
        };
        write!(
            f,
            "borg create made no progress for {} seconds and was stopped; {stuck_on}. A FIFO, a \
             device or a hung network mount in the backup sources blocks borg like this: exclude \
             it, or raise the stall limit on the System page if the run was only slow",
            self.limit.as_secs()
        )
    }
}

/// The fields of a `--log-json` line the watchdog reads.
#[derive(Debug, Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: RecordType,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    original_size: Option<u64>,
    #[serde(default)]
    nfiles: Option<u64>,
    #[serde(default)]
    finished: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordType {
    ArchiveProgress,
    #[serde(other)]
    Other,
}

/// The fields of a progress record that change as borg moves on.
#[derive(Debug, PartialEq, Eq)]
struct Position {
    path: Option<String>,
    original_size: Option<u64>,
    nfiles: Option<u64>,
    finished: Option<bool>,
}

/// What borg last reported, to tell a line that shows progress from one
/// repeating where it already was.
#[derive(Debug, Default)]
pub struct Progress {
    state: Option<Position>,
    last_path: Option<String>,
}

impl Progress {
    /// Takes in one stderr line; `true` when it shows borg moved on.
    pub fn observe(&mut self, line: &str) -> bool {
        let Ok(record) = serde_json::from_str::<Record>(line) else {
            // Anything but a progress record is borg doing something.
            return true;
        };
        match record.kind {
            RecordType::Other => true,
            RecordType::ArchiveProgress => {
                if let Some(path) = record.path.as_ref().filter(|path| !path.is_empty()) {
                    self.last_path = Some(path.clone());
                }
                let state = Some(Position {
                    path: record.path,
                    original_size: record.original_size,
                    nfiles: record.nfiles,
                    finished: record.finished,
                });
                let moved = state != self.state;
                self.state = state;
                moved
            }
        }
    }

    /// The last file borg reported progress on.
    #[must_use]
    pub fn last_path(&self) -> Option<&str> {
        self.last_path.as_deref()
    }
}

/// How long borg may go without progress, and what pauses that limit.
#[derive(Debug, Clone)]
pub struct StallLimit {
    /// How long borg may go without progress.
    pub after: Duration,
    /// The database dumps borg reads. While one runs, borg is not timed: the
    /// dump has a limit of its own, and a failure of it names the dump.
    pub dumps: Option<RunningDumps>,
}

impl From<Duration> for StallLimit {
    fn from(after: Duration) -> Self {
        Self { after, dumps: None }
    }
}

/// Watches the stderr lines borg sends on `lines`, passing each on to
/// `forward` (dropping it if that is full, as borg's own log channel does).
/// Returns once `limit` passes without progress; never returns while borg
/// keeps making progress or reads a running dump, nor after it closed its
/// stderr.
pub async fn watch(
    lines: &mut mpsc::Receiver<String>,
    forward: Option<&mpsc::Sender<String>>,
    limit: impl Into<StallLimit>,
    pid: Option<u32>,
) -> Stalled {
    let StallLimit {
        after: limit,
        mut dumps,
    } = limit.into();
    let mut progress = Progress::default();
    let mut deadline = deadline_after(limit);
    loop {
        let dumping = dumps.as_ref().is_some_and(|dumps| *dumps.borrow() > 0);
        let received = tokio::select! {
            biased;
            () = dumps_changed(dumps.as_mut()) => {
                // borg's own time starts anew once the dump is over.
                deadline = deadline_after(limit);
                continue;
            }
            line = lines.recv() => Some(line),
            () = reached(deadline.filter(|_| !dumping)) => None,
        };
        match received {
            Some(Some(line)) => {
                if progress.observe(&line) {
                    deadline = deadline_after(limit);
                }
                if let Some(forward) = forward {
                    forward.try_send(line).ok();
                }
            }
            // borg is exiting: whatever it does now, it does without the
            // watchdog.
            Some(None) => std::future::pending::<()>().await,
            None => {
                let reading = match pid {
                    Some(pid) => open_source_file(pid).await,
                    None => None,
                };
                return Stalled {
                    limit,
                    reading,
                    last_reported: progress.last_path().map(str::to_owned),
                };
            }
        }
    }
}

/// Waits until a dump starts or ends; for good when there are none to come.
async fn dumps_changed(dumps: Option<&mut RunningDumps>) {
    if let Some(dumps) = dumps
        && dumps.changed().await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

/// Waits for `deadline`; for good without one.
async fn reached(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// When `limit` from now passes; `None` when that is too far ahead for the
/// clock to hold, which leaves borg unwatched.
fn deadline_after(limit: Duration) -> Option<tokio::time::Instant> {
    tokio::time::Instant::now().checked_add(limit)
}

/// The FIFO or device `pid`, or a process it started, has open below the
/// backup sources, on Linux: what borg blocks on reading when a writer holds
/// a FIFO open but never writes. borg's own descriptors (`/dev/null` and the
/// like) are under `/dev`, which a run reading special files excludes. A
/// FIFO without a writer blocks borg in opening it, before it has a
/// descriptor, so then only the last reported file names the place. borg's
/// bundled build runs Python in a child of the process started.
#[cfg(target_os = "linux")]
async fn open_source_file(pid: u32) -> Option<PathBuf> {
    for process in process_tree(pid).await {
        for path in open_files(process).await {
            if !path.starts_with("/dev") && is_special(&path).await {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn open_source_file(pid: u32) -> std::future::Ready<Option<PathBuf>> {
    let _ = pid;
    std::future::ready(None)
}

/// `pid` and every process below it.
#[cfg(target_os = "linux")]
pub(crate) async fn process_tree(pid: u32) -> Vec<u32> {
    let mut tree = Vec::new();
    let mut pending = vec![pid];
    while let Some(current) = pending.pop() {
        tree.push(current);
        pending.extend(children(current).await);
    }
    tree
}

/// The processes `pid`'s threads started.
#[cfg(target_os = "linux")]
async fn children(pid: u32) -> Vec<u32> {
    let mut children = Vec::new();
    let Ok(mut tasks) = tokio::fs::read_dir(format!("/proc/{pid}/task")).await else {
        return children;
    };
    while let Ok(Some(task)) = tasks.next_entry().await {
        // A thread that ended since the listing has no children left.
        let listed = tokio::fs::read_to_string(task.path().join("children"))
            .await
            .unwrap_or_default();
        children.extend(
            listed
                .split_whitespace()
                .filter_map(|child| child.parse::<u32>().ok()),
        );
    }
    children
}

/// What `pid`'s file descriptors point at, in descriptor order. Pipes,
/// sockets and other descriptors without a path are left out.
#[cfg(target_os = "linux")]
pub(crate) async fn open_files(pid: u32) -> Vec<PathBuf> {
    let Ok(mut entries) = tokio::fs::read_dir(format!("/proc/{pid}/fd")).await else {
        return Vec::new();
    };
    let mut fds: Vec<(u64, PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let fd = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok());
        if let (Some(fd), Ok(target)) = (fd, tokio::fs::read_link(entry.path()).await)
            && target.is_absolute()
        {
            fds.push((fd, target));
        }
    }
    fds.sort_by_key(|(fd, _)| *fd);
    fds.into_iter().map(|(_, path)| path).collect()
}

#[cfg(target_os = "linux")]
async fn is_special(path: &std::path::Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| super::special_files::is_read_as_file(meta.file_type()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::process::Stdio;

    use tokio::io::AsyncReadExt;

    use super::*;

    /// A process that has already exited has nothing to name.
    #[tokio::test]
    async fn a_process_that_is_gone_names_no_file() {
        let mut child = tokio::process::Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        child.wait().await.unwrap();

        assert_eq!(open_source_file(pid).await, None);
    }

    /// A process with nothing but `/dev/null` and a pipe open holds no FIFO
    /// or device of the backup sources.
    #[tokio::test]
    async fn a_process_without_a_special_file_open_names_none() {
        // A process still starting has its libraries open for a moment, so this
        // one says when it is up, and then stops itself.
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "echo ready; kill -STOP $$"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let mut ready = [0; 6];
        let stdout = child.stdout.as_mut().unwrap();
        stdout.read_exact(&mut ready).await.unwrap();

        assert_eq!(
            open_files(pid).await,
            [PathBuf::from("/dev/null"), PathBuf::from("/dev/null")],
            "stdin and stderr; stdout is a pipe"
        );
        assert_eq!(open_source_file(pid).await, None);
        child.kill().await.unwrap();
    }
}
