// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State};
// Re-exported for openapi.rs etc.
pub use shared::responses::{
    ConfigExportResponse as ConfigExport, HostExportResponse as HostExport,
    ImportResultResponse as ImportResult, RepoExportResponse as RepoExport,
    ScheduleExportResponse as ScheduleExport, ScheduleRepoExportResponse as ScheduleRepoExport,
    ScheduleTargetExportResponse as ScheduleTargetExport,
};
use shared::{
    audit::AuditEvent,
    crypto::encrypt_passphrase,
    hooks::{HookCommand, MAX_HOOK_COMMAND_TIMEOUT_SECONDS},
    provider::HostProvider,
    responses::{ScheduleBackupPolicy, ScheduleCaptureOptions},
    time::Timestamp,
    types::ScheduleFilesMode,
};

mod text_limits;

use super::{
    audit_trail::{self, Actor, ClientIp},
    auth::RequireAdmin,
    helpers,
};
use crate::{
    AppState,
    db::{self, IMPORTED_TOKEN_HASH, ScheduleParams},
    error::{ApiError, ApiJson},
};

const EXPORT_VERSION: u32 = 1;

/// Clamps each hook command's own timeout into the accepted range.
///
/// Clamped rather than rejected for the same reason `hook_timeout_seconds` is:
/// an uploaded export is untrusted input, but import is best-effort across
/// many hosts and schedules, so one out-of-range value should not abort the
/// whole import.
fn clamp_hook_command_timeouts(commands: &[HookCommand]) -> Vec<HookCommand> {
    commands
        .iter()
        .map(|cmd| HookCommand {
            command: cmd.command.clone(),
            timeout_seconds: cmd
                .timeout_seconds
                .map(|seconds| seconds.clamp(1, MAX_HOOK_COMMAND_TIMEOUT_SECONDS)),
        })
        .collect()
}

#[utoipa::path(
    get,
    path = "/api/config/export",
    tag = "Config",
    operation_id = "exportConfig",
    responses(
        (status = 200, description = "Config export", body = ConfigExport),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Export all hosts and schedules as a portable JSON snapshot.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn export_config(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<ConfigExport>, ApiError> {
    let agents = db::list_agents(&state.pool, false).await?;
    let agent_id_to_hostname: HashMap<i64, (&str, Option<&str>)> = agents
        .iter()
        .map(|c| (c.id, (c.hostname.as_str(), c.domain.as_deref())))
        .collect();

    let mut hosts = Vec::new();
    for agent in &agents {
        if agent.agent_token_hash == IMPORTED_TOKEN_HASH {
            continue;
        }
        let patterns = db::patterns::list_patterns_for_agent(&state.pool, agent.id).await?;
        hosts.push(HostExport {
            hostname: agent.hostname.clone(),
            display_name: agent.display_name.clone(),
            domain: agent.domain.clone(),
            default_backup_paths: agent.default_backup_paths.clone(),
            default_exclude_patterns: agent.default_exclude_patterns.clone(),
            default_include_patterns: agent.default_include_patterns.clone(),
            default_pre_backup_commands: agent.default_pre_backup_commands.0.clone(),
            default_post_backup_commands: agent.default_post_backup_commands.0.clone(),
            default_file_change_patterns_raw: agent.default_file_change_patterns_raw.clone(),
            hostname_patterns: patterns.into_iter().map(|p| p.pattern).collect(),
        });
    }

    let schedule_rows = db::list_schedules(&state.pool).await?;
    let repos = db::list_all_repos(&state.pool).await?;
    let repo_id_to_name: HashMap<i64, &str> =
        repos.iter().map(|r| (r.id, r.name.as_str())).collect();

    let mut schedules = Vec::new();
    for sched in &schedule_rows {
        schedules.push(
            build_schedule_export(&state.pool, sched, &repo_id_to_name, &agent_id_to_hostname)
                .await?,
        );
    }

    // Export repositories with quotas, and tags (passphrases are NOT exported
    // for security - they are encrypted at rest with a server-specific key
    // and must be re-set on the target server after import).
    let host_providers: HashMap<String, HostProvider> =
        db::repo_hosts::list_repo_hosts(&state.pool)
            .await?
            .into_iter()
            .map(|summary| (summary.host.ssh_host, summary.host.provider))
            .collect();
    let mut repo_exports = Vec::new();
    for repo in &repos {
        let quota = db::quota::get_quota(&state.pool, repo.id)
            .await
            .map_err(ApiError::Database)?;
        let tags = db::list_tags_for_repo(&state.pool, repo.id)
            .await?
            .into_iter()
            .map(|t| t.name)
            .collect();

        let provider = host_providers
            .get(&repo.ssh_host)
            .copied()
            .unwrap_or_default();
        repo_exports.push(RepoExport {
            name: repo.name.clone(),
            repo_path: repo.repo_path.clone(),
            ssh_user: repo.ssh_user.clone(),
            ssh_host: repo.ssh_host.clone(),
            ssh_port: repo.ssh_port,
            compression: repo.compression.to_string(),
            encryption: repo.encryption.to_string(),
            enabled: repo.enabled,
            sync_schedule: repo.sync_schedule.clone(),
            ssh_host_key: None,
            provider,
            quota_warn_bytes: quota.as_ref().and_then(|q| q.warn_bytes),
            quota_critical_bytes: quota.as_ref().and_then(|q| q.critical_bytes),
            quota_warn_action: quota
                .as_ref()
                .map_or(String::new(), |q| q.warn_action.to_string()),
            quota_critical_action: quota
                .as_ref()
                .map_or(String::new(), |q| q.critical_action.to_string()),
            tags,
        });
    }

    // Query SSH host keys for all repos
    for repo_export in &mut repo_exports {
        if let Ok(Some(host_key)) = db::get_repo_ssh_host_key(&state.pool, &repo_export.name).await
        {
            repo_export.ssh_host_key = Some(host_key);
        }
    }

    Ok(Json(ConfigExport {
        version: EXPORT_VERSION,
        exported_at: Timestamp::now(),
        hosts,
        schedules,
        repos: repo_exports,
    }))
}

async fn build_schedule_export(
    pool: &sqlx::PgPool,
    sched: &db::ScheduleRow,
    repo_id_to_name: &HashMap<i64, &str>,
    agent_id_to_hostname: &HashMap<i64, (&str, Option<&str>)>,
) -> Result<ScheduleExport, ApiError> {
    let repo_name = sched
        .repo_id
        .and_then(|rid| repo_id_to_name.get(&rid).copied())
        .map(str::to_owned);

    let repo_targets = db::list_schedule_repos(pool, sched.id)
        .await?
        .into_iter()
        .filter_map(|target| {
            repo_id_to_name
                .get(&target.repo_id)
                .map(|name| ScheduleRepoExport {
                    repo_name: (*name).to_owned(),
                    required: target.required,
                })
        })
        .collect();

    let backup_sources = db::list_backup_sources_for_schedule(pool, sched.id).await?;
    let targets = build_schedule_targets_export(pool, sched.id, agent_id_to_hostname).await?;

    Ok(ScheduleExport {
        name: sched.name.clone(),
        schedule_type: sched.schedule_type,
        cron_expression: sched.cron_expression.clone(),
        enabled: sched.enabled,
        canary_enabled: sched.canary_enabled,
        capture: ScheduleCaptureOptions {
            vm_snapshot_enabled: sched.vm_snapshot_enabled,
            database_backup_enabled: sched.database_backup_enabled,
            fs_snapshot: sched.fs_snapshot,
            lvm_snapshot_percent: sched.lvm_snapshot_percent,
        },
        files_mode: Some(sched.files_mode),
        run_host_commands: sched.run_host_commands,
        execution_mode: sched.execution_mode,
        on_failure: sched.on_failure,
        exclude_patterns_raw: sched.exclude_patterns_raw.clone(),
        include_patterns_raw: sched.include_patterns_raw.clone(),
        file_change_patterns_raw: sched.file_change_patterns_raw.clone(),
        policy: ScheduleBackupPolicy {
            ignore_global_excludes: sched.ignore_global_excludes,
            keep_hourly: sched.keep_hourly,
            keep_daily: sched.keep_daily,
            keep_weekly: sched.keep_weekly,
            keep_monthly: sched.keep_monthly,
            keep_yearly: sched.keep_yearly,
            compact_enabled: sched.compact_enabled,
            rate_limit_kbps: sched.rate_limit_kbps,
            pre_backup_commands: sched.pre_backup_commands.0.clone(),
            post_backup_commands: sched.post_backup_commands.0.clone(),
        },
        hook_timeout_seconds: sched.hook_timeout_seconds,
        missed_backup_threshold: sched.missed_backup_threshold,
        wake_override: sched.wake_override,
        catch_up_min_lead_minutes: sched.catch_up_min_lead_minutes,
        repo_name,
        repo_targets,
        backup_sources,
        targets,
    })
}

/// Builds each target's per-agent overrides (backup sources, exclude/include/
/// file-change patterns), skipping any target whose agent no longer resolves
/// to a hostname.
async fn build_schedule_targets_export(
    pool: &sqlx::PgPool,
    schedule_id: i64,
    agent_id_to_hostname: &HashMap<i64, (&str, Option<&str>)>,
) -> Result<Vec<ScheduleTargetExport>, ApiError> {
    let target_rows = db::list_schedule_targets(pool, schedule_id).await?;
    let per_agent_sources =
        db::list_all_per_agent_backup_sources_for_schedule(pool, schedule_id).await?;
    let per_agent_excludes =
        db::list_all_per_agent_excludes_for_schedule(pool, schedule_id).await?;
    let per_agent_includes =
        db::list_all_per_agent_includes_for_schedule(pool, schedule_id).await?;
    let per_agent_file_change_patterns =
        db::list_all_per_agent_file_change_patterns_for_schedule(pool, schedule_id).await?;

    let per_agent_sources_map: HashMap<i64, &Vec<String>> = per_agent_sources
        .iter()
        .map(|s| (s.agent_id, &s.paths))
        .collect();
    let per_agent_excludes_map: HashMap<i64, &str> = per_agent_excludes
        .iter()
        .map(|e| (e.agent_id, e.raw_text.as_str()))
        .collect();
    let per_agent_includes_map: HashMap<i64, &str> = per_agent_includes
        .iter()
        .map(|i| (i.agent_id, i.raw_text.as_str()))
        .collect();
    let per_agent_file_change_patterns_map: HashMap<i64, &str> = per_agent_file_change_patterns
        .iter()
        .map(|f| (f.agent_id, f.raw_text.as_str()))
        .collect();

    Ok(target_rows
        .iter()
        .filter_map(|t| {
            let (hostname, domain) = agent_id_to_hostname.get(&t.agent_id).copied()?;
            Some(ScheduleTargetExport {
                hostname: hostname.to_owned(),
                domain: domain.map(str::to_owned),
                execution_order: t.execution_order,
                backup_sources: per_agent_sources_map
                    .get(&t.agent_id)
                    .map(|v| (*v).clone())
                    .unwrap_or_default(),
                exclude_patterns: per_agent_excludes_map
                    .get(&t.agent_id)
                    .copied()
                    .unwrap_or("")
                    .to_owned(),
                include_patterns: per_agent_includes_map
                    .get(&t.agent_id)
                    .copied()
                    .unwrap_or("")
                    .to_owned(),
                file_change_patterns: per_agent_file_change_patterns_map
                    .get(&t.agent_id)
                    .copied()
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

#[utoipa::path(
    post,
    path = "/api/config/import",
    tag = "Config",
    operation_id = "importConfig",
    request_body = ConfigExport,
    responses(
        (status = 200, description = "Import results", body = ImportResult),
        (status = 400, description = "Invalid version or format"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Import hosts and schedules from a JSON export.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn import_config(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(payload): ApiJson<ConfigExport>,
) -> Result<Json<ImportResult>, ApiError> {
    if payload.version != EXPORT_VERSION {
        return Err(ApiError::BadRequest(format!(
            "unsupported export version: {}",
            payload.version
        )));
    }
    text_limits::validate(&payload)?;

    let mut result = ImportResult {
        hosts_created: 0,
        hosts_updated: 0,
        schedules_created: 0,
        repos_created: 0,
        repos_updated: 0,
        warnings: Vec::new(),
    };
    // Each phase commits as it goes, so an import that fails part way has
    // still changed what it got to; it is recorded either way.
    let imported = import_phases(&state, &payload, &mut result).await;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::ImportConfig {
            hosts_created: result.hosts_created,
            hosts_updated: result.hosts_updated,
            schedules_created: result.schedules_created,
            repos_created: result.repos_created,
            repos_updated: result.repos_updated,
        },
    )
    .await;
    imported?;
    Ok(Json(result))
}

/// Imports `payload`'s repositories, then its hosts, then its schedules,
/// counting what changed in `result`.
async fn import_phases(
    state: &AppState,
    payload: &ConfigExport,
    result: &mut ImportResult,
) -> Result<(), ApiError> {
    // Phase 1: Import repositories (before schedules, which reference them by name)
    let repo_name_to_id_owned: HashMap<String, i64> =
        import_repos(&state.pool, &payload.repos, &state.encryption_key, result).await?;

    // Phase 2: Import hosts
    let existing_agents = db::list_agents(&state.pool, true).await?;
    let mut hostname_to_id: HashMap<(String, Option<String>), i64> = existing_agents
        .iter()
        .map(|a| ((a.hostname.clone(), a.domain.clone()), a.id))
        .collect();

    for host in &payload.hosts {
        import_host(&state.pool, host, &mut hostname_to_id, result).await?;
    }

    // Phase 3: Import schedules (repo_name_to_id now includes newly created repos)
    let repo_name_to_id: HashMap<&str, i64> = repo_name_to_id_owned
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();

    for sched in &payload.schedules {
        import_schedule(
            &state.pool,
            sched,
            &mut hostname_to_id,
            &repo_name_to_id,
            result,
        )
        .await?;
    }

    Ok(())
}

/// Import all repos from the export payload, creating or updating as needed.
async fn import_repos(
    pool: &sqlx::PgPool,
    repos: &[RepoExport],
    encryption_key: &[u8; 32],
    result: &mut ImportResult,
) -> Result<HashMap<String, i64>, ApiError> {
    let existing_repos = db::list_all_repos(pool).await?;
    let mut repo_name_to_id: HashMap<String, i64> = existing_repos
        .iter()
        .map(|r| (r.name.clone(), r.id))
        .collect();

    for repo_export in repos {
        let passphrase_encrypted = encrypt_passphrase("", encryption_key)?;

        if let Some(&existing_id) = repo_name_to_id.get(&repo_export.name) {
            // Update existing repo -- skip passphrase change. sync_schedule
            // from the export is always applied (null or a value).
            let repo = db::update_repo(
                pool,
                &db::UpdateRepoParams {
                    repo_id: existing_id,
                    name: &repo_export.name,
                    repo_path: &repo_export.repo_path,
                    ssh_user: &repo_export.ssh_user,
                    ssh_host: &repo_export.ssh_host,
                    ssh_port: repo_export.ssh_port,
                    compression: &repo_export.compression,
                    encryption: &repo_export.encryption,
                    enabled: repo_export.enabled,
                    sync_schedule: Some(repo_export.sync_schedule.as_deref()),
                },
            )
            .await?;

            import_host_key(pool, &repo, repo_export).await?;

            // Upsert quota
            upsert_repo_quota(pool, existing_id, repo_export, result).await;

            // Sync tags
            sync_repo_tags(pool, existing_id, &repo_export.tags).await?;

            result.repos_updated = result.repos_updated.saturating_add(1);
        } else {
            result.warnings.push(format!(
                "repo {:?}: passphrase must be set manually after import (passphrases are not \
                 exported for security)",
                repo_export.name,
            ));

            // A generic host is whatever it already is; any other provider is
            // written with the repository, in one transaction, so a failed
            // import leaves no host behind.
            let requested_provider = (!matches!(repo_export.provider, HostProvider::Generic))
                .then_some(repo_export.provider);

            // Create new repo
            let new_repo = db::insert_repo_for_provider(
                pool,
                &db::InsertRepoParams {
                    name: &repo_export.name,
                    repo_path: &repo_export.repo_path,
                    ssh_user: &repo_export.ssh_user,
                    ssh_host: &repo_export.ssh_host,
                    ssh_port: repo_export.ssh_port,
                    passphrase_encrypted: &passphrase_encrypted,
                    compression: &repo_export.compression,
                    encryption: &repo_export.encryption,
                    owner_id: None,
                    sync_schedule: Some(repo_export.sync_schedule.as_deref()),
                },
                requested_provider,
            )
            .await?;

            import_host_key(pool, &new_repo, repo_export).await?;

            // Upsert quota
            upsert_repo_quota(pool, new_repo.id, repo_export, result).await;

            // Hold it until its passphrase is set, so neither the scheduler
            // nor startup's import resume tries the placeholder (empty) one.
            db::hold_repo_for_passphrase(pool, new_repo.id).await?;

            // Sync tags
            sync_repo_tags(pool, new_repo.id, &repo_export.tags).await?;

            repo_name_to_id.insert(repo_export.name.clone(), new_repo.id);
            result.repos_created = result.repos_created.saturating_add(1);
        }
    }

    Ok(repo_name_to_id)
}

/// Stores the SSH host key `repo_export` carries, if any, for the host `repo`
/// now lives on, in its normalised `algorithm base64` form, and pins it for
/// that host's address and port, as accepting the key over the API does.
/// [`text_limits::validate`] has already refused a key that does not parse.
async fn import_host_key(
    pool: &sqlx::PgPool,
    repo: &db::RepoRow,
    repo_export: &RepoExport,
) -> Result<(), ApiError> {
    let Some(key) = repo_export.ssh_host_key.as_deref() else {
        return Ok(());
    };
    let host_key = helpers::parse_host_key(key, "ssh_host_key")?;
    db::update_repo_ssh_host_key(pool, repo.id, host_key.as_str()).await?;
    let port = super::repo_hosts::validate_port(repo.ssh_port)?;
    super::ssh_host_keys::store_pin(pool, &repo.ssh_host, port, &host_key).await?;
    Ok(())
}

async fn upsert_repo_quota(
    pool: &sqlx::PgPool,
    repo_id: i64,
    repo_export: &RepoExport,
    result: &mut ImportResult,
) {
    let warn_action = if repo_export.quota_warn_action.is_empty() {
        shared::types::QuotaAction::default()
    } else {
        match repo_export.quota_warn_action.parse() {
            Ok(a) => a,
            Err(e) => {
                result.warnings.push(format!(
                    "repo {:?}: invalid quota_warn_action {:?}, falling back to default: {e}",
                    repo_export.name, repo_export.quota_warn_action,
                ));
                shared::types::QuotaAction::default()
            }
        }
    };
    let critical_action = if repo_export.quota_critical_action.is_empty() {
        shared::types::QuotaAction::default()
    } else {
        match repo_export.quota_critical_action.parse() {
            Ok(a) => a,
            Err(e) => {
                result.warnings.push(format!(
                    "repo {:?}: invalid quota_critical_action {:?}, falling back to default: {e}",
                    repo_export.name, repo_export.quota_critical_action,
                ));
                shared::types::QuotaAction::default()
            }
        }
    };

    if let Err(e) = db::quota::upsert_quota(
        pool,
        repo_id,
        repo_export.quota_warn_bytes,
        repo_export.quota_critical_bytes,
        warn_action,
        critical_action,
        true,
    )
    .await
    {
        result.warnings.push(format!(
            "repo {:?}: failed to upsert quota: {e}",
            repo_export.name,
        ));
    }
}

async fn import_host(
    pool: &sqlx::PgPool,
    host: &HostExport,
    hostname_to_id: &mut HashMap<(String, Option<String>), i64>,
    result: &mut ImportResult,
) -> Result<(), ApiError> {
    let key = (host.hostname.clone(), host.domain.clone());
    let default_pre_backup_commands =
        clamp_hook_command_timeouts(&host.default_pre_backup_commands);
    let default_post_backup_commands =
        clamp_hook_command_timeouts(&host.default_post_backup_commands);
    let defaults = db::AgentDefaults {
        display_name: host.display_name.as_deref(),
        domain: host.domain.as_deref(),
        default_backup_paths: &host.default_backup_paths,
        default_exclude_patterns: &host.default_exclude_patterns,
        default_include_patterns: &host.default_include_patterns,
        default_pre_backup_commands: &default_pre_backup_commands,
        default_post_backup_commands: &default_post_backup_commands,
        default_file_change_patterns_raw: &host.default_file_change_patterns_raw,
    };
    if let Some(&existing_id) = hostname_to_id.get(&key) {
        db::update_agent(pool, existing_id, &host.hostname, defaults).await?;

        let existing_patterns = db::patterns::list_patterns_for_agent(pool, existing_id).await?;
        let existing_set: HashSet<&str> = existing_patterns
            .iter()
            .map(|p| p.pattern.as_str())
            .collect();
        for pattern in &host.hostname_patterns {
            if !existing_set.contains(pattern.as_str()) {
                db::patterns::add_hostname_pattern(pool, existing_id, pattern).await?;
            }
        }

        result.hosts_updated = result.hosts_updated.saturating_add(1);
    } else {
        let agent =
            db::insert_agent_with_paths(pool, &host.hostname, IMPORTED_TOKEN_HASH, defaults)
                .await?;
        for pattern in &host.hostname_patterns {
            db::patterns::add_hostname_pattern(pool, agent.id, pattern).await?;
        }
        hostname_to_id.insert(key, agent.id);
        result.hosts_created = result.hosts_created.saturating_add(1);
    }
    Ok(())
}

/// Maps an export's named target repositories onto this server's ids.
///
/// Returns `None` when the schedule's target list should be left as
/// `insert_schedule` created it - an export predating multiple targets, or one
/// whose targets this server does not have. A repository the export names and
/// this server lacks is warned about and dropped rather than failing the whole
/// import, and a list that loses every required target is discarded entirely:
/// a schedule that can report success without writing a copy is worse than one
/// pointing at its primary repository alone.
fn resolve_imported_repo_targets(
    sched: &ScheduleExport,
    repo_name_to_id: &HashMap<&str, i64>,
) -> (Option<Vec<(i64, bool)>>, Vec<String>) {
    if sched.repo_targets.is_empty() {
        return (None, Vec::new());
    }
    let mut warnings = Vec::new();
    let resolved: Vec<(i64, bool)> = sched
        .repo_targets
        .iter()
        .filter_map(|target| {
            let Some(&id) = repo_name_to_id.get(target.repo_name.as_str()) else {
                warnings.push(format!(
                    "schedule {:?}: target repository {:?} not found, skipped",
                    sched.name, target.repo_name
                ));
                return None;
            };
            Some((id, target.required))
        })
        .collect();

    if resolved.iter().any(|(_, required)| *required) {
        return (Some(resolved), warnings);
    }
    if !resolved.is_empty() {
        warnings.push(format!(
            "schedule {:?}: no required target repository survived the import, keeping its \
             primary repository as the only target",
            sched.name
        ));
    }
    (None, warnings)
}

/// The files mode of a schedule from an export written before schedules had
/// the choice: one that set any file field of its own took its own files.
fn files_mode_of_older_export(sched: &ScheduleExport) -> ScheduleFilesMode {
    let set = |text: &str| !text.trim().is_empty();
    let schedule_sets_files = !sched.backup_sources.is_empty()
        || set(&sched.exclude_patterns_raw)
        || set(&sched.include_patterns_raw)
        || set(&sched.file_change_patterns_raw)
        || !sched.policy.pre_backup_commands.is_empty()
        || !sched.policy.post_backup_commands.is_empty();
    let a_target_sets_files = sched.targets.iter().any(|target| {
        !target.backup_sources.is_empty()
            || set(&target.exclude_patterns)
            || set(&target.include_patterns)
            || set(&target.file_change_patterns)
    });
    if schedule_sets_files || a_target_sets_files {
        ScheduleFilesMode::Own
    } else {
        ScheduleFilesMode::Host
    }
}

async fn import_schedule(
    pool: &sqlx::PgPool,
    sched: &ScheduleExport,
    hostname_to_id: &mut HashMap<(String, Option<String>), i64>,
    repo_name_to_id: &HashMap<&str, i64>,
    result: &mut ImportResult,
) -> Result<(), ApiError> {
    let Some(repo_name) = &sched.repo_name else {
        result.warnings.push(format!(
            "skipped schedule {:?}: no repository assigned",
            sched.name
        ));
        return Ok(());
    };

    let Some(&repo_id) = repo_name_to_id.get(repo_name.as_str()) else {
        result.warnings.push(format!(
            "skipped schedule {:?}: repository {:?} not found",
            sched.name, repo_name
        ));
        return Ok(());
    };

    if sched.targets.is_empty() {
        result
            .warnings
            .push(format!("skipped schedule {:?}: no targets", sched.name));
        return Ok(());
    }

    let target_ids = resolve_schedule_target_agent_ids(pool, sched, hostname_to_id, result).await?;

    let pre_backup_commands = clamp_hook_command_timeouts(&sched.policy.pre_backup_commands);
    let post_backup_commands = clamp_hook_command_timeouts(&sched.policy.post_backup_commands);

    let params = ScheduleParams {
        wake_override: sched.wake_override,
        name: &sched.name,
        schedule_type: sched.schedule_type,
        cron_expression: &sched.cron_expression,
        enabled: sched.enabled,
        canary_enabled: sched.canary_enabled,
        vm_snapshot_enabled: sched.capture.vm_snapshot_enabled,
        database_backup_enabled: sched.capture.database_backup_enabled,
        fs_snapshot: sched.capture.fs_snapshot,
        // Clamped like the hook timeouts below: an uploaded export is
        // untrusted input, and the column refuses a size out of range.
        lvm_snapshot_percent: sched.capture.lvm_snapshot_percent.clamp(1, 100),
        files_mode: sched
            .files_mode
            .unwrap_or_else(|| files_mode_of_older_export(sched)),
        run_host_commands: sched.run_host_commands,
        exclude_patterns_raw: &sched.exclude_patterns_raw,
        include_patterns_raw: &sched.include_patterns_raw,
        file_change_patterns_raw: &sched.file_change_patterns_raw,
        ignore_global_excludes: sched.policy.ignore_global_excludes,
        keep_hourly: sched.policy.keep_hourly,
        keep_daily: sched.policy.keep_daily,
        keep_weekly: sched.policy.keep_weekly,
        keep_monthly: sched.policy.keep_monthly,
        keep_yearly: sched.policy.keep_yearly,
        compact_enabled: sched.policy.compact_enabled,
        rate_limit_kbps: sched.policy.rate_limit_kbps,
        pre_backup_commands: &pre_backup_commands,
        post_backup_commands: &post_backup_commands,
        // Clamped, not just passed through: an uploaded export is untrusted
        // input, and unlike the REST create/update paths (which reject an
        // out-of-range value with a 400 via validate_hook_timeout_seconds)
        // import is designed to be best-effort across many schedules, so a
        // bad value here shouldn't abort the whole import - it should still
        // land inside the same bound.
        hook_timeout_seconds: sched
            .hook_timeout_seconds
            .clamp(1, super::schedules::MAX_HOOK_TIMEOUT_SECONDS),
        missed_backup_threshold: sched
            .missed_backup_threshold
            .clamp(1, super::schedules::MAX_MISSED_BACKUP_THRESHOLD),
        catch_up_min_lead_minutes: sched
            .catch_up_min_lead_minutes
            .clamp(1, super::schedules::MAX_CATCH_UP_MIN_LEAD_MINUTES),
        on_failure: sched.on_failure,
    };

    let older_own = sched.files_mode.is_none() && params.files_mode == ScheduleFilesMode::Own;
    let new_sched = db::insert_schedule(pool, repo_id, &params, None).await?;
    db::insert_schedule_targets(pool, new_sched.id, &target_ids).await?;

    // `insert_schedule` already recorded `repo_id` as the sole target, which
    // is right for an export written before a schedule could have several.
    // A newer one carries the full list; a repository it names that this
    // server does not have is warned about and skipped rather than failing
    // the whole import.
    //
    // Safe to do in a second transaction: import never sets `next_run_at`, and
    // `list_due_schedules` skips a schedule without one, so nothing dispatches
    // an imported schedule while its target list is still the seeded primary.
    let (resolved_targets, mut target_warnings) =
        resolve_imported_repo_targets(sched, repo_name_to_id);
    result.warnings.append(&mut target_warnings);
    if let Some(targets) = resolved_targets {
        db::replace_schedule_repos(pool, new_sched.id, &targets).await?;
    }

    for (i, path) in sched.backup_sources.iter().enumerate() {
        let sort_order = i32::try_from(i).unwrap_or(0);
        db::insert_backup_source_for_schedule(pool, new_sched.id, path, sort_order).await?;
    }

    insert_schedule_target_overrides(pool, new_sched.id, sched, hostname_to_id).await?;
    if older_own {
        bake_inherited_host_files(
            pool,
            new_sched.id,
            sched,
            &pre_backup_commands,
            &post_backup_commands,
            &target_ids,
        )
        .await?;
    }

    result.schedules_created = result.schedules_created.saturating_add(1);
    Ok(())
}

/// Writes into an older export's "own" schedule the host values it used to
/// inherit, as the files-mode migration does for a schedule already stored.
///
/// Before files modes, a schedule's own paths replaced the host's but its
/// excludes, file change patterns and commands were combined with the host's,
/// and a schedule with no paths took the host's. An "own" schedule now reads
/// only its own set, so for each target host this writes, per host, the
/// host's paths where the export gives none and the combined excludes, file
/// change patterns and commands where the host adds any. Include patterns
/// were never inherited. Every imported backup reads what it read before.
async fn bake_inherited_host_files(
    pool: &sqlx::PgPool,
    schedule_id: i64,
    sched: &ScheduleExport,
    pre_backup_commands: &[HookCommand],
    post_backup_commands: &[HookCommand],
    target_ids: &[(i64, i32)],
) -> Result<(), ApiError> {
    fn joined(parts: [&str; 2]) -> String {
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
    // `target_ids` holds each target's host, resolved in the same order.
    for (target, &(agent_id, _)) in sched.targets.iter().zip(target_ids) {
        let host = db::get_agent_by_id(pool, agent_id).await?;

        if target.backup_sources.is_empty() && sched.backup_sources.is_empty() {
            for (i, path) in host.default_backup_paths.iter().enumerate() {
                let sort_order = i32::try_from(i).unwrap_or(0);
                db::insert_backup_source_for_schedule_agent(
                    pool,
                    schedule_id,
                    agent_id,
                    path,
                    sort_order,
                )
                .await?;
            }
        }

        if !host.default_exclude_patterns.is_empty() {
            let own = if target.exclude_patterns.is_empty() {
                sched.exclude_patterns_raw.as_str()
            } else {
                target.exclude_patterns.as_str()
            };
            let hosts = host.default_exclude_patterns.join("\n");
            db::upsert_per_agent_excludes_raw(pool, schedule_id, agent_id, &joined([&hosts, own]))
                .await?;
        }

        if !host.default_file_change_patterns_raw.is_empty() {
            let own = if target.file_change_patterns.is_empty() {
                sched.file_change_patterns_raw.as_str()
            } else {
                target.file_change_patterns.as_str()
            };
            db::upsert_per_agent_file_change_patterns_raw(
                pool,
                schedule_id,
                agent_id,
                &joined([own, &host.default_file_change_patterns_raw]),
            )
            .await?;
        }

        if !host.default_pre_backup_commands.is_empty()
            || !host.default_post_backup_commands.is_empty()
        {
            let pre: Vec<HookCommand> = host
                .default_pre_backup_commands
                .iter()
                .chain(pre_backup_commands)
                .cloned()
                .collect();
            let post: Vec<HookCommand> = post_backup_commands
                .iter()
                .chain(host.default_post_backup_commands.iter())
                .cloned()
                .collect();
            db::upsert_per_agent_commands(pool, schedule_id, agent_id, &pre, &post).await?;
        }
    }
    Ok(())
}

/// Resolves each target's hostname to an agent ID, creating a placeholder
/// agent (and recording a warning) for any hostname not already known.
async fn resolve_schedule_target_agent_ids(
    pool: &sqlx::PgPool,
    sched: &ScheduleExport,
    hostname_to_id: &mut HashMap<(String, Option<String>), i64>,
    result: &mut ImportResult,
) -> Result<Vec<(i64, i32)>, ApiError> {
    let mut target_ids: Vec<(i64, i32)> = Vec::new();
    for target in &sched.targets {
        let key = (target.hostname.clone(), target.domain.clone());
        let agent_id = if let Some(&cid) = hostname_to_id.get(&key) {
            cid
        } else {
            let agent = db::insert_agent(
                pool,
                &target.hostname,
                None,
                IMPORTED_TOKEN_HASH,
                None,
                target.domain.as_deref(),
            )
            .await?;
            result.warnings.push(format!(
                "created placeholder agent {:?} referenced by schedule {:?}",
                target.hostname, sched.name
            ));
            hostname_to_id.insert(key, agent.id);
            agent.id
        };
        target_ids.push((agent_id, target.execution_order));
    }
    Ok(target_ids)
}

/// Inserts per-target backup source, exclude pattern, and file-change
/// pattern overrides for a newly imported schedule. Targets whose hostname
/// isn't in `hostname_to_id` are skipped (this only happens if agent
/// resolution above failed to insert a placeholder, which itself returns an
/// error, so in practice every target is present here).
async fn insert_schedule_target_overrides(
    pool: &sqlx::PgPool,
    new_schedule_id: i64,
    sched: &ScheduleExport,
    hostname_to_id: &HashMap<(String, Option<String>), i64>,
) -> Result<(), ApiError> {
    for target in &sched.targets {
        let key = (target.hostname.clone(), target.domain.clone());
        let Some(&agent_id) = hostname_to_id.get(&key) else {
            continue;
        };
        for (i, path) in target.backup_sources.iter().enumerate() {
            let sort_order = i32::try_from(i).unwrap_or(0);
            db::insert_backup_source_for_schedule_agent(
                pool,
                new_schedule_id,
                agent_id,
                path,
                sort_order,
            )
            .await?;
        }
        if !target.exclude_patterns.is_empty() {
            db::upsert_per_agent_excludes_raw(
                pool,
                new_schedule_id,
                agent_id,
                &target.exclude_patterns,
            )
            .await?;
        }
        if !target.include_patterns.is_empty() {
            db::upsert_per_agent_includes_raw(
                pool,
                new_schedule_id,
                agent_id,
                &target.include_patterns,
            )
            .await?;
        }
        if !target.file_change_patterns.is_empty() {
            db::upsert_per_agent_file_change_patterns_raw(
                pool,
                new_schedule_id,
                agent_id,
                &target.file_change_patterns,
            )
            .await?;
        }
    }
    Ok(())
}

/// Look up a tag by name in the given scope, creating it if it does not exist.
async fn get_or_create_tag(
    pool: &sqlx::PgPool,
    name: &str,
    scope: &str,
) -> Result<db::TagRow, ApiError> {
    let existing = sqlx::query_as!(
        db::TagRow,
        "SELECT id, name, color, scope FROM tags WHERE name = $1 AND scope = $2",
        name,
        scope,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;

    if let Some(tag) = existing {
        return Ok(tag);
    }

    let color = tag_color_from_name(name);
    db::insert_tag(pool, name, &color, scope).await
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
    pool: &sqlx::PgPool,
    repo_id: i64,
    tag_names: &[String],
) -> Result<(), ApiError> {
    let mut tag_ids = Vec::new();
    for name in tag_names {
        let tag = get_or_create_tag(pool, name, "repo").await?;
        tag_ids.push(tag.id);
    }
    db::set_repo_tags(pool, repo_id, &tag_ids).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use shared::{
        responses::ScheduleRepoExportResponse,
        types::{ExecutionMode, OnFailure, ScheduleType},
    };

    use super::*;

    /// An export from before files modes: one that set any file field of its
    /// own took its own files, anything else each host's.
    #[test]
    fn an_older_export_takes_its_own_files_when_it_set_any_file_field() {
        let plain = export_with_targets(vec![]);
        assert_eq!(files_mode_of_older_export(&plain), ScheduleFilesMode::Host);

        let whitespace_only = ScheduleExport {
            exclude_patterns_raw: "  \n ".to_owned(),
            ..export_with_targets(vec![])
        };
        assert_eq!(
            files_mode_of_older_export(&whitespace_only),
            ScheduleFilesMode::Host
        );

        let own_fields: [fn(&mut ScheduleExport); 6] = [
            |s| s.backup_sources = vec!["/srv".to_owned()],
            |s| s.exclude_patterns_raw = "*.tmp".to_owned(),
            |s| s.include_patterns_raw = "/srv/keep".to_owned(),
            |s| s.file_change_patterns_raw = "/srv/** ignore".to_owned(),
            |s| s.policy.pre_backup_commands = vec![HookCommand::new("sync")],
            |s| s.policy.post_backup_commands = vec![HookCommand::new("sync")],
        ];
        for set in own_fields {
            let mut sched = export_with_targets(vec![]);
            set(&mut sched);
            assert_eq!(files_mode_of_older_export(&sched), ScheduleFilesMode::Own);
        }
    }

    #[test]
    fn an_older_export_takes_its_own_files_when_a_target_set_any() {
        let target_fields: [fn(&mut ScheduleTargetExport); 4] = [
            |t| t.backup_sources = vec!["/srv".to_owned()],
            |t| t.exclude_patterns = "*.tmp".to_owned(),
            |t| t.include_patterns = "/srv/keep".to_owned(),
            |t| t.file_change_patterns = "/srv/** ignore".to_owned(),
        ];
        for set in target_fields {
            let mut sched = export_with_targets(vec![]);
            let mut target = ScheduleTargetExport {
                hostname: "web".to_owned(),
                domain: None,
                execution_order: 0,
                backup_sources: Vec::new(),
                exclude_patterns: String::new(),
                include_patterns: String::new(),
                file_change_patterns: String::new(),
            };
            set(&mut target);
            sched.targets = vec![target];
            assert_eq!(files_mode_of_older_export(&sched), ScheduleFilesMode::Own);
        }
    }

    fn export_with_targets(targets: Vec<(&str, bool)>) -> ScheduleExport {
        ScheduleExport {
            name: "nightly".to_owned(),
            schedule_type: ScheduleType::Backup,
            cron_expression: "0 2 * * *".to_owned(),
            enabled: true,
            canary_enabled: true,
            capture: ScheduleCaptureOptions {
                vm_snapshot_enabled: false,
                database_backup_enabled: false,
                fs_snapshot: shared::snapshot::FsSnapshotMode::Off,
                lvm_snapshot_percent: 10,
            },
            files_mode: Some(shared::types::ScheduleFilesMode::Host),
            run_host_commands: true,
            execution_mode: ExecutionMode::default(),
            on_failure: OnFailure::default(),
            exclude_patterns_raw: String::new(),
            include_patterns_raw: String::new(),
            file_change_patterns_raw: String::new(),
            policy: ScheduleBackupPolicy {
                ignore_global_excludes: false,
                keep_hourly: 24,
                keep_daily: 7,
                keep_weekly: 4,
                keep_monthly: 6,
                keep_yearly: 0,
                compact_enabled: true,
                rate_limit_kbps: None,
                pre_backup_commands: Vec::new(),
                post_backup_commands: Vec::new(),
            },
            hook_timeout_seconds: 60,
            missed_backup_threshold: 3,
            catch_up_min_lead_minutes: 120,
            wake_override: shared::types::ScheduleWakeOverride::default(),
            repo_name: Some("primary".to_owned()),
            repo_targets: targets
                .into_iter()
                .map(|(repo_name, required)| ScheduleRepoExportResponse {
                    repo_name: repo_name.to_owned(),
                    required,
                })
                .collect(),
            backup_sources: Vec::new(),
            targets: Vec::new(),
        }
    }

    fn known_repos() -> HashMap<&'static str, i64> {
        HashMap::from([("primary", 1), ("offsite", 2)])
    }

    #[test]
    fn an_export_without_a_target_list_keeps_its_primary_repository() {
        let (targets, warnings) =
            resolve_imported_repo_targets(&export_with_targets(Vec::new()), &known_repos());
        assert!(targets.is_none());
        assert_eq!(warnings, Vec::<String>::new());
    }

    #[test]
    fn target_repositories_are_resolved_by_name_in_order() {
        let (targets, warnings) = resolve_imported_repo_targets(
            &export_with_targets(vec![("primary", true), ("offsite", false)]),
            &known_repos(),
        );
        assert_eq!(targets, Some(vec![(1, true), (2, false)]));
        assert_eq!(warnings, Vec::<String>::new());
    }

    #[test]
    fn a_target_repository_this_server_does_not_have_is_dropped_with_a_warning() {
        let (targets, warnings) = resolve_imported_repo_targets(
            &export_with_targets(vec![("primary", true), ("gone", false)]),
            &known_repos(),
        );
        assert_eq!(targets, Some(vec![(1, true)]));
        assert_eq!(warnings.len(), 1);
        assert!(warnings.first().is_some_and(|w| w.contains("\"gone\"")));
    }

    /// Importing a list whose every required target is missing would leave a
    /// schedule that reports success without writing a copy.
    #[test]
    fn losing_every_required_target_falls_back_to_the_primary_repository() {
        let (targets, warnings) = resolve_imported_repo_targets(
            &export_with_targets(vec![("gone", true), ("offsite", false)]),
            &known_repos(),
        );
        assert!(targets.is_none());
        assert_eq!(warnings.len(), 2);
    }

    /// An import is recorded with what it changed, from the caller's address.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_import_is_audited_with_what_it_changed(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"audit-config-import");
        let admin = crate::test_support::insert_auth_user(&pool, "importer").await;
        let payload: ConfigExport = serde_json::from_value(serde_json::json!({
            "version": EXPORT_VERSION,
            "exported_at": Timestamp::now(),
            "hosts": [{
                "hostname": "imported-host",
                "display_name": null,
                "default_backup_paths": [],
                "default_exclude_patterns": [],
                "default_pre_backup_commands": [],
                "default_post_backup_commands": [],
                "hostname_patterns": [],
            }],
            "schedules": [],
        }))
        .unwrap();

        let Json(_) = import_config(
            State(state),
            RequireAdmin(admin),
            crate::test_support::TEST_CLIENT_IP,
            ApiJson(payload),
        )
        .await
        .unwrap();

        let entry = crate::test_support::assert_audited(&pool, "import_config", None).await;
        assert_eq!(
            entry.event,
            AuditEvent::ImportConfig {
                hosts_created: 1,
                hosts_updated: 0,
                schedules_created: 0,
                repos_created: 0,
                repos_updated: 0,
            }
        );
    }
}
