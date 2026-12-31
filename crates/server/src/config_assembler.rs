// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    protocol::ServerToAgent,
    types::{AgentConfig, ConfigUpdate, RepoConfig, RepoId, ScheduleConfig, ScheduleFilesMode},
};
use sqlx::PgPool;

use crate::{AppState, db, error::ApiError};

mod file_set;

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::BadGateway`]: the upstream operation (e.g. SSH or borg) fails
pub async fn assemble_config(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    agent_id: i64,
) -> Result<AgentConfig, ApiError> {
    let agent = db::get_agent_by_id(pool, agent_id).await?;

    let global_excludes = parse_raw_pattern_lines(&db::get_global_excludes_raw(pool).await?);
    let stall_timeout_secs = crate::settings::BackupStallTimeout::load(pool).await?.get();

    let mut repo_map: std::collections::HashMap<
        i64,
        (db::RepoWithPassphraseRow, Vec<ScheduleConfig>),
    > = std::collections::HashMap::new();

    for WritingSchedule {
        schedule,
        repo_ids,
        files,
    } in writing_schedules(pool, &agent).await?
    {
        if repo_ids.iter().any(|id| !repo_map.contains_key(id)) {
            let repo_rows = db::list_repos_for_agent(pool, agent.id).await?;
            for repo in repo_rows {
                repo_map
                    .entry(repo.id)
                    .or_insert_with(|| (repo, Vec::new()));
            }
        }

        let schedule_config = build_schedule_config(schedule, files, &global_excludes)?;

        for repo_id in repo_ids {
            if let Some((_, schedules)) = repo_map.get_mut(&repo_id) {
                schedules.push(schedule_config.clone());
            }
        }
    }

    let mut repos = Vec::with_capacity(repo_map.len());
    for (_, (repo, schedules)) in repo_map {
        repos.push(
            build_repo_config(pool, encryption_key, repo, schedules, stall_timeout_secs).await?,
        );
    }

    let vm_snapshot = db::vms::load_config(pool, agent.id).await?;
    let database_backup = db::databases::load_config(pool, agent.id).await?;

    Ok(AgentConfig {
        agent_hostname: agent.hostname,
        skip_targets: Vec::new(),
        repos,
        vm_snapshot,
        database_backup,
    })
}

/// The message that brings `agent_id` its config, with the server's settings
/// that apply to every backup. [`crate::borg_2::config_message`] leaves out
/// what the agent has no borg for.
///
/// # Errors
///
/// As [`assemble_config`].
pub async fn config_message(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    agent_id: i64,
) -> Result<ServerToAgent, ApiError> {
    let dump_stall_timeout_secs = crate::settings::DumpStallTimeout::load(pool).await?.get();
    Ok(ServerToAgent::ConfigUpdate(Box::new(ConfigUpdate {
        config: assemble_config(pool, encryption_key, agent_id).await?,
        dump_stall_timeout_secs: Some(dump_stall_timeout_secs),
    })))
}

/// Every backup source `agent_id`'s config lists: the paths of each of its
/// schedules that writes into a repository, as [`assemble_config`] sends
/// them. A host's agent reads a file live only inside one of these, and the
/// server asks for nothing outside them either.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] for an unknown agent and
/// [`ApiError::Database`] if a query fails.
pub async fn backup_sources(pool: &PgPool, agent_id: i64) -> Result<Vec<String>, ApiError> {
    let agent = db::get_agent_by_id(pool, agent_id).await?;
    Ok(writing_schedules(pool, &agent)
        .await?
        .into_iter()
        .flat_map(|writing| writing.files.paths)
        .collect())
}

/// A schedule of an agent that writes into at least one repository, with
/// the repositories it writes into and its resolved file set.
struct WritingSchedule {
    schedule: db::ScheduleRow,
    repo_ids: Vec<i64>,
    files: file_set::FileSet,
}

/// The schedules of `agent` that actually write into a repository, each
/// with its file set resolved. A schedule without a target repository is
/// left out: it never runs, so the agent's config does not carry it and
/// none of its paths are backup sources. [`assemble_config`] and
/// [`backup_sources`] both read the agent's schedules through this, so the
/// server's idea of a host's sources always matches the config it sends.
async fn writing_schedules(
    pool: &PgPool,
    agent: &db::AgentRow,
) -> Result<Vec<WritingSchedule>, ApiError> {
    let mut writing = Vec::new();
    for schedule in db::list_schedules_for_agent(pool, agent.id).await? {
        // Every repository the schedule writes into gets its own copy of the
        // schedule config: the agent's config is keyed by repository, so a
        // two-target schedule appears under both, and each run writes one.
        let repo_ids: Vec<i64> = db::list_schedule_repos(pool, schedule.id)
            .await?
            .into_iter()
            .map(|target| target.repo_id)
            .collect();
        if repo_ids.is_empty() {
            continue;
        }
        let files = file_set::resolve(pool, &schedule, agent).await?;
        writing.push(WritingSchedule {
            schedule,
            repo_ids,
            files,
        });
    }
    Ok(writing)
}

struct RetentionCounts {
    keep_hourly: u32,
    keep_daily: u32,
    keep_weekly: u32,
    keep_monthly: u32,
    keep_yearly: u32,
    rate_limit_kbps: Option<u32>,
}

fn convert_retention_counts(schedule: &db::ScheduleRow) -> Result<RetentionCounts, ApiError> {
    let keep_hourly = u32::try_from(schedule.keep_hourly).map_err(|_| {
        ApiError::Internal(format!(
            "keep_hourly {} out of u32 range",
            schedule.keep_hourly
        ))
    })?;
    let keep_daily = u32::try_from(schedule.keep_daily).map_err(|_| {
        ApiError::Internal(format!(
            "keep_daily {} out of u32 range",
            schedule.keep_daily
        ))
    })?;
    let keep_weekly = u32::try_from(schedule.keep_weekly).map_err(|_| {
        ApiError::Internal(format!(
            "keep_weekly {} out of u32 range",
            schedule.keep_weekly
        ))
    })?;
    let keep_monthly = u32::try_from(schedule.keep_monthly).map_err(|_| {
        ApiError::Internal(format!(
            "keep_monthly {} out of u32 range",
            schedule.keep_monthly
        ))
    })?;
    let keep_yearly = u32::try_from(schedule.keep_yearly).map_err(|_| {
        ApiError::Internal(format!(
            "keep_yearly {} out of u32 range",
            schedule.keep_yearly
        ))
    })?;
    let rate_limit_kbps = match schedule.rate_limit_kbps {
        Some(rate_limit_kbps) => Some(u32::try_from(rate_limit_kbps).map_err(|_| {
            ApiError::Internal(format!(
                "rate_limit_kbps {rate_limit_kbps} out of u32 range"
            ))
        })?),
        None => None,
    };

    Ok(RetentionCounts {
        keep_hourly,
        keep_daily,
        keep_weekly,
        keep_monthly,
        keep_yearly,
        rate_limit_kbps,
    })
}

fn build_schedule_config(
    schedule: db::ScheduleRow,
    files: file_set::FileSet,
    global_excludes: &[String],
) -> Result<ScheduleConfig, ApiError> {
    let retention = convert_retention_counts(&schedule)?;

    let exclude_patterns = files.exclude_patterns(global_excludes, schedule.ignore_global_excludes);
    let hook_timeout_seconds = u32::try_from(schedule.hook_timeout_seconds).map_err(|_| {
        ApiError::Internal(format!(
            "hook_timeout_seconds {} out of u32 range",
            schedule.hook_timeout_seconds
        ))
    })?;

    Ok(ScheduleConfig {
        id: schedule.id,
        schedule_type: schedule.schedule_type,
        cron_expression: schedule.cron_expression,
        enabled: schedule.enabled,
        backup_sources: files.paths,
        rate_limit_kbps: retention.rate_limit_kbps,
        // The canary file is written into a source directory, and a schedule
        // that reads no files has none.
        canary_enabled: schedule.canary_enabled && schedule.files_mode != ScheduleFilesMode::Off,
        vm_snapshot_enabled: schedule.vm_snapshot_enabled,
        database_backup_enabled: schedule.database_backup_enabled,
        fs_snapshot: schedule.fs_snapshot,
        // The column holds 1 to 100, so this never falls back.
        lvm_snapshot_percent: u8::try_from(schedule.lvm_snapshot_percent)
            .unwrap_or(shared::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT),
        exclude_patterns,
        ignore_global_excludes: schedule.ignore_global_excludes,
        include_patterns: files.includes,
        keep_hourly: retention.keep_hourly,
        keep_daily: retention.keep_daily,
        keep_weekly: retention.keep_weekly,
        keep_monthly: retention.keep_monthly,
        keep_yearly: retention.keep_yearly,
        compact_enabled: schedule.compact_enabled,
        file_change_patterns: files.file_change_patterns,
        pre_backup_commands: files.pre_backup_commands,
        post_backup_commands: files.post_backup_commands,
        hook_timeout_seconds,
        hook_source: if files.command_sources.is_some() {
            None
        } else {
            schedule.files_mode.hook_source()
        },
        hook_command_sources: files.command_sources,
        name: schedule.name,
    })
}

async fn build_repo_config(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo: db::RepoWithPassphraseRow,
    schedules: Vec<ScheduleConfig>,
    stall_timeout_secs: u64,
) -> Result<RepoConfig, ApiError> {
    let passphrase = shared::crypto::decrypt_passphrase(&repo.passphrase_encrypted, encryption_key)
        .map_err(|e| ApiError::Internal(format!("failed to decrypt passphrase: {e}")))?;

    let compression = repo.compression;

    let ssh_port = u16::try_from(repo.ssh_port)
        .map_err(|_| ApiError::Internal(format!("ssh_port {} out of u16 range", repo.ssh_port)))?;

    let ssh_host_key = if let Some(ssh_host_key) = repo.ssh_host_key {
        ssh_host_key
    } else {
        let ssh_host_key = crate::ssh::scan_host_key(&repo.ssh_host, ssh_port)
            .await
            .map_err(|e| {
                ApiError::BadGateway(format!(
                    "failed to obtain SSH host key for {}:{}: {e}",
                    repo.ssh_host, ssh_port
                ))
            })?;
        db::update_repo_ssh_host_key(pool, repo.id, &ssh_host_key).await?;
        ssh_host_key
    };

    let append_only = db::append_only::is_repo_append_only(pool, repo.id).await?;
    let rollback = db::undo_deletes::latest_rollback(pool, repo.id).await?;
    let incomplete_archives = crate::incomplete::archives_of(pool, repo.id).await?;

    Ok(RepoConfig {
        repo_id: RepoId(repo.id),
        name: repo.name,
        repo_path: repo.repo_path,
        ssh_user: repo.ssh_user,
        ssh_host: repo.ssh_host,
        ssh_port,
        ssh_host_key,
        passphrase,
        compression,
        enabled: repo.enabled,
        accept_relocation: repo.relocation_pending,
        append_only,
        rollback,
        remote_borg: repo.provider.remote_borg(repo.encryption.borg_version()),
        borg_stall_timeout_secs: Some(stall_timeout_secs),
        incomplete_archives,
        schedules,
    })
}

/// Push the assembled config to a single agent via its WebSocket connection.
pub async fn push_config_to_agent(state: &AppState, agent_id: i64) {
    let message = crate::borg_2::config_message(
        &state.pool,
        &state.registry,
        &state.encryption_key,
        agent_id,
    );
    match message.await {
        Ok(msg) => {
            if let Err(e) = state.registry.send_to(agent_id, msg).await {
                tracing::debug!(
                    agent_id,
                    error = %e,
                    "agent not connected, config push skipped"
                );
            }
        }
        Err(e) => {
            tracing::error!(
                agent_id,
                error = %e,
                "failed to assemble config for push"
            );
        }
    }
}

/// Push the assembled config to every target agent of the given schedule.
pub async fn push_config_to_all_schedule_targets(state: &AppState, schedule_id: i64) {
    let targets = match db::get_schedule_targets_for_run(&state.pool, schedule_id).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(
                schedule_id,
                error = %e,
                "failed to get schedule targets for config push"
            );
            return;
        }
    };
    for target in &targets {
        push_config_to_agent(state, target.agent_id).await;
    }
}

pub(crate) fn parse_raw_pattern_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

// The same grammar as `parseFileChangePatterns` in
// `frontend/src/utils/fileChangePatterns.ts`; both run every case in
// testdata/parity/file_change_patterns.json, so a change to one that the other
// doesn't make fails CI.
fn parse_raw_file_change_patterns(raw: &str) -> Vec<shared::types::FileChangePattern> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| {
            // A trailing word that names an action sets it; without one the
            // whole line is the path and the change only warns.
            let (path, action) = line
                .rsplit_once(' ')
                .and_then(|(path, action)| Some((path.trim(), action.parse().ok()?)))
                .unwrap_or((line, shared::types::FileChangeAction::Warn));
            shared::types::FileChangePattern {
                path: path.to_string(),
                action,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::{parse_raw_file_change_patterns, parse_raw_pattern_lines};

    /// The grammar cases `frontend/src/utils/fileChangePatterns.ts` runs too.
    const SHARED_CASES: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/parity/file_change_patterns.json"
    ));

    #[derive(Deserialize)]
    struct SharedRow {
        path: String,
        action: String,
    }

    #[derive(Deserialize)]
    struct SharedCase {
        name: String,
        raw: String,
        rows: Vec<SharedRow>,
    }

    #[derive(Deserialize)]
    struct SharedCases {
        parse: Vec<SharedCase>,
        serialize: Vec<SharedCase>,
    }

    fn shared_cases() -> SharedCases {
        serde_json::from_str(SHARED_CASES).unwrap()
    }

    fn expected(rows: &[SharedRow]) -> Vec<shared::types::FileChangePattern> {
        rows.iter()
            .map(|row| shared::types::FileChangePattern {
                path: row.path.clone(),
                action: row.action.parse().unwrap(),
            })
            .collect()
    }

    #[test]
    fn parses_every_shared_grammar_case_like_the_frontend() {
        for case in shared_cases().parse {
            assert_eq!(
                parse_raw_file_change_patterns(&case.raw),
                expected(&case.rows),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn parses_back_every_form_the_frontend_serializes() {
        for case in shared_cases().serialize {
            assert_eq!(
                parse_raw_file_change_patterns(&case.raw),
                expected(&case.rows),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn empty_input_returns_empty() {
        assert_eq!(parse_raw_pattern_lines("").len(), 0);
    }

    #[test]
    fn blank_lines_stripped() {
        let input = "*.log\n\n*.tmp\n\n";
        assert_eq!(parse_raw_pattern_lines(input), vec!["*.log", "*.tmp"]);
    }

    #[test]
    fn comment_lines_stripped() {
        let input = "# cache files\n*.cache\n# runtime\n/proc";
        assert_eq!(parse_raw_pattern_lines(input), vec!["*.cache", "/proc"]);
    }

    #[test]
    fn leading_trailing_whitespace_trimmed_per_line() {
        let input = "  *.log  \n\t/proc\t";
        assert_eq!(parse_raw_pattern_lines(input), vec!["*.log", "/proc"]);
    }

    #[test]
    fn whitespace_only_lines_stripped() {
        let input = "*.log\n   \n\t\n/proc";
        assert_eq!(parse_raw_pattern_lines(input), vec!["*.log", "/proc"]);
    }

    #[test]
    fn mixed_content_produces_only_effective_patterns() {
        let input = "# System paths\n/proc\n/sys\n\n# Cache\n*.cache\npp:__pycache__\n\n# \
                     Downloads\n/home/*/Downloads";
        assert_eq!(
            parse_raw_pattern_lines(input),
            vec![
                "/proc",
                "/sys",
                "*.cache",
                "pp:__pycache__",
                "/home/*/Downloads"
            ]
        );
    }

    #[test]
    fn order_is_preserved() {
        let input = "/z\n/a\n/m";
        assert_eq!(parse_raw_pattern_lines(input), vec!["/z", "/a", "/m"]);
    }

    #[test]
    fn inline_comments_are_not_stripped() {
        // Only full-line comments (trimmed line starts with #) are stripped;
        // inline # is part of a valid borg pattern.
        let input = "re:/tmp/[^/]+\\.sock$";
        assert_eq!(
            parse_raw_pattern_lines(input),
            vec!["re:/tmp/[^/]+\\.sock$"]
        );
    }

    #[test]
    fn parse_raw_file_change_patterns_defaults_to_warn() {
        let input = "/etc/passwd\n/var/log";
        let patterns = parse_raw_file_change_patterns(input);
        let [passwd, log] = patterns.as_slice() else {
            panic!("expected exactly 2 patterns, got {patterns:?}");
        };
        assert_eq!(passwd.path, "/etc/passwd");
        assert_eq!(passwd.action, shared::types::FileChangeAction::Warn);
        assert_eq!(log.path, "/var/log");
        assert_eq!(log.action, shared::types::FileChangeAction::Warn);
    }

    #[test]
    fn parse_raw_file_change_patterns_with_actions() {
        let input = "/tmp ignore\n/etc warn\n/var/log fatal";
        let patterns = parse_raw_file_change_patterns(input);
        let [tmp, etc, log] = patterns.as_slice() else {
            panic!("expected exactly 3 patterns, got {patterns:?}");
        };
        assert_eq!(tmp.path, "/tmp");
        assert_eq!(tmp.action, shared::types::FileChangeAction::Ignore);
        assert_eq!(etc.path, "/etc");
        assert_eq!(etc.action, shared::types::FileChangeAction::Warn);
        assert_eq!(log.path, "/var/log");
        assert_eq!(log.action, shared::types::FileChangeAction::Fatal);
    }

    #[test]
    fn parse_raw_file_change_patterns_blank_and_comment_lines_stripped() {
        let input = "# comment\n/tmp ignore\n\n# another\n/var/log fatal";
        let patterns = parse_raw_file_change_patterns(input);
        assert_eq!(patterns.len(), 2);
    }

    #[test]
    fn parse_raw_file_change_patterns_empty_input() {
        let patterns = parse_raw_file_change_patterns("");
        assert_eq!(patterns.len(), 0);
    }

    /// The sources the server lets a live read ask for are the ones the
    /// agent's config lists.
    mod backup_sources {
        use shared::types::ScheduleFilesMode;
        use sqlx::PgPool;

        use crate::{config_assembler::backup_sources, db};

        async fn schedule(
            pool: &PgPool,
            agent_id: i64,
            name: &str,
            mode: ScheduleFilesMode,
        ) -> i64 {
            let repo_id = db::insert_repo(
                pool,
                &db::InsertRepoParams {
                    name,
                    repo_path: &format!("/backup/{name}"),
                    ssh_user: "borg",
                    ssh_host: "127.0.0.1",
                    ssh_port: 1,
                    passphrase_encrypted: b"irrelevant",
                    compression: "lz4",
                    encryption: "none",
                    owner_id: None,
                    sync_schedule: None,
                },
            )
            .await
            .unwrap()
            .id;
            let params = db::ScheduleParams {
                files_mode: mode,
                ..db::ScheduleParams::for_test("sources", "0 2 * * *")
            };
            let id = db::insert_schedule(pool, repo_id, &params, None)
                .await
                .unwrap()
                .id;
            db::insert_schedule_targets(pool, id, &[(agent_id, 0)])
                .await
                .unwrap();
            id
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn every_schedule_that_writes_somewhere_contributes_its_paths(pool: PgPool) {
            let paths = ["/etc".to_owned(), "/home".to_owned()];
            let agent = db::insert_agent_with_paths(
                &pool,
                "web-01",
                "hash",
                db::AgentDefaults {
                    display_name: None,
                    domain: None,
                    default_backup_paths: &paths,
                    default_exclude_patterns: &[],
                    default_include_patterns: &[],
                    default_pre_backup_commands: &[],
                    default_post_backup_commands: &[],
                    default_file_change_patterns_raw: "",
                },
            )
            .await
            .unwrap();
            assert_eq!(
                backup_sources(&pool, agent.id).await.unwrap(),
                Vec::<String>::new()
            );

            schedule(&pool, agent.id, "host", ScheduleFilesMode::Host).await;
            let own = schedule(&pool, agent.id, "own", ScheduleFilesMode::Own).await;
            db::insert_backup_source_for_schedule(&pool, own, "/srv", 0)
                .await
                .unwrap();
            schedule(&pool, agent.id, "off", ScheduleFilesMode::Off).await;
            let unwritten = schedule(&pool, agent.id, "unwritten", ScheduleFilesMode::Own).await;
            db::insert_backup_source_for_schedule(&pool, unwritten, "/root", 0)
                .await
                .unwrap();
            db::replace_schedule_repos(&pool, unwritten, &[])
                .await
                .unwrap();

            assert_eq!(
                backup_sources(&pool, agent.id).await.unwrap(),
                ["/etc", "/home", "/srv"]
            );
        }
    }
}
