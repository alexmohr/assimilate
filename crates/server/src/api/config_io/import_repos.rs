// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Storing the repositories of an uploaded configuration: an existing one is
//! changed through the same checks as an admin's edit, a new one is created
//! waiting for its passphrase, and each gets its quota, tags and host key.

use std::collections::HashMap;

use shared::{
    borg::Borg1Feature, crypto::encrypt_passphrase, provider::HostProvider, types::QuotaAction,
};
use sqlx::PgConnection;

use super::{ImportResult, RepoExport, repo_fields::ImportedRepo};
use crate::{
    AppState,
    api::{
        helpers, repo_hosts,
        repos::{CheckedRepoEdit, RepoEdit, StoredAddress, SyncScheduleEdit},
    },
    db,
    error::ApiError,
};

/// A host key the import pinned, to be remembered for new connections once
/// the import is committed.
#[derive(Debug)]
pub(super) struct PinnedKey {
    ssh_host: String,
    ssh_port: u16,
    host_key: String,
}

impl PinnedKey {
    /// Makes connections from now on expect the key.
    pub(super) fn remember(&self) {
        crate::ssh::host_keys::remember(&self.ssh_host, self.ssh_port, &self.host_key);
    }
}

/// Checks the change each uploaded repository that already exists makes to
/// it, as an admin's edit is checked, before anything is written. Returns the
/// checked edits by repository name.
///
/// # Errors
///
/// Returns what [`CheckedRepoEdit::check`] refuses, its message naming the
/// repository's position in the upload.
pub(super) async fn check_updates<'a>(
    state: &AppState,
    repos: &'a [ImportedRepo<'a>],
    existing: &'a [db::RepoRow],
) -> Result<HashMap<&'a str, CheckedRepoEdit<'a>>, ApiError> {
    let by_name: HashMap<&str, &db::RepoRow> =
        existing.iter().map(|r| (r.name.as_str(), r)).collect();
    let mut edits = HashMap::new();
    for repo in repos {
        check_borg_version(state, repo)
            .await
            .map_err(|e| naming(e, &repo.at))?;
        let name = repo.export.name.as_str();
        let Some(row) = by_name.get(name) else {
            continue;
        };
        let stored = StoredAddress {
            repo_path: &row.repo_path,
            ssh_user: &row.ssh_user,
            ssh_host: &row.ssh_host,
            ssh_port: row.ssh_port,
        };
        let edit = RepoEdit {
            repo_id: row.id,
            name,
            location: repo.location.clone(),
            ssh_port: repo.export.ssh_port,
            compression: repo.compression.clone(),
            encryption: repo.encryption,
            enabled: repo.export.enabled,
            // Always applied, a null in the export clearing it.
            sync_schedule: SyncScheduleEdit::Set(repo.export.sync_schedule.as_deref()),
        };
        let checked = CheckedRepoEdit::check(state, stored, edit)
            .await
            .map_err(|e| naming(e, &repo.at))?;
        edits.insert(name, checked);
    }
    Ok(edits)
}

/// Puts the repository's position in the upload in front of a refusal's
/// message.
fn naming(error: ApiError, at: &str) -> ApiError {
    match error {
        ApiError::BadRequest(message) => ApiError::BadRequest(format!("{at}: {message}")),
        ApiError::Conflict(message) => ApiError::Conflict(format!("{at}: {message}")),
        ApiError::BadGateway(message) => ApiError::BadGateway(format!("{at}: {message}")),
        error @ (ApiError::NotFound(_)
        | ApiError::Unprocessable(_)
        | ApiError::Unauthorized(_)
        | ApiError::Forbidden(_)
        | ApiError::Database(_)
        | ApiError::Crypto(_)
        | ApiError::Bcrypt(_)
        | ApiError::TooManyRequests(_)
        | ApiError::ServiceUnavailable(_)
        | ApiError::Internal(_)
        | ApiError::AdminActionFailed(_)
        | ApiError::HostKeyRefused(_)) => error,
    }
}

/// Stores every uploaded repository in `tx`: the checked `edits` for those
/// that exist, a new repository for each other one. Returns every
/// repository's id by name, those not in the upload included.
///
/// # Errors
///
/// Returns an error if a repository cannot be stored.
pub(super) async fn import_repos(
    tx: &mut PgConnection,
    repos: &[ImportedRepo<'_>],
    existing: &[db::RepoRow],
    edits: &HashMap<&str, CheckedRepoEdit<'_>>,
    encryption_key: &[u8; 32],
    result: &mut ImportResult,
    pins: &mut Vec<PinnedKey>,
) -> Result<HashMap<String, i64>, ApiError> {
    let mut repo_name_to_id: HashMap<String, i64> =
        existing.iter().map(|r| (r.name.clone(), r.id)).collect();

    for repo in repos {
        let export = repo.export;
        let stored = if let Some(edit) = edits.get(export.name.as_str()) {
            // The passphrase is left as it is.
            let stored = edit.store(tx).await?;
            result.repos_updated = result.repos_updated.saturating_add(1);
            stored
        } else {
            let stored = create_repo(tx, repo, encryption_key).await?;
            result.warnings.push(format!(
                "repo {:?}: passphrase must be set manually after import (passphrases are not \
                 exported for security)",
                export.name,
            ));
            repo_name_to_id.insert(export.name.clone(), stored.id);
            result.repos_created = result.repos_created.saturating_add(1);
            stored
        };

        import_host_key(tx, &stored, export, result, pins).await?;
        upsert_repo_quota(tx, stored.id, export, result).await?;
        sync_repo_tags(tx, stored.id, &export.tags).await?;
    }

    Ok(repo_name_to_id)
}

/// Checks that a repository of the upload has only what its borg version
/// allows.
pub(super) async fn check_borg_version(
    state: &AppState,
    repo: &ImportedRepo<'_>,
) -> Result<(), ApiError> {
    let version = repo.encryption.borg_version();
    let location = &repo.location;
    crate::borg_2::check_host(
        &state.pool,
        version,
        location.ssh_host.as_str(),
        location.ssh_user.as_str(),
        repo.export.provider,
    )
    .await?;
    if exports_a_quota(repo.export) {
        Borg1Feature::Quota.check(version)?;
    }
    Ok(())
}

async fn create_repo(
    tx: &mut PgConnection,
    repo: &ImportedRepo<'_>,
    encryption_key: &[u8; 32],
) -> Result<db::RepoRow, ApiError> {
    let export = repo.export;
    let passphrase_encrypted = encrypt_passphrase("", encryption_key)?;
    let compression = repo.compression.to_string();
    // A generic host is whatever it already is; any other provider is
    // written with the repository.
    let requested_provider =
        (!matches!(export.provider, HostProvider::Generic)).then_some(export.provider);
    let created = db::insert_repo_for_provider_in(
        tx,
        &db::InsertRepoParams {
            name: &export.name,
            repo_path: repo.location.repo_path.as_str(),
            ssh_user: repo.location.ssh_user.as_str(),
            ssh_host: repo.location.ssh_host.as_str(),
            ssh_port: export.ssh_port,
            passphrase_encrypted: &passphrase_encrypted,
            compression: &compression,
            encryption: repo.encryption.as_borg_arg(),
            owner_id: None,
            sync_schedule: Some(export.sync_schedule.as_deref()),
        },
        requested_provider,
    )
    .await?;
    // Hold it until its passphrase is set, so neither the scheduler nor
    // startup's import resume tries the placeholder (empty) one.
    db::hold_repo_for_passphrase(&mut *tx, created.id).await?;
    Ok(created)
}

/// Stores the SSH host key `repo_export` carries, if any, for the host `repo`
/// now lives on, in its normalised `algorithm base64` form, and pins it for
/// that host's address and port, as accepting the key over the API does.
///
/// Only a host with no key yet takes it. A host key is shared by every
/// repository on the host, and the key pinned for an address by every
/// connection to it, so a different key already there is kept, with a
/// warning: re-trusting a host is a decision made on its page, after looking
/// at the key it presents, not a side effect of an upload.
/// [`super::text_limits::validate`] has already refused a key that does not
/// parse.
async fn import_host_key(
    tx: &mut PgConnection,
    repo: &db::RepoRow,
    repo_export: &RepoExport,
    result: &mut ImportResult,
    pins: &mut Vec<PinnedKey>,
) -> Result<(), ApiError> {
    let Some(key) = repo_export.ssh_host_key.as_deref() else {
        return Ok(());
    };
    let host_key = helpers::parse_host_key(key, "ssh_host_key")?;
    let port = repo_hosts::validate_port(repo.ssh_port)?;
    let host_has = db::repo_hosts::find_repo_host_by_name(&mut *tx, &repo.ssh_host)
        .await?
        .and_then(|host| host.ssh_host_key);
    let pinned = db::ssh_host_keys::get_pin(&mut *tx, &repo.ssh_host, port).await?;
    let other_key = |stored: Option<&str>| stored.is_some_and(|k| k != host_key.as_str());
    if other_key(host_has.as_deref()) || other_key(pinned.as_deref()) {
        result.warnings.push(format!(
            "repo {:?}: kept the SSH host key already trusted for {}:{port}, which differs from \
             the export's; accept the new key on the repository host's page if the host's key \
             really changed",
            repo_export.name, repo.ssh_host,
        ));
        return Ok(());
    }
    if host_has.is_none() {
        db::update_repo_ssh_host_key(&mut *tx, repo.id, host_key.as_str()).await?;
    }
    if pinned.is_none() {
        db::ssh_host_keys::pin_in(tx, &repo.ssh_host, port, host_key.as_str()).await?;
        pins.push(PinnedKey {
            ssh_host: repo.ssh_host.clone(),
            ssh_port: port,
            host_key: host_key.as_str().to_owned(),
        });
    }
    Ok(())
}

/// The quota action an export names, the default for one it leaves empty or
/// names wrongly, with a warning for the latter.
fn quota_action(
    value: &str,
    field: &str,
    repo_export: &RepoExport,
    result: &mut ImportResult,
) -> QuotaAction {
    if value.is_empty() {
        return QuotaAction::default();
    }
    value.parse().unwrap_or_else(|e| {
        result.warnings.push(format!(
            "repo {:?}: invalid {field} {value:?}, falling back to default: {e}",
            repo_export.name,
        ));
        QuotaAction::default()
    })
}

/// Whether the export carries a quota: one of a repository without any names
/// no threshold and no action.
fn exports_a_quota(repo_export: &RepoExport) -> bool {
    repo_export.quota_warn_bytes.is_some()
        || repo_export.quota_critical_bytes.is_some()
        || !repo_export.quota_warn_action.is_empty()
        || !repo_export.quota_critical_action.is_empty()
}

/// Stores the export's quota for the repository. An export without
/// `quota_enabled`, from before it was exported, keeps whether the
/// repository's quota is enabled, or enables a new one. A repository exported
/// without a quota gets none.
async fn upsert_repo_quota(
    tx: &mut PgConnection,
    repo_id: i64,
    repo_export: &RepoExport,
    result: &mut ImportResult,
) -> Result<(), ApiError> {
    let warn_action = quota_action(
        &repo_export.quota_warn_action,
        "quota_warn_action",
        repo_export,
        result,
    );
    let critical_action = quota_action(
        &repo_export.quota_critical_action,
        "quota_critical_action",
        repo_export,
        result,
    );
    let enabled = if let Some(enabled) = repo_export.quota_enabled {
        enabled
    } else if let Some(quota) = db::quota::get_quota(&mut *tx, repo_id).await? {
        quota.enabled
    } else if exports_a_quota(repo_export) {
        true
    } else {
        return Ok(());
    };
    db::quota::upsert_quota(
        &mut *tx,
        repo_id,
        repo_export.quota_warn_bytes,
        repo_export.quota_critical_bytes,
        warn_action,
        critical_action,
        enabled,
    )
    .await?;
    Ok(())
}

/// Look up a tag by name in the given scope, creating it if it does not exist.
async fn get_or_create_tag(
    tx: &mut PgConnection,
    name: &str,
    scope: &str,
) -> Result<db::TagRow, ApiError> {
    let existing = sqlx::query_as!(
        db::TagRow,
        "SELECT id, name, color, scope FROM tags WHERE name = $1 AND scope = $2",
        name,
        scope,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    if let Some(tag) = existing {
        return Ok(tag);
    }

    let color = tag_color_from_name(name);
    db::insert_tag(&mut *tx, name, &color, scope).await
}

fn tag_color_from_name(name: &str) -> String {
    const PALETTE: [&str; 12] = [
        "#3B82F6", "#EF4444", "#10B981", "#F59E0B", "#8B5CF6", "#EC4899", "#06B6D4", "#84CC16",
        "#F97316", "#6366F1", "#14B8A6", "#E11D48",
    ];
    let hash: u64 = name.bytes().fold(0u64, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u64::from(b))
    });
    let palette_len = PALETTE.len();
    let remainder = hash
        .checked_rem(u64::try_from(palette_len).unwrap_or(12))
        .unwrap_or(0);
    let idx = usize::try_from(remainder).unwrap_or(0);
    PALETTE.get(idx).unwrap_or(&"#6366F1").to_string()
}

/// Sync tags for a repo: set tags by name (creating tags as needed).
async fn sync_repo_tags(
    tx: &mut PgConnection,
    repo_id: i64,
    tag_names: &[String],
) -> Result<(), ApiError> {
    let mut tag_ids = Vec::new();
    for name in tag_names {
        let tag = get_or_create_tag(tx, name, "repo").await?;
        tag_ids.push(tag.id);
    }
    db::set_repo_tags_in(tx, repo_id, &tag_ids).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal of what the upload says is told apart by its position; any
    /// other error is not about that repository and reads as it did.
    #[test]
    fn a_refusal_names_the_repositorys_position_and_other_errors_are_kept() {
        let message = || "why".to_owned();
        for (error, reported) in [
            (
                ApiError::BadRequest(message()),
                "bad request: repos[1]: why",
            ),
            (ApiError::Conflict(message()), "conflict: repos[1]: why"),
            (
                ApiError::BadGateway(message()),
                "bad gateway: repos[1]: why",
            ),
            (ApiError::NotFound(message()), "not found: why"),
            (ApiError::Internal(message()), "internal error: why"),
        ] {
            assert_eq!(naming(error, "repos[1]").to_string(), reported);
        }
    }
}
