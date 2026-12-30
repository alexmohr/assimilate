// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Changing an existing repository's settings and location, checked the same
//! way whether an admin edits it or a configuration import does.

use shared::{
    provider::HostProvider,
    repo_address::RepoLocation,
    types::{BorgEncryption, Compression},
};
use tokio::sync::OwnedMutexGuard;

use super::check_move_to_repo_host;
use crate::{
    AppState,
    api::{
        append_only::{self, NewRepositoryPath},
        helpers, repo_hosts,
    },
    borg_2,
    db::{self, RepoRow, UpdateRepoParams},
    error::ApiError,
};

/// Where a repository is stored now.
#[derive(Debug, Clone, Copy)]
pub(in crate::api) struct StoredAddress<'a> {
    /// Its path on the host.
    pub repo_path: &'a str,
    /// The login it is reached through.
    pub ssh_user: &'a str,
    /// Its host.
    pub ssh_host: &'a str,
    /// The host's SSH port.
    pub ssh_port: i32,
}

/// What an edit sets on an existing repository.
#[derive(Debug)]
pub(in crate::api) struct RepoEdit<'a> {
    /// The repository edited.
    pub repo_id: i64,
    /// Its new name.
    pub name: &'a str,
    /// Where it is to be reached.
    pub location: RepoLocation,
    /// The host's SSH port.
    pub ssh_port: i32,
    /// How borg compresses what it writes there.
    pub compression: Compression,
    /// The repository's encryption mode.
    pub encryption: BorgEncryption,
    /// Whether it is enabled.
    pub enabled: bool,
    /// What happens to its sync schedule.
    pub sync_schedule: SyncScheduleEdit<'a>,
}

/// What an edit does to a repository's sync schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::api) enum SyncScheduleEdit<'a> {
    /// Keeps the one it has.
    Keep,
    /// Sets this one, or none.
    Set(Option<&'a str>),
}

/// An edit that passed every check, ready to be stored.
///
/// For an append-only repository that moves it holds the repository's lock,
/// so maintenance cannot mark an archive vanished between the check and the
/// move being stored and followed: keep it until [`Self::follow`].
#[derive(Debug)]
pub(in crate::api) struct CheckedRepoEdit<'a> {
    edit: RepoEdit<'a>,
    compression: String,
    location_changed: bool,
    /// The host and login it leaves, when it moves.
    moved_from: Option<(String, String)>,
    _move_guard: Option<OwnedMutexGuard<()>>,
}

impl<'a> CheckedRepoEdit<'a> {
    /// Checks `edit` against the repository stored at `stored`: a name and a
    /// path, a port in range, a move onto a known host presenting the key
    /// pinned for it, and a move off an append-only login stranding no queued
    /// deletion or vanished archive.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::BadRequest`] for a missing name or path, a port out
    /// of range or a host on another port, [`ApiError::BadGateway`] if the new
    /// host cannot be scanned, a host key mismatch, or [`ApiError::Conflict`]
    /// if the move would strand append-only state.
    pub(in crate::api) async fn check(
        state: &AppState,
        stored: StoredAddress<'_>,
        edit: RepoEdit<'a>,
    ) -> Result<Self, ApiError> {
        helpers::validate_non_empty(edit.name, "name")?;
        helpers::validate_non_empty(edit.location.repo_path.as_str(), "repo_path")?;
        let ssh_port = repo_hosts::validate_port(edit.ssh_port)?;
        let repo_path = edit.location.repo_path.as_str();
        let ssh_user = edit.location.ssh_user.as_str();
        let ssh_host = edit.location.ssh_host.as_str();

        if stored.ssh_host != ssh_host {
            check_move_to_repo_host(&state.pool, ssh_host, edit.ssh_port, || async {
                crate::ssh::scan_host_key(ssh_host, ssh_port)
                    .await
                    .map_err(|e| ApiError::BadGateway(e.to_string()))
            })
            .await?;
        }

        let version = db::get_repo_borg_version(&state.pool, edit.repo_id).await?;
        if edit.encryption.borg_version() != version {
            return Err(ApiError::Conflict(format!(
                "this is a borg {version} repository, which cannot have the encryption mode '{}'",
                edit.encryption
            )));
        }

        let location_changed = stored.repo_path != repo_path
            || stored.ssh_host != ssh_host
            || stored.ssh_port != edit.ssh_port;
        // Where the repository lives decides which login's restriction names it.
        let moved = stored.repo_path != repo_path
            || stored.ssh_host != ssh_host
            || stored.ssh_user != ssh_user;
        let move_guard = if moved {
            borg_2::check_host(
                &state.pool,
                version,
                ssh_host,
                ssh_user,
                HostProvider::Generic,
            )
            .await?;
            append_only::check_repository_move(state, edit.repo_id, ssh_host, ssh_user).await?
        } else {
            None
        };

        Ok(Self {
            compression: edit.compression.to_string(),
            location_changed,
            moved_from: moved.then(|| (stored.ssh_host.to_owned(), stored.ssh_user.to_owned())),
            _move_guard: move_guard,
            edit,
        })
    }

    /// The path the repository moves to, which its new login has to let
    /// through before the move is stored; `None` when it stays where it is.
    pub(in crate::api) fn new_path(&self) -> Option<NewRepositoryPath<'_>> {
        self.moved_from.as_ref().map(|_| NewRepositoryPath {
            ssh_host: self.edit.location.ssh_host.as_str(),
            ssh_user: self.edit.location.ssh_user.as_str(),
            repo_path: self.edit.location.repo_path.as_str(),
        })
    }

    /// Stores the edit, marking the repository relocated when its host, port
    /// or path changed.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::NotFound`] if the repository is gone, or
    /// [`ApiError::Database`] if a query fails.
    pub(in crate::api) async fn store(
        &self,
        conn: &mut sqlx::PgConnection,
    ) -> Result<RepoRow, ApiError> {
        let params = UpdateRepoParams {
            repo_id: self.edit.repo_id,
            name: self.edit.name,
            repo_path: self.edit.location.repo_path.as_str(),
            ssh_user: self.edit.location.ssh_user.as_str(),
            ssh_host: self.edit.location.ssh_host.as_str(),
            ssh_port: self.edit.ssh_port,
            compression: &self.compression,
            encryption: self.edit.encryption.as_borg_arg(),
            enabled: self.edit.enabled,
            sync_schedule: match self.edit.sync_schedule {
                SyncScheduleEdit::Keep => None,
                SyncScheduleEdit::Set(sync_schedule) => Some(sync_schedule),
            },
        };
        if self.location_changed {
            db::update_repo_and_set_relocation_pending_in(conn, &params).await
        } else {
            db::update_repo_in(conn, &params).await
        }
    }

    /// Brings append-only in line once a move is stored, then lets go of the
    /// repository's lock.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if the maintenance state cannot be
    /// updated.
    pub(in crate::api) async fn follow(self, state: &AppState) -> Result<(), ApiError> {
        let Some((old_host, old_user)) = &self.moved_from else {
            return Ok(());
        };
        append_only::follow_repository_move(state, self.edit.repo_id, old_host, old_user).await
    }
}
