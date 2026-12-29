// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The storage snapshot a maintenance run takes before it writes anything, so
//! there is a way back to the repository as it was. Assimilate only has it
//! taken: the storage decides how long it is kept and removes it.

use shared::append_only::SnapshotLogin;

use crate::{
    AppState,
    api::append_only::ssh_port,
    db::{self, append_only::SnapshotLoginRow},
    error::ApiError,
    ssh,
};

impl TryFrom<SnapshotLoginRow> for SnapshotLogin {
    type Error = ApiError;

    fn try_from(row: SnapshotLoginRow) -> Result<Self, Self::Error> {
        Ok(Self {
            ssh_port: ssh_port(row.ssh_port)?,
            ssh_host: row.ssh_host,
            ssh_user: row.ssh_user,
        })
    }
}

/// Has the storage take a snapshot, if the repository's maintenance is set to.
///
/// # Errors
///
/// Returns an error if it cannot be told whether one is wanted, or if one is
/// and the storage did not confirm it. The run must not write then.
pub(super) async fn take_if_wanted(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    let Some(row) = db::append_only::get_snapshot_login(&state.pool, repo_id).await? else {
        return Ok(());
    };
    let output = ssh::snapshot::take(&row.try_into()?)
        .await
        .map_err(|e| ApiError::BadGateway(e.to_string()))?;
    tracing::info!(repo_id, output, "storage snapshot taken before maintenance");
    Ok(())
}

#[cfg(test)]
mod tests;
