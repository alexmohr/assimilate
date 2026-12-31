// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::PathBuf;

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use shared::{
    protocol::ServerToUi,
    responses::{AgentChannelKeyResponse, RepoRef},
    ssh::{SshKeyRegeneratedResponse, SshPublicKeysResponse},
};
use sqlx::PgPool;

use super::{
    deploy::{
        agent_binary_dir, query_available_agent_version, signed_agent_available,
        signed_windows_agent_available,
    },
    helpers::{self, MaxLen},
};
use crate::{
    AppState,
    api::auth::{AuthUser, RequireAdmin},
    cookies::CookieSecurity,
    db,
    error::ApiError,
    repo_jobs,
    settings::{
        BackupStallTimeout, BorgQueryTimeout, Bounded, BoundedSetting, DumpStallTimeout, MaxJobs,
        MaxJobsPerAgent, MaxJobsPerRepoHost, RetentionDays, StartedRunLimit,
    },
};

/// The admin key's `authorized_keys` line, generating the key first if the
/// server has none yet.
async fn admin_public_key() -> Result<String, ApiError> {
    crate::ssh::keys::ensure_admin_line()
        .await
        .map_err(ApiError::admin_action_failed(
            "failed to load the admin SSH key",
        ))
}

fn ssh_key_dir() -> PathBuf {
    PathBuf::from(std::env::var("SSH_KEY_DIR").unwrap_or_else(|_| "/app/ssh".to_string()))
}

#[utoipa::path(
    get,
    path = "/api/system/ssh-public-key",
    tag = "System",
    operation_id = "getSshPublicKey",
    responses(
        (status = 200, description = "SSH public keys", body = SshPublicKeysResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Get the server's SSH public keys: the repository key the agents borrow,
/// and the admin key the server logs in to agent hosts with.
///
/// # Errors
///
/// Returns [`ApiError::AdminActionFailed`] if a key cannot be read or stored.
pub async fn ssh_public_key(_admin: RequireAdmin) -> Result<Json<SshPublicKeysResponse>, ApiError> {
    let pub_path = ssh_key_dir().join("id_ed25519.pub");

    let public_key = tokio::fs::read_to_string(&pub_path)
        .await
        .map_err(ApiError::admin_action_failed("cannot read SSH public key"))?;

    Ok(Json(SshPublicKeysResponse {
        public_key: public_key.trim().to_string(),
        admin_public_key: admin_public_key().await?,
    }))
}

#[utoipa::path(
    get,
    path = "/api/system/agent-channel-key",
    tag = "System",
    operation_id = "getAgentChannelKey",
    responses(
        (status = 200, description = "The agent channel key", body = AgentChannelKeyResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get the public key agents pin for their encrypted channel. It is public:
/// any signed-in user may read it, so whoever sets up an agent can configure
/// `BORG_SERVER_KEY`.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if the key cannot be derived.
pub fn agent_channel_key(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> impl std::future::Future<Output = Result<Json<AgentChannelKeyResponse>, ApiError>> {
    std::future::ready(
        state
            .channel_keys
            .current()
            .public_key()
            .map(|key| {
                Json(AgentChannelKeyResponse {
                    public_key: key.to_string(),
                    fingerprint: key.fingerprint(),
                })
            })
            .map_err(|e| ApiError::Internal(e.to_string())),
    )
}

#[utoipa::path(
    post,
    path = "/api/system/ssh-regenerate-key",
    tag = "System",
    operation_id = "regenerateSshKey",
    responses(
        (status = 200, description = "New SSH public key", body = SshKeyRegeneratedResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 500, description = "Key generation failed"),
    )
)]
/// Regenerate the server's repository SSH key pair, the one the agents borrow.
///
/// The new key replaces the old one in the server's SSH agent too, so borg on
/// the agents signs with it at once. The answer says whether that worked, and
/// names the append-only repositories, whose hosts restrict only the old key
/// until append-only is reapplied.
///
/// # Errors
///
/// Returns [`ApiError::AdminActionFailed`] if a key cannot be read or stored.
/// The old key is then left in place.
pub async fn ssh_regenerate_key(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<SshKeyRegeneratedResponse>, ApiError> {
    // Everything the response needs besides the new key is read before the
    // old key is touched: once it is replaced, the request must not fail.
    let admin_public_key = admin_public_key().await?;
    let append_only_repos = db::append_only::list_append_only_repos(&state.pool)
        .await?
        .into_iter()
        .map(|(id, name)| RepoRef { id, name })
        .collect();

    let agent_socket = shared::ssh::agent_socket(std::env::var("SSH_AUTH_SOCK").ok());
    let (regenerated, ssh_agent) =
        crate::ssh::backup_key::regenerate_and_reload(&ssh_key_dir(), agent_socket.as_deref())
            .await
            .map_err(ApiError::admin_action_failed(
                "failed to regenerate the SSH key",
            ))?;
    let fingerprint = crate::ssh::keys::fingerprint(regenerated.public_key());
    tracing::info!(%fingerprint, "SSH keypair regenerated");

    Ok(Json(SshKeyRegeneratedResponse {
        public_key: regenerated.authorized_line().to_owned(),
        admin_public_key,
        ssh_agent,
        append_only_repos,
    }))
}

#[utoipa::path(
    post,
    path = "/api/system/ssh-regenerate-admin-key",
    tag = "System",
    operation_id = "regenerateAdminSshKey",
    responses(
        (status = 200, description = "New SSH public keys", body = SshPublicKeysResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 500, description = "Key generation failed"),
    )
)]
/// Regenerate the server's admin SSH key, the one it logs in to agent hosts
/// with. Agent hosts accept the server again once the new key is deployed to
/// them.
///
/// # Errors
///
/// Returns [`ApiError::AdminActionFailed`] if a key cannot be read or stored.
pub async fn ssh_regenerate_admin_key(
    _admin: RequireAdmin,
) -> Result<Json<SshPublicKeysResponse>, ApiError> {
    // Read before the admin key is replaced: once it is, the request must not
    // fail.
    let public_key = tokio::fs::read_to_string(ssh_key_dir().join("id_ed25519.pub"))
        .await
        .map_err(ApiError::admin_action_failed("cannot read SSH public key"))?;
    let key = crate::ssh::keys::regenerate_admin_key()
        .await
        .map_err(ApiError::admin_action_failed("cannot renew admin SSH key"))?;
    let admin_public_key = crate::ssh::keys::admin_authorized_line(&key)
        .map_err(|e| ApiError::AdminActionFailed(e.to_string()))?;

    let fingerprint = crate::ssh::keys::fingerprint(key.public_key());
    tracing::info!(%fingerprint, "admin SSH key regenerated");

    Ok(Json(SshPublicKeysResponse {
        public_key: public_key.trim().to_string(),
        admin_public_key,
    }))
}

/// Current system settings.
#[derive(Serialize, utoipa::ToSchema)]
pub struct SettingsResponse {
    /// Number of days to retain backup data.
    pub retention_days: i64,
    /// Number of days to retain backup reports.
    pub report_retention_days: i64,
    /// Number of days to retain failed backup reports.
    pub failed_report_retention_days: i64,
    /// Number of days to retain system events.
    pub system_event_retention_days: i64,
    /// Number of days to retain notification delivery-attempt history.
    pub notification_delivery_retention_days: i64,
    /// Number of days to retain a run's power-management event timeline.
    pub run_event_retention_days: i64,
    /// Number of days an archive's content index is kept after it was last
    /// indexed or browsed. `0` keeps every index forever.
    pub archive_index_retention_days: i64,
    /// System timezone (e.g. "UTC").
    pub timezone: String,
    /// Timeout in seconds for borg query operations.
    pub borg_query_timeout_secs: u64,
    /// How long an agent's `borg create` may go without progress before the
    /// agent stops it, in seconds.
    pub backup_stall_timeout_secs: u64,
    /// How long a database dump may go without sending data before the agent
    /// stops the backup, in seconds.
    pub dump_stall_timeout_secs: u64,
    /// How long a backup run may stay running before the server stops it
    /// and marks it failed, in hours.
    pub started_run_limit_hours: u64,
    /// How many jobs run at the same time on the whole server; `0` is no limit.
    pub max_concurrent_jobs: u64,
    /// How many jobs run at the same time per host that holds repositories;
    /// `0` is no limit.
    pub max_concurrent_jobs_per_repo_host: u64,
    /// How many jobs run at the same time per agent; `0` is no limit.
    pub max_concurrent_jobs_per_agent: u64,
    /// Whether session cookies carry the `Secure` flag and responses send
    /// `Strict-Transport-Security`. Read-only: set by the
    /// `ASSIMILATE_SECURE_COOKIES` environment variable at startup.
    pub secure_cookies: bool,
    /// Idle timeout for user sessions in minutes. `None` if the setting has
    /// never been configured (the effective default is still enforced).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_idle_timeout_minutes: Option<i64>,
    /// Base URL (scheme + host, no trailing slash, e.g. `https://backups.example.com`) used
    /// to build absolute deep links -- such as an Activity Log link on a failed backup --
    /// in email and webhook notifications. `None` when not configured, in which case those
    /// notifications omit the link. Web push notifications don't need this: the browser
    /// resolves their relative links against its own origin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

/// Reads the effective system settings back from the database. Used by both
/// the GET and PUT handlers so the PUT response always reflects what was
/// actually persisted, rather than echoing back request fields that may not
/// have been provided (and therefore not written).
async fn fetch_settings_response(
    pool: &PgPool,
    cookie_security: CookieSecurity,
) -> Result<SettingsResponse, ApiError> {
    let legacy = db::get_parsed_setting::<i64>(pool, "retention_days").await?;
    let retention_days = legacy.unwrap_or(7);

    let report_retention_days = db::get_parsed_setting::<i64>(pool, "report_retention_days")
        .await?
        .unwrap_or(0);

    let failed_report_retention_days =
        db::get_parsed_setting::<i64>(pool, "failed_report_retention_days")
            .await?
            .or(legacy)
            .unwrap_or(365);

    let system_event_retention_days =
        db::get_parsed_setting::<i64>(pool, "system_event_retention_days")
            .await?
            .or(legacy)
            .unwrap_or(90);

    let notification_delivery_retention_days =
        db::get_parsed_setting::<i64>(pool, "notification_delivery_retention_days")
            .await?
            .or(legacy)
            .unwrap_or(30);

    let run_event_retention_days = db::get_parsed_setting::<i64>(pool, "run_event_retention_days")
        .await?
        .or(legacy)
        .unwrap_or(90);

    let archive_index_retention_days =
        db::get_parsed_setting::<i64>(pool, crate::archive_index::eviction::RETENTION_SETTING)
            .await?
            .unwrap_or(0);

    let timezone = db::get_schedule_timezone(pool).await?;

    let borg_query_timeout_secs = BorgQueryTimeout::load(pool).await?.as_secs();
    let backup_stall_timeout_secs = BackupStallTimeout::load(pool).await?.get();
    let dump_stall_timeout_secs = DumpStallTimeout::load(pool).await?.get();
    let started_run_limit_hours = StartedRunLimit::load(pool).await?.get();
    let max_concurrent_jobs = MaxJobs::load(pool).await?.get();
    let max_concurrent_jobs_per_repo_host = MaxJobsPerRepoHost::load(pool).await?.get();
    let max_concurrent_jobs_per_agent = MaxJobsPerAgent::load(pool).await?.get();

    let session_idle_timeout_minutes =
        db::get_parsed_setting::<i64>(pool, "session_idle_timeout_minutes").await?;

    let public_url = db::get_setting(pool, "public_url")
        .await?
        .filter(|s| !s.is_empty());

    Ok(SettingsResponse {
        retention_days,
        report_retention_days,
        failed_report_retention_days,
        system_event_retention_days,
        notification_delivery_retention_days,
        run_event_retention_days,
        archive_index_retention_days,
        timezone: timezone.iana_name().unwrap_or("UTC").to_owned(),
        borg_query_timeout_secs,
        backup_stall_timeout_secs,
        dump_stall_timeout_secs,
        started_run_limit_hours,
        max_concurrent_jobs,
        max_concurrent_jobs_per_repo_host,
        max_concurrent_jobs_per_agent,
        secure_cookies: cookie_security.is_secure(),
        session_idle_timeout_minutes,
        public_url,
    })
}

#[utoipa::path(
    get,
    path = "/api/system/settings",
    tag = "System",
    operation_id = "getSettings",
    responses(
        (status = 200, description = "System settings", body = SettingsResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Get system settings.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_settings(
    _admin: RequireAdmin,
    State(state): State<AppState>,
) -> Result<Json<SettingsResponse>, ApiError> {
    Ok(Json(
        fetch_settings_response(&state.pool, state.cookie_security).await?,
    ))
}

/// Request payload for updating system settings.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateSettingsRequest {
    /// Number of days to retain backup data, from 0 to
    /// [`RetentionDays::MAX_DAYS`] (as are the `*_retention_days` fields).
    pub retention_days: i64,
    /// Number of days to retain backup reports.
    pub report_retention_days: Option<i64>,
    /// Number of days to retain failed backup reports.
    pub failed_report_retention_days: Option<i64>,
    /// Number of days to retain system events.
    pub system_event_retention_days: Option<i64>,
    /// Number of days to retain notification delivery-attempt history.
    pub notification_delivery_retention_days: Option<i64>,
    /// Number of days to retain a run's power-management event timeline.
    pub run_event_retention_days: Option<i64>,
    /// Number of days an archive's content index is kept after it was last
    /// indexed or browsed. `0` keeps every index forever.
    pub archive_index_retention_days: Option<i64>,
    /// New timezone (e.g. `"America/New_York"`).
    pub timezone: Option<String>,
    /// Timeout in seconds for borg query operations, from 1 to
    /// [`BorgQueryTimeout::MAX_SECS`] (a week).
    pub borg_query_timeout_secs: Option<u64>,
    /// How long an agent's `borg create` may go without progress before the
    /// agent stops it, in seconds, from 900 (15 minutes) to 604800 (a week).
    /// Sent to every connected agent when it changes.
    pub backup_stall_timeout_secs: Option<u64>,
    /// How long a database dump may go without sending data before the agent
    /// stops the backup, in seconds, from 900 (15 minutes) to 604800 (a week).
    /// Sent to every connected agent when it changes.
    pub dump_stall_timeout_secs: Option<u64>,
    /// How long a backup run may stay running before the server stops it
    /// and marks it failed, in hours, from 1 to 720 (30 days).
    pub started_run_limit_hours: Option<u64>,
    /// How many jobs run at the same time on the whole server; `0` is no limit, 1000 the most.
    pub max_concurrent_jobs: Option<u64>,
    /// How many jobs run at the same time per host that holds repositories;
    /// `0` is no limit, 1000 the most.
    pub max_concurrent_jobs_per_repo_host: Option<u64>,
    /// How many jobs run at the same time per agent; `0` is no limit, 1000 the most.
    pub max_concurrent_jobs_per_agent: Option<u64>,
    /// Idle timeout for user sessions in minutes, must be positive. `None`
    /// leaves the current value unchanged; the timeout cannot be disabled.
    pub session_idle_timeout_minutes: Option<i64>,
    /// New base URL for notification deep links (e.g. `https://backups.example.com`), or an
    /// empty string to clear it. `None` leaves the current value unchanged.
    pub public_url: Option<String>,
}

/// Validates a requested `public_url`, returning the value to store: its bare
/// origin, or an empty string (which clears the setting).
fn parse_public_url(public_url: &str) -> Result<String, ApiError> {
    if public_url.is_empty() {
        return Ok(String::new());
    }

    let parsed = reqwest::Url::parse(public_url)
        .map_err(|e| ApiError::BadRequest(format!("invalid public_url: {e}")))?;
    if matches!(
        crate::notifications::net::Scheme::from(parsed.scheme()),
        crate::notifications::net::Scheme::Other(_)
    ) {
        return Err(ApiError::BadRequest(
            "public_url must use http or https".to_string(),
        ));
    }
    if !matches!(parsed.path(), "" | "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(ApiError::BadRequest(
            "public_url must be a bare origin (scheme://host[:port]) with no path, query, \
             fragment, or credentials"
                .to_string(),
        ));
    }
    Ok(parsed.origin().ascii_serialization())
}

#[utoipa::path(
    put,
    path = "/api/system/settings",
    tag = "System",
    operation_id = "updateSettings",
    request_body = UpdateSettingsRequest,
    responses(
        (status = 200, description = "Updated settings", body = SettingsResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Update system settings.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn update_settings(
    _admin: RequireAdmin,
    State(state): State<AppState>,
    Json(body): Json<UpdateSettingsRequest>,
) -> Result<Json<SettingsResponse>, ApiError> {
    let retention_days = RetentionDays::parse("retention_days", body.retention_days)?;
    let retention_fields = [
        ("report_retention_days", body.report_retention_days),
        (
            "failed_report_retention_days",
            body.failed_report_retention_days,
        ),
        (
            "system_event_retention_days",
            body.system_event_retention_days,
        ),
        (
            "notification_delivery_retention_days",
            body.notification_delivery_retention_days,
        ),
        ("run_event_retention_days", body.run_event_retention_days),
        (
            crate::archive_index::eviction::RETENTION_SETTING,
            body.archive_index_retention_days,
        ),
    ]
    .into_iter()
    .filter_map(|(key, days)| days.map(|days| RetentionDays::parse(key, days).map(|d| (key, d))))
    .collect::<Result<Vec<_>, _>>()?;

    // Before parsing, so an oversized value is never echoed back in the
    // "invalid timezone" error.
    helpers::validate_opt_max_len(body.timezone.as_deref(), "timezone", MaxLen::Name)?;
    helpers::validate_opt_max_len(body.public_url.as_deref(), "public_url", MaxLen::Url)?;

    if let Some(ref timezone) = body.timezone
        && !timezone.is_empty()
    {
        jiff::tz::TimeZone::get(timezone)
            .map_err(|_| ApiError::BadRequest(format!("invalid timezone: {timezone}")))?;
    }

    let borg_query_timeout = body
        .borg_query_timeout_secs
        .map(BorgQueryTimeout::try_from)
        .transpose()?;

    let backup_stall_timeout = body
        .backup_stall_timeout_secs
        .map(BackupStallTimeout::try_from)
        .transpose()?;
    let dump_stall_timeout = body
        .dump_stall_timeout_secs
        .map(DumpStallTimeout::try_from)
        .transpose()?;
    let started_run_limit = body
        .started_run_limit_hours
        .map(StartedRunLimit::try_from)
        .transpose()?;
    let job_limits = RequestedJobLimits::parse(&body)?;

    // Checked with the others, before anything is written, so a rejected
    // request leaves every setting as it was.
    if let Some(v) = body.session_idle_timeout_minutes
        && v < 1
    {
        return Err(ApiError::BadRequest(
            "session_idle_timeout_minutes must be positive".to_string(),
        ));
    }

    let public_url = body
        .public_url
        .as_deref()
        .map(parse_public_url)
        .transpose()?;

    db::set_setting(&state.pool, "retention_days", &retention_days.to_string()).await?;

    for (key, days) in retention_fields {
        db::set_setting(&state.pool, key, &days.to_string()).await?;
    }

    // Unlike the retention fields above, an omitted `timezone`/
    // `borg_query_timeout_secs` must leave the persisted value untouched
    // rather than silently resetting it -- these used to be written
    // unconditionally via `.unwrap_or(default)`, which clobbered the
    // existing setting on any partial PUT that omitted them.
    if let Some(timezone) = body.timezone {
        db::set_setting(&state.pool, "timezone", &timezone).await?;
    }

    if let Some(borg_query_timeout) = borg_query_timeout {
        borg_query_timeout.store(&state.pool).await?;
    }

    if let Some(started_run_limit) = started_run_limit {
        started_run_limit.store(&state.pool).await?;
    }

    job_limits.store(&state).await?;

    let stall_changed = store_changed(&state.pool, backup_stall_timeout).await?;
    let dump_stall_changed = store_changed(&state.pool, dump_stall_timeout).await?;
    if stall_changed || dump_stall_changed {
        // Agents read the limits from their configuration. Assembling one
        // can scan a repository host's key, so the response does not
        // wait for it.
        let push_state = state.clone();
        state.background_task_tracker.spawn_tracked(async move {
            for agent_id in push_state.registry.connected_agents().await {
                crate::config_assembler::push_config_to_agent(&push_state, agent_id).await;
            }
        });
    }

    if let Some(v) = body.session_idle_timeout_minutes {
        db::set_setting(&state.pool, "session_idle_timeout_minutes", &v.to_string()).await?;
    }

    if let Some(public_url) = public_url {
        db::set_setting(&state.pool, "public_url", &public_url).await?;
    }

    // Refresh the cached session idle timeout
    state.reload_session_idle_timeout().await;

    Ok(Json(
        fetch_settings_response(&state.pool, state.cookie_security).await?,
    ))
}

/// The limits on jobs that run at the same time, as far as a request sets
/// them.
struct RequestedJobLimits {
    overall: Option<MaxJobs>,
    per_repo_host: Option<MaxJobsPerRepoHost>,
    per_agent: Option<MaxJobsPerAgent>,
}

impl RequestedJobLimits {
    fn parse(body: &UpdateSettingsRequest) -> Result<Self, ApiError> {
        Ok(Self {
            overall: body
                .max_concurrent_jobs
                .map(MaxJobs::try_from)
                .transpose()?,
            per_repo_host: body
                .max_concurrent_jobs_per_repo_host
                .map(MaxJobsPerRepoHost::try_from)
                .transpose()?,
            per_agent: body
                .max_concurrent_jobs_per_agent
                .map(MaxJobsPerAgent::try_from)
                .transpose()?,
        })
    }

    /// Stores them and holds the job queue to them from now on.
    async fn store(self, state: &AppState) -> Result<(), ApiError> {
        store_changed(&state.pool, self.overall).await?;
        store_changed(&state.pool, self.per_repo_host).await?;
        store_changed(&state.pool, self.per_agent).await?;
        state.repo_lock.jobs().refresh_limits(&state.pool).await;
        Ok(())
    }
}

/// Stores `requested`, if there is one; `true` when that changed the setting.
async fn store_changed<B: Bounded + Copy + PartialEq>(
    pool: &sqlx::PgPool,
    requested: Option<BoundedSetting<B>>,
) -> Result<bool, ApiError> {
    let Some(requested) = requested else {
        return Ok(false);
    };
    let previous = BoundedSetting::<B>::load(pool).await?;
    let changed = previous != requested;
    requested.store(pool).await?;
    Ok(changed)
}

/// `PostgreSQL` storage usage breakdown.
#[derive(Serialize, utoipa::ToSchema)]
pub struct DatabaseStorageResponse {
    /// Total database size in bytes.
    pub database_bytes: i64,
    /// Size consumed by non-application objects (indexes, system tables).
    pub other_bytes: i64,
    /// Per-relation size breakdown.
    pub relations: Vec<db::DatabaseRelationSizeRow>,
}

#[utoipa::path(
    get,
    path = "/api/system/database-storage",
    tag = "System",
    operation_id = "getDatabaseStorage",
    responses(
        (status = 200, description = "Database storage breakdown", body = DatabaseStorageResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Get `PostgreSQL` storage usage by application table.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_database_storage(
    _admin: RequireAdmin,
    State(state): State<AppState>,
) -> Result<Json<DatabaseStorageResponse>, ApiError> {
    let (database_bytes, relations) = db::get_database_storage(&state.pool).await?;
    let relation_bytes = relations
        .iter()
        .map(|relation| relation.total_bytes)
        .sum::<i64>();

    Ok(Json(DatabaseStorageResponse {
        database_bytes,
        other_bytes: database_bytes.saturating_sub(relation_bytes),
        relations,
    }))
}

/// Server and agent version information.
#[derive(Serialize, utoipa::ToSchema)]
pub struct VersionResponse {
    /// Server version string.
    pub server_version: String,
    /// Git SHA of the server build.
    pub server_git_sha: String,
    /// Build timestamp.
    pub build_timestamp: String,
    /// Number of Git commits for the server build.
    pub server_commit_count: Option<u32>,
    /// Latest available agent version.
    pub agent_version: Option<String>,
    /// Whether the server carries a signature beside the agent build it
    /// offers, which agents need to update themselves.
    pub signed_agent_available: bool,
    /// Whether the server carries the signed Windows package, which Windows
    /// agents need to update themselves.
    pub signed_windows_agent_available: bool,
}

#[utoipa::path(
    get,
    path = "/api/system/version",
    tag = "System",
    operation_id = "getVersion",
    responses(
        (status = 200, description = "Version information", body = VersionResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Get server and agent version information.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_version(_admin: RequireAdmin) -> Result<Json<VersionResponse>, ApiError> {
    let binary_dir = agent_binary_dir().await;
    let agent_version = query_available_agent_version(&binary_dir).await;
    let signed_agent_available = signed_agent_available(&binary_dir).await;
    let signed_windows_agent_available = signed_windows_agent_available(&binary_dir).await;

    let git_sha = option_env!("GIT_SHA").unwrap_or_default();
    let server_version = if git_sha.is_empty() {
        env!("APP_VERSION").to_owned()
    } else {
        format!("{}+{}", env!("APP_VERSION"), git_sha)
    };
    let build_timestamp = option_env!("BUILD_TIMESTAMP").unwrap_or("unknown");
    let server_commit_count = option_env!("GIT_COMMIT_COUNT")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0);

    Ok(Json(VersionResponse {
        server_version,
        server_git_sha: git_sha.to_owned(),
        build_timestamp: build_timestamp.to_owned(),
        server_commit_count,
        agent_version,
        signed_agent_available,
        signed_windows_agent_available,
    }))
}

/// Result of a system reset operation.
#[derive(Serialize, utoipa::ToSchema)]
pub struct SystemResetResponse {
    /// Number of backup reports cancelled.
    pub cancelled_backups: u64,
    /// Number of agents notified of the reset.
    pub notified_agents: usize,
}

#[utoipa::path(
    post,
    path = "/api/system/reset",
    tag = "System",
    operation_id = "resetSystem",
    responses(
        (status = 200, description = "Reset complete", body = SystemResetResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Cancel all running and pending backups on all agents.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn reset_system(
    _admin: RequireAdmin,
    State(state): State<AppState>,
) -> Result<Json<SystemResetResponse>, ApiError> {
    let repos = db::list_all_repos(&state.pool).await?;
    let agents = state.registry.connected_agents().await;
    let notified_agents = agents.len();

    for agent_id in &agents {
        for repo in &repos {
            if let Err(e) =
                repo_jobs::send_cancel(&state.pool, &state.registry, *agent_id, repo.id).await
            {
                tracing::warn!(
                    agent_id = *agent_id,
                    repo_id = repo.id,
                    error = %e,
                    "failed to send CancelBackup during system reset"
                );
            }
        }
    }

    crate::mounts::stop_all(&state).await;

    let cancelled_backups = db::cancel_all_active_backups(&state.pool).await?;
    state.ui_broadcast.stop_all_active_backups();

    // Force-clear the in-memory op tracker so the UI stops showing stuck
    // spinners, then broadcast the idle state for every affected repo.
    let cleared_repos = state.repo_op_tracker.clear_all().await;
    for repo_id in cleared_repos {
        state
            .ui_broadcast
            .send(ServerToUi::RepoOpChanged { repo_id, op: None });
    }

    // Replace the per-repo lock map with a clean slate. Tasks that are stuck
    // waiting inside a borg operation continue to hold their old OwnedMutexGuard
    // (which is now orphaned), but any new acquire() call gets a fresh mutex,
    // so new schedule runs are no longer blocked by the stuck tasks.
    state.repo_lock.force_reset().await;

    tracing::info!(
        cancelled_backups,
        notified_agents,
        "system reset performed by admin"
    );

    Ok(Json(SystemResetResponse {
        cancelled_backups,
        notified_agents,
    }))
}

#[cfg(test)]
mod tests {
    use shared::{protocol::ServerToAgent, time::Timestamp, types::RepoId};
    use sqlx::PgPool;

    use super::*;
    use crate::test_support::{
        build_test_state, insert_auth_user, insert_test_repo, jobs_on_record, test_channel_key,
    };

    /// The reset cancels every in-flight report and announces each backup the
    /// UI still shows as running as stopped, so no progress card is left
    /// behind.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reset_cancels_running_backups_and_clears_their_cards(pool: PgPool) {
        let admin = insert_auth_user(&pool, "reset-admin").await;
        let state = build_test_state(pool.clone(), b"system-reset-test");
        let agent = db::insert_agent(&pool, "reset-host", None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: "reset-repo",
                repo_path: "/backups/reset",
                ssh_user: "user",
                ssh_host: "host.local",
                ssh_port: 22,
                passphrase_encrypted: b"not-a-real-ciphertext",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap()
        .id;
        db::insert_backup_started(&pool, agent.id, repo_id, None, Timestamp::now(), None, None)
            .await
            .unwrap();
        state
            .ui_broadcast
            .set_active_backup(crate::ws::ui_broadcast::ActiveBackupSnapshot {
                hostname: "reset-host".to_owned(),
                agent_id: agent.id,
                target_name: "reset-repo".to_owned(),
                archive_name: None,
                schedule_id: None,
                repo_id,
                progress_line: None,
                hook_lines: std::collections::VecDeque::new(),
                started_at: Timestamp::now(),
            });
        let mut ui = state.ui_broadcast.subscribe();

        let Json(response) = reset_system(RequireAdmin(admin), State(state.clone()))
            .await
            .unwrap();

        assert_eq!(response.cancelled_backups, 1);
        assert!(state.ui_broadcast.current_active_backups().is_empty());
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            ServerToUi::BackupStopped { repo_id: r, .. } if *r == repo_id
        )));
    }

    /// A connected agent that was handed a backup, and what it was sent.
    async fn agent_with_a_backup(
        pool: &PgPool,
    ) -> (AppState, i64, tokio::sync::mpsc::Receiver<ServerToAgent>) {
        let state = build_test_state(pool.clone(), b"system-reset-test");
        let agent_id = db::insert_agent(pool, "reset-host", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let repo_id = insert_test_repo(&state, "reset-repo").await;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        state
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        let backup = ServerToAgent::RunBackupNow {
            repo_id: RepoId(repo_id),
            schedule_id: None,
            request_id: None,
            run_id: None,
        };
        repo_jobs::send(pool, &state.registry, agent_id, backup)
            .await
            .unwrap();
        (state, agent_id, rx)
    }

    /// The reset ends a connected agent's backup, and with it the logins the
    /// SSH relay signs for it, but for those of the cleanup.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reset_ends_the_jobs_of_connected_agents(pool: PgPool) {
        let admin = insert_auth_user(&pool, "reset-admin").await;
        let (state, agent_id, mut rx) = agent_with_a_backup(&pool).await;

        let Json(response) = reset_system(RequireAdmin(admin), State(state))
            .await
            .unwrap();

        assert_eq!(response.notified_agents, 1);
        assert!(matches!(
            rx.recv().await,
            Some(ServerToAgent::RunBackupNow { .. })
        ));
        assert!(matches!(
            rx.recv().await,
            Some(ServerToAgent::CancelBackup { .. })
        ));
        assert_eq!(
            jobs_on_record(&pool, agent_id).await,
            [repo_jobs::RepoJobKind::CancelledBackup]
        );
    }

    /// An agent whose connection is closing cannot be told to cancel. That
    /// neither fails the reset nor leaves it a login for the backup or for a
    /// cleanup it was never asked to do.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn reset_goes_on_past_an_agent_it_cannot_reach(pool: PgPool) {
        let admin = insert_auth_user(&pool, "reset-admin").await;
        let (state, agent_id, rx) = agent_with_a_backup(&pool).await;
        assert_eq!(
            jobs_on_record(&pool, agent_id).await,
            [repo_jobs::RepoJobKind::Backup]
        );
        drop(rx);

        let result = reset_system(RequireAdmin(admin), State(state)).await;

        assert!(result.is_ok());
        assert_eq!(jobs_on_record(&pool, agent_id).await, []);
    }

    /// Any signed-in user can read the key, and it is the one the server's
    /// agent channel is pinned to, in the form agents are configured with.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_agent_channel_key_is_the_servers_public_key(pool: PgPool) {
        let auth = insert_auth_user(&pool, "channel-key-reader").await;
        let state = build_test_state(pool, b"system-channel-key-test");

        let Json(response) = agent_channel_key(State(state), auth).await.unwrap();

        let expected = test_channel_key().public_key().unwrap();
        assert_eq!(response.public_key, expected.to_string());
        assert_eq!(response.fingerprint, expected.fingerprint());
        assert_eq!(
            response
                .public_key
                .parse::<shared::agent_channel::ChannelPublicKey>()
                .unwrap(),
            expected
        );
    }
}
