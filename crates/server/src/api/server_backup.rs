// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's backup of itself: its settings, running it, and the recovery
//! kit. Admin only throughout.

use axum::{Json, extract::State, http::StatusCode};
use shared::{
    audit::AuditEvent,
    server_backup::{
        ExportRecoveryKitRequest, RecoveryKitResponse, ServerBackupRefusal, ServerBackupResponse,
        UpdateServerBackupRequest,
    },
    time::Timestamp,
};

use super::{
    audit_trail::{self, Actor, ClientIp},
    auth::RequireAdmin,
    schedules::retention::MAX_KEEP_COUNT,
};
use crate::{
    AppState,
    db::{
        self,
        server_backup::{DestinationRow, SettingsUpdate},
    },
    error::{ApiError, ApiJson},
    server_backup::{
        self,
        kit::{self, KitError},
        status,
    },
};

#[utoipa::path(
    get,
    path = "/api/server-backup",
    tag = "Server backup",
    operation_id = "getServerBackup",
    responses(
        (status = 200, description = "Settings and state", body = ServerBackupResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Get the server backup's settings, destinations and latest runs (admin
/// only).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn get_server_backup(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<ServerBackupResponse>, ApiError> {
    Ok(Json(status::response(&state).await?))
}

fn validate(req: &UpdateServerBackupRequest) -> Result<(), ApiError> {
    shared::schedule::validate_cron(&req.cron_expression).map_err(ApiError::BadRequest)?;
    let counts = [req.keep_daily, req.keep_weekly, req.keep_monthly];
    if counts
        .iter()
        .any(|count| !(0..=MAX_KEEP_COUNT).contains(count))
    {
        return Err(ApiError::BadRequest(format!(
            "each keep count must be between 0 and {MAX_KEEP_COUNT}"
        )));
    }
    if req.enabled && req.repo_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "choose at least one repository to back the server up into".to_owned(),
        ));
    }
    Ok(())
}

/// The repositories `ids` name, unless one is missing or cannot hold a server
/// backup.
fn choose(destinations: Vec<DestinationRow>, ids: &[i64]) -> Result<Vec<DestinationRow>, ApiError> {
    if let Some(unknown) = ids
        .iter()
        .find(|id| !destinations.iter().any(|repo| repo.repo_id == **id))
    {
        return Err(ApiError::BadRequest(format!(
            "there is no repository {unknown}"
        )));
    }
    let chosen: Vec<DestinationRow> = destinations
        .into_iter()
        .filter(|repo| ids.contains(&repo.repo_id))
        .collect();
    let refused = chosen
        .iter()
        .find_map(|repo| Some((repo, ServerBackupRefusal::of(repo.encryption)?)));
    if let Some((repo, refusal)) = refused {
        return Err(ApiError::BadRequest(format!("{}: {refusal}", repo.name)));
    }
    Ok(chosen)
}

#[utoipa::path(
    put,
    path = "/api/server-backup",
    tag = "Server backup",
    operation_id = "updateServerBackup",
    request_body = UpdateServerBackupRequest,
    responses(
        (status = 200, description = "The new settings and state", body = ServerBackupResponse),
        (status = 400, description = "Invalid cron expression or keep count, or a repository \
            that does not exist or is not encrypted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Change when the server backs itself up, and into which repositories (admin
/// only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for settings that make no sense and for a
/// repository that would not protect the backup.
pub async fn update_server_backup(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<UpdateServerBackupRequest>,
) -> Result<Json<ServerBackupResponse>, ApiError> {
    validate(&req)?;
    let destinations = db::server_backup::list_destinations(&state.pool).await?;
    let chosen = choose(destinations, &req.repo_ids)?;
    let next_run_at = if req.enabled {
        crate::maintenance::next_cron_run(&state, &req.cron_expression).await
    } else {
        None
    };
    db::server_backup::update_settings(
        &state.pool,
        SettingsUpdate {
            enabled: req.enabled,
            cron_expression: &req.cron_expression,
            keep_daily: req.keep_daily,
            keep_weekly: req.keep_weekly,
            keep_monthly: req.keep_monthly,
            next_run_at,
            repo_ids: &req.repo_ids,
        },
    )
    .await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::SetServerBackup {
            enabled: req.enabled,
            cron_expression: req.cron_expression,
            repos: names(chosen),
        },
    )
    .await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(Json(status::response(&state).await?))
}

fn names(repos: Vec<DestinationRow>) -> Vec<String> {
    repos.into_iter().map(|repo| repo.name).collect()
}

/// The repositories the server is set to back itself up into.
async fn selected(state: &AppState) -> Result<Vec<DestinationRow>, ApiError> {
    let selected: Vec<DestinationRow> = db::server_backup::list_destinations(&state.pool)
        .await?
        .into_iter()
        .filter(|repo| repo.selected)
        .collect();
    if selected.is_empty() {
        return Err(ApiError::Conflict(
            "no repository is chosen for the server backup".to_owned(),
        ));
    }
    Ok(selected)
}

#[utoipa::path(
    post,
    path = "/api/server-backup/run",
    tag = "Server backup",
    operation_id = "runServerBackup",
    responses(
        (status = 202, description = "The backup started"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "One is running already, or no repository is chosen"),
    )
)]
/// Back up the server now (admin only). It runs in the background, behind any
/// other operation on each repository.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if one is running already or no repository
/// is chosen.
pub async fn run_server_backup(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
) -> Result<StatusCode, ApiError> {
    selected(&state).await?;
    let handle = state
        .server_backup
        .try_start(&state.shutdown_token)
        .ok_or_else(|| ApiError::Conflict("a server backup is already running".to_owned()))?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::RunServerBackup {},
    )
    .await;
    server_backup::spawn(&state, admin.username, handle);
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/server-backup/cancel",
    tag = "Server backup",
    operation_id = "cancelServerBackup",
    responses(
        (status = 202, description = "The backup is stopping"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "No server backup is running"),
    )
)]
/// Stop the running server backup (admin only).
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if none is running.
pub async fn cancel_server_backup(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
) -> Result<StatusCode, ApiError> {
    if !state.server_backup.cancel() {
        return Err(ApiError::Conflict("no server backup is running".to_owned()));
    }
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::CancelServerBackup {},
    )
    .await;
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/server-backup/recovery-kit",
    tag = "Server backup",
    operation_id = "exportRecoveryKit",
    request_body = ExportRecoveryKitRequest,
    responses(
        (status = 200, description = "The kit, sealed with the passphrase",
            body = RecoveryKitResponse),
        (status = 400, description = "The passphrase is too short"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "No repository is chosen for the server backup"),
    )
)]
/// Export the recovery kit (admin only): the server's secret key and the
/// passphrases of the server backup's repositories, encrypted under the given
/// passphrase. The server keeps neither the kit nor the passphrase.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the passphrase is too short and
/// [`ApiError::Conflict`] if no repository is chosen. Fails too if the audit
/// log cannot be written: the secrets never leave unrecorded.
pub async fn export_recovery_kit(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<ExportRecoveryKitRequest>,
) -> Result<Json<RecoveryKitResponse>, ApiError> {
    export(
        &state,
        Actor::new(&admin, ip),
        req.passphrase,
        kit::KDF_COST,
    )
    .await
    .map(Json)
}

/// Only the passphrase is up to whoever exports a kit.
fn export_error(error: &KitError) -> ApiError {
    let message = error.to_string();
    match error {
        KitError::WeakPassphrase => ApiError::BadRequest(message),
        KitError::Malformed
        | KitError::TooNew(_)
        | KitError::WrongPassphrase
        | KitError::Kdf(_)
        | KitError::Crypto(_)
        | KitError::Json(_) => ApiError::Internal(message),
    }
}

async fn export(
    state: &AppState,
    actor: Actor<'_>,
    passphrase: String,
    cost: u32,
) -> Result<RecoveryKitResponse, ApiError> {
    let repos = selected(state).await?;
    let repo_ids: Vec<i64> = repos.iter().map(|repo| repo.repo_id).collect();
    let contents = kit::contents(
        &state.pool,
        &state.encryption_key,
        &state.secret_key,
        &repo_ids,
    )
    .await?;
    let fingerprint = kit::fingerprint(&contents, &state.encryption_key);
    let content = tokio::task::spawn_blocking(move || kit::seal(&contents, &passphrase, cost))
        .await
        .map_err(|e| ApiError::Internal(format!("sealing the recovery kit failed: {e}")))?
        .map_err(|error| export_error(&error))?;
    audit_trail::try_record(
        &state.pool,
        actor,
        None,
        AuditEvent::ExportRecoveryKit {
            repos: names(repos),
        },
    )
    .await?;
    db::server_backup::record_kit_export(&state.pool, &fingerprint).await?;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(RecoveryKitResponse {
        file_name: format!(
            "assimilate-recovery-kit-{}.json",
            Timestamp::now().strftime("%Y-%m-%d")
        ),
        content,
    })
}

#[cfg(test)]
mod tests;
