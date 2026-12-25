// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Volume shadow copies on this host: where the agent keeps their records and
//! stages, and what takes them.

use std::path::{Path, PathBuf};

use shared::snapshot::FsSnapshotMode;

use super::{Request, com::Requester, volumes};
use crate::snapshot::RunEvents;

/// The snapshots a backup reads from.
pub type Snapshots = super::Snapshots<Requester>;

/// Whether the agent may take volume shadow copies here.
pub async fn is_available() -> bool {
    match Requester::open().await {
        Ok(_) => true,
        Err(e) => {
            tracing::info!("Backups cannot use volume shadow copies: {e}");
            false
        }
    }
}

/// Where the runs' records go and their stages are, in `dir`, the agent's own
/// folder.
fn folders(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("snapshots"), dir.join("vss"))
}

/// Snapshots the drives `sources` lie on, for the run `tag` to `repository`.
///
/// # Errors
///
/// Returns why a required snapshot could not be taken.
pub async fn take(
    sources: Vec<String>,
    mode: FsSnapshotMode,
    tag: String,
    repository: &str,
    events: Option<RunEvents>,
) -> Result<Snapshots, String> {
    // Only the service and administrators can write in it, so nobody else can
    // turn the links borg follows, or name a snapshot to delete.
    let dir = crate::service::private_dir()
        .await
        .map_err(|e| format!("could not set up the agent's folder: {e}"));
    let opened = match &dir {
        Ok(_) => open().await,
        Err(e) => Err(e.clone()),
    };
    let (record_dir, stages) = folders(&dir.unwrap_or_default());
    let request = Request {
        sources,
        mode,
        tag,
        record_dir,
        stage: super::stage_for(&stages, repository),
        events,
        reap_after: crate::snapshot::reap_after(),
    };
    super::take(request, opened).await
}

async fn open() -> Result<(Requester, Vec<super::Volume>), String> {
    let requester = Requester::open().await?;
    let volumes = tokio::task::spawn_blocking(volumes::list)
        .await
        .map_err(std::io::Error::other)
        .flatten()
        .map_err(|e| format!("could not list the volumes: {e}"))?;
    Ok((requester, volumes))
}

/// Removes the snapshots runs left behind when the agent stopped mid-run.
pub async fn remove_leftovers() {
    let dir = match crate::service::private_dir().await {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!("could not look for leftover snapshots: {e}");
            return;
        }
    };
    let (records, _) = folders(&dir);
    for failure in super::remove_leftovers(&records, Requester::open_for_leftovers).await {
        tracing::warn!("{failure}");
    }
}
