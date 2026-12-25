// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The files that name a run's snapshots, written before each snapshot is
//! taken so that one an agent crash or restart left behind is found and
//! removed the next time the agent starts. What names a snapshot is up to
//! the platform: `T`.

use std::path::{Path, PathBuf};

use serde::{Serialize, de::DeserializeOwned};

/// The record of one run's snapshots, a JSON file in the agent's state
/// directory.
#[derive(Debug)]
pub struct Record<T> {
    dir: PathBuf,
    path: PathBuf,
    pub(super) taken: Vec<T>,
}

impl<T: Serialize> Record<T> {
    /// An empty record for the run `tag`, in `dir`. Nothing is written until
    /// the first snapshot is noted.
    #[must_use]
    pub fn new(dir: &Path, tag: &str) -> Self {
        Self {
            dir: dir.to_path_buf(),
            path: dir.join(format!("{tag}.json")),
            taken: Vec::new(),
        }
    }

    /// Notes `taken` before it is taken, so a crash in between still finds
    /// it.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written.
    pub async fn note(&mut self, taken: T) -> std::io::Result<()> {
        self.taken.push(taken);
        let written = match tokio::fs::create_dir_all(&self.dir).await {
            Ok(()) => write(&self.path, &self.taken).await,
            Err(e) => Err(e),
        };
        // A snapshot that could not be noted is not taken, so a later note
        // must not write it down either.
        if written.is_err() {
            self.taken.pop();
        }
        written
    }

    /// Forgets the record once every snapshot in it is removed.
    pub async fn discard(self) {
        if let Err(e) = tokio::fs::remove_file(&self.path).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            let path = self.path.display();
            tracing::warn!("could not remove the snapshot record {path}: {e}");
        }
    }
}

/// The files a record directory holds, by their extension.
#[derive(Debug, Clone, Copy, strum_macros::EnumString)]
enum RecordFile {
    /// A run's record.
    #[strum(serialize = "json")]
    Record,
    /// A record [`write`] had not finished.
    #[strum(serialize = "partial")]
    Partial,
}

/// Writes `taken` to `path` through a temporary file, so a crash never
/// leaves a half-written record.
async fn write<T: Serialize>(path: &Path, taken: &[T]) -> std::io::Result<()> {
    let partial = path.with_extension("json.partial");
    let text = serde_json::to_vec_pretty(taken).map_err(std::io::Error::other)?;
    tokio::fs::write(&partial, text).await?;
    tokio::fs::rename(&partial, path).await
}

/// Reads the snapshots a record names.
async fn read<T: DeserializeOwned>(path: &Path) -> std::io::Result<Vec<T>> {
    let text = tokio::fs::read(path).await?;
    serde_json::from_slice(&text).map_err(std::io::Error::other)
}

/// The record a stopped run left behind.
#[derive(Debug)]
pub struct Leftover<T> {
    path: PathBuf,
    pub taken: Vec<T>,
}

impl<T> Leftover<T> {
    /// Removes the record, once every snapshot in it is gone.
    pub async fn forget(self) {
        let path = self.path.display();
        tracing::info!("Removed the snapshots a stopped run left behind ({path})");
        let _ = tokio::fs::remove_file(&self.path).await;
    }
}

/// The records in `dir`, and why each one that could not be read was not.
pub async fn leftovers<T: DeserializeOwned>(dir: &Path) -> (Vec<Leftover<T>>, Vec<String>) {
    let mut found = Vec::new();
    let mut failures = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return (found, failures);
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(|extension| extension.parse::<RecordFile>().ok())
        {
            Some(RecordFile::Record) => match read(&path).await {
                Ok(taken) => found.push(Leftover { path, taken }),
                Err(e) => {
                    let path = path.display();
                    failures.push(format!("could not read the snapshot record {path}: {e}"));
                }
            },
            // A record the agent stopped while writing. The snapshot it was
            // about to name was never taken, so there is nothing to remove.
            Some(RecordFile::Partial) => {
                let _ = tokio::fs::remove_file(&path).await;
            }
            None => {}
        }
    }
    (found, failures)
}
