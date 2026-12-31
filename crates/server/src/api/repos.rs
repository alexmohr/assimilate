// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    audit::AuditEvent,
    borg::{Borg1Feature, CommandLine},
    crypto::encrypt_passphrase,
    provider::HostProvider,
    repo_address::RepoLocation,
    responses::{
        BreakLockResponse, ConfirmRelocationResponse, ExecBorgResponse, InitRepoResponse,
        MigrateEncryptionResponse, PassphraseResponse, RepoQuotaSummaryResponse, RepoResponse,
        RepoWithStatsResponse, RescanResponse, SyncResponse,
    },
    time::Timestamp,
    types::{BORG_REPO_ENV_KEY, BorgEncryption, SystemEventType, build_repo_url},
};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

#[cfg(test)]
mod address_tests;
#[cfg(test)]
mod admin_error_tests;
mod archive_metadata;
mod archive_stats;
#[cfg(test)]
mod audit_tests;
mod borg_console;
mod borg_ops;
mod edit;
mod indexing;
mod listed_metadata;
#[cfg(test)]
mod on_disk_tests;
mod shifted_imports;
mod sync;
#[cfg(test)]
mod sync_info_calls_tests;
#[cfg(test)]
pub(crate) mod test_helpers;
mod text_limits;

pub(crate) use self::sync::measure_repo_size;
pub use self::sync::{
    begin_server_sync_op, clear_import_progress_state, finish_server_sync_task, lock_for_sync,
    refresh_after_deletion, set_server_sync_op, sync_existing_archives, sync_new_archives,
};
use self::{
    borg_console::ConsoleCommand,
    borg_ops::{
        get_borg_timeout, run_borg_break_lock, run_borg_info_with_env_if_available,
        run_borg_info_with_retry, run_borg_init,
    },
    indexing::index_archives_with_progress,
    sync::clear_server_sync_op,
    text_limits::RepoTextFields,
};
pub(super) use self::{
    borg_ops::verify_repo_access,
    edit::{CheckedRepoEdit, RepoEdit, StoredAddress, SyncScheduleEdit},
};
use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, RequireAdmin},
    helpers::{self, DomainQuery},
    read_scope::{readable_repos, require_readable_repo, visible_schedules},
};
use crate::{
    AppState, RepoLock,
    borg::Borg,
    borg_2, borg_failure, config_assembler,
    db::{self, InsertRepoParams, RepoRow, RepoWithStatsRow},
    error::{ApiError, ApiJson},
    repo_certificates::{self, ForNewRepository},
    repo_dir::{Found, RepoDir, RepoHost},
    repo_op_tracker::RepoOpGuard,
    ssh::shell_escape,
    ws::ui_broadcast::UiBroadcast,
};

impl From<RepoRow> for RepoResponse {
    fn from(row: RepoRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            repo_path: row.repo_path,
            ssh_user: row.ssh_user,
            ssh_host: row.ssh_host,
            ssh_port: row.ssh_port,
            compression: row.compression,
            encryption: row.encryption,
            borg_version: row.encryption.borg_version(),
            enabled: row.enabled,
            owner_id: row.owner_id,
            visibility: row.visibility,
            sync_schedule: row.sync_schedule,
            repo_host_id: row.repo_host_id,
            machine_id: row.machine_id,
            power: shared::responses::HostWakeSettingsResponse {
                wake_enabled: row.wake_enabled,
                wake_mac_address: row.wake_mac_address,
                wake_broadcast_address: row.wake_broadcast_address,
                wake_timeout_seconds: row.wake_timeout_seconds,
                shutdown_after_backup: row.shutdown_after_backup,
            },
        }
    }
}

impl From<RepoWithStatsRow> for RepoWithStatsResponse {
    fn from(row: RepoWithStatsRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            repo_path: row.repo_path,
            ssh_user: row.ssh_user,
            ssh_host: row.ssh_host,
            ssh_port: row.ssh_port,
            ssh_host_key: row.ssh_host_key,
            compression: row.compression,
            encryption: row.encryption,
            borg_version: row.encryption.borg_version(),
            enabled: row.enabled,
            importing: row.importing,
            import_error: row.import_error,
            import_progress: row.import_progress,
            import_total: row.import_total,
            import_status_message: row.import_status_message,
            owner_id: row.owner_id,
            visibility: row.visibility,
            sync_schedule: row.sync_schedule,
            last_synced_at: row.last_synced_at,
            archive_count: row.archive_count,
            last_backup_at: row.last_backup_at,
            total_original_size: row.total_original_size,
            total_compressed_size: row.total_compressed_size,
            total_deduplicated_size: row.total_deduplicated_size,
            agent_count: row.agent_count,
            unmatched_count: row.unmatched_count,
            relocation_pending: row.relocation_pending,
            last_op_kind: row.last_op_kind,
            last_op_at: row.last_op_at,
            last_op_by: row.last_op_by,
            current_op: None,
            append_only: row
                .append_only
                .then_some(shared::append_only::RepoAppendOnlyResponse {
                    maintenance_stopped: row.maintenance_stopped,
                    pending_deletion_count: row.pending_deletion_count,
                }),
            // The quota columns come from a LEFT JOIN: all set when the repo
            // has a quota row, all NULL when it has none.
            quota: match (
                row.quota_enabled,
                row.quota_warn_action,
                row.quota_critical_action,
            ) {
                (Some(enabled), Some(warn_action), Some(critical_action)) => {
                    Some(RepoQuotaSummaryResponse {
                        warn_bytes: row.quota_warn_bytes,
                        critical_bytes: row.quota_critical_bytes,
                        warn_action,
                        critical_action,
                        enabled,
                    })
                }
                _ => None,
            },
            repo_host: shared::responses::RepoHostRefResponse {
                id: row.repo_host_id,
                machine_id: row.host_machine_id,
                intermittent: row.host_intermittent,
                last_check_reachable: row.host_last_check_reachable,
                last_checked_at: row.host_last_checked_at,
            },
            power: shared::responses::HostWakeSettingsResponse {
                wake_enabled: row.wake_enabled,
                wake_mac_address: row.wake_mac_address,
                wake_broadcast_address: row.wake_broadcast_address,
                wake_timeout_seconds: row.wake_timeout_seconds,
                shutdown_after_backup: row.shutdown_after_backup,
            },
        }
    }
}

/// A new repository on a host that is already known joins it: it has to use
/// the host's port, and the key the host presents now has to be the one
/// already pinned for it. A different key is refused rather than pinned over
/// the old one, which would silently re-trust every other repository on the
/// host - accepting a new key is a decision made on the host, deliberately.
async fn check_known_repo_host(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: i32,
    scanned_key: &str,
) -> Result<(), ApiError> {
    let Some(host) = db::repo_hosts::find_repo_host_by_name(pool, ssh_host).await? else {
        return Ok(());
    };
    if host.ssh_port != ssh_port {
        return Err(ApiError::BadRequest(format!(
            "repository host {ssh_host} uses SSH port {}; use that port, or change it on the host",
            host.ssh_port
        )));
    }
    match host.ssh_host_key.as_deref() {
        Some(pinned) if pinned != scanned_key => Err(db::repo_hosts::host_key_mismatch(ssh_host)),
        Some(_) | None => Ok(()),
    }
}

/// An edit that moves a repository onto another host is held to the same
/// rule as adding one there: a known host that has a key pinned must present
/// that key now, or the move is refused - otherwise re-pointing a repository
/// would be a way around it. `scan` is only called for such a host, so a move
/// to a new host, or to one with no key yet, costs no connection and pins on
/// first use as before.
async fn check_move_to_repo_host<F, Fut>(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: i32,
    scan: F,
) -> Result<(), ApiError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<String, ApiError>>,
{
    let Some(host) = db::repo_hosts::find_repo_host_by_name(pool, ssh_host).await? else {
        return Ok(());
    };
    if host.ssh_host_key.is_none() {
        return Ok(());
    }
    let scanned_key = scan().await?;
    check_known_repo_host(pool, ssh_host, ssh_port, &scanned_key).await
}

#[utoipa::path(
    get,
    path = "/api/repos",
    tag = "Repositories",
    operation_id = "listRepos",
    responses(
        (status = 200, description = "List of repositories", body = Vec<RepoResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// List all repositories.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_repos(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<RepoResponse>>, ApiError> {
    let repos = db::list_all_repos(&state.pool).await?;
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    let can_view_wake_secrets =
        crate::api::principal::reads_every_repo(auth.principal(), &effective);
    let readable = readable_repos(&state.pool, auth.principal()).await?;
    let visible = repos
        .into_iter()
        .filter(|repo| readable.allows(repo.id))
        .map(|repo| {
            let mut response = RepoResponse::from(repo);
            if !can_view_wake_secrets {
                response.power.wake_mac_address = None;
                response.power.wake_broadcast_address = None;
            }
            response
        })
        .collect();
    Ok(Json(visible))
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}/repos",
    tag = "Repositories",
    operation_id = "getAgentRepos",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "List of repositories", body = Vec<RepoResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// List repositories for a specific host.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_agent_repos(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<Vec<RepoResponse>>, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let repos = db::list_repos_for_agent_public(&state.pool, agent.id).await?;
    Ok(Json(repos.into_iter().map(RepoResponse::from).collect()))
}

/// Request payload for adding an existing borg repository.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateRepoRequest {
    /// Display name for the repository.
    pub name: String,
    /// Remote path on the SSH host.
    pub repo_path: String,
    /// SSH user (defaults to "borg").
    #[serde(default = "helpers::default_ssh_user")]
    pub ssh_user: String,
    /// SSH hostname or IP.
    pub ssh_host: String,
    /// SSH port (defaults to 22).
    pub ssh_port: Option<i32>,
    /// Repository passphrase.
    pub passphrase: String,
    /// Compression algorithm (defaults to "lz4").
    pub compression: Option<String>,
    /// The hosting service of a new host. Omitted, an existing host keeps its
    /// provider and a new one is generic.
    #[serde(default)]
    pub provider: Option<HostProvider>,
}

shared::redacted_debug!(struct CreateRepoRequest {
    name,
    repo_path,
    ssh_user,
    ssh_host,
    ssh_port,
    passphrase: _,
    compression,
    provider,
});

/// Request payload for updating a repository.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateRepoRequest {
    /// New display name.
    pub name: Option<String>,
    /// Remote path on the SSH host.
    pub repo_path: String,
    /// SSH user (defaults to "borg").
    #[serde(default = "helpers::default_ssh_user")]
    pub ssh_user: String,
    /// SSH hostname or IP.
    pub ssh_host: String,
    /// SSH port (defaults to 22).
    pub ssh_port: Option<i32>,
    /// Compression algorithm.
    pub compression: Option<String>,
    /// Encryption mode.
    #[schema(value_type = Option<String>)]
    pub encryption: Option<BorgEncryption>,
    /// Whether the repository is enabled.
    pub enabled: Option<bool>,
    /// Sync schedule cron expression. `null` switches the scheduled sync off;
    /// left unchanged when omitted.
    #[serde(default, deserialize_with = "null_as_value")]
    pub sync_schedule: Option<Option<String>>,
}

/// Reads a field that is present, `null` included, as `Some`. By default serde
/// reads `null` for a nested `Option` as `None`, the same as an omitted field.
fn null_as_value<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// The SSH port of a repository being created or initialized, checked to fit
/// a `u16`, and its hosting provider, checked against the one its host
/// already has.
async fn new_repo_address(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: Option<i32>,
    requested_provider: Option<HostProvider>,
) -> Result<(i32, u16, HostProvider), ApiError> {
    let ssh_port = ssh_port.unwrap_or(22);
    let ssh_port_u16 = u16::try_from(ssh_port)
        .map_err(|_| ApiError::BadRequest("ssh_port out of range".into()))?;
    let provider = resolve_provider(pool, ssh_host, ssh_port, requested_provider).await?;
    Ok((ssh_port, ssh_port_u16, provider))
}

/// Where borg of `version` finds the repository at `location`.
fn repo_url_at(version: CommandLine, location: &RepoLocation, ssh_port: u16) -> String {
    version.repo_url(
        location.ssh_user.as_str(),
        location.ssh_host.as_str(),
        ssh_port,
        location.repo_path.as_str(),
    )
}

/// Stores the repository `$req` asks for - a [`CreateRepoRequest`] or an
/// [`InitRepoRequest`] - at its checked `$location` with `$encryption` and its
/// host pinned to `$host_key`, and evaluates to the stored repository.
macro_rules! insert_new_repo {
    ($state:expr, $req:expr, $location:expr, $ssh_port:expr, $encryption:expr, $host_key:expr) => {{
        let (passphrase_encrypted, compression) =
            stored_secrets($state, &$req.passphrase, $req.compression.as_deref())?;
        db::insert_repo_pinning_host_key_for_provider(
            &$state.pool,
            &InsertRepoParams {
                name: &$req.name,
                repo_path: $location.repo_path.as_str(),
                ssh_user: $location.ssh_user.as_str(),
                ssh_host: $location.ssh_host.as_str(),
                ssh_port: $ssh_port,
                passphrase_encrypted: &passphrase_encrypted,
                compression: &compression,
                encryption: $encryption,
                owner_id: None,
                sync_schedule: None,
            },
            $host_key,
            $req.provider,
        )
        .await?
    }};
}

/// A new repository's passphrase encrypted for storage, and its compression
/// checked.
fn stored_secrets(
    state: &AppState,
    passphrase: &str,
    compression: Option<&str>,
) -> Result<(Vec<u8>, String), ApiError> {
    let passphrase_encrypted = encrypt_passphrase(passphrase, &state.encryption_key)?;
    let compression = helpers::validate_compression(compression)?;
    Ok((passphrase_encrypted, compression))
}

#[utoipa::path(
    post,
    path = "/api/repos",
    tag = "Repositories",
    operation_id = "createRepo",
    request_body = CreateRepoRequest,
    responses(
        (status = 201, description = "Repository created", body = RepoResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 409, description = "The host's SSH key is not pinned, or changed; the body's \
            `host_key` is the key it presents"),
    )
)]
/// Create a new repository.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::BadGateway`]: the upstream operation (e.g. SSH or borg) fails
pub async fn create_repo(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<CreateRepoRequest>,
) -> Result<(StatusCode, Json<RepoResponse>), ApiError> {
    helpers::validate_non_empty(&req.name, "name")?;
    helpers::validate_non_empty(&req.repo_path, "repo_path")?;
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    RepoTextFields::from(&req).validate()?;
    let location = RepoLocation::parse(&req.ssh_user, &req.ssh_host, &req.repo_path)?;
    let (ssh_port, ssh_port_u16, provider) =
        new_repo_address(&state.pool, &req.ssh_host, req.ssh_port, req.provider).await?;
    let version =
        helpers::validate_path_exists(&req.ssh_host, &req.ssh_user, ssh_port_u16, &req.repo_path)
            .await?;
    borg_2::check_host(&state.pool, version, &req.ssh_host, &req.ssh_user, provider).await?;
    let ssh_host_key = crate::ssh::host_keys::confirmed(&req.ssh_host, ssh_port_u16)
        .await
        .map_err(|e| ApiError::from_ssh(e, ApiError::BadGateway))?;
    check_known_repo_host(&state.pool, &req.ssh_host, ssh_port, &ssh_host_key).await?;
    let repo_url = repo_url_at(version, &location, ssh_port_u16);
    let mut env = helpers::borg_base_env_for_provider(&req.passphrase, provider);
    helpers::add_repo_version(&mut env, version, provider, &repo_url, ssh_port_u16);

    let (repo, info_result) = super::append_only::with_new_repository_allowed(
        &state,
        &req.ssh_host,
        &req.ssh_user,
        &req.repo_path,
        async {
            let at = (&*req.ssh_host, &*req.ssh_user, &*req.repo_path);
            let (tasks, timeout) = (&state.task_registry, Duration::from_secs(30));
            let info = async |env| {
                run_borg_info_with_env_if_available(&repo_url, &env, tasks, timeout).await
            };
            let info_result = with_new_repo_certificate(&state, at, env, info).await?;

            let encryption =
                encryption_to_store(info_result.as_ref().map(|info| info.encryption), version);

            let repo =
                insert_new_repo!(&state, req, location, ssh_port, &encryption, &ssh_host_key);
            Ok((repo, info_result))
        },
    )
    .await?;

    // Recorded as soon as the repository is stored, so it is on record
    // even if scheduling its maintenance fails.
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo.id)),
        AuditEvent::CreateRepo {
            name: req.name.clone(),
            ssh_host: req.ssh_host.clone(),
            repo_path: req.repo_path.clone(),
        },
    )
    .await;
    super::append_only::adopt_new_repository(&state, repo.id).await?;

    let repo_id = repo.id;
    let pool = state.pool.clone();
    let encryption_key = state.encryption_key;
    let ui_broadcast = state.ui_broadcast.clone();
    let state_repo_lock = state.repo_lock.clone();
    let need_borg_info = info_result.is_none();
    let bg_repo_url = repo_url.clone();
    let bg_passphrase = req.passphrase.clone();
    let bg_ssh_host = req.ssh_host.clone();
    let bg_ssh_host_key = ssh_host_key.clone();
    let task_state = state.clone();

    db::set_repo_importing(&state.pool, repo_id, true).await?;
    ui_broadcast.send(shared::protocol::ServerToUi::DataChanged);
    let (task_id, cancel) = state.import_tasks.start(repo_id).await;

    // Tracked like the stat-enrichment spawn below: this task acquires the
    // repo lock and runs borg via sync_existing_archives, so a test that
    // returns without waiting for it leaves it running into whatever test
    // comes next.
    let import = run_initial_import_task(InitialImportTask {
        pool,
        encryption_key,
        ui_broadcast,
        repo_lock: state_repo_lock,
        task_state,
        repo_id,
        task_id,
        cancel,
        need_borg_info,
        bg_repo_url,
        bg_passphrase,
        bg_ssh_host,
        bg_ssh_port: ssh_port_u16,
        bg_ssh_host_key,
        bg_provider: provider,
    });
    state.background_task_tracker.spawn_tracked(import);

    Ok((StatusCode::CREATED, Json(RepoResponse::from(repo))))
}

struct InitialImportTask {
    pool: PgPool,
    encryption_key: [u8; 32],
    ui_broadcast: UiBroadcast,
    repo_lock: RepoLock,
    task_state: AppState,
    repo_id: i64,
    task_id: u64,
    cancel: CancellationToken,
    need_borg_info: bool,
    bg_repo_url: String,
    bg_passphrase: String,
    bg_ssh_host: String,
    bg_ssh_port: u16,
    bg_ssh_host_key: String,
    bg_provider: HostProvider,
}

/// Arguments for [`run_initial_import_work`], bundled (rather than passed
/// individually) to stay under clippy's argument-count limit.
struct InitialImportWork<'a> {
    pool: &'a PgPool,
    encryption_key: [u8; 32],
    ui_broadcast: &'a UiBroadcast,
    state_repo_lock: RepoLock,
    task_state: &'a AppState,
    repo_id: i64,
    task_id: u64,
    need_borg_info: bool,
    bg_repo_url: &'a str,
    bg_passphrase: &'a str,
    bg_ssh_host: &'a str,
    bg_ssh_port: u16,
    bg_ssh_host_key: &'a str,
    bg_provider: HostProvider,
    op_guard: &'a RepoOpGuard,
}

/// The encryption mode to store for a new repository of `version`, for which
/// borg reported `mode`, if it could already say.
fn encryption_to_store(mode: Option<BorgEncryption>, version: CommandLine) -> String {
    match (mode, version) {
        (Some(mode), _) => mode.to_string(),
        (None, CommandLine::V1) => "unknown".to_owned(),
        // Its version has to be on record before borg opens it again.
        (None, CommandLine::V2) => BorgEncryption::default_for(version).to_string(),
    }
}

/// Stores the encryption a deferred `borg info` found.
async fn record_encryption(pool: &PgPool, repo_id: i64, encryption: BorgEncryption) {
    if let Err(e) = db::update_repo_encryption(pool, repo_id, &encryption.to_string()).await {
        warn!(
            repo_id,
            error = %e,
            "failed to update encryption after deferred borg info"
        );
    }
}

/// The actual sync work `run_initial_import_task` races against
/// cancellation: deferred encryption detection (if `borg info` couldn't be
/// reached synchronously during creation), the initial archive sync, and
/// content indexing. Split out so the outer task stays under clippy's
/// function-length limit.
async fn run_initial_import_work(work: InitialImportWork<'_>) {
    let InitialImportWork {
        pool,
        encryption_key,
        ui_broadcast,
        state_repo_lock,
        task_state,
        repo_id,
        task_id,
        need_borg_info,
        bg_repo_url,
        bg_passphrase,
        bg_ssh_host,
        bg_ssh_port,
        bg_ssh_host_key,
        bg_provider,
        op_guard,
    } = work;

    // Detect encryption before syncing rather than concurrently: both borg
    // info and the sync's borg list contend for the same repository lock, so
    // running them in parallel would force the list into the lock-retry path.
    if need_borg_info {
        let timeout = get_borg_timeout(pool).await;
        // The repo row (and its ssh_host_key) was already persisted before this
        // background task was spawned, so - unlike the synchronous attempt in
        // create_repo, which runs before any repo exists to pin against - this
        // deferred retry can and should pin against the accepted host key.
        let info = async {
            let mut env = helpers::borg_env_for_repo(
                bg_passphrase,
                repo_id,
                bg_ssh_host,
                bg_ssh_port,
                Some(bg_ssh_host_key),
                bg_provider,
            )
            .await?;
            repo_certificates::authorize(pool, &encryption_key, repo_id, &mut env).await?;
            let version = db::get_repo_borg_version(pool, repo_id).await?;
            helpers::add_repo_version(&mut env, version, bg_provider, bg_repo_url, bg_ssh_port);
            run_borg_info_with_retry(bg_repo_url, &env, timeout, &task_state.task_registry).await
        };
        match info.await {
            Ok(info) => record_encryption(pool, repo_id, info.encryption).await,
            Err(e) => warn!(
                repo_id,
                error = %e,
                "deferred borg info failed, continuing to archive sync"
            ),
        }
    }

    let _import_lock = lock_for_sync(&state_repo_lock, ui_broadcast, repo_id, op_guard).await;
    let sync_ok = match sync_existing_archives(
        pool,
        &encryption_key,
        repo_id,
        ui_broadcast,
        &task_state.background_task_tracker,
        &task_state.task_registry,
    )
    .await
    {
        Ok(_) => {
            if let Err(e) = db::update_repo_last_synced(pool, repo_id).await {
                warn!(
                    repo_id,
                    error = %e,
                    "failed to set last_synced_at after initial import"
                );
            }
            true
        }
        Err(e) => {
            warn!(repo_id, error = %e, "failed to sync existing archives on import");
            if task_state.import_tasks.is_current(repo_id, task_id).await {
                let _ = db::set_repo_import_error(pool, repo_id, Some(&format!("{e}"))).await;
            }
            false
        }
    };

    if sync_ok && task_state.import_tasks.is_current(repo_id, task_id).await {
        index_archives_with_progress(
            pool.clone(),
            encryption_key,
            repo_id,
            ui_broadcast.clone(),
            state_repo_lock,
            // `_import_lock` is held until this is done.
            true,
            task_state.task_registry.clone(),
        )
        .await;
    }

    if task_state.import_tasks.is_current(repo_id, task_id).await {
        if let Err(e) = db::set_repo_importing(pool, repo_id, false).await {
            warn!(repo_id, error = %e, "failed to clear importing flag");
        }
        clear_import_progress_state(pool, ui_broadcast, repo_id).await;
        ui_broadcast.send(shared::protocol::ServerToUi::DataChanged);
    }
}

/// Runs the background work kicked off when a repository is first created:
/// deferred encryption detection (if `borg info` couldn't be reached
/// synchronously during creation), the initial archive sync, and content
/// indexing.
async fn run_initial_import_task(task: InitialImportTask) {
    let InitialImportTask {
        pool,
        encryption_key,
        ui_broadcast,
        repo_lock: state_repo_lock,
        task_state,
        repo_id,
        task_id,
        cancel,
        need_borg_info,
        bg_repo_url,
        bg_passphrase,
        bg_ssh_host,
        bg_ssh_port,
        bg_ssh_host_key,
        bg_provider,
    } = task;

    let op_clear_guard = set_server_sync_op(&task_state, repo_id).await;
    tokio::select! {
        () = cancel.cancelled() => {
            info!(repo_id, "initial import cancelled");
        }
        () = run_initial_import_work(InitialImportWork {
            pool: &pool,
            encryption_key,
            ui_broadcast: &ui_broadcast,
            state_repo_lock,
            task_state: &task_state,
            repo_id,
            task_id,
            need_borg_info,
            bg_repo_url: &bg_repo_url,
            bg_passphrase: &bg_passphrase,
            bg_ssh_host: &bg_ssh_host,
            bg_ssh_port,
            bg_ssh_host_key: &bg_ssh_host_key,
            bg_provider,
            op_guard: &op_clear_guard,
        }) => {}
    }

    finish_server_sync_task(
        &task_state.import_tasks,
        &ui_broadcast,
        repo_id,
        task_id,
        op_clear_guard,
    )
    .await;
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}",
    tag = "Repositories",
    operation_id = "updateRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = UpdateRepoRequest,
    responses(
        (status = 200, description = "Updated repository", body = RepoResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Update a repository (admin only).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn update_repo(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<UpdateRepoRequest>,
) -> Result<Json<RepoResponse>, ApiError> {
    helpers::validate_non_empty(&req.repo_path, "repo_path")?;
    RepoTextFields::from(&req).validate()?;
    let location = RepoLocation::parse(&req.ssh_user, &req.ssh_host, &req.repo_path)?;
    let compression = helpers::parse_compression(req.compression.as_deref(), "compression")?;

    let existing = db::get_repo_with_passphrase(&state.pool, repo_id).await?;
    let name = req.name.as_deref().unwrap_or(&existing.name);
    let stored = StoredAddress {
        repo_path: &existing.repo_path,
        ssh_user: &existing.ssh_user,
        ssh_host: &existing.ssh_host,
        ssh_port: existing.ssh_port,
    };
    let edit = RepoEdit {
        repo_id,
        name,
        location,
        ssh_port: req.ssh_port.unwrap_or(22),
        compression,
        encryption: req.encryption.unwrap_or(existing.encryption),
        enabled: req.enabled.unwrap_or(true),
        sync_schedule: req
            .sync_schedule
            .as_ref()
            .map_or(SyncScheduleEdit::Keep, |v| {
                SyncScheduleEdit::Set(v.as_deref())
            }),
    };
    let edit = CheckedRepoEdit::check(&state, stored, edit).await?;
    let mut conn = state.pool.acquire().await.map_err(ApiError::Database)?;
    let repo = match edit.new_path() {
        // Let the new path through before it is stored, as when adding one.
        Some(path) => {
            super::append_only::with_new_repository_allowed(
                &state,
                path.ssh_host,
                path.ssh_user,
                path.repo_path,
                edit.store(&mut conn),
            )
            .await?
        }
        None => edit.store(&mut conn).await?,
    };
    edit.follow(&state).await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::UpdateRepo {
            name: repo.name.clone(),
            ssh_host: repo.ssh_host.clone(),
            repo_path: repo.repo_path.clone(),
        },
    )
    .await;

    Ok(Json(RepoResponse::from(repo)))
}

#[utoipa::path(
    delete,
    path = "/api/repos/{repo_id}",
    tag = "Repositories",
    operation_id = "deleteRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Remove a repository from the database (admin only).
///
/// Removes the repository record and associated schedules/reports from the database. Does NOT
/// delete any data on disk.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_repo(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let conn = db::get_repo_connection(&state.pool, repo_id).await?;
    let name = db::get_repo_name(&state.pool, repo_id).await?;
    // A maintenance run in progress would be left writing to rows that are gone.
    let _maintenance = super::append_only::lock_if_append_only(&state, repo_id).await?;
    // Recorded before anything is deleted, so a removal that fails part way
    // is on record; one that cannot be recorded removes nothing.
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::DeleteRepo { name },
    )
    .await?;

    db::delete_repo(&state.pool, repo_id).await?;
    crate::ssh::remove_pinned_known_hosts(repo_id).await;
    super::append_only::forget_repository_path(&state, &conn.ssh_host, &conn.ssh_user).await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/destroy",
    tag = "Repositories",
    operation_id = "destroyRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 202, description = "The host is still deleting the repository; its record is \
            removed once that has finished"),
        (status = 204, description = "Destroyed"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "There is no borg repository at its path on the host \
            (`DELETE /api/repos/{repo_id}` then removes only the record), or the repository is \
            busy or already being deleted; nothing was deleted"),
        (status = 500, description = "Failed to delete from disk"),
    )
)]
/// Destroy a repository from disk and remove from database (admin only).
///
/// DANGEROUS: Permanently deletes the repository data from the remote filesystem via SSH (rm -rf)
/// and then removes the database record. This action is irreversible. Nothing is deleted, on disk
/// or from the database, unless the directory borg uses for the repository is there and is one.
///
/// A deletion that takes long goes on in the background: the answer is then `202`, and the
/// repository stays on record, and busy, until its directory is gone.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Conflict`]: there is no repository at its path, or it is busy
/// - [`ApiError::AdminActionFailed`]: the host cannot be reached or refuses
pub async fn destroy_repo(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    destroy_answering_within(DESTROY_ANSWER_WITHIN, state, &admin, ip, repo_id).await
}

/// How long [`destroy_repo`] waits for the host before it answers that the
/// deletion is still going on.
const DESTROY_ANSWER_WITHIN: Duration = Duration::from_secs(30);

async fn destroy_answering_within(
    answer_within: Duration,
    state: AppState,
    admin: &AuthUser,
    ip: ClientIp,
    repo_id: i64,
) -> Result<StatusCode, ApiError> {
    let conn = db::get_repo_connection(&state.pool, repo_id).await?;
    let repo = db::get_repo_with_stats(&state.pool, repo_id).await?;
    // Nothing may use the directory while it is being removed, and a second
    // request must not take what is half gone for no repository at all.
    let lock = super::append_only::lock_unless_busy(&state, repo_id).await?;

    let path = locate_repository_on_disk(&conn, &repo).await?;
    let command = format!("rm -rf {}", shell_escape(&path));
    info!(
        repo_id,
        repo_name = %repo.name,
        ssh_host = %conn.ssh_host,
        path = %path,
        "destroying repository from disk"
    );
    // Recorded before anything is deleted, so a destroy that fails part way
    // is on record; one that cannot be recorded deletes nothing.
    audit_trail::try_record(
        &state.pool,
        Actor::new(admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::DestroyRepo {
            name: repo.name.clone(),
            ssh_host: conn.ssh_host.clone(),
            repo_path: repo.repo_path.clone(),
        },
    )
    .await?;

    // A task of its own, so that neither a slow host nor a caller that hangs
    // up leaves a repository on record whose data is partly gone.
    let (done, outcome) = tokio::sync::oneshot::channel();
    let tracker = state.background_task_tracker.clone();
    tracker.spawn_tracked(async move {
        let _lock = lock;
        let destroyed = destroy_and_forget(&state, repo_id, &conn, &repo, &command).await;
        match &destroyed {
            Ok(()) => info!(repo_id, "repository destroyed successfully"),
            Err(e) => error!(repo_id, error = %e, "failed to destroy repository"),
        }
        // Nobody listens once the request was answered.
        done.send(destroyed).ok();
    });
    match tokio::time::timeout(answer_within, outcome).await {
        Ok(destroyed) => destroyed
            .unwrap_or_else(|e| Err(ApiError::Internal(format!("destroying ended early: {e}"))))
            .map(|()| StatusCode::NO_CONTENT),
        Err(_) => Ok(StatusCode::ACCEPTED),
    }
}

/// Runs `command`, which deletes `repo` from its host, and then removes its
/// record.
async fn destroy_and_forget(
    state: &AppState,
    repo_id: i64,
    conn: &db::RepoConnectionRow,
    repo: &db::RepoWithStatsRow,
    command: &str,
) -> Result<(), ApiError> {
    delete_on_host(conn, repo.ssh_host_key.clone(), command)
        .await
        .map_err(|e| ApiError::AdminActionFailed(format!("{DESTROY_FAILED}: {e}")))?;
    db::delete_repo(&state.pool, repo_id).await?;
    crate::ssh::remove_pinned_known_hosts(repo_id).await;
    super::append_only::forget_repository_path(state, &conn.ssh_host, &conn.ssh_user).await;
    Ok(())
}

/// Runs `command` until it ends: deleting a large repository can take hours.
async fn delete_on_host(
    conn: &db::RepoConnectionRow,
    host_key: Option<String>,
    command: &str,
) -> Result<(), String> {
    let port = u16::try_from(conn.ssh_port).map_err(|e| format!("invalid SSH port: {e}"))?;
    let session = crate::ssh::connect_with_key(&conn.ssh_host, &conn.ssh_user, port, host_key)
        .await
        .map_err(|e| e.to_string())?;
    let (exit_status, stderr) = crate::ssh::exec_until_done(&session, command)
        .await
        .map_err(|e| e.to_string())?;
    if exit_status == 0 {
        Ok(())
    } else {
        Err(stderr)
    }
}

/// The directory of `repo` for a command that deletes it, once the host has
/// shown that it is a borg repository: `rm -rf` says nothing about a directory
/// that is not there, and would delete any other.
async fn locate_repository_on_disk(
    conn: &db::RepoConnectionRow,
    repo: &db::RepoWithStatsRow,
) -> Result<String, ApiError> {
    let refused = |what: String| {
        ApiError::Conflict(format!(
            "{what}. Nothing was deleted. To remove only its entry here, use \"Remove \
             repository\"."
        ))
    };
    let path = RepoDir::from(repo.repo_path.as_str())
        .location()
        .map_err(|e| refused(format!("The repository cannot be deleted from disk: {e}")))?;
    let found = async {
        let port = u16::try_from(conn.ssh_port).map_err(|e| format!("invalid SSH port: {e}"))?;
        RepoHost::connect(
            &conn.ssh_host,
            &conn.ssh_user,
            port,
            repo.ssh_host_key.clone(),
        )
        .await
        .map_err(|e| e.to_string())?
        .look_at(&path)
        .await
        .map_err(|e| e.to_string())
    }
    .await
    .map_err(|e| ApiError::AdminActionFailed(format!("{DESTROY_FAILED}: {e}")))?;
    let host = &conn.ssh_host;
    match found {
        Found::Repository => Ok(path),
        Found::Nothing => Err(refused(format!(
            "There is no repository at {path} on {host} any more"
        ))),
        Found::SymbolicLink => Err(refused(format!(
            "{path} on {host} is a symbolic link, and deleting it would leave the repository"
        ))),
        Found::SomethingElse => Err(refused(format!(
            "{path} on {host} is not a borg repository"
        ))),
    }
}

/// What a destroy that did not go through starts its error with.
const DESTROY_FAILED: &str = "failed to delete repository from disk";

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/passphrase",
    tag = "Repositories",
    operation_id = "getRepoPassphrase",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Passphrase", body = PassphraseResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Get the decrypted passphrase for a repository (admin only).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_passphrase(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<Json<PassphraseResponse>, ApiError> {
    let encrypted = db::get_repo_passphrase(&state.pool, repo_id).await?;
    // A passphrase that cannot be recorded as shown is not shown.
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::RevealRepoPassphrase {},
    )
    .await?;
    let passphrase = shared::crypto::decrypt_passphrase(&encrypted, &state.encryption_key)?;
    Ok(Json(PassphraseResponse { passphrase }))
}

#[utoipa::path(
    get,
    path = "/api/repos/stats",
    tag = "Repositories",
    operation_id = "listReposWithStats",
    responses(
        (status = 200, description = "Repositories with stats", body = Vec<RepoWithStatsResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// List repositories with backup statistics.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_repos_with_stats(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<RepoWithStatsResponse>>, ApiError> {
    let repos = db::list_repos_with_stats(&state.pool).await?;
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    let readable = readable_repos(&state.pool, auth.principal()).await?;
    // Quota configuration is otherwise gated to operators/admins (see
    // `require_operator_or_admin` in api/quota.rs) - strip it here too, so embedding it on the
    // list response doesn't leak it to a viewer who can see the repo but not its quota.
    let can_view_quota = crate::api::principal::reads_every_repo(auth.principal(), &effective);
    let sees_detail = crate::api::principal::administers_repos(auth.principal(), &effective);
    let visible = repos
        .into_iter()
        .filter(|repo| readable.allows(repo.id))
        .map(|repo| {
            let mut response = RepoWithStatsResponse::from(repo);
            limit_import_error(&mut response, sees_detail);
            if !can_view_quota {
                response.quota = None;
                // Wake-on-LAN's MAC/broadcast address let anyone who has
                // them power the host on remotely, so they're gated to the
                // same audience as quota rather than embedded for any
                // viewer who can merely see the repo.
                response.power.wake_mac_address = None;
                response.power.wake_broadcast_address = None;
            }
            response
        })
        .collect();
    Ok(Json(visible))
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}",
    tag = "Repositories",
    operation_id = "getRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Repository with stats", body = RepoWithStatsResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Get a repository with statistics.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_repo(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(repo_id): Path<i64>,
) -> Result<Json<RepoWithStatsResponse>, ApiError> {
    require_readable_repo(&state.pool, &auth, repo_id).await?;
    let mut res: RepoWithStatsResponse =
        db::get_repo_with_stats(&state.pool, repo_id).await?.into();
    res.current_op = state.repo_op_tracker.get(repo_id).await;
    // Quota configuration is otherwise gated to operators/admins (see
    // `require_operator_or_admin` in api/quota.rs) - strip it here too, so embedding it on this
    // response doesn't leak it to a viewer who can see the repo but not its quota.
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    let sees_detail = crate::api::principal::administers_repos(auth.principal(), &effective);
    limit_import_error(&mut res, sees_detail);
    if !crate::api::principal::reads_every_repo(auth.principal(), &effective) {
        res.quota = None;
        res.power.wake_mac_address = None;
        res.power.wake_broadcast_address = None;
    }
    Ok(Json(res))
}

/// Leaves only the cause of a failed import, without borg's output, for a user
/// who does not administer the repositories.
fn limit_import_error(response: &mut RepoWithStatsResponse, sees_detail: bool) {
    response.import_error = response
        .import_error
        .take()
        .map(|error| borg_failure::for_reader(error, sees_detail));
}

/// Request payload for initializing a new borg repository.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct InitRepoRequest {
    /// Display name for the repository.
    pub name: String,
    /// Remote path on the SSH host.
    pub repo_path: String,
    /// SSH user (defaults to "borg").
    #[serde(default = "helpers::default_ssh_user")]
    pub ssh_user: String,
    /// SSH hostname or IP.
    pub ssh_host: String,
    /// SSH port (defaults to 22).
    pub ssh_port: Option<i32>,
    /// Repository passphrase.
    pub passphrase: String,
    /// Encryption mode for the new repository.
    #[schema(value_type = String)]
    pub encryption: BorgEncryption,
    /// Compression algorithm (defaults to "lz4").
    pub compression: Option<String>,
    /// The hosting service of a new host. Omitted, an existing host keeps its
    /// provider and a new one is generic.
    #[serde(default)]
    pub provider: Option<HostProvider>,
}

shared::redacted_debug!(struct InitRepoRequest {
    name,
    repo_path,
    ssh_user,
    ssh_host,
    ssh_port,
    passphrase: _,
    encryption,
    compression,
    provider,
});

/// Runs `borg` with `env` and the certificate it needs for the repository `at`
/// (host, user and path), which is not stored yet, if its login takes them.
async fn with_new_repo_certificate<T>(
    state: &AppState,
    at: (&str, &str, &str),
    mut env: HashMap<String, String>,
    borg: impl AsyncFnOnce(HashMap<String, String>) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let certificate =
        ForNewRepository::authorize(&state.pool, &state.encryption_key, at, &mut env).await?;
    let result = borg(env).await;
    certificate.remove().await;
    result
}

/// The provider a repository on this host will have, refusing one that
/// disagrees with the host or its port. Nothing is written: the host is
/// created by the insert of the repository it is for, so a request that fails
/// before that leaves no host behind.
async fn resolve_provider(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: i32,
    requested: Option<HostProvider>,
) -> Result<HostProvider, ApiError> {
    db::repo_hosts::check_repo_host_provider(pool, ssh_host, ssh_port, requested).await
}

#[utoipa::path(
    post,
    path = "/api/repos/init",
    tag = "Repositories",
    operation_id = "initRepo",
    request_body = InitRepoRequest,
    responses(
        (status = 201, description = "Repository initialized", body = InitRepoResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 409, description = "Repository already exists, or the host's SSH key is not \
            pinned or changed (the body's `host_key` is the key it presents)"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Initialize a new borg repository and register it.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::BadGateway`]: the upstream operation (e.g. SSH or borg) fails
pub async fn init_repo(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<InitRepoRequest>,
) -> Result<(StatusCode, Json<InitRepoResponse>), ApiError> {
    helpers::validate_non_empty(&req.name, "name")?;
    helpers::validate_non_empty(&req.repo_path, "repo_path")?;
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    RepoTextFields::from(&req).validate()?;
    let location = RepoLocation::parse(&req.ssh_user, &req.ssh_host, &req.repo_path)?;
    let (ssh_port, ssh_port_u16, provider) =
        new_repo_address(&state.pool, &req.ssh_host, req.ssh_port, req.provider).await?;
    let ssh_host_key = crate::ssh::host_keys::confirmed(&req.ssh_host, ssh_port_u16)
        .await
        .map_err(|e| ApiError::from_ssh(e, ApiError::BadGateway))?;
    check_known_repo_host(&state.pool, &req.ssh_host, ssh_port, &ssh_host_key).await?;
    let version = req.encryption.borg_version();
    borg_2::check_host(&state.pool, version, &req.ssh_host, &req.ssh_user, provider).await?;
    let repo_url = repo_url_at(version, &location, ssh_port_u16);

    let (borg_output, repo) = super::append_only::with_new_repository_allowed(
        &state,
        &req.ssh_host,
        &req.ssh_user,
        &req.repo_path,
        async {
            let at = (&*req.ssh_host, &*req.ssh_user, &*req.repo_path);
            let mut env = helpers::borg_base_env_for_provider(&req.passphrase, provider);
            helpers::add_repo_version(&mut env, version, provider, &repo_url, ssh_port_u16);
            let init = async |env| {
                run_borg_init(&repo_url, &env, req.encryption, &state.task_registry).await
            };
            let borg_output = with_new_repo_certificate(&state, at, env, init).await?;

            let encryption = req.encryption.to_string();

            let repo =
                insert_new_repo!(&state, req, location, ssh_port, &encryption, &ssh_host_key);
            Ok((borg_output, repo))
        },
    )
    .await?;

    // Recorded as soon as the repository is stored, so it is on record
    // even if scheduling its maintenance fails.
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo.id)),
        AuditEvent::InitRepo {
            name: req.name.clone(),
            ssh_host: req.ssh_host.clone(),
            repo_path: req.repo_path.clone(),
            encryption: req.encryption,
        },
    )
    .await;
    super::append_only::adopt_new_repository(&state, repo.id).await?;

    info!(repo_id = repo.id, name = %req.name, "repository initialized");

    Ok((
        StatusCode::CREATED,
        Json(InitRepoResponse {
            repo: repo.into(),
            borg_output,
        }),
    ))
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/confirm-relocation",
    tag = "Repositories",
    operation_id = "confirmRepoRelocation",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Relocation accepted", body = ConfirmRelocationResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Accept a borg repository relocation for the next backup run.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn confirm_relocation(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<Json<ConfirmRelocationResponse>, ApiError> {
    let repo = db::get_repo_with_passphrase(&state.pool, repo_id).await?;
    db::set_relocation_pending(&state.pool, repo_id).await?;
    info!(repo_id, name = %repo.name, "relocation confirmation set");

    let targets = db::get_schedule_target_agents_for_repo(&state.pool, repo_id).await?;
    for target in &targets {
        config_assembler::push_config_to_agent(&state, target.agent_id).await;
    }

    Ok(Json(ConfirmRelocationResponse {
        message: format!(
            "Relocation accepted for '{}'. The next backup will set \
             BORG_RELOCATED_REPO_ACCESS_IS_OK=yes.",
            repo.name
        ),
    }))
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/schedules",
    tag = "Repositories",
    operation_id = "listSchedulesForRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "List of schedules", body = Vec<crate::db::ScheduleRow>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// List schedules for a repository.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedules_for_repo(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(repo_id): Path<i64>,
) -> Result<Json<Vec<db::ScheduleRow>>, ApiError> {
    require_readable_repo(&state.pool, &auth, repo_id).await?;
    let scope = visible_schedules(&state.pool, auth.principal()).await?;
    let visible = db::list_schedules_for_repo(&state.pool, repo_id)
        .await?
        .into_iter()
        .filter(|schedule| scope.allows(schedule.id))
        .collect();
    Ok(Json(visible))
}

/// Repository `repo_id` as an admin has borg run against it from the server:
/// the repository, the environment borg gets and the repository's URL.
async fn repo_for_borg(
    state: &AppState,
    repo_id: i64,
) -> Result<(db::RepoWithPassphraseRow, HashMap<String, String>, String), ApiError> {
    let repo = db::get_repo_with_passphrase(&state.pool, repo_id).await?;
    let passphrase =
        shared::crypto::decrypt_passphrase(&repo.passphrase_encrypted, &state.encryption_key)?;
    let ssh_port = u16::try_from(repo.ssh_port).unwrap_or(22);
    let mut env = helpers::borg_env_for_repo(
        &passphrase,
        repo_id,
        &repo.ssh_host,
        ssh_port,
        repo.ssh_host_key.as_deref(),
        repo.provider,
    )
    .await
    .map_err(ApiError::shown_to_admin)?;
    repo_certificates::authorize(&state.pool, &state.encryption_key, repo_id, &mut env)
        .await
        .map_err(ApiError::shown_to_admin)?;
    let version = repo.encryption.borg_version();
    let repo_url = version.repo_url(&repo.ssh_user, &repo.ssh_host, ssh_port, &repo.repo_path);
    helpers::add_repo_version(&mut env, version, repo.provider, &repo_url, ssh_port);
    Ok((repo, env, repo_url))
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/break-lock",
    tag = "Repositories",
    operation_id = "breakRepoLock",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Lock broken", body = BreakLockResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Break a stale lock on a borg repository.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn break_lock(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<Json<BreakLockResponse>, ApiError> {
    let (repo, env, repo_url) = repo_for_borg(&state, repo_id).await?;

    state
        .repo_op_tracker
        .set(
            repo_id,
            shared::protocol::RepoOpKind::BreakLock,
            "server".to_owned(),
            None,
        )
        .await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });

    let result = run_borg_break_lock(
        repo_id,
        &repo_url,
        &env,
        &state.task_registry,
        &state.repo_lock,
    )
    .await;

    state.repo_op_tracker.clear(repo_id).await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged { repo_id, op: None });

    let borg_output = result.map_err(ApiError::shown_to_admin)?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::BreakLock {},
    )
    .await;

    let now = Timestamp::now();
    if let Err(e) = db::update_repo_last_op(
        &state.pool,
        repo_id,
        shared::protocol::RepoOpKind::BreakLock,
        now,
        "server",
    )
    .await
    {
        warn!(repo_id, error = %e, "failed to persist last_op for break_lock");
    }

    info!(repo_id, name = %repo.name, "repository lock broken");

    Ok(Json(BreakLockResponse {
        message: format!("lock broken on repository '{}'", repo.name),
        borg_output,
    }))
}

/// Request payload for executing an ad-hoc borg command.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ExecBorgRequest {
    /// Borg subcommand and arguments (e.g. `["info", "--json"]`). Only the
    /// options the console allows for that subcommand are accepted, and an
    /// archive is addressed as `::NAME` in this repository.
    pub args: Vec<String>,
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/exec",
    tag = "Repositories",
    operation_id = "execBorgCommand",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = ExecBorgRequest,
    responses(
        (status = 200, description = "Command output", body = ExecBorgResponse),
        (status = 400, description = "Invalid subcommand or arguments"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Admin only"),
        (status = 404, description = "Not found"),
    )
)]
/// Execute a borg command against the repository (admin only).
///
/// The command is checked against the console's allowlist and recorded in the
/// audit log before borg runs.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the subcommand, an option or an argument is not
///   allowed
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn exec_borg(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<ExecBorgRequest>,
) -> Result<Json<ExecBorgResponse>, ApiError> {
    let command =
        ConsoleCommand::parse(&req.args).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let subcommand = command.subcommand();

    borg_2::check_feature(&state.pool, repo_id, Borg1Feature::Console).await?;
    let (repo, env, repo_url) = repo_for_borg(&state, repo_id).await?;
    // A person reads the times it prints, and nothing else does.
    let mut env = helpers::in_local_time(&env);
    env.insert(BORG_REPO_ENV_KEY.to_owned(), repo_url);

    // Recorded before borg runs, so a command that hangs or is cut short is
    // still on record; a command that cannot be recorded does not run.
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::ExecBorg {
            subcommand,
            args: command.args(),
        },
    )
    .await?;

    info!(repo_id, name = %repo.name, subcommand = %subcommand, "admin executing borg command");

    // Serializes against every other operation that touches this repo's local borg cache
    // (backup, delete, import, rescan, reset & sync, and Break Lock's own cache-lock
    // clearing) - an ad-hoc admin command like `compact`/`prune`/`recreate` genuinely uses
    // the cache exactly like those do, and without this an unrelated concurrent operation
    // could corrupt state.
    let _repo_lock_guard = state.repo_lock.acquire(repo_id).await;

    let output = Borg::new()
        .with_registry(state.task_registry.clone())
        .run(&command.argv(), &env)
        .await
        .map_err(ApiError::admin_action_failed("failed to execute borg"))?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    Ok(Json(ExecBorgResponse {
        stdout,
        stderr,
        exit_code,
    }))
}

/// Request payload for migrating a repository's encryption mode.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MigrateEncryptionRequest {
    /// Target encryption mode.
    #[schema(value_type = String)]
    pub target_encryption: BorgEncryption,
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/migrate-encryption",
    tag = "Repositories",
    operation_id = "migrateRepoEncryption",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = MigrateEncryptionRequest,
    responses(
        (status = 200, description = "Migration completed", body = MigrateEncryptionResponse),
        (status = 400, description = "Invalid request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Admin only"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Migration failed"),
    )
)]
/// Migrate repository to a different encryption mode.
///
/// Renames the existing repository and creates a new one at the original path with the target
/// encryption. Old repo preserved at .migrated-<date> path, numbered (`-2`) if there already is
/// one.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::BadGateway`]: the upstream operation (e.g. SSH or borg) fails
pub async fn migrate_encryption(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<MigrateEncryptionRequest>,
) -> Result<Json<MigrateEncryptionResponse>, ApiError> {
    let repo = db::get_repo_with_passphrase(&state.pool, repo_id).await?;
    let passphrase =
        shared::crypto::decrypt_passphrase(&repo.passphrase_encrypted, &state.encryption_key)?;

    let current_encryption = repo.encryption;
    Borg1Feature::ChangeEncryption.check(current_encryption.borg_version())?;
    Borg1Feature::ChangeEncryption.check(req.target_encryption.borg_version())?;

    if current_encryption == req.target_encryption {
        return Err(ApiError::BadRequest(
            "repository already uses the target encryption mode".to_owned(),
        ));
    }

    let repo_url = build_repo_url(
        &repo.ssh_user,
        &repo.ssh_host,
        u16::try_from(repo.ssh_port).unwrap_or(22),
        &repo.repo_path,
    );

    // Serializes against every other operation that touches this repo's local borg cache
    // (backup, delete, import, rescan, reset & sync, Break Lock's cache-lock clearing) for
    // the whole migration, not just the `borg init` call below - the SSH rename that
    // precedes it already mutates the repository a concurrent operation could be using.
    let _repo_lock_guard = state.repo_lock.acquire(repo_id).await;

    let migrated_path = rename_and_reinit_repo(RenameAndReinitParams {
        state: &state,
        repo_id,
        repo: &repo,
        repo_url: &repo_url,
        passphrase: &passphrase,
        target_encryption: req.target_encryption,
    })
    .await?;

    db::update_repo_encryption(&state.pool, repo_id, req.target_encryption.as_borg_arg()).await?;

    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::MigrateEncryption {
            from: current_encryption,
            to: req.target_encryption,
            migrated_path: migrated_path.clone(),
        },
    )
    .await;

    info!(
        repo_id,
        encryption = req.target_encryption.as_borg_arg(),
        "encryption migration completed"
    );

    Ok(Json(MigrateEncryptionResponse {
        success: true,
        message: format!(
            "migrated to {}; old repo preserved at {migrated_path}",
            req.target_encryption.as_borg_arg()
        ),
        migrated_path: Some(migrated_path),
    }))
}

/// Arguments for [`rename_and_reinit_repo`], bundled (rather than passed
/// individually) to stay under clippy's argument-count limit.
struct RenameAndReinitParams<'a> {
    state: &'a AppState,
    repo_id: i64,
    repo: &'a db::RepoWithPassphraseRow,
    repo_url: &'a str,
    passphrase: &'a str,
    target_encryption: BorgEncryption,
}

/// Where a repository's old directory is kept while it is re-created with another encryption:
/// its own path with the day of the migration appended.
fn migrated_repo_path(repo_path: &str, now: Timestamp) -> String {
    format!("{repo_path}.migrated-{}", now.strftime("%Y-%m-%d"))
}

/// Renames the repository's on-disk directory to a `.migrated-<date>` path that
/// is not taken yet - `mv` would put it inside an existing directory - and runs
/// `borg init` at the original path with the target encryption, rolling the
/// rename back if `borg init` fails. Returns the migrated path on success.
async fn rename_and_reinit_repo(params: RenameAndReinitParams<'_>) -> Result<String, ApiError> {
    let RenameAndReinitParams {
        state,
        repo_id,
        repo,
        repo_url,
        passphrase,
        target_encryption,
    } = params;

    // Built first: it does not depend on the rename, and a repository whose
    // environment cannot be built should not have been renamed.
    let mut env = helpers::borg_env_for_repo(
        passphrase,
        repo_id,
        &repo.ssh_host,
        u16::try_from(repo.ssh_port).unwrap_or(22),
        repo.ssh_host_key.as_deref(),
        repo.provider,
    )
    .await?;
    repo_certificates::authorize(&state.pool, &state.encryption_key, repo_id, &mut env).await?;

    let path = RepoDir::from(repo.repo_path.as_str())
        .location()
        .map_err(|e| ApiError::BadRequest(format!("the repository cannot be migrated: {e}")))?;
    let now = Timestamp::now();
    let migrated_path = move_to_free_path(repo, &path, &migrated_repo_path(&path, now))
        .await
        .map_err(|e| ApiError::BadGateway(format!("failed to rename old repository: {e}")))?;

    info!(repo_id, %migrated_path, "renamed old repo for migration");

    if let Err(e) = run_borg_init(repo_url, &env, target_encryption, &state.task_registry).await {
        warn!(repo_id, %e, "borg init failed during migration, rolling back");
        let outcome = match roll_back_migration(repo, &path, &migrated_path, now).await {
            Ok(()) => "rolled back".to_owned(),
            Err(rollback) => {
                error!(repo_id, %migrated_path, %rollback, "could not roll back the migration");
                format!("not rolled back, the repository is still at {migrated_path}: {rollback}")
            }
        };
        return Err(ApiError::BadGateway(format!(
            "borg init failed during migration ({outcome}): {e}"
        )));
    }

    Ok(migrated_path)
}

/// Moves the old repository from `migrated_path` back to `path`. What a failed
/// `borg init` left there is moved out of the way first, not deleted.
async fn roll_back_migration(
    repo: &db::RepoWithPassphraseRow,
    path: &str,
    migrated_path: &str,
    now: Timestamp,
) -> Result<(), String> {
    let host = connect_to_repo_host(repo).await?;
    if host.exists(path).await.map_err(|e| e.to_string())? {
        let failed_path = format!("{path}.failed-{}", now.strftime("%Y-%m-%d"));
        move_to_free_path(repo, path, &failed_path).await?;
    }
    run_mv(repo, migrated_path, path).await
}

/// Moves the directory `from` to `wanted`, or, if that is taken, to a numbered
/// variant of it. Returns where it went.
async fn move_to_free_path(
    repo: &db::RepoWithPassphraseRow,
    from: &str,
    wanted: &str,
) -> Result<String, String> {
    let host = connect_to_repo_host(repo).await?;
    let to = host.free_path(wanted).await.map_err(|e| e.to_string())?;
    run_mv(repo, from, &to).await?;
    Ok(to)
}

async fn connect_to_repo_host(repo: &db::RepoWithPassphraseRow) -> Result<RepoHost, String> {
    let port = u16::try_from(repo.ssh_port).map_err(|e| format!("invalid SSH port: {e}"))?;
    let host_key = repo.ssh_host_key.clone();
    RepoHost::connect(&repo.ssh_host, &repo.ssh_user, port, host_key)
        .await
        .map_err(|e| e.to_string())
}

async fn run_mv(repo: &db::RepoWithPassphraseRow, from: &str, to: &str) -> Result<(), String> {
    run_ssh_command(
        &repo.ssh_user,
        &repo.ssh_host,
        repo.ssh_port,
        &format!("mv {} {}", shell_escape(from), shell_escape(to)),
        repo.ssh_host_key.clone(),
    )
    .await
}

async fn run_ssh_command(
    ssh_user: &str,
    ssh_host: &str,
    ssh_port: i32,
    command: &str,
    expected_host_key: Option<String>,
) -> Result<(), String> {
    let port = u16::try_from(ssh_port).map_err(|e| format!("invalid SSH port: {e}"))?;

    let session = crate::ssh::connect_with_key(ssh_host, ssh_user, port, expected_host_key)
        .await
        .map_err(|e| e.to_string())?;

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::ssh::exec_command(&session, command),
    )
    .await
    .map_err(|_| "SSH command timed out after 30 seconds".to_owned())?
    .map_err(|e| e.to_string())?;

    let (exit_code, _stdout, stderr) = result;
    if exit_code != 0 {
        return Err(stderr);
    }

    Ok(())
}

#[derive(sqlx::FromRow)]
struct UnmatchedRow {
    report_id: i64,
    hostname: String,
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/rescan",
    tag = "Repositories",
    operation_id = "rescanRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Rescan results", body = RescanResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Re-scan unmatched archives against hostname patterns.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn rescan_repo(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<Json<RescanResponse>, ApiError> {
    db::get_repo_with_stats(&state.pool, repo_id).await?;

    let unmatched_rows = sqlx::query_as!(
        UnmatchedRow,
        "SELECT br.id AS report_id, c.hostname FROM backup_reports br JOIN agents c ON c.id = \
         br.agent_id WHERE br.repo_id = $1 AND br.matched = false",
        repo_id,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(ApiError::Database)?;

    let mut matched_count = 0u64;

    for row in &unmatched_rows {
        let result = db::resolve_agent_for_hostname(&state.pool, &row.hostname).await?;
        let new_agent_id = match result {
            db::ResolveResult::ExactMatch(c) | db::ResolveResult::PatternMatch(c) => Some(c.id),
            db::ResolveResult::Unmatched => None,
        };

        if let Some(agent_id) = new_agent_id {
            sqlx::query!(
                "UPDATE backup_reports SET agent_id = $1, matched = true WHERE id = $2",
                agent_id,
                row.report_id,
            )
            .execute(&state.pool)
            .await
            .map_err(ApiError::Database)?;
            matched_count = matched_count.saturating_add(1);
        }
    }

    db::delete_orphaned_placeholder_agents(&state.pool).await?;

    let remaining_unmatched = u64::try_from(unmatched_rows.len())
        .unwrap_or(0)
        .saturating_sub(matched_count);

    Ok(Json(RescanResponse {
        matched: matched_count,
        remaining_unmatched,
    }))
}

/// Query parameters for the repo sync endpoint.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct SyncQuery {
    /// Whether to rebuild the archive index after sync.
    #[serde(default)]
    pub build_index: bool,
}

const SYNC_WARN_DURATION: Duration = Duration::from_mins(5);

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/sync",
    tag = "Repositories",
    operation_id = "syncRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("build_index" = bool, Query, description = "Also build archive indexes while syncing"),
    ),
    responses(
        (status = 202, description = "Sync accepted, progress via WebSocket", body = SyncResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Sync already in progress"),
    )
)]
/// Full repository sync - re-reads all archives from borg.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if the request conflicts with the current state.
pub async fn sync_repo(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Query(query): Query<SyncQuery>,
    Path(repo_id): Path<i64>,
) -> Result<(StatusCode, Json<SyncResponse>), ApiError> {
    start_repo_sync(&state, repo_id, query.build_index, false, "repo sync").await
}

/// Starts syncing repository `repo_id` with borg in the background - first
/// deleting its archive metadata when `reset_first` - and answers at once.
async fn start_repo_sync(
    state: &AppState,
    repo_id: i64,
    build_index: bool,
    reset_first: bool,
    operation_label: &'static str,
) -> Result<(StatusCode, Json<SyncResponse>), ApiError> {
    let repo = db::get_repo_with_stats(&state.pool, repo_id).await?;
    if repo.importing {
        return Err(ApiError::Conflict("sync already in progress".to_string()));
    }

    // Set importing immediately so the scheduler and other callers know.
    db::set_repo_importing(&state.pool, repo_id, true).await?;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);

    let repo_name = repo.name.clone();
    let (task_id, cancel) = state.import_tasks.start(repo_id).await;

    // Spawn the sync in a background task so client/proxy disconnects (e.g.
    // nginx 504 after 60s) do not cancel the cleanup -- the task owns the full
    // lifecycle and always clears importing + broadcasts DataChanged.
    // Tracked like the `enrich_archive_stats_background` spawn above: this task
    // acquires the repo lock and runs borg via sync_existing_archives, so a test
    // that returns without waiting for it leaves it running into whatever test
    // comes next.
    let sync = run_repo_sync_task(RepoSyncTask {
        task_state: state.clone(),
        pool: state.pool.clone(),
        encryption_key: state.encryption_key,
        ui_broadcast: state.ui_broadcast.clone(),
        repo_lock: state.repo_lock.clone(),
        repo_id,
        repo_name,
        build_index,
        task_id,
        cancel,
        reset_first,
        operation_label,
    });
    state.background_task_tracker.spawn_tracked(sync);

    Ok((
        StatusCode::ACCEPTED,
        Json(SyncResponse {
            imported: 0,
            removed: 0,
            duration_secs: 0,
        }),
    ))
}

struct RepoSyncTask {
    task_state: AppState,
    pool: PgPool,
    encryption_key: [u8; 32],
    ui_broadcast: UiBroadcast,
    repo_lock: RepoLock,
    repo_id: i64,
    repo_name: String,
    build_index: bool,
    task_id: u64,
    cancel: CancellationToken,
    /// Whether to delete all existing archive metadata before syncing
    /// (`reset-and-sync`) or sync incrementally (`sync`).
    reset_first: bool,
    /// Used only in log messages and system-event text to distinguish the
    /// two operations ("repo sync" vs "reset-and-sync").
    operation_label: &'static str,
}

/// Arguments for [`run_repo_sync_work`], bundled (rather than passed
/// individually) to stay under clippy's argument-count limit.
struct RepoSyncWork<'a> {
    task_state: &'a AppState,
    pool: &'a PgPool,
    encryption_key: [u8; 32],
    ui_broadcast: &'a UiBroadcast,
    repo_lock: RepoLock,
    repo_id: i64,
    repo_name: &'a str,
    build_index: bool,
    task_id: u64,
    reset_first: bool,
    operation_label: &'static str,
    op_guard: &'a RepoOpGuard,
}

/// The actual sync work `run_repo_sync_task` races against cancellation.
/// Split out so the outer task stays under clippy's function-length limit.
async fn run_repo_sync_work(work: RepoSyncWork<'_>) {
    let RepoSyncWork {
        task_state,
        pool,
        encryption_key,
        ui_broadcast,
        repo_lock,
        repo_id,
        repo_name,
        build_index,
        task_id,
        reset_first,
        operation_label,
        op_guard,
    } = work;

    let _sync_guard = lock_for_sync(&repo_lock, ui_broadcast, repo_id, op_guard).await;
    let start = std::time::Instant::now();

    if reset_first {
        let reset_ok =
            reset_repo_archive_data_before_sync(task_state, pool, ui_broadcast, repo_id, task_id)
                .await;
        if !reset_ok {
            return;
        }
    }

    let result = sync_existing_archives(
        pool,
        &encryption_key,
        repo_id,
        ui_broadcast,
        &task_state.background_task_tracker,
        &task_state.task_registry,
    )
    .await;
    let elapsed = start.elapsed();

    let (imported, removed) = match result {
        Ok(counts) => {
            let _ = db::update_repo_last_synced(pool, repo_id).await;
            crate::maintenance::notices::announce(task_state, repo_id).await;
            counts
        }
        Err(e) => {
            handle_repo_sync_failure(
                task_state,
                pool,
                ui_broadcast,
                repo_id,
                repo_name,
                operation_label,
                task_id,
                elapsed,
                &e,
            )
            .await;
            return;
        }
    };

    log_repo_sync_completion(
        pool,
        repo_id,
        repo_name,
        operation_label,
        imported,
        removed,
        elapsed,
    )
    .await;

    if !task_state.import_tasks.is_current(repo_id, task_id).await {
        return;
    }

    let _ = db::set_repo_import_error(pool, repo_id, None).await;
    if build_index {
        index_archives_with_progress(
            pool.clone(),
            encryption_key,
            repo_id,
            ui_broadcast.clone(),
            repo_lock,
            true,
            task_state.task_registry.clone(),
        )
        .await;
    }

    let _ = db::set_repo_importing(pool, repo_id, false).await;
    clear_import_progress_state(pool, ui_broadcast, repo_id).await;
    ui_broadcast.send(shared::protocol::ServerToUi::DataChanged);
}

/// Shared background task body for both `sync_repo` and `reset_and_sync_repo`;
/// the only behavioral difference is whether archive metadata is wiped first.
async fn run_repo_sync_task(task: RepoSyncTask) {
    let RepoSyncTask {
        task_state,
        pool,
        encryption_key,
        ui_broadcast,
        repo_lock,
        repo_id,
        repo_name,
        build_index,
        task_id,
        cancel,
        reset_first,
        operation_label,
    } = task;

    let op_clear_guard = set_server_sync_op(&task_state, repo_id).await;

    tokio::select! {
        () = cancel.cancelled() => {
            info!(repo_id, "{operation_label} cancelled");
        }
        () = run_repo_sync_work(RepoSyncWork {
            task_state: &task_state,
            pool: &pool,
            encryption_key,
            ui_broadcast: &ui_broadcast,
            repo_lock,
            repo_id,
            repo_name: &repo_name,
            build_index,
            task_id,
            reset_first,
            operation_label,
            op_guard: &op_clear_guard,
        }) => {}
    }

    finish_server_sync_task(
        &task_state.import_tasks,
        &ui_broadcast,
        repo_id,
        task_id,
        op_clear_guard,
    )
    .await;
}

/// Wipes existing archive metadata for a `reset-and-sync` before the
/// incremental sync runs. Returns `false` (after cleaning up importing
/// state) if the deletion itself failed, signalling the caller to abort.
async fn reset_repo_archive_data_before_sync(
    task_state: &AppState,
    pool: &PgPool,
    ui_broadcast: &UiBroadcast,
    repo_id: i64,
    task_id: u64,
) -> bool {
    if let Err(e) = db::delete_all_repo_archive_data(pool, repo_id).await {
        error!(repo_id, error = %e, "failed to delete archive data for reset-and-sync");
        if task_state.import_tasks.is_current(repo_id, task_id).await {
            let _ = db::set_repo_importing(pool, repo_id, false).await;
            let _ = db::set_repo_import_error(pool, repo_id, Some(&format!("{e}"))).await;
            clear_import_progress_state(pool, ui_broadcast, repo_id).await;
            ui_broadcast.send(shared::protocol::ServerToUi::DataChanged);
        }
        return false;
    }
    if let Err(e) = db::delete_orphaned_placeholder_agents(pool).await {
        warn!(repo_id, error = %e, "failed to clean up orphaned placeholder agents");
    }
    true
}

#[allow(
    clippy::too_many_arguments,
    reason = "grouping these into a struct would obscure the call site more than it would clarify \
              it; all params are single-use scalars/refs from the caller's own locals"
)]
async fn handle_repo_sync_failure(
    task_state: &AppState,
    pool: &PgPool,
    ui_broadcast: &UiBroadcast,
    repo_id: i64,
    repo_name: &str,
    operation_label: &str,
    task_id: u64,
    elapsed: Duration,
    e: &ApiError,
) {
    let msg = format!(
        "{operation_label} failed for '{repo_name}' after {:.1}s: {e}",
        elapsed.as_secs_f64()
    );
    error!("{msg}");
    let _ =
        db::insert_repo_system_event(pool, SystemEventType::RepoSyncFailed, repo_id, &msg).await;
    if task_state.import_tasks.is_current(repo_id, task_id).await {
        let _ = db::set_repo_import_error(pool, repo_id, Some(&format!("{e}"))).await;
        let _ = db::set_repo_importing(pool, repo_id, false).await;
        clear_import_progress_state(pool, ui_broadcast, repo_id).await;
        ui_broadcast.send(shared::protocol::ServerToUi::DataChanged);
    }
}

async fn log_repo_sync_completion(
    pool: &PgPool,
    repo_id: i64,
    repo_name: &str,
    operation_label: &str,
    imported: u64,
    removed: u64,
    elapsed: Duration,
) {
    let duration_secs = elapsed.as_secs();
    let msg = format!(
        "{operation_label} completed for '{repo_name}': imported {imported}, removed {removed} \
         archives in {duration_secs}s"
    );

    if elapsed > SYNC_WARN_DURATION {
        error!(
            repo_id,
            duration_secs,
            "{operation_label} exceeded {}s threshold",
            SYNC_WARN_DURATION.as_secs()
        );
        let warn_msg = format!(
            "{operation_label} for '{repo_name}' took {duration_secs}s (exceeds {}s threshold)",
            SYNC_WARN_DURATION.as_secs()
        );
        let _ =
            db::insert_repo_system_event(pool, SystemEventType::RepoSyncSlow, repo_id, &warn_msg)
                .await;
    }

    info!("{msg}");
    let _ = db::insert_repo_system_event(pool, SystemEventType::RepoSync, repo_id, &msg).await;
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/reset-and-sync",
    tag = "Repositories",
    operation_id = "resetImport",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 204, description = "Import state reset"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Reset a stuck importing state (admin only).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn reset_import(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let repo = db::get_repo_with_stats(&state.pool, repo_id).await?;
    let cancelled = state.import_tasks.cancel(repo_id).await;
    if cancelled {
        info!(repo_id, repo_name = %repo.name, "repo sync cancelled");
        let msg = format!("repo sync cancelled for '{}'", repo.name);
        if let Err(e) = db::insert_repo_system_event(
            &state.pool,
            SystemEventType::RepoSyncCancelled,
            repo_id,
            &msg,
        )
        .await
        {
            tracing::error!(repo_id, error = %e, "failed to log sync cancelled event");
        }
    }
    // A reset ends a passphrase hold too: once `importing` is clear a sync can
    // start, and a hold outliving it would be released under that sync. The
    // hold goes first, clearing both flags at once, so a held repository is
    // never briefly not importing while still held.
    db::release_passphrase_hold(&state.pool, repo_id).await?;
    db::set_repo_importing(&state.pool, repo_id, false).await?;
    db::set_repo_import_error(&state.pool, repo_id, None).await?;
    clear_import_progress_state(&state.pool, &state.ui_broadcast, repo_id).await;
    clear_server_sync_op(&state, repo_id).await;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::ResetImport {},
    )
    .await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/reset-and-sync",
    tag = "Repositories",
    operation_id = "resetAndSyncRepo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("build_index" = bool, Query, description = "Also build archive indexes while syncing"),
    ),
    responses(
        (status = 202, description = "Reset accepted, progress via WebSocket", body = SyncResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Sync already in progress"),
    )
)]
/// Delete all archive metadata and re-import from borg (admin only).
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if the request conflicts with the current state.
pub async fn reset_and_sync_repo(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Query(query): Query<SyncQuery>,
    Path(repo_id): Path<i64>,
) -> Result<(StatusCode, Json<SyncResponse>), ApiError> {
    start_repo_sync(&state, repo_id, query.build_index, true, "reset-and-sync").await
}

#[cfg(test)]
mod tests {
    mod real_borg;

    #[test]
    fn the_migrated_directory_is_named_for_the_day_of_the_migration() {
        let now = shared::time::Timestamp::utc(2026, 3, 4, 23, 59, 59).unwrap();
        assert_eq!(
            migrated_repo_path("/srv/backups/repo", now),
            "/srv/backups/repo.migrated-2026-03-04"
        );
    }

    #[tokio::test]
    async fn an_encryption_that_cannot_be_stored_is_logged() {
        let pool = PgPool::connect_lazy("postgres://localhost/closed").unwrap();
        pool.close().await;
        let recording = record_encryption(&pool, 1, BorgEncryption::Repokey);
        let ((), logs) = crate::test_support::formatted_logs_while(recording).await;
        assert!(logs.contains("failed to update encryption"), "{logs}");
    }

    #[test]
    fn a_borg_2_repository_is_stored_as_one_before_borg_tells_its_mode() {
        let stored = |mode, version| encryption_to_store(mode, version);
        assert_eq!(stored(None, CommandLine::V1), "unknown");
        assert_eq!(stored(None, CommandLine::V2), "aes256-ocb");
        let mode = Some(BorgEncryption::ChaCha20Poly1305);
        assert_eq!(stored(mode, CommandLine::V2), "chacha20-poly1305");
    }

    /// A repository keeps its borg version whatever borg reports.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_mode_of_the_other_borg_is_not_stored(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool, b"other-borg-mode");
        let repo_id = crate::test_support::insert_test_repo(&state, "one").await;
        for (reported, stored) in [
            (BorgEncryption::Keyfile, BorgEncryption::Keyfile),
            (BorgEncryption::Aes256Ocb, BorgEncryption::Keyfile),
        ] {
            record_encryption(&state.pool, repo_id, reported).await;
            let repo = db::get_repo_with_passphrase(&state.pool, repo_id).await;
            assert_eq!(repo.unwrap().encryption, stored);
        }
    }

    use super::*;

    #[test]
    fn repo_row_from_valid_compression_lz4() {
        let row = db::RepoRow {
            id: 1,
            name: "test".into(),
            repo_path: "/repo".into(),
            ssh_user: "borg".into(),
            ssh_host: "host".into(),
            ssh_port: 22,
            compression: shared::types::Compression::Lz4,
            encryption: shared::types::BorgEncryption::Repokey,
            enabled: true,
            owner_id: None,
            visibility: shared::types::Visibility::Private,
            sync_schedule: None,
            repo_host_id: 1,
            wake_enabled: false,
            wake_mac_address: None,
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup: false,
            machine_id: 1,
        };
        let resp = RepoResponse::from(row);
        assert_eq!(resp.compression, shared::types::Compression::Lz4);
        assert_eq!(resp.encryption, shared::types::BorgEncryption::Repokey);
    }

    /// A stats row for a repository that is not append-only.
    fn plain_stats_row() -> db::RepoWithStatsRow {
        db::RepoWithStatsRow {
            id: 1,
            name: "test".into(),
            repo_path: "/repo".into(),
            ssh_user: "borg".into(),
            ssh_host: "host".into(),
            ssh_port: 22,
            ssh_host_key: None,
            compression: shared::types::Compression::Lz4,
            encryption: shared::types::BorgEncryption::Repokey,
            enabled: true,
            importing: false,
            import_error: None,
            import_progress: 0,
            import_total: 0,
            import_status_message: None,
            owner_id: None,
            visibility: shared::types::Visibility::Private,
            sync_schedule: None,
            last_synced_at: None,
            archive_count: 0,
            last_backup_at: None,
            total_original_size: 0,
            total_compressed_size: 0,
            total_deduplicated_size: 0,
            agent_count: 0,
            unmatched_count: 0,
            last_op_kind: None,
            relocation_pending: false,
            last_op_at: None,
            last_op_by: None,
            quota_warn_bytes: None,
            quota_critical_bytes: None,
            quota_warn_action: None,
            quota_critical_action: None,
            quota_enabled: None,
            append_only: false,
            maintenance_stopped: false,
            pending_deletion_count: 0,
            repo_host_id: 1,
            host_intermittent: false,
            host_last_check_reachable: None,
            host_last_checked_at: None,
            host_machine_id: 1,
            wake_enabled: false,
            wake_mac_address: None,
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup: false,
        }
    }

    #[test]
    fn a_repository_that_is_not_append_only_has_no_append_only_summary() {
        let resp = RepoWithStatsResponse::from(plain_stats_row());
        assert!(resp.append_only.is_none());
    }

    #[test]
    fn an_append_only_repository_summarises_its_maintenance_and_queue() {
        let resp = RepoWithStatsResponse::from(db::RepoWithStatsRow {
            append_only: true,
            maintenance_stopped: true,
            pending_deletion_count: 3,
            ..plain_stats_row()
        });
        let summary = resp.append_only.expect("an append-only summary");
        assert!(summary.maintenance_stopped);
        assert_eq!(summary.pending_deletion_count, 3);
    }

    #[test]
    fn maintenance_state_is_not_reported_for_a_repository_that_is_not_append_only() {
        // The flags come from a LEFT JOIN, so they may be set on a row whose
        // login has since been turned off: the summary follows `append_only`.
        let resp = RepoWithStatsResponse::from(db::RepoWithStatsRow {
            maintenance_stopped: true,
            pending_deletion_count: 2,
            ..plain_stats_row()
        });
        assert!(resp.append_only.is_none());
    }

    #[test]
    fn repo_with_stats_row_from_valid_last_op_kind() {
        let row = db::RepoWithStatsRow {
            last_op_kind: Some(shared::protocol::RepoOpKind::AgentBackup),
            ..plain_stats_row()
        };
        let resp = RepoWithStatsResponse::from(row);
        assert_eq!(
            resp.last_op_kind,
            Some(shared::protocol::RepoOpKind::AgentBackup)
        );
    }

    #[test]
    fn repo_with_stats_row_from_no_quota_row_yields_none() {
        let row = plain_stats_row();
        let resp = RepoWithStatsResponse::from(row);
        assert!(resp.quota.is_none());
    }

    #[test]
    fn repo_with_stats_row_from_quota_row_maps_fields() {
        let row = db::RepoWithStatsRow {
            quota_warn_bytes: Some(500),
            quota_critical_bytes: Some(600),
            quota_warn_action: Some(shared::types::QuotaAction::NotifyOnly),
            quota_critical_action: Some(shared::types::QuotaAction::BlockBackups),
            quota_enabled: Some(true),
            ..plain_stats_row()
        };
        let resp = RepoWithStatsResponse::from(row);
        let quota = resp.quota.expect("quota should be present");
        assert_eq!(quota.warn_bytes, Some(500));
        assert_eq!(quota.critical_bytes, Some(600));
        assert_eq!(quota.warn_action, shared::types::QuotaAction::NotifyOnly);
        assert_eq!(
            quota.critical_action,
            shared::types::QuotaAction::BlockBackups
        );
        assert!(quota.enabled);
    }

    async fn insert_repo_host(pool: &PgPool, ssh_host: &str, ssh_port: i32, key: Option<&str>) {
        let mut tx = pool.begin().await.expect("begin");
        let id = db::repo_hosts::resolve_repo_host(&mut tx, ssh_host, ssh_port)
            .await
            .expect("insert repo host");
        tx.commit().await.expect("commit");
        if let Some(key) = key {
            db::repo_hosts::update_repo_host_key(pool, id, key)
                .await
                .expect("pin host key");
        }
    }

    /// A migration whose repository host cannot be reached fails at the rename, before
    /// anything is created, and says which step it was.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_migration_whose_host_cannot_be_reached_fails_at_the_rename(pool: PgPool) {
        let created = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: "unreachable-repo",
                repo_path: "/backup/unreachable",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let repo = db::get_repo_with_passphrase(&pool, created.id)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-migration-test-key");

        let result = rename_and_reinit_repo(RenameAndReinitParams {
            state: &state,
            repo_id: created.id,
            repo: &repo,
            repo_url: "ssh://borg@127.0.0.1:1/backup/unreachable",
            passphrase: "secret",
            target_encryption: BorgEncryption::Repokey,
        })
        .await;

        match result {
            Err(ApiError::BadGateway(message)) => {
                assert!(
                    message.contains("failed to rename old repository"),
                    "{message}"
                );
            }
            other => panic!("expected a bad gateway at the rename, got {other:?}"),
        }
    }

    /// A sync that ran past the warning threshold records a slow-sync event
    /// beside its completion, both about the repository it synced.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_slow_sync_records_a_slow_sync_event_about_its_repository(pool: PgPool) {
        log_repo_sync_completion(
            &pool,
            42,
            "slow-repo",
            "Sync",
            1,
            0,
            SYNC_WARN_DURATION.saturating_add(Duration::from_secs(1)),
        )
        .await;

        let scope = db::SystemEventScope {
            hostnames: None,
            repo_ids: Some(&[42]),
        };
        let mut types: Vec<SystemEventType> =
            db::get_system_events(&pool, 10, shared::types::AcknowledgedFilter::All, scope)
                .await
                .unwrap()
                .into_iter()
                .map(|event| event.event_type)
                .collect();
        types.sort_by_key(ToString::to_string);
        assert_eq!(
            types,
            vec![SystemEventType::RepoSync, SystemEventType::RepoSyncSlow]
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn check_known_repo_host_lets_an_unknown_or_matching_host_through(pool: PgPool) {
        insert_repo_host(&pool, "nas.lan", 22, Some("ssh-ed25519 AAAAPINNED")).await;
        insert_repo_host(&pool, "fresh.lan", 22, None).await;

        check_known_repo_host(&pool, "elsewhere.lan", 2222, "ssh-ed25519 AAAAANY")
            .await
            .expect("an unknown host becomes a new one");
        check_known_repo_host(&pool, "nas.lan", 22, "ssh-ed25519 AAAAPINNED")
            .await
            .expect("the pinned key matches");
        check_known_repo_host(&pool, "fresh.lan", 22, "ssh-ed25519 AAAAFIRST")
            .await
            .expect("a host with no pinned key has nothing to refuse");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn check_known_repo_host_refuses_another_port_or_key(pool: PgPool) {
        insert_repo_host(&pool, "nas.lan", 22, Some("ssh-ed25519 AAAAPINNED")).await;

        let port = check_known_repo_host(&pool, "nas.lan", 2222, "ssh-ed25519 AAAAPINNED").await;
        assert!(
            matches!(&port, Err(ApiError::BadRequest(msg)) if msg.contains("uses SSH port 22")),
            "{port:?}"
        );

        let key = check_known_repo_host(&pool, "nas.lan", 22, "ssh-ed25519 AAAACHANGED").await;
        let Err(ApiError::Conflict(msg)) = key else {
            panic!("expected a conflict, got {key:?}");
        };
        let expected = concat!(
            "nas.lan presents a different SSH host key than the one pinned on its ",
            "repository host; check the host and accept the new key there first",
        );
        assert_eq!(msg, expected);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn moving_a_repository_to_a_known_host_checks_its_pinned_key(pool: PgPool) {
        insert_repo_host(&pool, "nas.lan", 22, Some("ssh-ed25519 AAAAPINNED")).await;
        insert_repo_host(&pool, "fresh.lan", 22, None).await;

        let key = check_move_to_repo_host(&pool, "nas.lan", 22, || async {
            Ok("ssh-ed25519 AAAACHANGED".to_owned())
        })
        .await;
        assert!(matches!(key, Err(ApiError::Conflict(_))), "{key:?}");

        check_move_to_repo_host(&pool, "nas.lan", 22, || async {
            Ok("ssh-ed25519 AAAAPINNED".to_owned())
        })
        .await
        .expect("the pinned key matches");

        // No key to hold it to, or no host yet: nothing is scanned.
        for ssh_host in ["fresh.lan", "unknown.lan"] {
            check_move_to_repo_host(&pool, ssh_host, 22, || async {
                panic!("{ssh_host} has no pinned key, so nothing may be scanned")
            })
            .await
            .expect("a host without a pinned key is joined as before");
        }
    }

    #[tokio::test]
    async fn a_reset_whose_archive_data_cannot_be_deleted_stops_and_clears_the_import() {
        let state =
            crate::test_support::build_test_state(test_helpers::closed_pool().await, b"reset-key");
        let (task_id, _cancel) = state.import_tasks.start(1).await;
        let mut events = state.ui_broadcast.subscribe();

        let reset = reset_repo_archive_data_before_sync(
            &state,
            &state.pool,
            &state.ui_broadcast,
            1,
            task_id,
        )
        .await;

        assert!(
            !reset,
            "the sync must not run on top of archive data it failed to delete"
        );
        let mut saw_data_changed = false;
        while let Ok(event) = events.try_recv() {
            saw_data_changed |= matches!(event, shared::protocol::ServerToUi::DataChanged);
        }
        assert!(saw_data_changed, "the UI is told the import ended");
    }

    /// Resetting and re-syncing a repository that is already syncing is
    /// refused, rather than deleting its archive data under the running sync.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reset_and_sync_is_refused_while_a_sync_runs(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"reset-and-sync-busy");
        let repo_id = crate::test_support::insert_test_repo(&state, "reset-busy").await;
        db::set_repo_importing(&pool, repo_id, true).await.unwrap();

        let result = reset_and_sync_repo(
            State(state),
            admin(),
            Query(SyncQuery { build_index: false }),
            Path(repo_id),
        )
        .await;

        assert!(
            matches!(&result, Err(ApiError::Conflict(msg)) if msg.contains("already in progress")),
            "a second sync is refused"
        );
    }

    /// A fake borg that says which remote borg it was told to run.
    const REMOTE_PATH_BORG: &str =
        "#!/bin/sh\nprintf 'remote=%s\\n' \"${BORG_REMOTE_PATH:-none}\"\n";

    fn admin() -> RequireAdmin {
        RequireAdmin(crate::api::auth::AuthUser {
            user_id: 1,
            username: "admin".to_owned(),
            session_id: None,
            token: None,
        })
    }

    /// A repository on `ssh_host`, a host of `provider`, whose passphrase the
    /// returned state can decrypt.
    async fn provider_repo(
        pool: &PgPool,
        state: &AppState,
        ssh_host: &str,
        ssh_port: i32,
        provider: HostProvider,
    ) -> i64 {
        let passphrase = encrypt_passphrase("pw", &state.encryption_key).unwrap();
        db::insert_repo_for_provider(
            pool,
            &InsertRepoParams {
                name: ssh_host,
                repo_path: "backups/r",
                ssh_user: "u",
                ssh_host,
                ssh_port,
                passphrase_encrypted: &passphrase,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
            Some(provider),
        )
        .await
        .unwrap()
        .id
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_admin_borg_command_runs_the_providers_borg(pool: PgPool) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let state = crate::test_support::build_test_state(pool.clone(), b"exec-remote-borg");
        let repo_id =
            provider_repo(&pool, &state, "ab1.rsync.net", 22, HostProvider::RsyncNet).await;
        let (_dir, _guard) = test_helpers::install_fake_script(REMOTE_PATH_BORG).await;

        let out =
            test_helpers::run_console_list(state, repo_id, crate::test_support::TEST_CLIENT_IP)
                .await;

        assert_eq!(out.stdout.trim(), "remote=borg14");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_admin_borg_command_does_not_see_the_servers_environment(pool: PgPool) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let state = crate::test_support::build_test_state(pool.clone(), b"exec-clean-env");
        let repo_id = provider_repo(
            &pool,
            &state,
            "clean-env.example",
            22,
            HostProvider::Generic,
        )
        .await;
        assert!(
            std::env::var("DATABASE_URL").is_ok(),
            "the server's own DATABASE_URL is set while this test runs"
        );
        let (_dir, _guard) = test_helpers::install_fake_script(
            "#!/bin/sh\nprintf 'db=%s repo=%s pass=%s path=%s\\n' \"${DATABASE_URL:-unset}\" \
             \"${BORG_REPO:+set}\" \"${BORG_PASSPHRASE:-unset}\" \"${PATH:+set}\"\n",
        )
        .await;

        let out =
            test_helpers::run_console_list(state, repo_id, crate::test_support::TEST_CLIENT_IP)
                .await;

        assert_eq!(out.stdout.trim(), "db=unset repo=set pass=pw path=set");
    }

    /// Runs the import of a repository on `ssh_host` whose encryption is still
    /// to be detected, with `key_dir` as `SSH_KEY_DIR`.
    async fn run_deferred_import(
        state: &AppState,
        repo_id: i64,
        key_dir: std::path::PathBuf,
        ssh_host: &str,
        ssh_port: u16,
        provider: HostProvider,
    ) {
        let (task_id, _cancel) = state.import_tasks.start(repo_id).await;
        let op_guard = set_server_sync_op(state, repo_id).await;
        let work = InitialImportWork {
            pool: &state.pool,
            encryption_key: state.encryption_key,
            ui_broadcast: &state.ui_broadcast,
            state_repo_lock: state.repo_lock.clone(),
            task_state: state,
            repo_id,
            task_id,
            need_borg_info: true,
            bg_repo_url: &format!("ssh://u@{ssh_host}:{ssh_port}/backups/r"),
            bg_passphrase: "pw",
            bg_ssh_host: ssh_host,
            bg_ssh_port: ssh_port,
            bg_ssh_host_key: "ssh-ed25519 AAAA",
            bg_provider: provider,
            op_guard: &op_guard,
        };
        crate::ssh::TEST_KEY_DIR
            .scope(key_dir, run_initial_import_work(work))
            .await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_deferred_import_detects_encryption_with_the_providers_borg(pool: PgPool) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let state = crate::test_support::build_test_state(pool.clone(), b"import-remote-borg");
        let repo_id = provider_repo(
            &pool,
            &state,
            "u1.your-storagebox.de",
            23,
            HostProvider::Hetzner,
        )
        .await;
        let seen = tempfile::tempdir().unwrap();
        let seen_file = seen.path().join("remote");
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"${{BORG_REMOTE_PATH:-none}}\" > {}\nprintf \
             '{{\"encryption\":{{\"mode\":\"repokey-blake2\"}}}}'\n",
            seen_file.display()
        );
        let (_dir, _guard) = test_helpers::install_fake_script(&script).await;
        run_deferred_import(
            &state,
            repo_id,
            seen.path().join("keys"),
            "u1.your-storagebox.de",
            23,
            HostProvider::Hetzner,
        )
        .await;

        assert_eq!(
            tokio::fs::read_to_string(&seen_file).await.unwrap(),
            "borg-1.4"
        );
    }

    /// Prints one archive for the repository, and no files for the archive.
    const ONE_ARCHIVE_BORG: &str = r#"#!/bin/sh
case "$*" in
  list*::*) ;;
  list*) echo '{"archives": [{
    "name": "web-1", "id": "aa", "hostname": "web",
    "start": "2026-06-01T10:00:00.000000", "end": "2026-06-01T10:09:00.000000"
  }]}' ;;
  info*) echo '{
    "encryption": {"mode": "repokey-blake2"}, "archives": [],
    "cache": {"stats": {"total_size": 9, "total_csize": 8, "unique_csize": 7}}
  }' ;;
esac
"#;

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn importing_a_repository_with_archives_indexes_them_and_ends(pool: PgPool) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let state = crate::test_support::build_test_state(pool.clone(), b"import-with-archives");
        let repo_id =
            provider_repo(&pool, &state, "archives.example", 22, HostProvider::Generic).await;
        db::set_repo_importing(&pool, repo_id, true).await.unwrap();
        let (dir, _guard) = test_helpers::install_fake_script(ONE_ARCHIVE_BORG).await;

        // The import holds the repository's lock, so indexing must not wait
        // for it.
        let import = run_deferred_import(
            &state,
            repo_id,
            dir.path().join("keys"),
            "archives.example",
            22,
            HostProvider::Generic,
        );
        tokio::time::timeout(std::time::Duration::from_secs(30), import)
            .await
            .expect("the import ends");

        let repo = db::get_repo_with_stats(&pool, repo_id).await.unwrap();
        assert!(!repo.importing);
        assert_eq!(repo.import_error, None);
        let indexed = crate::archive_index::list_indexed_archive_names(&pool, repo_id)
            .await
            .unwrap();
        assert_eq!(indexed, ["web-1".to_owned()].into());
        assert!(state.repo_lock.try_acquire(repo_id).await.is_some());
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_import_never_starts_borg_without_the_pinned_host_key(pool: PgPool) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let state = crate::test_support::build_test_state(pool.clone(), b"import-pinned-key");
        let repo_id =
            provider_repo(&pool, &state, "pinned.example", 22, HostProvider::Generic).await;
        db::update_repo_ssh_host_key(&pool, repo_id, "ssh-ed25519 AAAA")
            .await
            .unwrap();
        let (dir, _guard) =
            test_helpers::install_fake_script("#!/bin/sh\n: > \"$0.started\"\n").await;
        // No directory can be made below a file.
        run_deferred_import(
            &state,
            repo_id,
            dir.path().join("borg/keys"),
            "pinned.example",
            22,
            HostProvider::Generic,
        )
        .await;

        let started = tokio::fs::try_exists(dir.path().join("borg.started")).await;
        assert!(!started.unwrap());
        let repo = db::get_repo_with_stats(&pool, repo_id).await.unwrap();
        let error = repo.import_error;
        assert!(
            error.as_ref().is_some_and(|e| e.contains("known_hosts")),
            "{error:?}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_encryption_migration_that_cannot_reach_the_host_renames_nothing(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"migrate-remote-borg");
        let repo_id = provider_repo(&pool, &state, "127.0.0.1", 1, HostProvider::Generic).await;
        let repo = db::get_repo_with_passphrase(&pool, repo_id).await.unwrap();

        let result = rename_and_reinit_repo(RenameAndReinitParams {
            state: &state,
            repo_id,
            repo: &repo,
            repo_url: "ssh://u@127.0.0.1:1/backups/r",
            passphrase: "pw",
            target_encryption: BorgEncryption::Repokey,
        })
        .await;

        assert!(
            matches!(&result, Err(ApiError::BadGateway(m)) if m.contains("failed to rename")),
            "{result:?}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_edit_sets_keeps_or_clears_the_sync_schedule(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"sync-schedule-edit");
        let admin = crate::test_support::insert_auth_user(&pool, "editor").await;
        let repo_id = crate::test_support::insert_test_repo(&state, "synced").await;
        let nightly = Some("0 5 * * *".to_owned());

        for (sync_schedule, stored) in [
            (Some(nightly.clone()), nightly.clone()),
            (None, nightly),
            (Some(None), None),
        ] {
            let Json(updated) = update_repo(
                State(state.clone()),
                RequireAdmin(admin.clone()),
                crate::test_support::TEST_CLIENT_IP,
                Path(repo_id),
                ApiJson(UpdateRepoRequest {
                    name: None,
                    repo_path: "/backups/synced".to_owned(),
                    ssh_user: "backup".to_owned(),
                    ssh_host: "storage.local".to_owned(),
                    ssh_port: None,
                    compression: None,
                    encryption: None,
                    enabled: None,
                    sync_schedule,
                }),
            )
            .await
            .unwrap();

            assert_eq!(updated.sync_schedule, stored);
            let row = db::get_repo_by_id(&pool, repo_id).await.unwrap();
            assert_eq!(row.sync_schedule, stored);
        }
    }
}
