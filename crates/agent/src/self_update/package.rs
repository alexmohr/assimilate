// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Installing the Windows package: the agent, its `borg.exe` and their
//! license texts, in one zip whose signature has been checked.
//!
//! The Windows service runs as `LocalSystem`, so it has no updater to hand a
//! build to and replaces itself. Windows lets a running program be renamed
//! but not overwritten: each part of the installation is moved aside to
//! [`PREVIOUS_DIR`] and the new one moved into its place, the agent last.
//! When a step fails, the parts already replaced are put back.

use std::{
    collections::BTreeSet,
    future::Future,
    io::{Cursor, ErrorKind, Read as _},
    path::{Component, Path, PathBuf},
    time::Duration,
};

/// The folder everything in the package is in.
const PACKAGE_ROOT: &str = "assimilate-agent";
/// The agent, in the installation's folder and in the package's.
const AGENT_EXE: &str = "assimilate-agent.exe";
/// The borg the agent looks for next to itself.
const BORG_EXE: &str = "borg/borg.exe";
/// Where the new parts are written before they are moved into place, on the
/// same volume.
const STAGED_DIR: &str = "update.new";
/// Where the parts of the installation before this one stay.
const PREVIOUS_DIR: &str = "update.previous";

/// The most a package may unpack to.
const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;

/// How often a move is tried while something else has the file open, such as
/// a virus scanner looking at what was just written, and how long apart.
const MOVE_ATTEMPTS: u32 = 10;
const MOVE_RETRY_DELAY: Duration = Duration::from_millis(500);

/// Why a package was not installed.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("the package is not a readable zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("the package holds {0}, which is outside its folder")]
    Outside(String),
    #[error("the package has no {0}")]
    Missing(&'static str),
    #[error("the package unpacks to more than {0} bytes")]
    TooLarge(u64),
    #[error("reading the package was interrupted")]
    Interrupted,
    #[error("{} has no {AGENT_EXE} to replace; install the agent from its package", .0.display())]
    NotInstalled(PathBuf),
    #[error("{what}: {source}")]
    Io {
        what: String,
        source: std::io::Error,
    },
}

fn io(what: String) -> impl FnOnce(std::io::Error) -> PackageError {
    move |source| PackageError::Io { what, source }
}

/// A file of the package, by its path below the package's folder.
type PackagedFile = (PathBuf, Vec<u8>);

/// Installs the checked `package` over the agent in `dir`, which runs on from
/// its old program until it is restarted.
///
/// # Errors
///
/// Fails, leaving the installation as it was, if the package cannot be read
/// or a part of the installation cannot be replaced: borg's, while a borg runs.
pub async fn install(dir: &Path, package: Vec<u8>) -> Result<(), PackageError> {
    if !exists(&dir.join(AGENT_EXE)).await? {
        return Err(PackageError::NotInstalled(dir.to_owned()));
    }
    let files = tokio::task::spawn_blocking(move || read(&package, MAX_UNPACKED_BYTES))
        .await
        .map_err(|_| PackageError::Interrupted)??;
    let (staged, previous) = (dir.join(STAGED_DIR), dir.join(PREVIOUS_DIR));
    remove_dir(&staged).await?;
    remove_dir(&previous).await?;
    create_dir(&previous).await?;
    let installed = match write(&staged, &files).await {
        Ok(()) => replace_all(dir, &parts(&files)).await,
        Err(e) => Err(e),
    };
    // The installation is settled either way; what is left over is removed by
    // the next update.
    remove_dir(&staged)
        .await
        .unwrap_or_else(|e| tracing::warn!("{e}"));
    installed
}

/// The files in `package`, which may unpack to at most `limit` bytes.
fn read(package: &[u8], limit: u64) -> Result<Vec<PackagedFile>, PackageError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(package))?;
    let mut files = Vec::with_capacity(archive.len());
    let mut left = limit;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let path = below_root(&entry.name()?)?;
        let mut bytes = Vec::new();
        // One byte more than may be left tells a file that does not fit.
        let read = entry
            .by_ref()
            .take(left.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(io(format!("reading {} in the package", path.display())))?;
        left = u64::try_from(read)
            .ok()
            .and_then(|read| left.checked_sub(read))
            .ok_or(PackageError::TooLarge(limit))?;
        files.push((path, bytes));
    }
    [AGENT_EXE, BORG_EXE]
        .into_iter()
        .find(|name| !files.iter().any(|(path, _)| path == Path::new(name)))
        .map_or(Ok(files), |name| Err(PackageError::Missing(name)))
}

/// The entry `name` below the package's folder. Every name in it has to be a
/// plain one, and none may be a folder the update itself uses.
fn below_root(name: &str) -> Result<PathBuf, PackageError> {
    let outside = || PackageError::Outside(name.to_owned());
    let path = Path::new(name)
        .strip_prefix(PACKAGE_ROOT)
        .map_err(|_| outside())?;
    let plain = !name.contains(['\\', ':'])
        && path.components().next().is_some()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        && !path.starts_with(STAGED_DIR)
        && !path.starts_with(PREVIOUS_DIR);
    plain.then(|| path.to_owned()).ok_or_else(outside)
}

/// What the package puts next to each other in the installation's folder: the
/// agent last, so that a borg in use stops the update before it is touched.
fn parts(files: &[PackagedFile]) -> Vec<PathBuf> {
    let agent = Path::new(AGENT_EXE);
    files
        .iter()
        .filter_map(|(path, _)| path.components().next())
        .map(|first| PathBuf::from(first.as_os_str()))
        .filter(|part| part != agent)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .chain(std::iter::once(agent.to_owned()))
        .collect()
}

/// Writes the package's files below `staged`, each flushed to disk.
async fn write(staged: &Path, files: &[PackagedFile]) -> Result<(), PackageError> {
    use tokio::io::AsyncWriteExt as _;

    for (path, bytes) in files {
        let path = staged.join(path);
        create_dir(path.parent().unwrap_or(staged)).await?;
        let what = || io(format!("writing {}", path.display()));
        let mut file = tokio::fs::File::create(&path).await.map_err(what())?;
        file.write_all(bytes).await.map_err(what())?;
        file.sync_all().await.map_err(what())?;
    }
    Ok(())
}

/// Replaces every one of `parts` in `dir`, or none.
async fn replace_all(dir: &Path, parts: &[PathBuf]) -> Result<(), PackageError> {
    let mut replaced = Vec::with_capacity(parts.len());
    for part in parts {
        if let Err(e) = replace(dir, part).await {
            for part in replaced.into_iter().rev() {
                put_back(dir, part)
                    .await
                    .unwrap_or_else(|e| tracing::error!("undoing the update: {e}"));
            }
            return Err(e);
        }
        replaced.push(part);
    }
    Ok(())
}

/// Moves `part` aside, if it is there, and the new one into its place.
async fn replace(dir: &Path, part: &Path) -> Result<(), PackageError> {
    let (current, previous) = (dir.join(part), dir.join(PREVIOUS_DIR).join(part));
    let was_there = exists(&current).await?;
    if was_there {
        move_to(&current, &previous).await?;
    }
    let moved = move_to(&dir.join(STAGED_DIR).join(part), &current).await;
    if moved.is_err() && was_there {
        move_to(&previous, &current)
            .await
            .unwrap_or_else(|e| tracing::error!("undoing the update: {e}"));
    }
    moved
}

/// Undoes [`replace`]: the new `part` goes, and the old one comes back.
async fn put_back(dir: &Path, part: &Path) -> Result<(), PackageError> {
    let (current, previous) = (dir.join(part), dir.join(PREVIOUS_DIR).join(part));
    move_to(&current, &dir.join(STAGED_DIR).join(part)).await?;
    if exists(&previous).await? {
        move_to(&previous, &current).await?;
    }
    Ok(())
}

async fn move_to(from: &Path, to: &Path) -> Result<(), PackageError> {
    retrying(|| tokio::fs::rename(from, to))
        .await
        .map_err(io(format!("moving {} to {}", from.display(), to.display())))
}

/// Runs `operation` again while Windows refuses it because the file is open.
async fn retrying<F: Future<Output = std::io::Result<()>>>(
    operation: impl Fn() -> F,
) -> std::io::Result<()> {
    for _ in 1..MOVE_ATTEMPTS {
        match operation().await {
            Err(e) if is_in_use(&e) => tokio::time::sleep(MOVE_RETRY_DELAY).await,
            done => return done,
        }
    }
    operation().await
}

/// Whether another process has the file open: Windows then refuses to move
/// it, or the folder it is in.
fn is_in_use(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ResourceBusy
    )
}

async fn exists(path: &Path) -> Result<bool, PackageError> {
    tokio::fs::try_exists(path)
        .await
        .map_err(io(format!("looking for {}", path.display())))
}

async fn create_dir(path: &Path) -> Result<(), PackageError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(io(format!("creating {}", path.display())))
}

async fn remove_dir(path: &Path) -> Result<(), PackageError> {
    match tokio::fs::remove_dir_all(path).await {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(io(format!("removing {}", path.display()))(e))
        }
        Ok(()) | Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
