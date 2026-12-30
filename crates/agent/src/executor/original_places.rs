// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a restore to the original paths writes on Windows.
//!
//! Everywhere else the archived paths form one tree, and borg restores them
//! by running in `/`. borg for Windows archives `C:\Users\me` as
//! `C/Users/me`, so there borg runs once for each drive, in its root, and
//! leaves the drive letter out of the paths it writes. An archived path
//! without a drive letter is a file of a network share or of another system.
//! Both look the same, so nothing is restored rather than guessing.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;
use shared::{borg::CommandLine, restore::RestoreDestination};
use tokio::io::{AsyncBufReadExt as _, BufReader};

use crate::{
    borg::{Borg, StreamingBorg},
    database::read_tail,
    host_policy::RestoreRules,
};

/// One `borg extract` of a restore.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Extract {
    /// The directory borg runs in.
    pub(super) dir: PathBuf,
    /// The archived paths it restores; none for the whole archive.
    pub(super) paths: Vec<String>,
    /// The drive whose root `dir` is. The first folder of every archived path
    /// is then its letter, and is not written.
    pub(super) drive: Option<char>,
}

/// The drives of a host whose original paths have drive letters.
pub(super) struct Drives {
    /// The root folder of a drive.
    root: Box<dyn Fn(char) -> String + Send + Sync>,
}

/// The root folder of a drive to Windows.
fn windows_root(letter: char) -> String {
    format!("{letter}:\\")
}

impl Drives {
    /// `None` on a host without drive letters.
    pub(super) fn of_this_host() -> Option<Self> {
        cfg!(windows).then(|| Self::rooted_at(windows_root))
    }

    fn rooted_at(root: impl Fn(char) -> String + Send + Sync + 'static) -> Self {
        Self {
            root: Box::new(root),
        }
    }

    /// The borg runs that put `paths` of `archive_name`, or all of it if
    /// there are none, back where they came from. An error says why nothing
    /// may be restored: every drive is checked before borg writes to any.
    pub(super) async fn extracts(
        &self,
        rules: &RestoreRules,
        archive_name: &str,
        paths: Vec<String>,
        borg: &Borg,
        env: &[(String, String)],
    ) -> Result<Vec<Extract>, String> {
        let paths = if paths.is_empty() {
            top_folders(archive_name, borg, env).await?
        } else {
            paths
        };
        let mut extracts = Vec::new();
        for (letter, paths) in by_drive(paths)? {
            let root = RestoreDestination::try_from((self.root)(letter).as_str());
            let root = root.map_err(|e| e.to_string())?;
            let gone = |e: String| {
                format!("nothing was restored: drive {letter}: is not available on this host: {e}")
            };
            let dir = rules
                .prepare(&root)
                .await
                .map_err(|e| gone(e.to_string()))?;
            // To Rust, the root of a drive never has to be created, so the
            // above also succeeds for a drive that does not exist.
            let found = tokio::fs::metadata(&dir).await;
            found.map_err(|e| gone(e.to_string()))?;
            extracts.push(Extract {
                dir,
                paths,
                drive: Some(letter),
            });
        }
        Ok(extracts)
    }
}

/// `paths` by the drive each was backed up from.
fn by_drive(paths: Vec<String>) -> Result<BTreeMap<char, Vec<String>>, String> {
    let mut drives: BTreeMap<char, Vec<String>> = BTreeMap::new();
    for path in paths {
        let letter = drive_of(&path).ok_or_else(|| no_drive(&path))?;
        drives.entry(letter).or_default().push(path);
    }
    Ok(drives)
}

/// The upper-cased letter of the drive the archived `path` was backed up
/// from, or `None` if it does not start with one or could lead off it. borg
/// takes either kind of slash.
fn drive_of(path: &str) -> Option<char> {
    let path = path.replace('\\', "/");
    let mut folders = Path::new(&path).components();
    let Some(Component::Normal(first)) = folders.next() else {
        return None;
    };
    let mut letters = first.to_str()?.chars();
    let letter = letters.next().filter(char::is_ascii_alphabetic)?;
    let stays = letters.next().is_none() && !folders.any(|folder| folder == Component::ParentDir);
    stays.then(|| letter.to_ascii_uppercase())
}

fn no_drive(path: &str) -> String {
    format!(
        "nothing was restored: {path:?} has no drive letter in the archive, so it is from a \
         network share or another system and its original place on this host is unknown; restore \
         it into a folder, and only paths below a drive letter to their original paths"
    )
}

/// The one field [`top_folders`] reads of an item `borg list` names.
#[derive(Deserialize)]
struct ListedItem {
    path: String,
}

/// The first folder of everything in the archive, each once. All of them are
/// drive letters; in both cases if the sources of the backup were written so.
async fn top_folders(
    archive_name: &str,
    borg: &Borg,
    env: &[(String, String)],
) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("failed to list the archive: {e}");
    let line = CommandLine::of(env).map_err(failed)?;
    let archive = line.archive("", archive_name);
    let args = line.args([
        "list",
        "--log-json",
        "--json-lines",
        "--format",
        "{path}",
        &archive,
    ]);
    let StreamingBorg {
        mut child,
        stdout,
        stderr,
    } = borg.spawn(&args, env).map_err(failed)?;
    // An archive can hold millions of files, so the list is never kept.
    let reading = async move {
        let mut lines = BufReader::new(stdout).lines();
        let mut folders = BTreeSet::new();
        while let Some(line) = lines.next_line().await.map_err(failed)? {
            let item: Result<ListedItem, _> = serde_json::from_str(&line);
            let ListedItem { path } = item.map_err(|e| failed(e.into()))?;
            drive_of(&path).ok_or_else(|| no_drive(&path))?;
            folders.extend(path.split('/').next().map(str::to_owned));
        }
        Ok::<Vec<String>, String>(folders.into_iter().collect())
    };
    // The first refused path ends this at once, and dropping the child stops
    // borg, which may have hours of listing left.
    let said = async { Ok(read_tail(stderr).await) };
    let (folders, said) = tokio::try_join!(reading, said)?;
    match child.wait().await.map_err(failed)?.code() {
        Some(0 | 1) => Ok(folders),
        code => {
            let code = code.unwrap_or(-1);
            Err(format!("borg list failed (exit {code}): {}", said.trim()))
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
#[cfg(windows)]
mod windows_tests;
