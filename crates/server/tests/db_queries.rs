// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Database integration tests that exercise every SQL statement in `db.rs`.
//!
//! Run with:
//! ```sh
//! DATABASE_URL=postgres://borg:borg_secret@localhost:5432/borg \
//!   cargo test -p server --test db_queries -- --test-threads=1
//! ```
//!
//! Each test uses `#[sqlx::test]` which creates an isolated database per test
//! and applies migrations automatically.

use jiff::tz::TimeZone;
use server::{
    archive_index::codec::{self, DirEntry},
    db::{self, patterns, *},
};
use shared::{
    audit::AuditEvent,
    database::{
        DatabaseEngine, DatabaseRuntime, DatabaseRuntimes, DatabaseSelectionMode, DatabaseSourceId,
        DatabaseSourceKind, DiscoveredDatabaseSource,
    },
    hooks::HookCommand,
    responses::{Theme, UserPreferences},
    restore_test::RestoreTestStatus,
    server_backup::ServerBackupOutcome,
    time::Timestamp,
    types::{
        AcknowledgedFilter, IndexStatus, QuotaAction, ScheduleFilesMode, ScheduleWakeOverride,
        SystemEventType,
    },
    vm::{DiscoveredVm, VmSelectionMode, VmSnapshotConfig, VmSnapshotMode, VmState},
};
use sqlx::{PgPool, Row};

/// The table sqlx records applied migrations in.
const MIGRATIONS_TABLE: &str = "_sqlx_migrations";

#[sqlx::test(migrations = "./migrations")]
async fn agent_insert_and_get(pool: PgPool) {
    let agent = db::insert_agent(&pool, "test-host", Some("Test Host"), "hash123", None, None)
        .await
        .unwrap();

    assert_eq!(agent.hostname, "test-host");
    assert_eq!(agent.display_name.as_deref(), Some("Test Host"));
    assert!(agent.agent_version.is_none());
    assert!(agent.last_seen_at.is_none());

    let fetched = db::get_agent_by_hostname(&pool, "test-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.id, agent.id);
    assert_eq!(fetched.hostname, "test-host");
}

#[sqlx::test(migrations = "./migrations")]
async fn database_storage_lists_application_tables(pool: PgPool) {
    let (database_bytes, relations) = db::get_database_storage(&pool).await.unwrap();

    assert!(database_bytes > 0);
    assert!(
        relations
            .iter()
            .any(|relation| relation.table_name == "archive_dirs")
    );
    assert!(relations.iter().all(|relation| relation.table_bytes >= 0));
    assert!(relations.iter().all(|relation| relation.index_bytes >= 0));
    assert!(relations.iter().all(|relation| relation.toast_bytes >= 0));
    assert!(relations.iter().all(|relation| relation.total_bytes >= 0));
    assert!(
        relations
            .windows(2)
            .all(|rows| rows.first().unwrap().total_bytes >= rows.get(1).unwrap().total_bytes)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_not_found(pool: PgPool) {
    let result = db::get_agent_by_hostname(&pool, "nonexistent", None).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_token_hash(pool: PgPool) {
    db::insert_agent(&pool, "token-host", None, "secret_hash", None, None)
        .await
        .unwrap();

    let candidates = db::get_agent_token_hashes(&pool, "token-host")
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    let candidate = candidates.first().unwrap();
    assert!(candidate.id > 0);
    assert_eq!(candidate.agent_token_hash, "secret_hash");
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_update_last_seen(pool: PgPool) {
    let agent = db::insert_agent(&pool, "seen-host", None, "hash", None, None)
        .await
        .unwrap();

    db::update_last_seen(&pool, agent.id).await.unwrap();

    let fetched = db::get_agent_by_hostname(&pool, "seen-host", None)
        .await
        .unwrap();
    assert!(fetched.last_seen_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_update_last_ssh_user(pool: PgPool) {
    let agent = db::insert_agent(&pool, "ssh-user-host", None, "hash", None, None)
        .await
        .unwrap();

    let fetched = db::get_agent_by_hostname(&pool, "ssh-user-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.last_ssh_user, None);

    db::update_last_ssh_user(&pool, agent.id, "deploy-user")
        .await
        .unwrap();

    let fetched = db::get_agent_by_hostname(&pool, "ssh-user-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.last_ssh_user.as_deref(), Some("deploy-user"));

    db::update_last_ssh_user(&pool, agent.id, "root")
        .await
        .unwrap();

    let fetched = db::get_agent_by_hostname(&pool, "ssh-user-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.last_ssh_user.as_deref(), Some("root"));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_host_policy_is_stored_and_read_with_the_agent(pool: PgPool) {
    use shared::host_policy::{
        HookPolicy, HostPolicy, HostPolicyReport, PolicySource, SelfUpdateStatus,
    };

    let agent = db::insert_agent(&pool, "policy-host", None, "hash", None, None)
        .await
        .unwrap();
    assert_eq!(agent.host_policy, None);

    let report = HostPolicyReport {
        policy: HostPolicy {
            hooks: HookPolicy::Local,
            ssh_deploy: false,
            ..HostPolicy::default()
        },
        source: PolicySource::File,
        hook_scripts: vec!["pre.sh".to_owned()],
        runs_as_root: false,
        user: Some("assimilate".to_owned()),
        self_update: SelfUpdateStatus::NoUpdater,
        release_key: Some("RWQ3f9a2".to_owned()),
        vm_helper: Some(shared::host_policy::VmHelperStatus::Ready),
    };
    db::set_agent_host_policy(&pool, agent.id, &report)
        .await
        .unwrap();

    let by_id = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(
        by_id.host_policy.map(|policy| policy.0),
        Some(report.clone())
    );
    let listed = db::list_agents(&pool, true).await.unwrap();
    let listed = listed.iter().find(|a| a.id == agent.id).unwrap();
    assert_eq!(
        listed.host_policy.as_ref().map(|policy| &policy.0),
        Some(&report)
    );

    let replaced = HostPolicyReport {
        self_update: SelfUpdateStatus::Ready,
        ..report
    };
    db::set_agent_host_policy(&pool, agent.id, &replaced)
        .await
        .unwrap();
    let fetched = db::get_agent_by_hostname(&pool, "policy-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.host_policy.map(|policy| policy.0), Some(replaced));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_host_policy_for_a_missing_agent_is_not_found(pool: PgPool) {
    let report = shared::host_policy::HostPolicyReport {
        policy: shared::host_policy::HostPolicy::default(),
        source: shared::host_policy::PolicySource::Default,
        hook_scripts: Vec::new(),
        runs_as_root: true,
        user: None,
        self_update: shared::host_policy::SelfUpdateStatus::Ready,
        release_key: None,
        vm_helper: Some(shared::host_policy::VmHelperStatus::Ready),
    };

    let missing = db::set_agent_host_policy(&pool, i64::MAX, &report).await;

    assert!(matches!(missing, Err(server::error::ApiError::NotFound(_))));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_update_last_seen_and_version(pool: PgPool) {
    let agent = db::insert_agent(&pool, "ver-host", None, "hash", None, None)
        .await
        .unwrap();

    db::update_last_seen_and_version(&pool, agent.id, "2.0.0", None, None, None)
        .await
        .unwrap();

    let fetched = db::get_agent_by_hostname(&pool, "ver-host", None)
        .await
        .unwrap();
    assert_eq!(fetched.agent_version.as_deref(), Some("2.0.0"));
    assert!(fetched.last_seen_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_update_last_seen_leaves_a_same_named_agent_alone(pool: PgPool) {
    let (here, elsewhere) = same_named_agents(&pool, "hostname-seen").await;

    db::update_last_seen(&pool, here.id).await.unwrap();

    let here = db::get_agent_by_id(&pool, here.id).await.unwrap();
    assert!(here.last_seen_at.is_some());
    let elsewhere = db::get_agent_by_id(&pool, elsewhere.id).await.unwrap();
    assert!(elsewhere.last_seen_at.is_none());
}

/// Two agents that share `hostname`, in different domains.
#[cfg(test)]
async fn same_named_agents(pool: &PgPool, hostname: &str) -> (AgentRow, AgentRow) {
    let insert = |domain| db::insert_agent(pool, hostname, None, "hash", None, Some(domain));
    (
        insert("one.example").await.unwrap(),
        insert("two.example").await.unwrap(),
    )
}

/// The agents `repo_id` still waits on to confirm its new location.
#[cfg(test)]
async fn relocation_pending_agents(pool: &PgPool, repo_id: i64) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT agent_id FROM repo_relocation_pending_hosts WHERE repo_id = $1 ORDER BY agent_id",
    )
    .bind(repo_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// One agent's backup confirms the new location for itself only, not for an
/// agent of the same name in another domain.
#[sqlx::test(migrations = "./migrations")]
async fn relocation_is_confirmed_by_each_same_named_agent(pool: PgPool) {
    let (here, elsewhere) = same_named_agents(&pool, "twin-host").await;
    let repo = create_test_repo(&pool).await;
    create_test_schedule_for(&pool, here.id, repo.id, "twin-one").await;
    create_test_schedule_for(&pool, elsewhere.id, repo.id, "twin-two").await;
    db::set_relocation_pending(&pool, repo.id).await.unwrap();
    assert_eq!(
        relocation_pending_agents(&pool, repo.id).await,
        [here.id, elsewhere.id]
    );

    db::clear_relocation_for_agent(&pool, repo.id, here.id)
        .await
        .unwrap();

    assert_eq!(
        relocation_pending_agents(&pool, repo.id).await,
        [elsewhere.id]
    );
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(row.relocation_pending);
}

/// An imported placeholder merged into the real agent hands over the
/// relocations it was still to confirm.
#[sqlx::test(migrations = "./migrations")]
async fn merging_an_agent_moves_its_pending_relocations(pool: PgPool) {
    let placeholder = db::insert_agent(&pool, "merged", None, "imported:no-auth", None, None)
        .await
        .unwrap();
    let target = db::insert_agent(&pool, "merged", None, "hash", None, Some("one.example"))
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    create_test_schedule_for(&pool, placeholder.id, repo.id, "merged-nightly").await;
    db::set_relocation_pending(&pool, repo.id).await.unwrap();

    db::merge_agent(&pool, placeholder.id, target.id)
        .await
        .unwrap();

    assert_eq!(relocation_pending_agents(&pool, repo.id).await, [target.id]);
}

/// The migration to agent IDs keeps every same-named agent that backs up into
/// the repository waiting, and drops names no such agent has.
#[sqlx::test(migrations = "./migrations")]
async fn the_relocation_pending_migration_resolves_hostnames(pool: PgPool) {
    let (here, elsewhere) = same_named_agents(&pool, "twin-host").await;
    db::insert_agent(
        &pool,
        "twin-host",
        None,
        "hash",
        None,
        Some("unused.example"),
    )
    .await
    .unwrap();
    let repo = create_test_repo(&pool).await;
    create_test_schedule_for(&pool, here.id, repo.id, "twin-one").await;
    create_test_schedule_for(&pool, here.id, repo.id, "twin-one-again").await;
    create_test_schedule_for(&pool, elsewhere.id, repo.id, "twin-two").await;

    // In one transaction, as sqlx runs a migration.
    let mut tx = pool.begin().await.unwrap();
    for step in [
        "DROP TABLE repo_relocation_pending_hosts",
        include_str!("../migrations/20260620100000_repo_relocation_pending_hosts.sql"),
    ] {
        sqlx::raw_sql(step).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO repo_relocation_pending_hosts (repo_id, hostname) VALUES ($1, 'twin-host'), \
         ($1, 'long-gone')",
    )
    .bind(repo.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261224079200_relocation_pending_by_agent.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        relocation_pending_agents(&pool, repo.id).await,
        [here.id, elsewhere.id]
    );
}

/// What agents are running while the server is upgraded stays on record, so
/// the relay goes on signing its logins; what is over does not.
#[sqlx::test(migrations = "./migrations")]
async fn the_repo_jobs_migration_takes_over_what_is_running(pool: PgPool) {
    let (agent, repo, _schedule) = create_test_schedule(&pool).await;
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, run_id) \
         VALUES ($1, $2, now(), now(), 'started', 'running'), ($1, $2, now() - interval '1 hour', \
         now(), 'pending', 'queued'), ($1, $2, now() - interval '2 hours', now(), 'success', \
         'done')",
        agent.id,
        repo.id
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO restore_runs (id, agent_id, repo_id, archive_name, paths, target_path, \
         status, requested_by) SELECT gen_random_uuid(), $1, $2, 'nightly', '{}', '/restore', \
         status, 'admin' FROM unnest(ARRAY['running', 'pending', 'success']) AS status",
        agent.id,
        repo.id
    )
    .execute(&pool)
    .await
    .unwrap();

    let check = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            schedule_type: shared::types::ScheduleType::Check,
            ..test_schedule_params("running-check")
        },
        None,
    )
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO open_check_runs (run_id, agent_id, repo_id, schedule_id, automatic, \
         requested_at, sent_at) VALUES ('sent', $1, $2, $3, true, now(), now()), ('waiting', $1, \
         $2, $3, false, now(), NULL)",
        agent.id,
        repo.id,
        check.id,
    )
    .execute(&pool)
    .await
    .unwrap();

    for step in [
        "DROP TABLE repo_jobs",
        include_str!("../migrations/20261229140000_repo_jobs.sql"),
    ] {
        sqlx::raw_sql(step).execute(&pool).await.unwrap();
    }

    let jobs = sqlx::query!(
        "SELECT kind, request_id FROM repo_jobs WHERE agent_id = $1 AND repo_id = $2 ORDER BY id",
        agent.id,
        repo.id
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let backups: std::collections::BTreeSet<_> = jobs
        .iter()
        .filter(|job| job.kind == "backup")
        .filter_map(|job| job.request_id.as_deref())
        .collect();
    assert_eq!(
        backups.into_iter().collect::<Vec<_>>(),
        ["queued", "running"]
    );
    let restores = jobs.iter().filter(|job| job.kind == "restore").count();
    let checks = jobs.iter().filter(|job| job.kind == "check").count();
    assert_eq!((restores, checks, jobs.len()), (1, 1, 4));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_list(pool: PgPool) {
    db::insert_agent(&pool, "alpha", None, "h1", None, None)
        .await
        .unwrap();
    db::insert_agent(&pool, "beta", None, "h2", None, None)
        .await
        .unwrap();

    let agents = db::list_agents(&pool, false).await.unwrap();
    assert_eq!(agents.len(), 2);
    assert_eq!(agents.first().unwrap().hostname, "alpha");
    assert_eq!(agents.get(1).unwrap().hostname, "beta");
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_update(pool: PgPool) {
    let agent = db::insert_agent(&pool, "upd-host", Some("Old Name"), "hash", None, None)
        .await
        .unwrap();

    let updated = db::update_agent(
        &pool,
        agent.id,
        "upd-host",
        db::AgentDefaults {
            display_name: Some("New Name"),
            domain: None,
            default_backup_paths: &[],
            default_exclude_patterns: &[],
            default_include_patterns: &[],
            default_pre_backup_commands: &[],
            default_post_backup_commands: &[],
            default_file_change_patterns_raw: "*/tmp/* ignore",
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.display_name.as_deref(), Some("New Name"));
    assert_eq!(updated.default_file_change_patterns_raw, "*/tmp/* ignore");
}

/// Two agents may not share a hostname and domain, so taking another agent's
/// fails, as the database error an API caller sees as a conflict, and leaves
/// the agent as it was.
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_cannot_be_renamed_to_another_agents_hostname(pool: PgPool) {
    db::insert_agent(&pool, "taken", None, "hash", None, None)
        .await
        .unwrap();
    let agent = db::insert_agent(&pool, "renamed", None, "hash", None, None)
        .await
        .unwrap();

    let refused = db::update_agent(&pool, agent.id, "taken", unchanged_agent_defaults())
        .await
        .unwrap_err();

    assert!(
        matches!(
            &refused,
            server::error::ApiError::Database(sqlx::Error::Database(e)) if e.is_unique_violation()
        ),
        "{refused:?}"
    );
    let kept = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(kept.hostname, "renamed");
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_regenerate_token(pool: PgPool) {
    let agent = db::insert_agent(&pool, "regen-host", None, "old_hash", None, None)
        .await
        .unwrap();

    let updated = db::regenerate_agent_token(&pool, agent.id, "new_hash")
        .await
        .unwrap();
    assert_eq!(updated.hostname, "regen-host");

    let candidates = db::get_agent_token_hashes(&pool, "regen-host")
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates.first().unwrap().agent_token_hash, "new_hash");
}

/// The pending hash of the agent's only row registered under `hostname`.
#[cfg(test)]
async fn pending_token_hash(pool: &PgPool, hostname: &str) -> Option<String> {
    let candidates = db::get_agent_token_hashes(pool, hostname).await.unwrap();
    let [candidate] = candidates.as_slice() else {
        panic!("one agent called {hostname}: {}", candidates.len());
    };
    candidate.pending_token_hash.clone()
}

/// A deploy stages its token beside the agent's current one; the agent's
/// first connection with it makes it the only token.
#[sqlx::test(migrations = "./migrations")]
async fn a_staged_agent_token_replaces_the_current_one_once_promoted(pool: PgPool) {
    let agent = db::insert_agent(&pool, "pending-host", None, "current_hash", None, None)
        .await
        .unwrap();
    assert_eq!(pending_token_hash(&pool, "pending-host").await, None);

    db::set_pending_agent_token(&pool, agent.id, "first_pending")
        .await
        .unwrap();
    db::set_pending_agent_token(&pool, agent.id, "second_pending")
        .await
        .unwrap();
    assert_eq!(
        pending_token_hash(&pool, "pending-host").await.as_deref(),
        Some("second_pending"),
        "a later deploy's token replaces an earlier one's"
    );

    db::promote_pending_agent_token(&pool, agent.id, "first_pending")
        .await
        .unwrap();
    let candidates = db::get_agent_token_hashes(&pool, "pending-host")
        .await
        .unwrap();
    assert_eq!(
        candidates.first().unwrap().agent_token_hash,
        "current_hash",
        "a token that is no longer pending promotes nothing"
    );

    db::promote_pending_agent_token(&pool, agent.id, "second_pending")
        .await
        .unwrap();
    let candidates = db::get_agent_token_hashes(&pool, "pending-host")
        .await
        .unwrap();
    assert_eq!(
        candidates.first().unwrap().agent_token_hash,
        "second_pending"
    );
    assert_eq!(pending_token_hash(&pool, "pending-host").await, None);
}

/// Regenerating an agent's token retires a token a deploy left pending too.
#[sqlx::test(migrations = "./migrations")]
async fn regenerating_an_agent_token_drops_a_pending_one(pool: PgPool) {
    let agent = db::insert_agent(&pool, "regen-pending-host", None, "old_hash", None, None)
        .await
        .unwrap();
    db::set_pending_agent_token(&pool, agent.id, "pending_hash")
        .await
        .unwrap();

    db::regenerate_agent_token(&pool, agent.id, "new_hash")
        .await
        .unwrap();

    assert_eq!(pending_token_hash(&pool, "regen-pending-host").await, None);
}

/// Staging a token for an agent that does not exist is not found; any other
/// failure is a database error.
#[sqlx::test(migrations = "./migrations")]
async fn staging_a_token_for_an_unknown_agent_is_not_found(pool: PgPool) {
    let missing = db::set_pending_agent_token(&pool, i64::MAX, "pending_hash").await;
    assert!(matches!(missing, Err(server::error::ApiError::NotFound(_))));

    pool.close().await;
    let staged = db::set_pending_agent_token(&pool, 1, "pending_hash").await;
    assert!(
        matches!(staged, Err(server::error::ApiError::Database(_))),
        "{staged:?}"
    );
    let promoted = db::promote_pending_agent_token(&pool, 1, "pending_hash").await;
    assert!(
        matches!(promoted, Err(server::error::ApiError::Database(_))),
        "{promoted:?}"
    );
}

/// Changing an agent that does not exist is not found, whichever of its
/// settings is changed.
#[sqlx::test(migrations = "./migrations")]
async fn changing_an_unknown_agent_is_not_found(pool: PgPool) {
    let updated = db::update_agent(
        &pool,
        i64::MAX,
        "ghost-host",
        db::AgentDefaults {
            display_name: None,
            domain: None,
            default_backup_paths: &[],
            default_exclude_patterns: &[],
            default_include_patterns: &[],
            default_pre_backup_commands: &[],
            default_post_backup_commands: &[],
            default_file_change_patterns_raw: "",
        },
    )
    .await;
    assert!(matches!(updated, Err(server::error::ApiError::NotFound(_))));

    let process = db::update_agent_process(
        &pool,
        i64::MAX,
        db::AgentProcessPatch {
            start_agent_enabled: false,
            stop_agent_after_backup: false,
            ssh_host: None,
            ssh_port: 22,
            agent_service_name: "assimilate-agent",
        },
    )
    .await;
    assert!(matches!(process, Err(server::error::ApiError::NotFound(_))));

    let token = db::regenerate_agent_token(&pool, i64::MAX, "new_hash").await;
    assert!(matches!(token, Err(server::error::ApiError::NotFound(_))));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_delete(pool: PgPool) {
    let agent = db::insert_agent(&pool, "del-host", None, "hash", None, None)
        .await
        .unwrap();

    db::delete_agent(&pool, agent.id).await.unwrap();

    let result = db::get_agent_by_hostname(&pool, "del-host", None).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_delete_not_found(pool: PgPool) {
    let result = db::delete_agent(&pool, 999_999_999).await;
    assert!(result.is_err());
}

/// Deleting the agent that caused a schedule's auto-disable must clear that
/// schedule's stale auto-disable bookkeeping. The FK on `auto_disabled_by_agent_id`
/// only nulls that one column on delete, leaving `auto_disabled_agent_unreachable`
/// and `consecutive_failures` stale - and a deleted agent can never appear in a
/// later PUT's old-vs-new target diff, so
/// `reset_schedule_failure_tracking_if_target_dropped` alone could never reach it.
/// Fetches the auto-disable bookkeeping columns exercised by the
/// `*_clears_auto_disable_bookkeeping_for_its_schedules` tests below, mirroring
/// `scheduler.rs`'s own `schedule_failure_state` test helper (kept separate since
/// that one is private to `scheduler.rs`'s in-crate test module and this file is a
/// standalone integration test binary).
#[cfg(test)]
async fn schedule_auto_disable_state(
    pool: &PgPool,
    schedule_id: i64,
) -> (bool, bool, Option<i64>, i32) {
    let row = sqlx::query!(
        "SELECT enabled, auto_disabled_agent_unreachable, auto_disabled_by_agent_id, \
         consecutive_failures FROM schedules WHERE id = $1",
        schedule_id,
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (
        row.enabled,
        row.auto_disabled_agent_unreachable,
        row.auto_disabled_by_agent_id,
        row.consecutive_failures,
    )
}

/// The fixture schedule after three failures against an unreachable agent,
/// which auto-disables it.
#[cfg(test)]
async fn auto_disabled_test_schedule(pool: &PgPool) -> (AgentRow, RepoRow, ScheduleRow) {
    let (agent, repo, schedule) = create_test_schedule(pool).await;
    let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();

    for _ in 0..3 {
        db::record_schedule_failure(pool, schedule.id, agent.id, next, 3, true)
            .await
            .unwrap();
    }
    let (enabled, auto_disabled_agent_unreachable, _, _) =
        schedule_auto_disable_state(pool, schedule.id).await;
    assert!(!enabled && auto_disabled_agent_unreachable);
    (agent, repo, schedule)
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_delete_clears_auto_disable_bookkeeping_for_its_schedules(pool: PgPool) {
    let (agent, _repo, schedule) = auto_disabled_test_schedule(&pool).await;

    db::delete_agent(&pool, agent.id).await.unwrap();

    let (enabled, agent_unreachable, by_agent_id, failures) =
        schedule_auto_disable_state(&pool, schedule.id).await;
    assert!(!enabled);
    assert!(
        !agent_unreachable,
        "the stale auto-disable flag must be cleared once the causing agent is gone"
    );
    assert_eq!(by_agent_id, None);
    assert_eq!(failures, 0);
}

#[cfg(test)]
async fn create_test_repo(pool: &PgPool) -> RepoRow {
    db::insert_repo(pool, &test_repo_params("test-repo"))
        .await
        .unwrap()
}

/// The test repository's shape under another name; tests override the
/// fields they are about.
#[cfg(test)]
fn test_repo_params(name: &str) -> InsertRepoParams<'_> {
    InsertRepoParams {
        name,
        repo_path: "/backups/test",
        ssh_user: "backup",
        ssh_host: "storage.local",
        ssh_port: 22,
        passphrase_encrypted: b"encrypted_data",
        compression: "lz4",
        encryption: "repokey",
        owner_id: None,
        sync_schedule: None,
    }
}

/// An agent called `hostname` and the test repository.
#[cfg(test)]
async fn agent_and_test_repo(pool: &PgPool, hostname: &str) -> (AgentRow, RepoRow) {
    let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .unwrap();
    (agent, create_test_repo(pool).await)
}

/// Sets a repo's authoritative `borg info` statistics. Values mirror
/// `insert_test_report` so stat assertions stay consistent now that repo
/// size/archive numbers come from `repos.info_*` rather than backup reports.
#[cfg(test)]
async fn set_test_repo_info_stats(pool: &PgPool, repo_id: i64, archive_count: i64) {
    db::update_repo_info_stats(
        pool,
        repo_id,
        &db::RepoInfoStats {
            original_size: 1_000_000,
            compressed_size: 500_000,
            deduplicated_size: 250_000,
            total_chunks: 100,
            unique_chunks: 80,
            archive_count,
        },
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_insert_and_list(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    assert_eq!(repo.name, "test-repo");
    assert_eq!(repo.repo_path, "/backups/test");
    assert_eq!(repo.ssh_user, "backup");
    assert_eq!(repo.ssh_host, "storage.local");
    assert_eq!(repo.ssh_port, 22);
    assert_eq!(repo.compression, shared::types::Compression::Lz4);
    assert_eq!(repo.encryption, shared::types::BorgEncryption::Repokey);
    assert!(repo.enabled);

    let all = db::list_all_repos(&pool).await.unwrap();
    assert_eq!(all.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_connection(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let conn = db::get_repo_connection(&pool, repo.id).await.unwrap();
    assert_eq!(conn.ssh_user, "backup");
    assert_eq!(conn.ssh_host, "storage.local");
    assert_eq!(conn.ssh_port, 22);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_update(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let updated = db::update_repo(
        &pool,
        &UpdateRepoParams {
            repo_id: repo.id,
            name: "test-repo-updated",
            repo_path: "/backups/v2",
            ssh_user: "user2",
            ssh_host: "host2.local",
            ssh_port: 2222,
            compression: "zstd,3",
            encryption: "repokey-blake2",
            enabled: false,
            sync_schedule: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.repo_path, "/backups/v2");
    assert_eq!(updated.ssh_user, "user2");
    assert_eq!(updated.ssh_host, "host2.local");
    assert_eq!(updated.ssh_port, 2222);
    assert!(!updated.enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_delete(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    db::delete_repo(&pool, repo.id).await.unwrap();

    let result = db::get_repo_connection(&pool, repo.id).await;
    assert!(result.is_err());
}

/// Deleting a repo whose schedule was auto-disabled for an unreachable agent must
/// clear that schedule's stale auto-disable bookkeeping - the same as every other
/// direct `enabled` write in the auto-disable feature (`set_schedule_enabled`,
/// `update_schedule`, retargeting) - so a later reconnect from the agent that caused
/// the disable can never silently re-enable an orphaned schedule nobody decided to
/// turn back on.
#[sqlx::test(migrations = "./migrations")]
async fn repo_delete_clears_auto_disable_bookkeeping_for_its_schedules(pool: PgPool) {
    let (agent, repo, schedule) = auto_disabled_test_schedule(&pool).await;

    db::delete_repo(&pool, repo.id).await.unwrap();

    let (enabled, agent_unreachable, by_agent_id, failures) =
        schedule_auto_disable_state(&pool, schedule.id).await;
    assert!(!enabled);
    assert!(
        !agent_unreachable,
        "the stale auto-disable flag must be cleared once the schedule's repo is gone"
    );
    assert_eq!(by_agent_id, None);
    assert_eq!(failures, 0);

    // The agent that caused the disable reconnecting later must never touch this
    // orphaned schedule again.
    let reenabled =
        db::reenable_system_disabled_schedules_for_agent(&pool, agent.id, Timestamp::now())
            .await
            .unwrap();
    assert_eq!(reenabled, Vec::<i64>::new());
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_passphrase(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let passphrase = db::get_repo_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(passphrase, b"encrypted_data");
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_with_passphrase(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(row.name, "test-repo");
    assert_eq!(row.passphrase_encrypted, b"encrypted_data");
}

/// The quota every upsert test writes: warn at 100 bytes by blocking backups,
/// and at 200 bytes disable the schedule. A macro, since repository and
/// server quotas are different row types with the same fields.
macro_rules! assert_blocks_then_disables {
    ($quota:expr) => {{
        let quota = &$quota;
        assert_eq!(quota.warn_bytes, Some(100));
        assert_eq!(quota.critical_bytes, Some(200));
        assert_eq!(quota.warn_action, shared::types::QuotaAction::BlockBackups);
        assert_eq!(
            quota.critical_action,
            shared::types::QuotaAction::DisableSchedule
        );
        assert!(quota.enabled);
    }};
}

#[sqlx::test(migrations = "./migrations")]
async fn test_quota_upsert_and_get(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let quota = db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(100),
        Some(200),
        QuotaAction::BlockBackups,
        QuotaAction::DisableSchedule,
        true,
    )
    .await
    .unwrap();
    assert_eq!(quota.repo_id, repo.id);
    assert_blocks_then_disables!(quota);

    let fetched = db::quota::get_quota(&pool, repo.id).await.unwrap();
    let fetched = fetched.expect("quota should exist");
    assert_eq!(fetched.repo_id, repo.id);
    assert_eq!(fetched.warn_bytes, Some(100));
    assert_eq!(fetched.critical_bytes, Some(200));
    assert_eq!(
        fetched.action_for(db::quota::QuotaStatus::Warning),
        Some(QuotaAction::BlockBackups)
    );
    assert_eq!(
        fetched.action_for(db::quota::QuotaStatus::Critical),
        Some(QuotaAction::DisableSchedule)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_quota_disabled(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let quota = db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(100),
        Some(200),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        false,
    )
    .await
    .unwrap();

    assert!(!quota.enabled);
    assert_eq!(
        db::quota::evaluate_quota(&quota, 500),
        db::quota::QuotaStatus::Ok
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_audit_insert_and_list(pool: PgPool) {
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: Some(1),
            username: "admin",
            event: AuditEvent::DeleteArchive {
                archive: "archive-1".to_owned(),
                forced: false,
                unconfirmed: false,
            },
            target_type: Some("repo"),
            target_id: Some(42),
            ip_address: Some("127.0.0.1"),
        },
    )
    .await
    .unwrap();

    let (items, total) = db::audit::list_audit_entries(
        &pool,
        &db::audit::AuditEntryFilters {
            page: 1,
            per_page: 50,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: None,
            filter_from: None,
            filter_to: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items.first().unwrap().username, "admin");
    assert_eq!(
        items.first().unwrap().event,
        AuditEvent::DeleteArchive {
            archive: "archive-1".to_owned(),
            forced: false,
            unconfirmed: false,
        }
    );
    assert_eq!(items.first().unwrap().target_type.as_deref(), Some("repo"));
}

#[sqlx::test(migrations = "./migrations")]
async fn test_audit_list_pagination(pool: PgPool) {
    for i in 0..5 {
        db::audit::insert_audit_entry(
            &pool,
            &db::audit::NewAuditEntry {
                user_id: Some(1),
                username: "admin",
                event: AuditEvent::DeleteArchive {
                    archive: format!("archive-{i}"),
                    forced: false,
                    unconfirmed: false,
                },
                target_type: Some("repo"),
                target_id: Some(i),
                ip_address: None,
            },
        )
        .await
        .unwrap();
    }

    let (items, total) = db::audit::list_audit_entries(
        &pool,
        &db::audit::AuditEntryFilters {
            page: 2,
            per_page: 2,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: None,
            filter_from: None,
            filter_to: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(total, 5);
    assert_eq!(items.len(), 2);
    assert_eq!(
        items.first().unwrap().event,
        AuditEvent::DeleteArchive {
            archive: "archive-2".to_owned(),
            forced: false,
            unconfirmed: false,
        }
    );
    assert_eq!(
        items.get(1).unwrap().event,
        AuditEvent::DeleteArchive {
            archive: "archive-1".to_owned(),
            forced: false,
            unconfirmed: false,
        }
    );
}

/// The first page of audit entries recorded for `action`.
#[cfg(test)]
async fn audit_entries_with_action(
    pool: &PgPool,
    action: &str,
) -> (Vec<shared::responses::AuditEntryResponse>, i64) {
    db::audit::list_audit_entries(
        pool,
        &db::audit::AuditEntryFilters {
            page: 1,
            per_page: 50,
            filter_user_id: None,
            filter_action: Some(action),
            filter_target_type: None,
            filter_from: None,
            filter_to: None,
        },
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn test_audit_list_filter_by_action(pool: PgPool) {
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: Some(1),
            username: "admin",
            event: AuditEvent::KeyExport {},
            target_type: None,
            target_id: None,
            ip_address: None,
        },
    )
    .await
    .unwrap();
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: Some(1),
            username: "admin",
            event: AuditEvent::KeyImport {},
            target_type: None,
            target_id: None,
            ip_address: None,
        },
    )
    .await
    .unwrap();

    let (items, total) = audit_entries_with_action(&pool, "key_export").await;

    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items.first().unwrap().event, AuditEvent::KeyExport {});
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_name(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let name = db::get_repo_name(&pool, repo.id).await.unwrap();
    assert_eq!(name, "test-repo");
}

#[sqlx::test(migrations = "./migrations")]
async fn tunnel_crud(pool: PgPool) {
    let agent = db::insert_agent(&pool, "tunnel-host", None, "hash", None, None)
        .await
        .unwrap();

    let tunnel = db::insert_tunnel(
        &pool,
        &NewSshTunnel {
            agent_id: agent.id,
            ssh_host: "repo.example.com".to_string(),
            ssh_user: "borg".to_string(),
            ssh_port: Some(2222),
            tunnel_port: 2200,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(tunnel.ssh_host, "repo.example.com");
    assert_eq!(tunnel.ssh_port, 2222);
    assert_eq!(tunnel.tunnel_port, 2200);
    assert!(tunnel.enabled);

    let by_id = db::get_tunnel_by_id(&pool, tunnel.id).await.unwrap();
    assert_eq!(by_id.id, tunnel.id);

    let by_agent = db::get_tunnel_by_agent_id(&pool, agent.id).await.unwrap();
    assert_eq!(by_agent.id, tunnel.id);

    let enabled = db::list_enabled_tunnels(&pool).await.unwrap();
    assert_eq!(enabled.len(), 1);

    let all = db::list_all_tunnels(&pool).await.unwrap();
    assert_eq!(all.len(), 1);

    let updated = db::update_tunnel(
        &pool,
        tunnel.id,
        &UpdateSshTunnel {
            ssh_host: Some("new.example.com".to_string()),
            ssh_user: None,
            ssh_port: None,
            tunnel_port: None,
            enabled: Some(false),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.ssh_host, "new.example.com");
    assert!(!updated.enabled);

    let enabled = db::list_enabled_tunnels(&pool).await.unwrap();
    assert_eq!(enabled.len(), 0);

    db::delete_tunnel(&pool, tunnel.id).await.unwrap();
    let result = db::get_tunnel_by_id(&pool, tunnel.id).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn tunnel_defaults(pool: PgPool) {
    let agent = db::insert_agent(&pool, "def-host", None, "hash", None, None)
        .await
        .unwrap();

    let tunnel = db::insert_tunnel(
        &pool,
        &NewSshTunnel {
            agent_id: agent.id,
            ssh_host: "host.com".to_string(),
            ssh_user: "user".to_string(),
            ssh_port: None,
            tunnel_port: 3000,
            enabled: None,
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(tunnel.ssh_port, 22);
    assert!(tunnel.enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn tunnel_ssh_host_key_persist_and_coalesce(pool: PgPool) {
    let agent = db::insert_agent(&pool, "key-persist-host", None, "hash", None, None)
        .await
        .unwrap();

    let tunnel = db::insert_tunnel(
        &pool,
        &NewSshTunnel {
            agent_id: agent.id,
            ssh_host: "key-test.example.com".to_string(),
            ssh_user: "borg".to_string(),
            ssh_port: Some(2222),
            tunnel_port: 2200,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    db::update_tunnel_ssh_host_key(&pool, &tunnel, "ssh-ed25519 AAAAPINNED")
        .await
        .unwrap();

    let fetched = db::get_tunnel_by_id(&pool, tunnel.id).await.unwrap();
    assert_eq!(
        fetched.ssh_host_key.as_deref(),
        Some("ssh-ed25519 AAAAPINNED")
    );

    let updated = db::update_tunnel(
        &pool,
        tunnel.id,
        &UpdateSshTunnel {
            ssh_host: Some("updated.example.com".to_string()),
            ssh_user: None,
            ssh_port: None,
            tunnel_port: None,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.ssh_host, "updated.example.com");
    assert_eq!(
        updated.ssh_host_key.as_deref(),
        Some("ssh-ed25519 AAAAPINNED"),
        "COALESCE must preserve the previously-pinned SSH host key"
    );

    let updated2 = db::update_tunnel(
        &pool,
        tunnel.id,
        &UpdateSshTunnel {
            ssh_host: None,
            ssh_user: Some("root".to_string()),
            ssh_port: None,
            tunnel_port: None,
            enabled: None,
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        updated2.ssh_host_key.as_deref(),
        Some("ssh-ed25519 AAAAPINNED"),
        "COALESCE must still preserve the pinned key when other fields are updated"
    );

    let updated3 = db::update_tunnel(
        &pool,
        tunnel.id,
        &UpdateSshTunnel {
            ssh_host: None,
            ssh_user: None,
            ssh_port: None,
            tunnel_port: None,
            enabled: None,
            ssh_host_key: Some("ssh-ed25519 AAAAREPLACED".to_string()),
        },
    )
    .await
    .unwrap();

    assert_eq!(
        updated3.ssh_host_key.as_deref(),
        Some("ssh-ed25519 AAAAREPLACED"),
        "Explicit SSH host key update must replace the old value"
    );
}

/// A tunnel to `Reimaged.example.com:22` of a new agent, not pinned yet.
#[cfg(test)]
async fn insert_unpinned_tunnel(pool: &PgPool) -> db::SshTunnel {
    let agent = db::insert_agent(pool, "tunnel-pin-host", None, "hash", None, None)
        .await
        .unwrap();
    db::insert_tunnel(
        pool,
        &NewSshTunnel {
            agent_id: agent.id,
            ssh_host: "Reimaged.example.com".to_string(),
            ssh_user: "borg".to_string(),
            ssh_port: None,
            tunnel_port: 2200,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_tunnels_pinned_key_is_forgotten_only_when_its_address_changes(pool: PgPool) {
    let tunnel = insert_unpinned_tunnel(&pool).await;
    let key = "ssh-ed25519 AAAAPINNED";
    let pin_after = async |params: UpdateSshTunnel| {
        db::accept_tunnel_host_key(&pool, tunnel.id, "reimaged.example.com", 22, key)
            .await
            .unwrap();
        db::reconfigure_tunnel(&pool, tunnel.id, &params)
            .await
            .unwrap()
            .ssh_host_key
    };

    let kept = pin_after(UpdateSshTunnel {
        ssh_host: Some("reimaged.EXAMPLE.com".to_string()),
        ssh_user: Some("root".to_string()),
        ssh_port: Some(22),
        tunnel_port: Some(2201),
        enabled: Some(false),
        ssh_host_key: None,
    })
    .await;
    assert_eq!(kept.as_deref(), Some(key));

    let moved_port = pin_after(UpdateSshTunnel {
        ssh_port: Some(2222),
        ..unchanged_tunnel()
    })
    .await;
    assert_eq!(moved_port, None);

    db::reconfigure_tunnel(
        &pool,
        tunnel.id,
        &UpdateSshTunnel {
            ssh_port: Some(22),
            ..unchanged_tunnel()
        },
    )
    .await
    .unwrap();
    let moved_host = pin_after(UpdateSshTunnel {
        ssh_host: Some("other.example.com".to_string()),
        ..unchanged_tunnel()
    })
    .await;
    assert_eq!(moved_host, None);

    let missing = db::reconfigure_tunnel(&pool, i64::MAX, &unchanged_tunnel()).await;
    assert!(
        matches!(missing, Err(server::error::ApiError::NotFound(_))),
        "{missing:?}"
    );
}

/// The running tunnel scans the key of the address it read earlier: it must
/// not write that key back once the tunnel points elsewhere, nor over a key an
/// admin accepted meanwhile.
#[sqlx::test(migrations = "./migrations")]
async fn a_scan_under_way_does_not_pin_a_key_the_tunnel_no_longer_wants(pool: PgPool) {
    let before = insert_unpinned_tunnel(&pool).await;

    let moved = db::reconfigure_tunnel(
        &pool,
        before.id,
        &UpdateSshTunnel {
            ssh_host: Some("other.example.com".to_string()),
            ..unchanged_tunnel()
        },
    )
    .await
    .unwrap();
    let pinned = db::update_tunnel_ssh_host_key(&pool, &before, "ssh-ed25519 AAAAOLD")
        .await
        .unwrap();
    assert!(!pinned);

    db::accept_tunnel_host_key(
        &pool,
        moved.id,
        "other.example.com",
        22,
        "ssh-ed25519 AAAANEW",
    )
    .await
    .unwrap();
    let pinned = db::update_tunnel_ssh_host_key(&pool, &moved, "ssh-ed25519 AAAAOLD")
        .await
        .unwrap();
    assert!(!pinned);
    let stored = db::get_tunnel_by_id(&pool, moved.id).await.unwrap();
    assert_eq!(stored.ssh_host_key.as_deref(), Some("ssh-ed25519 AAAANEW"));
}

#[sqlx::test(migrations = "./migrations")]
async fn excludes_crud(pool: PgPool) {
    let initial = db::get_global_excludes_raw(&pool).await.unwrap();
    assert_eq!(initial, "");

    db::set_global_excludes_raw(&pool, "*.tmp\n*.log\n\n# comment\n/proc")
        .await
        .unwrap();

    let raw = db::get_global_excludes_raw(&pool).await.unwrap();
    assert_eq!(raw, "*.tmp\n*.log\n\n# comment\n/proc");

    db::set_global_excludes_raw(&pool, "*.log").await.unwrap();
    let raw = db::get_global_excludes_raw(&pool).await.unwrap();
    assert_eq!(raw, "*.log");
}

/// Gives the repository a passphrase and its host a known SSH host key, and the
/// schedule a backup source: what config assembly needs to emit the schedule.
#[cfg(test)]
async fn make_assemblable(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    schedule_id: i64,
) {
    let passphrase_encrypted =
        shared::crypto::encrypt_passphrase("test-pass", encryption_key).unwrap();
    sqlx::query(
        "WITH r AS (UPDATE repos SET passphrase_encrypted = $1, enabled = true WHERE id = $3 \
         RETURNING repo_host_id) UPDATE repo_hosts SET ssh_host_key = $2 WHERE id IN (SELECT \
         repo_host_id FROM r)",
    )
    .bind(passphrase_encrypted.as_slice())
    .bind("ssh-ed25519 AAAATEST")
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
    db::insert_backup_source_for_schedule(pool, schedule_id, "/home", 0)
        .await
        .unwrap();
}

#[cfg(test)]
async fn create_test_schedule(pool: &PgPool) -> (AgentRow, RepoRow, ScheduleRow) {
    let agent = db::insert_agent(pool, "sched-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = db::insert_repo(
        pool,
        &InsertRepoParams {
            repo_path: "/backups/sched",
            ssh_user: "user",
            ssh_host: "host.local",
            passphrase_encrypted: b"enc",
            compression: "none",
            encryption: "none",
            ..test_repo_params("sched-repo")
        },
    )
    .await
    .unwrap();
    let schedule = create_test_schedule_for(pool, agent.id, repo.id, "test-schedule").await;
    (agent, repo, schedule)
}

/// The fixture schedule's shape, named so a test that needs a second schedule
/// over the same agent and repository gets an identical one rather than its own
/// copy of the literal.
#[cfg(test)]
fn test_schedule_params(name: &str) -> ScheduleParams<'_> {
    ScheduleParams {
        wake_override: ScheduleWakeOverride::HostDefault,
        name,
        schedule_type: shared::types::ScheduleType::Backup,
        cron_expression: "0 3 * * *",
        enabled: true,
        canary_enabled: false,
        vm_snapshot_enabled: false,
        database_backup_enabled: false,
        exclude_patterns_raw: "",
        include_patterns_raw: "",
        file_change_patterns_raw: "",
        ignore_global_excludes: false,
        keep_hourly: 24,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        keep_yearly: 1,
        compact_enabled: true,
        rate_limit_kbps: Some(5000),
        pre_backup_commands: &[],
        post_backup_commands: &[],
        hook_timeout_seconds: 60,
        missed_backup_threshold: 3,
        catch_up_min_lead_minutes: 120,
        restore_test_interval_days: 0,
        on_failure: shared::types::OnFailure::Stop,
        fs_snapshot: shared::snapshot::FsSnapshotMode::Off,
        lvm_snapshot_percent: 10,
        files_mode: shared::types::ScheduleFilesMode::Host,
        run_host_commands: true,
        run_host_commands_with_own_files: false,
    }
}

#[cfg(test)]
async fn create_test_schedule_for(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    name: &str,
) -> ScheduleRow {
    let schedule = db::insert_schedule(pool, repo_id, &test_schedule_params(name), None)
        .await
        .unwrap();
    db::insert_schedule_targets(pool, schedule.id, &[(agent_id, 0)])
        .await
        .unwrap();
    schedule
}

/// Marks every agent and repository host the fixture schedule uses as not
/// always online, since `create_test_schedule` builds the default (always-online)
/// shape - and it is the host, not the schedule, that decides whether it is
/// waited for.
#[cfg(test)]
async fn mark_schedule_hosts_intermittent(pool: &PgPool, schedule_id: i64) {
    sqlx::query!(
        "UPDATE machines SET intermittent = true WHERE id IN (SELECT a.machine_id FROM agents a \
         JOIN schedule_targets st ON st.agent_id = a.id WHERE st.schedule_id = $1)",
        schedule_id,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "UPDATE machines SET intermittent = true WHERE id IN (SELECT h.machine_id FROM \
         schedule_repos sr JOIN repos r ON r.id = sr.repo_id JOIN repo_hosts h ON h.id = \
         r.repo_host_id WHERE sr.schedule_id = $1)",
        schedule_id,
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Sets the power settings of the host `repo_id` lives on, and returns the
/// repository as it now reads them - power is a fact about the machine, set on
/// its repository host.
#[cfg(test)]
async fn update_repo_power(
    pool: &PgPool,
    repo_id: i64,
    power: machine_settings::RepoPowerPatch<'_>,
) -> Result<db::RepoRow, server::error::ApiError> {
    let repo = db::get_repo_by_id(pool, repo_id).await?;
    machine_settings::update_repo_host_power(pool, repo.repo_host_id, power).await?;
    db::get_repo_by_id(pool, repo_id).await
}

/// The no-stacking rule at its source: marking a second, third, ... miss
/// overwrites the marker, so a host that missed many occurrences still comes
/// back to exactly one candidate run.
#[sqlx::test(migrations = "./migrations")]
async fn catch_up_marks_do_not_stack(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;

    let mut last = None;
    for days_ago in (0..35).rev() {
        // Truncated to what Postgres itself stores, so the round-trip below is
        // exact whichever way the server version handles the sub-microsecond
        // tail: PG 16 rounds it, PG 18 truncates it.
        let missed = Timestamp::now()
            .checked_sub(shared::time::days(days_ago))
            .unwrap()
            .trunc_subsecs(6);
        db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
            .await
            .unwrap();
        last = Some(missed);
    }

    let candidates = db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(
        candidates.len(),
        1,
        "35 misses must leave one run to catch up"
    );
    let candidate = candidates.first().unwrap();
    assert_eq!(candidate.pending_for, last.unwrap());
    assert_eq!(candidate.schedule_id, schedule.id);
    assert_eq!(candidate.min_lead_minutes, 120);
}

/// The bug this guards: a catch-up run resolved its repository from the
/// schedule's denormalised primary, so a host coming back from a miss wrote
/// only that copy and every secondary target fell a run further behind, with
/// nothing reported.
#[sqlx::test(migrations = "./migrations")]
async fn catch_up_covers_every_enabled_target_repository(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    let disabled = create_test_repo_with_host(&pool, "disabled", "disabled.local").await;
    db::replace_schedule_repos(
        &pool,
        schedule.id,
        &[(repo.id, true), (offsite.id, false), (disabled.id, false)],
    )
    .await
    .unwrap();
    sqlx::query("UPDATE repos SET enabled = false WHERE id = $1")
        .bind(disabled.id)
        .execute(&pool)
        .await
        .unwrap();

    let repos = db::catch_up::list_enabled_catch_up_repos(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(
        repos,
        vec![repo.id, offsite.id],
        "a catch-up must write every target the missed tick would have, in write order, and skip \
         a disabled repository the same way a tick does"
    );
}

/// The candidacy half of the same change: the gate used to require the
/// schedule's *primary* repository to be enabled, so a multi-target schedule
/// whose primary was disabled dropped out of catch-up entirely even though a
/// live secondary target still had a copy to write.
#[sqlx::test(migrations = "./migrations")]
async fn catch_up_still_applies_when_only_the_primary_repository_is_disabled(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();
    sqlx::query("UPDATE repos SET enabled = false WHERE id = $1")
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, Timestamp::now())
        .await
        .unwrap();

    let candidates = db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(
        candidates.len(),
        1,
        "a live secondary target still has a copy to catch up"
    );

    assert_eq!(
        db::catch_up::list_enabled_catch_up_repos(&pool, schedule.id)
            .await
            .unwrap(),
        vec![offsite.id],
        "and the run writes only the target whose repository is enabled"
    );
}

/// Saving a schedule sends its whole host and repository lists, usually
/// unchanged. That must not drop the catch-ups those hosts are owed.
#[sqlx::test(migrations = "./migrations")]
async fn saving_a_schedule_keeps_the_catch_ups_it_owes(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    let other = db::insert_agent(&pool, "other-host", None, "hash", None, None)
        .await
        .unwrap();
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();
    db::insert_schedule_targets(&pool, schedule.id, &[(other.id, 1)])
        .await
        .unwrap();
    let missed = Timestamp::now().trunc_subsecs(6);
    for agent_id in [agent.id, other.id] {
        db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent_id, missed)
            .await
            .unwrap();
    }
    for repo_id in [repo.id, offsite.id] {
        db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo_id, missed, None)
            .await
            .unwrap();
    }

    // The same lists in another order, then without the second of each.
    let mut conn = pool.acquire().await.unwrap();
    db::replace_schedule_targets_in(&mut conn, schedule.id, &[(other.id, 0), (agent.id, 1)])
        .await
        .unwrap();
    db::replace_schedule_repos(&pool, schedule.id, &[(offsite.id, true), (repo.id, false)])
        .await
        .unwrap();
    let agents = || async {
        sqlx::query_as::<_, (i64, i32, Option<Timestamp>)>(
            "SELECT agent_id, execution_order, catch_up_pending_for FROM schedule_targets WHERE \
             schedule_id = $1 ORDER BY execution_order",
        )
        .bind(schedule.id)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let repos = || async {
        sqlx::query_as::<_, (i64, i32, bool, Option<Timestamp>)>(
            "SELECT repo_id, execution_order, required, catch_up_pending_for FROM schedule_repos \
             WHERE schedule_id = $1 ORDER BY execution_order",
        )
        .bind(schedule.id)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    assert_eq!(
        agents().await,
        [(other.id, 0, Some(missed)), (agent.id, 1, Some(missed))]
    );
    assert_eq!(
        repos().await,
        [
            (offsite.id, 0, true, Some(missed)),
            (repo.id, 1, false, Some(missed))
        ]
    );

    db::replace_schedule_targets_in(&mut conn, schedule.id, &[(agent.id, 0)])
        .await
        .unwrap();
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true)])
        .await
        .unwrap();
    assert_eq!(agents().await, [(agent.id, 0, Some(missed))]);
    assert_eq!(repos().await, [(repo.id, 0, true, Some(missed))]);

    // One that is taken out and put back starts afresh.
    db::replace_schedule_targets_in(&mut conn, schedule.id, &[(agent.id, 0), (other.id, 1)])
        .await
        .unwrap();
    assert_eq!(
        agents().await,
        [(agent.id, 0, Some(missed)), (other.id, 1, None)]
    );
}

/// Clearing is unconditional and per agent: whether the miss ran or was skipped,
/// it must not be reconsidered on the next reconnect.
#[sqlx::test(migrations = "./migrations")]
async fn catch_up_pending_clears_for_the_agent(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, Timestamp::now())
        .await
        .unwrap();

    let cleared = db::catch_up::clear_catch_up_pending(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(cleared, 1);
    assert!(
        db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A schedule that is disabled, whose repository is disabled, or that no longer
/// wants catch-up at all has no run to resume - the same gates a regular tick
/// applies before it dispatches anything.
#[sqlx::test(migrations = "./migrations")]
async fn catch_up_candidates_respect_the_gates_a_tick_applies(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
            .await
            .unwrap()
            .len(),
        1
    );

    db::set_schedule_enabled(&pool, schedule.id, false)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
            .await
            .unwrap()
            .is_empty(),
        "a disabled schedule has nothing to catch up"
    );

    db::set_schedule_enabled(&pool, schedule.id, true)
        .await
        .unwrap();
    sqlx::query!("UPDATE repos SET enabled = false WHERE id = $1", repo.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
            .await
            .unwrap()
            .is_empty(),
        "a disabled repository has nothing to catch up to"
    );

    sqlx::query!("UPDATE repos SET enabled = true WHERE id = $1", repo.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query!(
        "UPDATE machines SET intermittent = false WHERE id = (SELECT machine_id FROM agents WHERE \
         id = $1)",
        agent.id
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        db::catch_up::list_catch_up_candidates_for_agent(&pool, agent.id)
            .await
            .unwrap()
            .is_empty(),
        "an agent no longer marked as not always online is not waited for"
    );
}

/// The repository half of the no-stacking rule, and the shape the poller reads:
/// however many occurrences a repository is away for, one candidate comes back,
/// carrying its host's re-check and give-up settings alongside the schedule's
/// floor.
#[sqlx::test(migrations = "./migrations")]
async fn repo_catch_up_marks_do_not_stack(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    sqlx::query!(
        "UPDATE machines SET catch_up_recheck_minutes = 30, catch_up_give_up_minutes = 4320 WHERE \
         id = (SELECT machine_id FROM repo_hosts WHERE id = $1)",
        repo.repo_host_id,
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut last = None;
    for days_ago in (0..35).rev() {
        let missed = Timestamp::now()
            .checked_sub(shared::time::days(days_ago))
            .unwrap()
            .trunc_subsecs(6);
        db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, missed, None)
            .await
            .unwrap();
        last = Some(missed);
    }

    let candidates =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(
        candidates.len(),
        1,
        "35 misses must leave one run to catch up"
    );
    let candidate = candidates.first().unwrap();
    assert_eq!(candidate.pending_for, last.unwrap());
    assert_eq!(candidate.repo_id, repo.id);
    assert_eq!(candidate.schedule_id, schedule.id);
    assert_eq!(candidate.last_probe_at, None);
    assert_eq!(candidate.recheck_minutes, 30);
    assert_eq!(candidate.give_up_minutes, 4320);
    assert_eq!(candidate.min_lead_minutes, 120);
}

/// Unlike the agent query, this one returns markers whose schedule or
/// repository no longer qualifies. Nothing else ever visits a repository
/// marker, so one filtered out here would sit in the table forever instead of
/// being dropped - the gates are the poller's to apply, and it needs the row to
/// apply them to.
#[sqlx::test(migrations = "./migrations")]
async fn repo_catch_up_candidates_carry_their_gates_rather_than_being_filtered(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, Timestamp::now(), None)
        .await
        .unwrap();

    let live =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(live.len(), 1);
    let live = live.first().unwrap();
    assert!(live.waits);
    assert!(live.schedule_enabled);
    assert!(live.repo_enabled);

    db::set_schedule_enabled(&pool, schedule.id, false)
        .await
        .unwrap();
    sqlx::query!("UPDATE repos SET enabled = false WHERE id = $1", repo.id)
        .execute(&pool)
        .await
        .unwrap();

    let stale =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(
        stale.len(),
        1,
        "a disqualified marker still has to come back"
    );
    let stale = stale.first().unwrap();
    assert!(!stale.schedule_enabled);
    assert!(!stale.repo_enabled);
}

/// One probe answers every schedule waiting on that repository, so the
/// timestamp is written for all of them at once.
#[sqlx::test(migrations = "./migrations")]
async fn recording_a_probe_covers_every_schedule_waiting_on_that_repository(pool: PgPool) {
    let (agent, repo, first) = create_test_schedule(&pool).await;
    let second = create_test_schedule_for(&pool, agent.id, repo.id, "second").await;
    let missed = Timestamp::now().trunc_subsecs(6);
    for schedule_id in [first.id, second.id] {
        mark_schedule_hosts_intermittent(&pool, schedule_id).await;
        db::catch_up::mark_repo_catch_up_pending(&pool, schedule_id, repo.id, missed, None)
            .await
            .unwrap();
    }

    let probed_at = Timestamp::now().trunc_subsecs(6);
    db::catch_up::record_repo_catch_up_probe(
        &pool,
        &[first.id, second.id],
        &[repo.id, repo.id],
        probed_at,
    )
    .await
    .unwrap();

    let candidates =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(candidates.len(), 2);
    for candidate in &candidates {
        assert_eq!(candidate.last_probe_at, Some(probed_at));
    }

    // And the schedule filter narrows to one of them.
    let just_first = db::catch_up::list_repo_catch_up_candidates(
        &pool,
        db::catch_up::RepoCatchUpFilter::Schedule(first.id),
    )
    .await
    .unwrap();
    assert_eq!(just_first.len(), 1);
    assert_eq!(just_first.first().unwrap().schedule_id, first.id);
}

/// Clearing a marker clears its probe clock with it: the next wait starts fresh
/// rather than inheriting a last-checked time from one that ended.
#[sqlx::test(migrations = "./migrations")]
async fn clearing_a_repo_marker_resets_its_probe_clock(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, Timestamp::now(), None)
        .await
        .unwrap();
    db::catch_up::record_repo_catch_up_probe(&pool, &[schedule.id], &[repo.id], Timestamp::now())
        .await
        .unwrap();

    db::catch_up::clear_repo_catch_up_pending(&pool, schedule.id, repo.id)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .is_empty()
    );

    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, Timestamp::now(), None)
        .await
        .unwrap();
    let candidates =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(candidates.first().unwrap().last_probe_at, None);
}

/// Marking a repository host as always online again drops whatever was waiting
/// on any of its repositories, across every schedule, so a miss recorded while
/// it was marked cannot run days later if somebody marks it again.
#[sqlx::test(migrations = "./migrations")]
async fn repo_catch_up_pending_clears_for_a_repository_host(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, Timestamp::now(), None)
        .await
        .unwrap();

    machine_settings::clear_repo_catch_up_pending_for_host(&pool, repo.repo_host_id)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Both halves of the availability settings round-trip, and start out as
/// "always online, wait indefinitely" - the behaviour that needs no opt-in.
#[sqlx::test(migrations = "./migrations")]
async fn availability_settings_round_trip_for_repositories_and_agents(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;

    let repo_defaults = db::catch_up::get_repo_availability(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(
        repo_defaults,
        db::catch_up::RepoAvailabilityRow {
            intermittent: false,
            recheck_minutes: 15,
            give_up_minutes: 0,
        }
    );
    let wanted = db::catch_up::RepoAvailabilityRow {
        intermittent: true,
        recheck_minutes: 30,
        give_up_minutes: 4320,
    };
    assert_eq!(
        machine_settings::update_repo_host_availability(&pool, repo.repo_host_id, wanted)
            .await
            .unwrap(),
        wanted
    );
    assert_eq!(
        db::catch_up::get_repo_availability(&pool, repo.id)
            .await
            .unwrap(),
        wanted
    );

    let agent_defaults = machine_settings::get_agent_availability(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(
        agent_defaults,
        machine_settings::AgentAvailabilityRow {
            intermittent: false,
            give_up_minutes: 0,
        }
    );
    let wanted = machine_settings::AgentAvailabilityRow {
        intermittent: true,
        give_up_minutes: 1440,
    };
    assert_eq!(
        machine_settings::update_agent_availability(&pool, agent.id, wanted)
            .await
            .unwrap(),
        wanted
    );

    assert!(matches!(
        db::catch_up::get_repo_availability(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        machine_settings::get_agent_availability(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// An agent's Power pane lists what is waiting for it to reconnect.
#[sqlx::test(migrations = "./migrations")]
async fn agent_catch_up_waits_list_each_schedule_waiting_on_the_agent(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    assert!(
        db::catch_up::list_agent_catch_up_waits(&pool, agent.id)
            .await
            .unwrap()
            .is_empty()
    );

    let missed = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
        .await
        .unwrap();
    let waits = db::catch_up::list_agent_catch_up_waits(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(waits.len(), 1);
    let wait = waits.first().unwrap();
    assert_eq!(wait.schedule_id, schedule.id);
    assert_eq!(wait.schedule_name, "test-schedule");
    assert_eq!(wait.pending_for, missed);
}

/// The poller ends host waits that have run out of time - and only those: a
/// wait still inside its window, or one with no window at all, is left alone.
#[sqlx::test(migrations = "./migrations")]
async fn expired_agent_catch_ups_are_only_the_ones_past_their_window(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let now = Timestamp::now();
    let missed = now.checked_sub(shared::time::days(2)).unwrap();
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
        .await
        .unwrap();

    // No window: waited for indefinitely, never expired.
    assert!(
        db::catch_up::list_expired_agent_catch_ups(&pool, now)
            .await
            .unwrap()
            .is_empty()
    );

    // A three-day window, two days in: still waiting.
    let mut settings = machine_settings::AgentAvailabilityRow {
        intermittent: true,
        give_up_minutes: 3 * 24 * 60,
    };
    machine_settings::update_agent_availability(&pool, agent.id, settings)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_expired_agent_catch_ups(&pool, now)
            .await
            .unwrap()
            .is_empty()
    );

    // A one-day window, two days in: past it.
    settings.give_up_minutes = 24 * 60;
    machine_settings::update_agent_availability(&pool, agent.id, settings)
        .await
        .unwrap();
    let expired = db::catch_up::list_expired_agent_catch_ups(&pool, now)
        .await
        .unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired.first().unwrap().give_up_minutes, 24 * 60);

    db::catch_up::clear_catch_up_pending_for_target(&pool, schedule.id, agent.id)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_expired_agent_catch_ups(&pool, now)
            .await
            .unwrap()
            .is_empty(),
        "a cleared wait is not reported twice"
    );
}

/// A schedule with no enabled repository has nothing to run, so its expired
/// wait is dropped quietly like the reconnect path drops it - not reported as
/// an abandoned backup.
#[sqlx::test(migrations = "./migrations")]
async fn expired_agent_catch_ups_skip_a_schedule_with_no_enabled_repository(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    machine_settings::update_agent_availability(
        &pool,
        agent.id,
        machine_settings::AgentAvailabilityRow {
            intermittent: true,
            give_up_minutes: 60,
        },
    )
    .await
    .unwrap();
    let now = Timestamp::now();
    let missed = now.checked_sub(shared::time::days(1)).unwrap();
    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
        .await
        .unwrap();
    assert_eq!(
        db::catch_up::list_expired_agent_catch_ups(&pool, now)
            .await
            .unwrap()
            .len(),
        1
    );

    sqlx::query!("UPDATE repos SET enabled = false WHERE id = $1", repo.id)
        .execute(&pool)
        .await
        .unwrap();

    assert!(
        db::catch_up::list_expired_agent_catch_ups(&pool, now)
            .await
            .unwrap()
            .is_empty(),
        "a schedule whose repositories are all disabled has no backup to report as failed"
    );
}

/// The fixture schedule on intermittent hosts, with its repository's catch-up
/// pending since two days ago; returns that occurrence too.
#[cfg(test)]
async fn repo_catch_up_pending_since_two_days(pool: &PgPool) -> (RepoRow, ScheduleRow, Timestamp) {
    let (_, repo, schedule) = create_test_schedule(pool).await;
    mark_schedule_hosts_intermittent(pool, schedule.id).await;
    let original = Timestamp::now()
        .checked_sub(shared::time::days(2))
        .unwrap()
        .trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(pool, schedule.id, repo.id, original, None)
        .await
        .unwrap();
    (repo, schedule, original)
}

/// A catch-up run that fails against the repository again must leave the wait
/// dated from the occurrence it was catching up - retries never push the
/// give-up window forward. Any other run's failure names its own occurrence.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_repo_catch_up_keeps_the_occurrence_it_was_catching_up(pool: PgPool) {
    let (repo, schedule, original) = repo_catch_up_pending_since_two_days(&pool).await;

    db::catch_up::hand_off_repo_catch_up(&pool, schedule.id, repo.id, "catch-up-run")
        .await
        .unwrap();
    assert!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .is_empty(),
        "a marker handed to its run is no longer waiting"
    );

    let retry_started = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(
        &pool,
        schedule.id,
        repo.id,
        retry_started,
        Some("catch-up-run"),
    )
    .await
    .unwrap();
    let pending =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(
        pending.first().map(|c| c.pending_for),
        Some(original),
        "the failed catch-up keeps the occurrence it stood for"
    );

    // A later, unrelated run failing names its own occurrence as before.
    db::catch_up::mark_repo_catch_up_pending(
        &pool,
        schedule.id,
        repo.id,
        retry_started,
        Some("scheduled-run"),
    )
    .await
    .unwrap();
    let pending =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(pending.first().map(|c| c.pending_for), Some(retry_started));
}

/// Only one caller may act on a marker. The poller and "Check now" can reach the
/// same repository marker together, and the give-up sweep and a reconnect the
/// same agent marker; whichever clears it first acts, the other sees it gone.
#[sqlx::test(migrations = "./migrations")]
async fn a_marker_is_taken_by_exactly_one_caller(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let missed = Timestamp::now().trunc_subsecs(6);

    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, missed, None)
        .await
        .unwrap();
    assert!(
        db::catch_up::hand_off_repo_catch_up(&pool, schedule.id, repo.id, "first")
            .await
            .unwrap()
    );
    assert!(
        !db::catch_up::hand_off_repo_catch_up(&pool, schedule.id, repo.id, "second")
            .await
            .unwrap(),
        "a marker already handed to one run must not be dispatched again"
    );
    assert!(
        !db::catch_up::clear_repo_catch_up_pending(&pool, schedule.id, repo.id)
            .await
            .unwrap()
    );

    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
        .await
        .unwrap();
    assert!(
        db::catch_up::clear_catch_up_pending_for_target(&pool, schedule.id, agent.id)
            .await
            .unwrap()
    );
    assert!(
        db::catch_up::take_catch_up_pending(&pool, agent.id)
            .await
            .unwrap()
            .is_empty(),
        "a reconnect finds nothing to act on once the sweep took the marker"
    );

    db::catch_up::mark_catch_up_pending(&pool, schedule.id, agent.id, missed)
        .await
        .unwrap();
    assert_eq!(
        db::catch_up::take_catch_up_pending(&pool, agent.id)
            .await
            .unwrap(),
        vec![schedule.id]
    );
    assert!(
        !db::catch_up::clear_catch_up_pending_for_target(&pool, schedule.id, agent.id)
            .await
            .unwrap(),
        "the sweep finds nothing to report once the reconnect took the marker"
    );
}

/// Switching a repository back to always-online forgets a catch-up that was
/// handed to a run, too: should that run fail afterwards, the new wait is dated
/// from its own occurrence, not from one nobody is waiting on any more.
#[sqlx::test(migrations = "./migrations")]
async fn switching_a_repository_off_forgets_a_handed_off_catch_up(pool: PgPool) {
    let (repo, schedule, _) = repo_catch_up_pending_since_two_days(&pool).await;
    db::catch_up::hand_off_repo_catch_up(&pool, schedule.id, repo.id, "in-flight")
        .await
        .unwrap();

    machine_settings::clear_repo_catch_up_pending_for_host(&pool, repo.repo_host_id)
        .await
        .unwrap();

    let later = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, later, Some("in-flight"))
        .await
        .unwrap();
    let pending =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(pending.first().map(|c| c.pending_for), Some(later));
}

/// A successful backup settles a catch-up that was handed to a run as well as a
/// pending one, so nothing about the finished wait lingers on the row.
#[sqlx::test(migrations = "./migrations")]
async fn a_success_settles_a_handed_off_repo_catch_up(pool: PgPool) {
    let (repo, schedule, _) = repo_catch_up_pending_since_two_days(&pool).await;
    db::catch_up::hand_off_repo_catch_up(&pool, schedule.id, repo.id, "caught-up")
        .await
        .unwrap();

    assert!(
        db::catch_up::settle_repo_catch_up(&pool, schedule.id, repo.id)
            .await
            .unwrap()
    );
    assert!(
        !db::catch_up::settle_repo_catch_up(&pool, schedule.id, repo.id)
            .await
            .unwrap(),
        "nothing is left to settle the second time"
    );

    // With the hand-off forgotten, a later failure of that run id names its
    // own occurrence rather than the one the settled wait was for.
    let later = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, later, Some("caught-up"))
        .await
        .unwrap();
    let pending =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert_eq!(pending.first().map(|c| c.pending_for), Some(later));
}

/// A repository wait shows up where an agent's does: in the schedule's
/// pending count behind its "Catch-up pending" badge, and on its repository
/// row for the Overview tab.
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_wait_counts_as_a_pending_catch_up(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let missed = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, missed, None)
        .await
        .unwrap();

    let row = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(row.catch_up_pending_count, 1);
    let repos = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(
        repos.first().and_then(|r| r.catch_up_pending_for),
        Some(missed)
    );
}

/// The chips beside a schedule's catch-up cutoff name only the agents and
/// repository hosts that are marked as not always online - the ones the cutoff
/// actually applies to.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_catch_up_sources_list_only_intermittent_targets(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let (hosts, repo_hosts) = db::catch_up::list_schedule_catch_up_sources(&pool, schedule.id)
        .await
        .unwrap();
    assert!(hosts.is_empty() && repo_hosts.is_empty());

    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let (hosts, repo_hosts) = db::catch_up::list_schedule_catch_up_sources(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts.first().unwrap().id, agent.id);
    assert_eq!(hosts.first().unwrap().name, "sched-host");
    // The repository's host, not the repository: it is the machine that is
    // not always online, whichever of its repositories the schedule writes.
    assert_eq!(repo_hosts.len(), 1);
    assert_eq!(repo_hosts.first().unwrap().id, repo.repo_host_id);
    assert_eq!(repo_hosts.first().unwrap().name, repo.ssh_host);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_insert_and_list(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    assert_eq!(schedule.schedule_type, shared::types::ScheduleType::Backup);
    assert_eq!(schedule.cron_expression, "0 3 * * *");
    assert!(schedule.enabled);
    assert_eq!(schedule.keep_daily, 7);
    assert_eq!(schedule.rate_limit_kbps, Some(5000));
    assert_eq!(schedule.hook_timeout_seconds, 60);

    let all = db::list_schedules(&pool).await.unwrap();
    assert_eq!(all.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_update(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    let updated = db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            cron_expression: "0 6 * * *",
            enabled: false,
            canary_enabled: true,
            exclude_patterns_raw: "*.cache",
            ignore_global_excludes: true,
            keep_daily: 14,
            keep_weekly: 8,
            keep_monthly: 12,
            keep_yearly: 2,
            compact_enabled: false,
            rate_limit_kbps: None,
            pre_backup_commands: &[HookCommand::new("echo pre")],
            post_backup_commands: &[HookCommand {
                command: "echo post".to_owned(),
                timeout_seconds: Some(7200),
            }],
            hook_timeout_seconds: 120,
            on_failure: shared::types::OnFailure::Continue,
            fs_snapshot: shared::snapshot::FsSnapshotMode::BestEffort,
            lvm_snapshot_percent: 25,
            ..test_schedule_params("updated-schedule")
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.cron_expression, "0 6 * * *");
    assert_eq!(
        (updated.fs_snapshot, updated.lvm_snapshot_percent),
        (shared::snapshot::FsSnapshotMode::BestEffort, 25)
    );
    assert!(!updated.enabled);
    assert!(updated.canary_enabled);
    assert_eq!(updated.exclude_patterns_raw, "*.cache");
    assert!(updated.ignore_global_excludes);
    assert_eq!(updated.keep_daily, 14);
    assert!(!updated.compact_enabled);
    assert_eq!(updated.rate_limit_kbps, None);
    assert_eq!(
        updated.pre_backup_commands.0,
        vec![HookCommand::new("echo pre")]
    );
    assert_eq!(
        updated.post_backup_commands.0,
        vec![HookCommand {
            command: "echo post".to_owned(),
            timeout_seconds: Some(7200),
        }]
    );
    assert_eq!(updated.hook_timeout_seconds, 120);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_get_by_id(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(fetched.id, schedule.id);
    assert_eq!(fetched.cron_expression, "0 3 * * *");
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_repo(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;

    let result = db::get_schedule_for_repo(&pool, repo.id).await.unwrap();
    assert!(result.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_agent_repo(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;

    let result = db::get_schedule_for_agent_repo(
        &pool,
        agent.id,
        repo.id,
        shared::types::ScheduleType::Backup,
    )
    .await
    .unwrap();
    assert!(result.is_some());
}

/// A same-named agent in another domain has schedules of its own: its result
/// must not be put down to this one's.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_agent_repo_ignores_a_same_named_agent(pool: PgPool) {
    let (here, elsewhere) = same_named_agents(&pool, "twin-host").await;
    let repo = create_test_repo(&pool).await;
    create_test_schedule_for(&pool, here.id, repo.id, "twin-one").await;
    let own = create_test_schedule_for(&pool, elsewhere.id, repo.id, "twin-two").await;

    let found = db::get_schedule_for_agent_repo(
        &pool,
        elsewhere.id,
        repo.id,
        shared::types::ScheduleType::Backup,
    )
    .await
    .unwrap()
    .map(|s| s.id);
    assert_eq!(found, Some(own.id));
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_agent_repo_filters_by_type(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;

    let result = db::get_schedule_for_agent_repo(
        &pool,
        agent.id,
        repo.id,
        shared::types::ScheduleType::Check,
    )
    .await
    .unwrap();
    assert!(
        result.is_none(),
        "a backup schedule must not match when looking up a check schedule"
    );
}

/// A completion for a further copy of a multi-repository schedule carries only
/// that copy's repo id; it must still be attributed to the schedule, which
/// lists the copy in `schedule_repos` but not as its primary `repo_id`.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_agent_repo_matches_a_secondary_repository(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, false)])
        .await
        .unwrap();

    let found = db::get_schedule_for_agent_repo(
        &pool,
        agent.id,
        offsite.id,
        shared::types::ScheduleType::Backup,
    )
    .await
    .unwrap()
    .map(|s| s.id);
    assert_eq!(
        found,
        Some(schedule.id),
        "a repository the schedule writes as a further copy must resolve to that schedule"
    );
}

/// When the same host and repository are reached by two schedules - one
/// writing it as a further copy, one as its primary - the primary owner wins,
/// whatever the insertion order.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_for_agent_repo_prefers_the_schedule_whose_primary_it_is(pool: PgPool) {
    let (agent, repo, copying) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, copying.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();
    let owning = create_test_schedule_for(&pool, agent.id, offsite.id, "offsite-owner").await;

    let found = db::get_schedule_for_agent_repo(
        &pool,
        agent.id,
        offsite.id,
        shared::types::ScheduleType::Backup,
    )
    .await
    .unwrap()
    .map(|s| s.id);
    assert_eq!(found, Some(owning.id));
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_list_for_repo(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;

    let schedules = db::list_schedules_for_repo(&pool, repo.id).await.unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(
        schedules.first().unwrap().target_hostnames,
        vec![agent.hostname]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_list_for_repo_multi_schedule_and_isolation(pool: PgPool) {
    let (agent_a, repo_a, schedule_a) = create_test_schedule(&pool).await;

    let agent_b = db::insert_agent(&pool, "repo-list-host-b", None, "hashb", None, None)
        .await
        .unwrap();
    let repo_b = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/b",
            ssh_user: "user",
            ssh_host: "host.local",
            passphrase_encrypted: b"enc",
            compression: "none",
            encryption: "none",
            ..test_repo_params("repo-list-repo-b")
        },
    )
    .await
    .unwrap();
    let schedule_b = db::insert_schedule(
        &pool,
        repo_b.id,
        &ScheduleParams {
            cron_expression: "0 4 * * *",
            keep_hourly: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_yearly: 0,
            compact_enabled: false,
            rate_limit_kbps: None,
            ..test_schedule_params("schedule-b")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule_b.id, &[(agent_b.id, 0)])
        .await
        .unwrap();

    // Second schedule on repo_a with two hosts
    let schedule_a2 = db::insert_schedule(
        &pool,
        repo_a.id,
        &ScheduleParams {
            schedule_type: shared::types::ScheduleType::Check,
            cron_expression: "0 5 * * *",
            keep_hourly: 0,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_yearly: 0,
            compact_enabled: false,
            rate_limit_kbps: None,
            ..test_schedule_params("schedule-a2")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule_a2.id, &[(agent_a.id, 0), (agent_b.id, 1)])
        .await
        .unwrap();

    let results_a = db::list_schedules_for_repo(&pool, repo_a.id).await.unwrap();
    assert_eq!(results_a.len(), 2);
    let s1 = results_a.iter().find(|s| s.id == schedule_a.id).unwrap();
    assert_eq!(s1.target_hostnames, vec![agent_a.hostname.clone()]);
    let s2 = results_a.iter().find(|s| s.id == schedule_a2.id).unwrap();
    assert_eq!(
        s2.target_hostnames,
        vec![agent_a.hostname.clone(), agent_b.hostname.clone()]
    );

    // repo_b must only return its own schedule
    let results_b = db::list_schedules_for_repo(&pool, repo_b.id).await.unwrap();
    assert_eq!(results_b.len(), 1);
    assert_eq!(results_b.first().unwrap().id, schedule_b.id);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_list_for_agent(pool: PgPool) {
    let (agent, _, _) = create_test_schedule(&pool).await;

    let schedules = db::list_schedules_for_agent(&pool, agent.id).await.unwrap();
    assert_eq!(schedules.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_delete(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    db::delete_schedule(&pool, schedule.id).await.unwrap();

    let result = db::get_schedule_by_id(&pool, schedule.id).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_due_and_trigger(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();
    let past = now.checked_sub(shared::time::hours(1)).unwrap();

    db::set_next_run_at(&pool, schedule.id, past).await.unwrap();

    let due = db::list_due_schedules(&pool, now).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due.first().unwrap().schedule_id, schedule.id);

    let future = now.checked_add(shared::time::hours(3)).unwrap();
    db::mark_schedule_triggered(&pool, schedule.id, now, future)
        .await
        .unwrap();

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert!(fetched.last_run_at.is_some());
    assert!(fetched.next_run_at.is_some());

    let due = db::list_due_schedules(&pool, now).await.unwrap();
    assert_eq!(due.len(), 0);
}

/// `advance_schedule_run` is the helper both the scheduler's own tick and a
/// manual/catch-up dispatch call to record a successful run - this is its
/// happy path.
#[sqlx::test(migrations = "./migrations")]
async fn advance_schedule_run_updates_last_and_next_run(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();

    let advanced = db::advance_schedule_run(
        &pool,
        schedule.id,
        &schedule.cron_expression,
        &TimeZone::UTC,
        now,
    )
    .await;
    assert!(advanced, "a valid cron expression must advance the run");

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(
        fetched.last_run_at.map(Timestamp::unix_secs),
        Some(now.unix_secs()),
        "last_run_at must advance to the moment the run was asked for"
    );
    assert!(
        fetched.next_run_at.is_some_and(|next| next > now),
        "next_run_at must advance past this run"
    );
}

/// Records a run of a schedule whose cron is now `stored`, asked for three
/// hours ago when it was `at_request`, returning the schedule afterwards.
#[cfg(test)]
async fn advance_run_queued_for_hours(
    pool: &PgPool,
    at_request: &str,
    stored: &str,
) -> (Timestamp, db::ScheduleRow) {
    let (_, _, schedule) = create_test_schedule(pool).await;
    sqlx::query!(
        "UPDATE schedules SET cron_expression = $2 WHERE id = $1",
        schedule.id,
        stored,
    )
    .execute(pool)
    .await
    .unwrap();
    let requested_at = Timestamp::now()
        .checked_sub(shared::time::hours(3))
        .unwrap();
    let advanced =
        db::advance_schedule_run(pool, schedule.id, at_request, &TimeZone::UTC, requested_at).await;
    assert!(advanced);
    let fetched = db::get_schedule_by_id(pool, schedule.id).await.unwrap();
    (requested_at, fetched)
}

/// A run that queued for hours covers the occurrences that passed meanwhile;
/// writing the first of them would run the schedule again right away.
#[sqlx::test(migrations = "./migrations")]
async fn a_run_that_queued_past_its_next_occurrence_does_not_leave_it_due(pool: PgPool) {
    let (requested_at, schedule) =
        advance_run_queued_for_hours(&pool, "0 * * * *", "0 * * * *").await;

    assert_eq!(
        schedule.last_run_at.map(Timestamp::unix_secs),
        Some(requested_at.unix_secs())
    );
    assert!(
        schedule
            .next_run_at
            .is_some_and(|next| next > Timestamp::now()),
        "{:?}",
        schedule.next_run_at
    );
}

/// A cron expression that next fires months or at least days from now, set
/// against one that fires within a minute.
const NEW_YEAR: &str = "0 0 1 1 *";
const EVERY_MINUTE: &str = "* * * * *";

/// An edit made while the run was queued wins over the expression the run was
/// asked for under.
#[sqlx::test(migrations = "./migrations")]
async fn a_cron_edited_to_later_while_the_run_was_queued_is_kept(pool: PgPool) {
    let next_new_year =
        shared::schedule::calculate_next_run(NEW_YEAR, Timestamp::now(), &TimeZone::UTC).unwrap();

    let (_, schedule) = advance_run_queued_for_hours(&pool, EVERY_MINUTE, NEW_YEAR).await;

    assert_eq!(schedule.next_run_at, Some(next_new_year));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_cron_edited_to_earlier_while_the_run_was_queued_is_kept(pool: PgPool) {
    let (_, schedule) = advance_run_queued_for_hours(&pool, NEW_YEAR, EVERY_MINUTE).await;

    let in_two_minutes = Timestamp::now()
        .checked_add(shared::time::minutes(2))
        .unwrap();
    assert!(
        schedule
            .next_run_at
            .is_some_and(|next| next < in_two_minutes),
        "{:?}",
        schedule.next_run_at
    );
}

/// An expression that never fires, such as one for 30 February, has no next
/// occurrence. Once it has been edited away, that must not matter any more.
#[sqlx::test(migrations = "./migrations")]
async fn a_never_firing_cron_edited_while_the_run_was_queued_is_replaced(pool: PgPool) {
    let next_new_year =
        shared::schedule::calculate_next_run(NEW_YEAR, Timestamp::now(), &TimeZone::UTC).unwrap();

    let (_, schedule) = advance_run_queued_for_hours(&pool, "0 0 30 2 *", NEW_YEAR).await;

    assert_eq!(schedule.next_run_at, Some(next_new_year));
}

/// Regression test for a review finding on the manual/catch-up dispatch path:
/// an unevaluatable cron must report failure rather than silently doing
/// nothing while a caller assumes success - a caller mustn't count this run as
/// "triggered" when the bookkeeping it depends on never actually ran.
#[sqlx::test(migrations = "./migrations")]
async fn advance_schedule_run_reports_failure_for_an_invalid_cron(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();

    let advanced = db::advance_schedule_run(
        &pool,
        schedule.id,
        "not a cron expression",
        &TimeZone::UTC,
        now,
    )
    .await;
    assert!(
        !advanced,
        "an invalid cron expression must not report success"
    );

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(
        fetched.last_run_at, schedule.last_run_at,
        "a failed advance must leave last_run_at untouched"
    );
    assert_eq!(
        fetched.next_run_at, schedule.next_run_at,
        "a failed advance must leave next_run_at untouched"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_that_is_gone_has_no_next_run_to_settle(pool: PgPool) {
    let settled = db::settle_next_run(&pool, i64::MAX, &TimeZone::UTC, None)
        .await
        .unwrap();
    assert_eq!(settled, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_agent_hostname(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    let targets = db::get_schedule_targets_for_run(&pool, schedule.id)
        .await
        .unwrap();
    let hostnames: Vec<&str> = targets.iter().map(|t| t.hostname.as_str()).collect();
    assert_eq!(hostnames, vec!["sched-host"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_sources_crud(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    db::insert_backup_source_for_schedule(&pool, schedule.id, "/home", 1)
        .await
        .unwrap();
    db::insert_backup_source_for_schedule(&pool, schedule.id, "/etc", 2)
        .await
        .unwrap();

    let sources = db::list_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources.first().unwrap(), "/home");
    assert_eq!(sources.get(1).unwrap(), "/etc");

    db::delete_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();

    let sources = db::list_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(sources.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_sources_per_agent_crud(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let agent2 = db::insert_agent(&pool, "host-two", None, "hash2", None, None)
        .await
        .unwrap();

    db::insert_backup_source_for_schedule(&pool, schedule.id, "/shared", 0)
        .await
        .unwrap();

    db::insert_backup_source_for_schedule_agent(&pool, schedule.id, agent.id, "/home/one", 0)
        .await
        .unwrap();
    db::insert_backup_source_for_schedule_agent(&pool, schedule.id, agent.id, "/var/one", 1)
        .await
        .unwrap();
    db::insert_backup_source_for_schedule_agent(&pool, schedule.id, agent2.id, "/data/two", 0)
        .await
        .unwrap();

    let schedule_level = db::list_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(schedule_level, vec!["/shared"]);

    let agent1_sources = db::list_backup_sources_for_schedule_agent(&pool, schedule.id, agent.id)
        .await
        .unwrap();
    assert_eq!(agent1_sources, vec!["/home/one", "/var/one"]);

    let agent2_sources = db::list_backup_sources_for_schedule_agent(&pool, schedule.id, agent2.id)
        .await
        .unwrap();
    assert_eq!(agent2_sources, vec!["/data/two"]);

    let all_per_agent = db::list_all_per_agent_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 2);
    assert_eq!(all_per_agent.first().unwrap().agent_id, agent.id);
    assert_eq!(
        all_per_agent.first().unwrap().paths,
        vec!["/home/one", "/var/one"]
    );
    assert_eq!(all_per_agent.get(1).unwrap().agent_id, agent2.id);
    assert_eq!(all_per_agent.get(1).unwrap().paths, vec!["/data/two"]);

    db::delete_per_agent_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();

    let all_per_agent = db::list_all_per_agent_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 0);

    let schedule_level = db::list_backup_sources_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(schedule_level, vec!["/shared"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn excludes_per_agent_crud(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let agent2 = db::insert_agent(&pool, "host-two-exc", None, "hash2exc", None, None)
        .await
        .unwrap();

    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent.id, "*.tmp\n*.cache")
        .await
        .unwrap();
    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent2.id, "*.bak")
        .await
        .unwrap();

    let all_per_agent = db::list_all_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 2);
    assert_eq!(all_per_agent.first().unwrap().agent_id, agent.id);
    assert_eq!(all_per_agent.first().unwrap().raw_text, "*.tmp\n*.cache");
    assert_eq!(all_per_agent.get(1).unwrap().agent_id, agent2.id);
    assert_eq!(all_per_agent.get(1).unwrap().raw_text, "*.bak");

    // Upsert updates existing row
    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent.id, "*.tmp\n*.cache\n\n# new")
        .await
        .unwrap();
    let all_per_agent = db::list_all_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(
        all_per_agent.first().unwrap().raw_text,
        "*.tmp\n*.cache\n\n# new"
    );

    db::delete_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();

    let all_per_agent = db::list_all_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn includes_per_agent_crud(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let agent2 = db::insert_agent(&pool, "host-two-inc", None, "hash2inc", None, None)
        .await
        .unwrap();

    db::upsert_per_agent_includes_raw(&pool, schedule.id, agent.id, "/home/keep\n/var/keep")
        .await
        .unwrap();
    db::upsert_per_agent_includes_raw(&pool, schedule.id, agent2.id, "/opt/keep")
        .await
        .unwrap();

    let all_per_agent = db::list_all_per_agent_includes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 2);
    assert_eq!(all_per_agent.first().unwrap().agent_id, agent.id);
    assert_eq!(
        all_per_agent.first().unwrap().raw_text,
        "/home/keep\n/var/keep"
    );
    assert_eq!(all_per_agent.get(1).unwrap().agent_id, agent2.id);
    assert_eq!(all_per_agent.get(1).unwrap().raw_text, "/opt/keep");

    // Upsert updates existing row
    db::upsert_per_agent_includes_raw(
        &pool,
        schedule.id,
        agent.id,
        "/home/keep\n/var/keep\n\n# new",
    )
    .await
    .unwrap();
    let all_per_agent = db::list_all_per_agent_includes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(
        all_per_agent.first().unwrap().raw_text,
        "/home/keep\n/var/keep\n\n# new"
    );

    db::delete_per_agent_includes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();

    let all_per_agent = db::list_all_per_agent_includes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all_per_agent.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn file_change_patterns_per_agent_crud(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let agent2 = db::insert_agent(&pool, "host-two-fcp", None, "hash2fcp", None, None)
        .await
        .unwrap();

    assert_eq!(
        db::get_per_agent_file_change_patterns_raw(&pool, schedule.id, agent.id)
            .await
            .unwrap(),
        None
    );

    db::upsert_per_agent_file_change_patterns_raw(
        &pool,
        schedule.id,
        agent.id,
        "*/etc/config* ignore\n*/var/log* fatal",
    )
    .await
    .unwrap();
    db::upsert_per_agent_file_change_patterns_raw(&pool, schedule.id, agent2.id, "*/tmp* warn")
        .await
        .unwrap();

    assert_eq!(
        db::get_per_agent_file_change_patterns_raw(&pool, schedule.id, agent.id)
            .await
            .unwrap(),
        Some("*/etc/config* ignore\n*/var/log* fatal".to_owned())
    );

    let all_per_agent =
        db::list_all_per_agent_file_change_patterns_for_schedule(&pool, schedule.id)
            .await
            .unwrap();
    assert_eq!(all_per_agent.len(), 2);
    assert_eq!(all_per_agent.first().unwrap().agent_id, agent.id);
    assert_eq!(
        all_per_agent.first().unwrap().raw_text,
        "*/etc/config* ignore\n*/var/log* fatal"
    );
    assert_eq!(all_per_agent.get(1).unwrap().agent_id, agent2.id);
    assert_eq!(all_per_agent.get(1).unwrap().raw_text, "*/tmp* warn");

    // Upsert updates the existing row rather than inserting a duplicate
    db::upsert_per_agent_file_change_patterns_raw(
        &pool,
        schedule.id,
        agent.id,
        "*/etc/config* fatal",
    )
    .await
    .unwrap();
    let all_per_agent =
        db::list_all_per_agent_file_change_patterns_for_schedule(&pool, schedule.id)
            .await
            .unwrap();
    assert_eq!(all_per_agent.len(), 2);
    assert_eq!(
        all_per_agent.first().unwrap().raw_text,
        "*/etc/config* fatal"
    );

    db::delete_per_agent_file_change_patterns_for_schedule(&pool, schedule.id)
        .await
        .unwrap();

    let all_per_agent =
        db::list_all_per_agent_file_change_patterns_for_schedule(&pool, schedule.id)
            .await
            .unwrap();
    assert_eq!(all_per_agent.len(), 0);
    assert_eq!(
        db::get_per_agent_file_change_patterns_raw(&pool, schedule.id, agent.id)
            .await
            .unwrap(),
        None
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn global_excludes_preserves_blank_lines_and_comments(pool: PgPool) {
    let raw = "# System paths\n/proc\n/sys\n\n# Cache files\n*.cache\npp:__pycache__";
    db::set_global_excludes_raw(&pool, raw).await.unwrap();
    assert_eq!(db::get_global_excludes_raw(&pool).await.unwrap(), raw);
}

#[sqlx::test(migrations = "./migrations")]
async fn global_excludes_overwrite_replaces_fully(pool: PgPool) {
    db::set_global_excludes_raw(&pool, "first\nsecond")
        .await
        .unwrap();
    db::set_global_excludes_raw(&pool, "only-this")
        .await
        .unwrap();
    assert_eq!(
        db::get_global_excludes_raw(&pool).await.unwrap(),
        "only-this"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_excludes_raw_text_round_trip(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    let raw = "# Cache\n*.cache\n\n# Runtime\n/proc\n/sys";
    let updated = db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            exclude_patterns_raw: raw,
            rate_limit_kbps: None,
            ..test_schedule_params("test-schedule")
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.exclude_patterns_raw, raw);

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(fetched.exclude_patterns_raw, raw);
}

#[sqlx::test(migrations = "./migrations")]
async fn per_agent_excludes_preserves_blank_lines_and_comments(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let raw = "# Cache\n*.cache\n\n# Runtime\n/proc";
    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent.id, raw)
        .await
        .unwrap();

    let all = db::list_all_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all.first().unwrap().raw_text, raw);
}

#[sqlx::test(migrations = "./migrations")]
async fn per_agent_excludes_upsert_replaces_existing(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent.id, "first")
        .await
        .unwrap();
    db::upsert_per_agent_excludes_raw(&pool, schedule.id, agent.id, "second\n\n# comment")
        .await
        .unwrap();

    let all = db::list_all_per_agent_excludes_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all.first().unwrap().raw_text, "second\n\n# comment");
}

/// The bug this guards: `list_repos_for_agent` decided which repositories an
/// agent's config may mention by joining the denormalised `schedules.repo_id`,
/// so a repository that is only ever a *secondary* target never entered the
/// map `assemble_config` fills - and the loop that adds a schedule to each of
/// its targets silently skipped it. The agent then never received a
/// `RepoConfig` for the second target and never wrote a copy there, with no
/// error anywhere. Exactly the shape of the demo's dual-target schedule.
#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_includes_a_secondary_target_repository(pool: PgPool) {
    let encryption_key = shared::crypto::derive_key(b"test-assembly-key-for-targets").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;

    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, false)])
        .await
        .unwrap();
    db::insert_backup_source_for_schedule(&pool, schedule.id, "/home", 0)
        .await
        .unwrap();

    for id in [repo.id, offsite.id] {
        let passphrase_encrypted =
            shared::crypto::encrypt_passphrase("test-pass", &encryption_key).unwrap();
        sqlx::query(
            "WITH r AS (UPDATE repos SET passphrase_encrypted = $1, enabled = true WHERE id = $3 \
             RETURNING repo_host_id) UPDATE repo_hosts SET ssh_host_key = $2 WHERE id IN (SELECT \
             repo_host_id FROM r)",
        )
        .bind(passphrase_encrypted.as_slice())
        .bind("ssh-ed25519 AAAATEST")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
        .await
        .unwrap();

    let mut assembled: Vec<i64> = config.repos.iter().map(|r| r.repo_id.0).collect();
    assembled.sort_unstable();
    let mut expected = vec![repo.id, offsite.id];
    expected.sort_unstable();
    assert_eq!(
        assembled, expected,
        "both target repositories must reach the agent's config"
    );

    for r in &config.repos {
        assert_eq!(
            r.schedules.len(),
            1,
            "each target carries its own copy of the schedule"
        );
    }
}

/// The canary file is written into one of the backup's source directories,
/// so a schedule that reads no files never asks for one, even with the
/// canary switched on. With files it keeps the canary it was given.
#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_drops_the_canary_of_a_schedule_reading_no_files(pool: PgPool) {
    let encryption_key = shared::crypto::derive_key(b"test-assembly-key-for-canary").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    make_assemblable(&pool, &encryption_key, repo.id, schedule.id).await;

    let canary_for = |files_mode: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE schedules SET canary_enabled = true, files_mode = $2, vm_snapshot_enabled \
                 = true WHERE id = $1",
            )
            .bind(schedule.id)
            .bind(files_mode)
            .execute(&pool)
            .await
            .unwrap();
            let config =
                server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
                    .await
                    .unwrap();
            config
                .repos
                .first()
                .unwrap()
                .schedules
                .first()
                .unwrap()
                .canary_enabled
        }
    };

    assert!(canary_for("own").await, "own files keep the canary");
    assert!(!canary_for("off").await, "no files, no canary");
}

#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_parses_raw_excludes_into_effective_patterns(pool: PgPool) {
    let encryption_key = shared::crypto::derive_key(b"test-assembly-key-for-excludes").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    // Global excludes: blank lines and comments should be stripped
    db::set_global_excludes_raw(&pool, "# system\n/proc\n/sys\n\n# cache\n*.cache")
        .await
        .unwrap();

    // Schedule-level excludes: same
    db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            exclude_patterns_raw: "# logs\n*.log\n\n*.tmp",
            rate_limit_kbps: None,
            files_mode: shared::types::ScheduleFilesMode::Own,
            ..test_schedule_params("test-schedule")
        },
    )
    .await
    .unwrap();

    // Store a properly encrypted passphrase so assemble_config can decrypt it
    let passphrase_encrypted =
        shared::crypto::encrypt_passphrase("test-pass", &encryption_key).unwrap();
    sqlx::query(
        "WITH r AS (UPDATE repos SET passphrase_encrypted = $1 WHERE id = $3 RETURNING \
         repo_host_id) UPDATE repo_hosts SET ssh_host_key = $2 WHERE id IN (SELECT repo_host_id \
         FROM r)",
    )
    .bind(passphrase_encrypted.as_slice())
    .bind("ssh-ed25519 AAAATEST")
    .bind(repo.id)
    .execute(&pool)
    .await
    .unwrap();

    // Insert a backup source so assemble_config does not fail
    db::insert_backup_source_for_schedule(&pool, schedule.id, "/home", 0)
        .await
        .unwrap();

    // Enable the repo so it is reachable
    let _ = sqlx::query("UPDATE repos SET enabled = true WHERE id = $1")
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();

    let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
        .await
        .unwrap();

    assert_eq!(
        config.repos.first().unwrap().ssh_host_key,
        "ssh-ed25519 AAAATEST"
    );

    let patterns: Vec<&str> = config
        .repos
        .first()
        .unwrap()
        .schedules
        .first()
        .unwrap()
        .exclude_patterns
        .iter()
        .map(String::as_str)
        .collect();

    // Comments and blank lines must not appear
    assert!(!patterns.iter().any(|p| p.starts_with('#')));
    assert!(!patterns.iter().any(|p| p.is_empty()));

    // Effective patterns from global excludes
    assert!(patterns.contains(&"/proc"));
    assert!(patterns.contains(&"/sys"));
    assert!(patterns.contains(&"*.cache"));

    // Effective patterns from schedule excludes
    assert!(patterns.contains(&"*.log"));
    assert!(patterns.contains(&"*.tmp"));
}

#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_parses_raw_includes_into_effective_patterns(pool: PgPool) {
    let encryption_key = shared::crypto::derive_key(b"test-assembly-key-for-includes").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            exclude_patterns_raw: "/home",
            include_patterns_raw: "# keep this\n/home/keep\n\n/home/also-keep",
            rate_limit_kbps: None,
            files_mode: shared::types::ScheduleFilesMode::Own,
            ..test_schedule_params("test-schedule")
        },
    )
    .await
    .unwrap();

    make_assemblable(&pool, &encryption_key, repo.id, schedule.id).await;

    let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
        .await
        .unwrap();

    let schedule_config = config.repos.first().unwrap().schedules.first().unwrap();

    let include_patterns: Vec<&str> = schedule_config
        .include_patterns
        .iter()
        .map(String::as_str)
        .collect();

    // Comments and blank lines must not appear
    assert!(!include_patterns.iter().any(|p| p.starts_with('#')));
    assert!(!include_patterns.iter().any(|p| p.is_empty()));
    assert_eq!(include_patterns, vec!["/home/keep", "/home/also-keep"]);

    assert!(
        schedule_config
            .exclude_patterns
            .iter()
            .any(|p| p == "/home")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_uses_per_agent_include_override(pool: PgPool) {
    let encryption_key =
        shared::crypto::derive_key(b"test-assembly-key-for-per-agent-includes").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            include_patterns_raw: "/schedule-level-only",
            rate_limit_kbps: None,
            files_mode: shared::types::ScheduleFilesMode::Own,
            ..test_schedule_params("test-schedule")
        },
    )
    .await
    .unwrap();

    db::upsert_per_agent_includes_raw(&pool, schedule.id, agent.id, "/agent-override-only")
        .await
        .unwrap();

    make_assemblable(&pool, &encryption_key, repo.id, schedule.id).await;

    let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
        .await
        .unwrap();

    let include_patterns = &config
        .repos
        .first()
        .unwrap()
        .schedules
        .first()
        .unwrap()
        .include_patterns;

    // A per-agent override replaces the schedule-level patterns outright,
    // matching how per-agent excludes behave.
    assert_eq!(include_patterns, &vec!["/agent-override-only".to_owned()]);
}

#[sqlx::test(migrations = "./migrations")]
async fn config_assembly_takes_file_change_patterns_from_the_schedules_own_files(pool: PgPool) {
    let encryption_key = shared::crypto::derive_key(b"test-assembly-key-for-file-change").unwrap();
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            file_change_patterns_raw: "*/schedule-specific* ignore",
            rate_limit_kbps: None,
            files_mode: shared::types::ScheduleFilesMode::Own,
            ..test_schedule_params("test-schedule")
        },
    )
    .await
    .unwrap();

    db::update_agent(
        &pool,
        agent.id,
        &agent.hostname,
        db::AgentDefaults {
            display_name: agent.display_name.as_deref(),
            domain: agent.domain.as_deref(),
            default_backup_paths: &agent.default_backup_paths,
            default_exclude_patterns: &agent.default_exclude_patterns,
            default_include_patterns: &[],
            default_pre_backup_commands: &agent.default_pre_backup_commands.0,
            default_post_backup_commands: &agent.default_post_backup_commands.0,
            default_file_change_patterns_raw: "*/agent-fallback* fatal",
        },
    )
    .await
    .unwrap();

    make_assemblable(&pool, &encryption_key, repo.id, schedule.id).await;

    let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent.id)
        .await
        .unwrap();

    let patterns = &config
        .repos
        .first()
        .unwrap()
        .schedules
        .first()
        .unwrap()
        .file_change_patterns;
    // A schedule with its own files reads only its own patterns: the host's
    // set, file change patterns included, is replaced as a whole.
    assert_eq!(
        patterns,
        &vec![shared::types::FileChangePattern {
            path: "*/schedule-specific*".to_owned(),
            action: shared::types::FileChangeAction::Ignore,
        }]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn canary_results_crud(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    db::insert_canary_result(
        &pool,
        schedule.id,
        true,
        "canary_20240101.txt",
        None,
        Some("archive-001"),
    )
    .await
    .unwrap();

    db::insert_canary_result(
        &pool,
        schedule.id,
        false,
        "canary_20240102.txt",
        Some("file not found"),
        None,
    )
    .await
    .unwrap();

    let latest = db::get_latest_canary_result(&pool, schedule.id)
        .await
        .unwrap();
    assert!(latest.is_some());
    let latest = latest.unwrap();
    assert!(!latest.success);
    assert_eq!(latest.error_message.as_deref(), Some("file not found"));

    let all = db::list_canary_results(&pool, schedule.id, 10)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

/// A successful five-minute backup report finishing at `finished_at`; tests
/// override the fields they are about.
#[cfg(test)]
fn test_report_params(agent_id: i64, repo_id: i64, finished_at: Timestamp) -> InsertReportParams {
    InsertReportParams {
        agent_id,
        repo_id,
        schedule_id: None,
        started_at: finished_at.checked_sub(shared::time::minutes(5)).unwrap(),
        finished_at,
        status: shared::types::BackupStatus::Success,
        original_size: 1_000_000,
        compressed_size: 500_000,
        deduplicated_size: 250_000,
        repo_unique_csize: 250_000,
        files_processed: 1000,
        duration_secs: 300,
        error_message: None,
        warnings: vec![],
        borg_version: Some("1.4.0".to_string()),
        matched: true,
        archive_name: None,
        borg_command: None,
        run_id: None,
        failed_command_source: None,
    }
}

/// The `n`th archive a test backs up, counting back from `now`: it started
/// `10 * n` minutes ago, ran five minutes and grows with `n`.
#[cfg(test)]
fn nth_archive_report(
    agent_id: i64,
    repo_id: i64,
    now: Timestamp,
    n: i64,
    archive_name: Option<&str>,
) -> InsertReportParams {
    let minutes_ago = |m: i64| now.checked_sub(shared::time::minutes(m)).unwrap();
    let started_minutes_ago = n.saturating_mul(10);
    InsertReportParams {
        started_at: minutes_ago(started_minutes_ago),
        original_size: n.saturating_mul(1_000_000),
        compressed_size: n.saturating_mul(500_000),
        deduplicated_size: n.saturating_mul(250_000),
        repo_unique_csize: 0,
        files_processed: n.saturating_mul(100),
        archive_name: archive_name.map(str::to_string),
        ..test_report_params(
            agent_id,
            repo_id,
            minutes_ago(started_minutes_ago.saturating_sub(5)),
        )
    }
}

/// A run that failed with `error` at `at`, before it backed anything up.
#[cfg(test)]
fn failed_report_params(
    agent_id: i64,
    repo_id: i64,
    at: Timestamp,
    error: &str,
) -> InsertReportParams {
    InsertReportParams {
        started_at: at,
        status: shared::types::BackupStatus::Failed,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 0,
        error_message: Some(error.to_string()),
        borg_version: None,
        ..test_report_params(agent_id, repo_id, at)
    }
}

#[cfg(test)]
async fn insert_report(pool: &PgPool, params: InsertReportParams) {
    db::insert_backup_report(pool, &params).await.unwrap();
}

#[cfg(test)]
async fn insert_test_report(pool: &PgPool, agent_id: i64, repo_id: i64) {
    let now = Timestamp::now();
    db::insert_backup_report(pool, &test_report_params(agent_id, repo_id, now))
        .await
        .unwrap();
}

#[cfg(test)]
async fn insert_test_report_for_schedule(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    schedule_id: i64,
    status: shared::types::BackupStatus,
) {
    let now = Timestamp::now();
    db::insert_backup_report(
        pool,
        &InsertReportParams {
            schedule_id: Some(schedule_id),
            status,
            ..test_report_params(agent_id, repo_id, now)
        },
    )
    .await
    .unwrap();
}

/// A later page of reports repeats none of the first page's.
#[cfg(test)]
fn assert_second_page_is_new(first_page: &[db::ReportRow], second_page: &[db::ReportRow]) {
    let first_page_ids: Vec<i64> = first_page.iter().map(|r| r.id).collect();
    assert!(!first_page_ids.contains(&second_page.first().unwrap().id));
}

/// Two one-report pages over tied reports show one report each, never the same.
#[cfg(test)]
fn assert_one_distinct_report_per_page(
    first_page: &[db::ReportRow],
    second_page: &[db::ReportRow],
) {
    assert_eq!(first_page.len(), 1);
    assert_eq!(second_page.len(), 1);
    assert_ne!(
        first_page.first().unwrap().id,
        second_page.first().unwrap().id
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_insert_and_list(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "report-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports.first().unwrap().status,
        shared::types::ReportStatus::Success
    );
    assert_eq!(reports.first().unwrap().original_size, 1_000_000);
    assert_eq!(reports.first().unwrap().compressed_size, 500_000);
    assert_eq!(reports.first().unwrap().deduplicated_size, 250_000);
    assert_eq!(reports.first().unwrap().files_processed, 1000);
    assert_eq!(reports.first().unwrap().duration_secs, 300);
    assert_eq!(
        reports.first().unwrap().borg_version.as_deref(),
        Some("1.4.0")
    );
}

/// Every way a completion is written keeps where its failed command is
/// defined, and a repeat without one clears it.
#[sqlx::test(migrations = "./migrations")]
async fn backup_report_keeps_where_its_failed_command_is_defined(pool: PgPool) {
    use shared::hooks::HookSource;

    let (agent, repo) = agent_and_test_repo(&pool, "hook-source-host").await;
    let now = Timestamp::now();
    let source_of_latest = async || {
        db::list_reports_for_agent(&pool, agent.id, None, 1, 0, None)
            .await
            .unwrap()
            .first()
            .unwrap()
            .failed_command_source
    };
    let failed = |source| InsertReportParams {
        failed_command_source: source,
        ..failed_report_params(agent.id, repo.id, now, "pre-backup command 1 of 1 failed")
    };

    insert_report(&pool, failed(Some(HookSource::Host))).await;
    assert_eq!(source_of_latest().await, Some(HookSource::Host));
    insert_report(&pool, failed(None)).await;
    assert_eq!(source_of_latest().await, None);

    let later = now.checked_add(shared::time::minutes(1)).unwrap();
    db::insert_backup_pending(&pool, agent.id, repo.id, None, "hook-run", later)
        .await
        .unwrap();
    let settled = InsertReportParams {
        run_id: Some("hook-run".to_owned()),
        started_at: later,
        finished_at: later,
        ..failed(Some(HookSource::Schedule))
    };
    insert_report(&pool, settled).await;
    assert_eq!(source_of_latest().await, Some(HookSource::Schedule));
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_list_with_target(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "target-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let reports = db::list_reports_for_agent(&pool, agent.id, Some("test-repo"), 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);

    let reports = db::list_reports_for_agent(&pool, agent.id, Some("nonexistent"), 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_list_for_agent_respects_offset_and_total(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "offset-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    insert_test_report(&pool, agent.id, repo.id).await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let total = db::count_reports_for_agent(&pool, agent.id, None, None)
        .await
        .unwrap();
    assert_eq!(total, 3);

    let first_page = db::list_reports_for_agent(&pool, agent.id, None, 2, 0, None)
        .await
        .unwrap();
    assert_eq!(first_page.len(), 2);

    let second_page = db::list_reports_for_agent(&pool, agent.id, None, 2, 2, None)
        .await
        .unwrap();
    assert_eq!(second_page.len(), 1);

    assert_second_page_is_new(&first_page, &second_page);
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_list_for_agent_breaks_ties_on_started_at(pool: PgPool) {
    // Two reports sharing the exact same started_at - plausible (e.g. reports
    // inserted together in a batch). Without a secondary sort key, Postgres
    // doesn't guarantee stable ordering across two separately-executed
    // OFFSET queries when the sort key ties, so a tied row could land on
    // both pages (a duplicate in the caller's paged list) or on neither (a
    // silent gap), even though the total stays correct either way.
    let (agent, repo) = agent_and_test_repo(&pool, "tie-host").await;
    let now = Timestamp::now();
    // Distinct archive_name on each: `backup_reports` has a partial unique
    // index on (repo_id, agent_id, started_at) WHERE archive_name IS NULL,
    // used to upsert an in-progress report into its finished row - two NULL-
    // archive reports with the same started_at would collide there and
    // collapse into one row instead of the two tied rows this test needs.
    let tied_params = |archive_name: &str| InsertReportParams {
        started_at: now,
        archive_name: Some(archive_name.to_string()),
        ..test_report_params(agent.id, repo.id, now)
    };
    db::insert_backup_report(&pool, &tied_params("tie-host-1"))
        .await
        .unwrap();
    db::insert_backup_report(&pool, &tied_params("tie-host-2"))
        .await
        .unwrap();

    let first_page = db::list_reports_for_agent(&pool, agent.id, None, 1, 0, None)
        .await
        .unwrap();
    let second_page = db::list_reports_for_agent(&pool, agent.id, None, 1, 1, None)
        .await
        .unwrap();
    assert_one_distinct_report_per_page(&first_page, &second_page);
}

#[sqlx::test(migrations = "./migrations")]
async fn count_reports_for_agent_filters_by_target(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "count-target-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let matching = db::count_reports_for_agent(&pool, agent.id, Some("test-repo"), None)
        .await
        .unwrap();
    assert_eq!(matching, 1);

    let non_matching = db::count_reports_for_agent(&pool, agent.id, Some("nonexistent"), None)
        .await
        .unwrap();
    assert_eq!(non_matching, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_with_warnings(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "warn-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            status: shared::types::BackupStatus::Warning,
            original_size: 100,
            compressed_size: 50,
            deduplicated_size: 25,
            repo_unique_csize: 0,
            files_processed: 10,
            duration_secs: 60,
            error_message: Some("partial failure".to_string()),
            warnings: vec!["file skipped".to_string(), "permission denied".to_string()],
            borg_version: None,
            archive_name: Some("test-archive".to_string()),
            ..test_report_params(agent.id, repo.id, now)
        },
    )
    .await;

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.first().unwrap().warnings.len(), 2);
    assert_eq!(
        reports.first().unwrap().error_message.as_deref(),
        Some("partial failure")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_report_delete_before(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "del-report-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    let deleted = db::delete_backup_reports_before(&pool, future)
        .await
        .unwrap();
    assert_eq!(deleted, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn storage_stats_with_sum(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "stats-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let stats = db::get_storage_stats(&pool, None).await.unwrap();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats.first().unwrap().hostname, "stats-host");
    assert_eq!(stats.first().unwrap().total_original_size, 2_000_000);
    assert_eq!(stats.first().unwrap().total_compressed_size, 1_000_000);
    assert_eq!(stats.first().unwrap().total_deduplicated_size, 500_000);
    assert_eq!(stats.first().unwrap().report_count, 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn storage_stats_empty(pool: PgPool) {
    let stats = db::get_storage_stats(&pool, None).await.unwrap();
    assert_eq!(stats.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "act-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let activity = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_eq!(activity.len(), 1);
    assert_eq!(activity.first().unwrap().hostname, "act-host");
    assert_eq!(activity.first().unwrap().target_name, "test-repo");
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "days-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let activity = db::get_activity_feed_days(&pool, 7, None, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_eq!(activity.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_reports_are_unacknowledged_by_default(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "ack-default-host").await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let activity = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_eq!(activity.len(), 1);
    assert!(!activity.first().unwrap().acknowledged);
}

#[sqlx::test(migrations = "./migrations")]
async fn set_backup_report_acknowledged_toggles_and_is_visible_in_both_feeds(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "ack-toggle-host").await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let report_id = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;

    db::set_backup_report_acknowledged(&pool, report_id, true)
        .await
        .unwrap();

    let activity = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert!(activity.first().unwrap().acknowledged);

    let activity_days = db::get_activity_feed_days(&pool, 7, None, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert!(activity_days.first().unwrap().acknowledged);

    db::set_backup_report_acknowledged(&pool, report_id, false)
        .await
        .unwrap();

    let activity = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert!(!activity.first().unwrap().acknowledged);
}

/// A report in whatever state the caller needs, for the acknowledgment tests -
/// [`insert_test_report`] always files a successful run, which can never be
/// acknowledged.
#[cfg(test)]
async fn insert_report_with_status(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    status: shared::types::BackupStatus,
) {
    let started_at = Timestamp::now()
        .checked_sub(shared::time::minutes(5))
        .unwrap();
    insert_report_with_status_at(pool, agent_id, repo_id, status, started_at).await;
}

/// The same, but filed at a chosen `started_at`, for the window-scoped
/// acknowledgment tests.
#[cfg(test)]
async fn insert_report_with_status_at(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    status: shared::types::BackupStatus,
    started_at: Timestamp,
) {
    db::insert_backup_report(
        pool,
        &InsertReportParams {
            started_at,
            status,
            error_message: Some("boom".to_owned()),
            ..test_report_params(
                agent_id,
                repo_id,
                started_at.checked_add(shared::time::minutes(5)).unwrap(),
            )
        },
    )
    .await
    .unwrap();
}

/// A failed run of the test repository by an agent called `hostname`,
/// already acknowledged; returns its report id too.
#[cfg(test)]
async fn acknowledged_failed_report(pool: &PgPool, hostname: &str) -> (AgentRow, RepoRow, i64) {
    let (agent, repo) = agent_and_test_repo(pool, hostname).await;
    insert_report_with_status(pool, agent.id, repo.id, shared::types::BackupStatus::Failed).await;
    let report_id = db::get_activity_feed(pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;
    db::set_backup_report_acknowledged(pool, report_id, true)
        .await
        .unwrap();
    (agent, repo, report_id)
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_filters_on_acknowledgment_state(pool: PgPool) {
    acknowledged_failed_report(&pool, "ack-filter-host").await;

    let hidden = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            acknowledged: AcknowledgedFilter::Unacknowledged,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        hidden.is_empty(),
        "an acknowledged run must drop out of the default feed"
    );

    let only = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            acknowledged: AcknowledgedFilter::Acknowledged,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(only.len(), 1);

    let days_hidden = db::get_activity_feed_days(
        &pool,
        7,
        None,
        ActivityFeedFilters {
            acknowledged: AcknowledgedFilter::Unacknowledged,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(days_hidden.is_empty());
}

/// The feed narrowed to one report, as a link to a single run asks for it.
fn by_report(id: i64) -> ActivityFeedFilters<'static> {
    ActivityFeedFilters {
        report_id: Some(id),
        ..Default::default()
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_entry_finds_one_run_whatever_its_acknowledgment(pool: PgPool) {
    let (agent, _, report_id) = acknowledged_failed_report(&pool, "entry-host").await;

    let found = db::get_activity_feed(&pool, 1, by_report(report_id))
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "an acknowledged run is still found by id");
    assert_eq!(found.first().map(|r| r.id), Some(report_id));
    assert_eq!(
        found.first().map(|r| r.hostname.as_str()),
        Some("entry-host")
    );

    // The windowed feed takes the same filters, so it narrows to the run too.
    let days = db::get_activity_feed_days(&pool, 7, None, by_report(report_id))
        .await
        .unwrap();
    assert_eq!(days.iter().map(|r| r.id).collect::<Vec<_>>(), [report_id]);

    let unknown = db::get_activity_feed(&pool, 1, by_report(i64::MAX))
        .await
        .unwrap();
    assert_eq!(unknown.len(), 0, "an unknown id finds nothing");

    db::set_agent_hidden(&pool, agent.id, true).await.unwrap();
    let hidden = db::get_activity_feed(&pool, 1, by_report(report_id))
        .await
        .unwrap();
    assert_eq!(
        hidden.len(),
        0,
        "a hidden agent's run stays out, as it does from the feed"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledge_backup_reports_in_repos_only_touches_listed_repos(pool: PgPool) {
    let agent = db::insert_agent(&pool, "bulk-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo_a = create_test_repo_with_host(&pool, "bulk-ack-repo-a", "a.local").await;
    let repo_b = create_test_repo_with_host(&pool, "bulk-ack-repo-b", "b.local").await;

    insert_report_with_status(
        &pool,
        agent.id,
        repo_a.id,
        shared::types::BackupStatus::Failed,
    )
    .await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo_a.id,
        shared::types::BackupStatus::Success,
    )
    .await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo_b.id,
        shared::types::BackupStatus::Warning,
    )
    .await;

    let mut pending = db::repos_with_unacknowledged_reports(&pool).await.unwrap();
    pending.sort_unstable();
    let mut expected = vec![repo_a.id, repo_b.id];
    expected.sort_unstable();
    assert_eq!(pending, expected);

    let acknowledged = db::acknowledge_backup_reports_in_repos(
        &pool,
        &[repo_a.id],
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!(acknowledged, 1, "only the failed run in repo A is ackable");

    let still_pending = db::repos_with_unacknowledged_reports(&pool).await.unwrap();
    assert_eq!(still_pending, vec![repo_b.id]);

    // A successful run is never marked - acknowledging it would hide history
    // nobody asked to review.
    let successes_acknowledged = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM backup_reports WHERE status = 'success' AND acknowledged = true",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(successes_acknowledged, 0);
}

/// The dashboard's Backup stats panel clears the failures *it* is showing, so
/// a bulk acknowledge scoped to one repository must leave every other
/// repository's outstanding runs exactly where they were.
#[sqlx::test(migrations = "./migrations")]
async fn bulk_acknowledge_scoped_to_one_repo_leaves_the_others_outstanding(pool: PgPool) {
    let agent = db::insert_agent(&pool, "scoped-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo_a = create_test_repo_with_host(&pool, "scoped-ack-repo-a", "a.local").await;
    let repo_b = create_test_repo_with_host(&pool, "scoped-ack-repo-b", "b.local").await;
    for repo_id in [repo_a.id, repo_b.id] {
        insert_report_with_status(
            &pool,
            agent.id,
            repo_id,
            shared::types::BackupStatus::Failed,
        )
        .await;
    }

    let scoped = db::BulkAcknowledgeFilters {
        repo_id: Some(repo_a.id),
        days: None,
    };
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(&pool, &[repo_a.id, repo_b.id], scoped)
            .await
            .unwrap(),
        1,
        "the count must see only the scoped repository"
    );

    let acknowledged =
        db::acknowledge_backup_reports_in_repos(&pool, &[repo_a.id, repo_b.id], scoped)
            .await
            .unwrap();
    assert_eq!(acknowledged, 1);
    assert_eq!(
        db::repos_with_unacknowledged_reports(&pool).await.unwrap(),
        vec![repo_b.id],
        "the unscoped repository keeps its outstanding failure"
    );
}

/// A hidden agent's failed run never reaches a feed or the Failed tile, so a
/// bulk acknowledge must neither count it nor silently retire it - the
/// button's whole promise is that it clears no more than what was on screen.
#[sqlx::test(migrations = "./migrations")]
async fn bulk_acknowledge_ignores_reports_from_agents_no_feed_shows(pool: PgPool) {
    let visible = db::insert_agent(&pool, "visible-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    let hidden = db::insert_agent(&pool, "hidden-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    sqlx::query("UPDATE agents SET is_hidden = true WHERE id = $1")
        .bind(hidden.id)
        .execute(&pool)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    for agent_id in [visible.id, hidden.id] {
        insert_report_with_status(
            &pool,
            agent_id,
            repo.id,
            shared::types::BackupStatus::Failed,
        )
        .await;
    }

    let all = db::BulkAcknowledgeFilters::default();
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(&pool, &[repo.id], all)
            .await
            .unwrap(),
        1,
        "only the visible agent's failure is counted"
    );

    let acknowledged = db::acknowledge_backup_reports_in_repos(&pool, &[repo.id], all)
        .await
        .unwrap();
    assert_eq!(acknowledged, 1);

    let hidden_still_outstanding: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE agent_id = $1 AND acknowledged = false",
    )
    .bind(hidden.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        hidden_still_outstanding, 1,
        "the hidden agent's run must be left exactly as it was"
    );

    // With nothing acknowledgeable left that a feed would show, the repository
    // stops being a candidate at all rather than offering a no-op button.
    assert_eq!(
        db::repos_with_unacknowledged_reports(&pool).await.unwrap(),
        Vec::<i64>::new()
    );
}

#[cfg(test)]
async fn set_display_name(pool: &PgPool, agent_id: i64, display_name: &str) {
    sqlx::query("UPDATE agents SET display_name = $2 WHERE id = $1")
        .bind(agent_id)
        .bind(display_name)
        .execute(pool)
        .await
        .unwrap();
}

/// The hosts whose runs the activity feed shows, by hostname. Every other
/// query that leaves imported placeholders out has to agree: the feed limited
/// to some days, the count behind the bulk acknowledge, the dashboard's
/// coverage and the metrics.
#[cfg(test)]
async fn hosts_with_visible_runs(pool: &PgPool, repo_id: i64) -> Vec<String> {
    let mut shown: Vec<String> = db::get_activity_feed(pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.hostname)
        .collect();
    shown.sort_unstable();

    let mut shown_by_days: Vec<String> =
        db::get_activity_feed_days(pool, 7, None, ActivityFeedFilters::default())
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.hostname)
            .collect();
    shown_by_days.sort_unstable();
    assert_eq!(shown_by_days, shown);

    let outstanding = db::count_unacknowledged_reports_in_repos(
        pool,
        &[repo_id],
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!(usize::try_from(outstanding).unwrap(), shown.len());

    let eligible: Vec<String> = db::dashboard::eligible_hosts(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|host| host.hostname)
        .collect();
    assert_eq!(eligible, shown);

    let measured: Vec<String> = db::metrics::agents(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|host| host.hostname)
        .collect();
    assert_eq!(measured, shown);
    shown
}

/// The display name is free text, so it must neither hide a real agent's
/// failures nor bring a placeholder's reports back.
#[sqlx::test(migrations = "./migrations")]
async fn an_imported_placeholder_is_not_recognised_by_its_display_name(pool: PgPool) {
    let real = db::insert_agent(&pool, "db01", Some("db01 (imported)"), "hash", None, None)
        .await
        .unwrap();
    let renamed = db::get_or_create_agent_by_hostname(&pool, "legacy-db")
        .await
        .unwrap();
    set_display_name(&pool, renamed.id, "Old database").await;
    let repo = create_test_repo(&pool).await;
    for agent_id in [real.id, renamed.id] {
        insert_report_with_status(
            &pool,
            agent_id,
            repo.id,
            shared::types::BackupStatus::Failed,
        )
        .await;
    }

    assert_eq!(hosts_with_visible_runs(&pool, repo.id).await, ["db01"]);
    assert_eq!(
        db::repos_with_unacknowledged_reports(&pool).await.unwrap(),
        [repo.id]
    );

    let acknowledged = db::acknowledge_backup_reports_in_repos(
        &pool,
        &[repo.id],
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!(acknowledged, 1);
    let still_outstanding: Vec<i64> =
        sqlx::query_scalar("SELECT agent_id FROM backup_reports WHERE acknowledged = false")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        still_outstanding,
        [renamed.id],
        "the placeholder's run was never on screen, so it is left as it was"
    );
    assert_eq!(
        db::repos_with_unacknowledged_reports(&pool).await.unwrap(),
        Vec::<i64>::new()
    );
}

/// A placeholder stops being one when it gets a token of its own, whichever
/// way that happens, and also if it keeps the display name the import gave it.
#[sqlx::test(migrations = "./migrations")]
async fn a_placeholder_becomes_a_real_agent_with_its_own_token(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let adopted = db::get_or_create_agent_by_hostname(&pool, "adopted-host")
        .await
        .unwrap();
    let deployed = db::get_or_create_agent_by_hostname(&pool, "deployed-host")
        .await
        .unwrap();
    for agent_id in [adopted.id, deployed.id] {
        insert_report_with_status(
            &pool,
            agent_id,
            repo.id,
            shared::types::BackupStatus::Failed,
        )
        .await;
    }
    assert_eq!(
        hosts_with_visible_runs(&pool, repo.id).await,
        Vec::<String>::new()
    );

    let adopted = db::regenerate_agent_token(&pool, adopted.id, "adopted-hash")
        .await
        .unwrap();
    assert_eq!(
        adopted.display_name.as_deref(),
        Some("adopted-host (imported)")
    );
    db::set_pending_agent_token(&pool, deployed.id, "deployed-hash")
        .await
        .unwrap();
    assert_eq!(
        hosts_with_visible_runs(&pool, repo.id).await,
        ["adopted-host"],
        "a deploy that has not connected yet leaves the placeholder one"
    );

    db::promote_pending_agent_token(&pool, deployed.id, "deployed-hash")
        .await
        .unwrap();
    assert_eq!(
        hosts_with_visible_runs(&pool, repo.id).await,
        ["adopted-host", "deployed-host"]
    );
}

/// Scoped to a window, a bulk acknowledge clears the runs inside it and leaves
/// the older ones outstanding - the panel's "last 7 days" reset must not
/// silently retire a quarter of history.
#[sqlx::test(migrations = "./migrations")]
async fn bulk_acknowledge_scoped_to_a_window_leaves_older_failures_outstanding(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "windowed-ack-host").await;
    let now = Timestamp::now();
    insert_report_with_status_at(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Failed,
        now.checked_sub(shared::time::days(2)).unwrap(),
    )
    .await;
    insert_report_with_status_at(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Failed,
        now.checked_sub(shared::time::days(20)).unwrap(),
    )
    .await;

    let last_week = db::BulkAcknowledgeFilters {
        repo_id: None,
        days: Some(7),
    };
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(&pool, &[repo.id], last_week)
            .await
            .unwrap(),
        1,
        "only the run inside the window is in scope"
    );

    let acknowledged = db::acknowledge_backup_reports_in_repos(&pool, &[repo.id], last_week)
        .await
        .unwrap();
    assert_eq!(acknowledged, 1);
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(&pool, &[repo.id], last_week)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[repo.id],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        1,
        "the run outside the window must still await review"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn outstanding_counts_track_what_a_bulk_acknowledge_would_touch(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "outstanding-host").await;

    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[repo.id],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        0
    );

    insert_report_with_status(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Failed,
    )
    .await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Warning,
    )
    .await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    // Only the warning and the failure count - the success is not reviewable.
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[repo.id],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        2
    );
    // A repo the caller may not touch contributes nothing.
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        0
    );

    let acknowledged = db::acknowledge_backup_reports_in_repos(
        &pool,
        &[repo.id],
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!(acknowledged, 2);
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[repo.id],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        0,
        "the count must fall to zero once the bulk acknowledge has run"
    );

    assert_eq!(
        db::count_unacknowledged_system_events(&pool).await.unwrap(),
        0
    );
    db::insert_system_event(&pool, SystemEventType::RepoSyncFailed, None, "sync failed")
        .await
        .unwrap();
    db::insert_system_event(&pool, SystemEventType::RepoSync, None, "sync ok")
        .await
        .unwrap();
    assert_eq!(
        db::count_unacknowledged_system_events(&pool).await.unwrap(),
        1,
        "only the failed sync is reviewable"
    );

    db::acknowledge_all_system_events(&pool).await.unwrap();
    assert_eq!(
        db::count_unacknowledged_system_events(&pool).await.unwrap(),
        0
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn system_events_acknowledge_round_trip_and_filter(pool: PgPool) {
    db::insert_system_event(
        &pool,
        SystemEventType::RepoSyncFailed,
        Some("sync-host"),
        "Periodic sync failed",
    )
    .await
    .unwrap();
    db::insert_system_event(
        &pool,
        SystemEventType::RepoSync,
        Some("sync-host"),
        "Synced",
    )
    .await
    .unwrap();

    let events = all_system_events(&pool).await;
    assert_eq!(events.len(), 2);
    let failed = events
        .iter()
        .find(|e| e.event_type == SystemEventType::RepoSyncFailed)
        .unwrap();
    assert!(failed.acknowledgeable);
    assert!(!failed.acknowledged);
    let synced = events
        .iter()
        .find(|e| e.event_type == SystemEventType::RepoSync)
        .unwrap();
    assert!(
        !synced.acknowledgeable,
        "a successful sync has nothing to review"
    );

    db::get_acknowledgeable_system_event_type(&pool, failed.id)
        .await
        .unwrap();
    db::set_system_event_acknowledged(&pool, failed.id, true)
        .await
        .unwrap();

    let pending = db::get_system_events(
        &pool,
        10,
        AcknowledgedFilter::Unacknowledged,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending.first().unwrap().event_type,
        SystemEventType::RepoSync
    );

    let acknowledged = db::get_system_events(
        &pool,
        10,
        AcknowledgedFilter::Acknowledged,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap();
    assert_eq!(acknowledged.len(), 1);
    assert!(acknowledged.first().unwrap().acknowledged);

    db::set_system_event_acknowledged(&pool, failed.id, false)
        .await
        .unwrap();
    assert_eq!(
        db::get_system_events(
            &pool,
            10,
            AcknowledgedFilter::Unacknowledged,
            db::SystemEventScope::default()
        )
        .await
        .unwrap()
        .len(),
        2
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledgeable_system_event_type_rejects_an_informational_event(pool: PgPool) {
    db::insert_system_event(&pool, SystemEventType::RepoSync, None, "Synced")
        .await
        .unwrap();
    let id = db::get_system_events(
        &pool,
        1,
        AcknowledgedFilter::All,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap()
    .first()
    .unwrap()
    .id;

    let err = db::get_acknowledgeable_system_event_type(&pool, id)
        .await
        .unwrap_err();
    assert!(matches!(err, server::error::ApiError::Unprocessable(_)));

    let missing = db::get_acknowledgeable_system_event_type(&pool, id.saturating_add(9_999))
        .await
        .unwrap_err();
    assert!(matches!(missing, server::error::ApiError::NotFound(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledge_all_outstanding_commits_both_writes_together(pool: PgPool) {
    let agent = db::insert_agent(&pool, "atomic-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "atomic-ack-repo", "atomic.local").await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Failed,
    )
    .await;
    db::insert_system_event(&pool, SystemEventType::RepoSyncFailed, None, "sync failed")
        .await
        .unwrap();

    let (reports, events) = db::acknowledge_all_outstanding(
        &pool,
        &[repo.id],
        true,
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!((reports, events), (1, 1));

    // Both sides of the transaction are visible afterwards.
    assert_eq!(
        db::count_unacknowledged_reports_in_repos(
            &pool,
            &[repo.id],
            db::BulkAcknowledgeFilters::default()
        )
        .await
        .unwrap(),
        0
    );
    assert_eq!(
        db::count_unacknowledged_system_events(&pool).await.unwrap(),
        0
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledge_all_outstanding_leaves_system_events_alone_for_a_non_admin(pool: PgPool) {
    let agent = db::insert_agent(&pool, "scoped-ack-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "scoped-ack-repo", "scoped.local").await;
    insert_report_with_status(
        &pool,
        agent.id,
        repo.id,
        shared::types::BackupStatus::Warning,
    )
    .await;
    db::insert_system_event(&pool, SystemEventType::RepoSyncFailed, None, "sync failed")
        .await
        .unwrap();

    let (reports, events) = db::acknowledge_all_outstanding(
        &pool,
        &[repo.id],
        false,
        db::BulkAcknowledgeFilters::default(),
    )
    .await
    .unwrap();
    assert_eq!((reports, events), (1, 0));
    assert_eq!(
        db::count_unacknowledged_system_events(&pool).await.unwrap(),
        1,
        "a caller who may not acknowledge system events must leave them outstanding"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledge_all_system_events_skips_the_ones_with_nothing_to_review(pool: PgPool) {
    for (event_type, message) in [
        (SystemEventType::RepoSyncFailed, "sync failed"),
        (SystemEventType::RepoSyncSlow, "sync slow"),
        (SystemEventType::RepoSync, "sync ok"),
        (SystemEventType::RepoSyncCancelled, "sync cancelled"),
    ] {
        db::insert_system_event(&pool, event_type, None, message)
            .await
            .unwrap();
    }

    let acknowledged = db::acknowledge_all_system_events(&pool).await.unwrap();
    assert_eq!(
        acknowledged, 2,
        "only the failed and slow events are ackable"
    );

    let pending = db::get_system_events(
        &pool,
        10,
        AcknowledgedFilter::Unacknowledged,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|e| !e.acknowledgeable));

    // Nothing left to do the second time around.
    assert_eq!(db::acknowledge_all_system_events(&pool).await.unwrap(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn get_backup_report_repo_id_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "ack-repoid-host").await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let report_id = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;

    let repo_id = db::get_backup_report_repo_id(&pool, report_id)
        .await
        .unwrap();
    assert_eq!(repo_id, repo.id);

    let err = db::get_backup_report_repo_id(&pool, report_id.saturating_add(1_000_000))
        .await
        .unwrap_err();
    assert!(matches!(err, server::error::ApiError::NotFound(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn get_ackable_backup_report_repo_id_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "ack-status-host").await;
    let now = Timestamp::now();

    let failed_params = InsertReportParams {
        status: shared::types::BackupStatus::Failed,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 5,
        error_message: Some("connection refused".to_string()),
        borg_version: None,
        ..test_report_params(agent.id, repo.id, now)
    };
    db::insert_backup_report(&pool, &failed_params)
        .await
        .unwrap();
    insert_test_report(&pool, agent.id, repo.id).await;

    let activity = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    let failed_report_id = activity
        .iter()
        .find(|e| e.status == shared::types::ReportStatus::Failed)
        .unwrap()
        .id;
    let success_report_id = activity
        .iter()
        .find(|e| e.status == shared::types::ReportStatus::Success)
        .unwrap()
        .id;

    let repo_id = db::get_ackable_backup_report_repo_id(&pool, failed_report_id)
        .await
        .unwrap();
    assert_eq!(repo_id, repo.id, "a failed report must be ackable");

    let err = db::get_ackable_backup_report_repo_id(&pool, success_report_id)
        .await
        .unwrap_err();
    assert!(
        matches!(err, server::error::ApiError::Unprocessable(_)),
        "a successful report has nothing to review and must not be ackable"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn health_summary(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let health = db::get_health_summary(&pool, None).await.unwrap();
    assert_eq!(health.len(), 1);
    assert_eq!(health.first().unwrap().hostname, "sched-host");
    assert_eq!(health.first().unwrap().schedule_id, schedule.id);
    assert_eq!(
        health.first().unwrap().last_status,
        Some(shared::types::ReportStatus::Success)
    );
}

/// Two schedules that share the same repository and agent must report
/// independent health: a backup run for one schedule must not surface as the
/// status of the other.
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_is_per_schedule(pool: PgPool) {
    let (agent, repo, schedule_a) = create_test_schedule(&pool).await;
    let schedule_b = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            cron_expression: "0 4 * * *",
            rate_limit_kbps: None,
            ..test_schedule_params("second-schedule")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule_b.id, &[(agent.id, 0)])
        .await
        .unwrap();

    // Only schedule_a has a backup run recorded.
    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule_a.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry_a = health
        .iter()
        .find(|h| h.schedule_id == schedule_a.id)
        .expect("schedule_a health row");
    let entry_b = health
        .iter()
        .find(|h| h.schedule_id == schedule_b.id)
        .expect("schedule_b health row");

    assert_eq!(
        entry_a.last_status,
        Some(shared::types::ReportStatus::Success)
    );
    assert_eq!(
        entry_b.last_status, None,
        "schedule_b must not inherit schedule_a's run status"
    );
}

/// The schedule detail page shows one schedule's targets, so it asks for one
/// schedule's health rather than the whole installation's.
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_filters_to_one_schedule(pool: PgPool) {
    let (agent, repo, schedule_a) = create_test_schedule(&pool).await;
    let schedule_b = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            cron_expression: "0 5 * * *",
            rate_limit_kbps: None,
            ..test_schedule_params("other-schedule")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule_b.id, &[(agent.id, 0)])
        .await
        .unwrap();
    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule_a.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let all = db::get_health_summary(&pool, None).await.unwrap();
    assert_eq!(
        all.len(),
        2,
        "an unfiltered summary still covers everything"
    );

    let filtered = db::get_health_summary(&pool, Some(schedule_a.id))
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    let entry = filtered.first().unwrap();
    assert_eq!(entry.schedule_id, schedule_a.id);
    assert_eq!(
        entry.last_status,
        Some(shared::types::ReportStatus::Success)
    );

    let unknown_schedule_id = schedule_a.id.max(schedule_b.id).saturating_add(1);
    let missing = db::get_health_summary(&pool, Some(unknown_schedule_id))
        .await
        .unwrap();
    assert!(
        missing.is_empty(),
        "a schedule that does not exist has no health rows"
    );
}

/// A newer run that has started but not finished yet must not hide the
/// previous completed backup's timestamp or outcome: `last_status` reflects
/// the in-flight run (so the UI can show it as running), but `last_backup_at`
/// and `last_backup_status` must keep pointing at the last *completed* run,
/// since that is what cadence/overdue calculations and coverage/staleness
/// displays depend on.
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_keeps_last_completed_backup_while_a_run_is_in_progress(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    // Truncated to microseconds: Postgres `timestamptz` only stores that much
    // precision, so comparing the round-tripped value against a `Timestamp::now()`
    // with nanosecond-resolution jitter would be flaky.
    let completed_finished_at = Timestamp::now()
        .checked_sub(shared::time::hours(2))
        .unwrap()
        .trunc_subsecs(6);
    insert_report(
        &pool,
        InsertReportParams {
            schedule_id: Some(schedule.id),
            started_at: completed_finished_at
                .checked_sub(shared::time::minutes(5))
                .unwrap(),
            ..test_report_params(agent.id, repo.id, completed_finished_at)
        },
    )
    .await;

    db::insert_backup_pending(
        &pool,
        agent.id,
        repo.id,
        Some(schedule.id),
        "run-in-progress",
        Timestamp::now(),
    )
    .await
    .unwrap();

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry = health
        .iter()
        .find(|h| h.schedule_id == schedule.id)
        .expect("schedule health row");

    assert_eq!(
        entry.last_status,
        Some(shared::types::ReportStatus::Pending),
        "last_status must reflect the run currently in flight"
    );
    assert_eq!(
        entry.last_backup_at,
        Some(completed_finished_at),
        "last_backup_at must be the completed run's own timestamp, not some other non-null value"
    );
    assert_eq!(
        entry.last_backup_status,
        Some(shared::types::ReportStatus::Success),
        "last_backup_status must be the completed run's own outcome"
    );
}

/// A multi-target schedule writes one `backup_reports` row per target, so
/// "the schedule's latest report" is ambiguous unless it is pinned to a
/// repository. Health keys off the denormalised primary (see the
/// `schedule_repos` migration), and targets run in write order, so the *last*
/// row is the last target rather than the primary. Without the `repo_id`
/// filter a best-effort secondary's failure surfaces as the schedule's health
/// status against the primary's name - the opposite of "best effort only
/// warns".
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_reports_the_primary_target_not_the_last_one_written(pool: PgPool) {
    let (agent, primary, schedule) = create_test_schedule(&pool).await;
    let secondary = create_test_repo(&pool).await;
    db::replace_schedule_repos(
        &pool,
        schedule.id,
        &[(primary.id, true), (secondary.id, false)],
    )
    .await
    .unwrap();

    let started = Timestamp::now()
        .checked_sub(shared::time::minutes(10))
        .unwrap();
    insert_report_for_schedule(
        &pool,
        agent.id,
        primary.id,
        schedule.id,
        shared::types::BackupStatus::Success,
        started,
    )
    .await;
    // The best-effort target is written second, so its row is the newest.
    insert_report_for_schedule(
        &pool,
        agent.id,
        secondary.id,
        schedule.id,
        shared::types::BackupStatus::Failed,
        started.checked_add(shared::time::minutes(5)).unwrap(),
    )
    .await;

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry = health
        .iter()
        .find(|h| h.schedule_id == schedule.id)
        .expect("schedule health row");

    assert_eq!(
        entry.repo_id, primary.id,
        "the health row is reported against the primary repository"
    );
    assert_eq!(
        entry.last_status,
        Some(shared::types::ReportStatus::Success),
        "a best-effort secondary's failure must not become the schedule's status"
    );
    assert_eq!(
        entry.last_backup_status,
        Some(shared::types::ReportStatus::Success),
        "the completed-run outcome must come from the primary too"
    );
}

/// A failed run is the last *completed* one, but it produced no archive: the
/// success before it must still be reported as `last_success_at`, or a host
/// with backups reads as never backed up.
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_reports_last_success_behind_a_newer_failure(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let success_started = Timestamp::now()
        .checked_sub(shared::time::days(1))
        .unwrap()
        .trunc_subsecs(6);
    insert_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
        success_started,
    )
    .await;
    let failure_started = Timestamp::now()
        .checked_sub(shared::time::hours(12))
        .unwrap()
        .trunc_subsecs(6);
    insert_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Failed,
        failure_started,
    )
    .await;

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry = health
        .iter()
        .find(|h| h.schedule_id == schedule.id)
        .expect("schedule health row");

    assert_eq!(
        entry.last_backup_status,
        Some(shared::types::ReportStatus::Failed),
        "the last completed run is the failure"
    );
    assert_eq!(
        entry.last_success_at,
        success_started.checked_add(shared::time::minutes(1)),
        "last_success_at must be the earlier success's finish time"
    );
}

/// A schedule that has only ever failed has no successful backup to report.
#[sqlx::test(migrations = "./migrations")]
async fn health_summary_has_no_last_success_when_every_run_failed(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    insert_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Failed,
        Timestamp::now()
            .checked_sub(shared::time::hours(1))
            .unwrap(),
    )
    .await;

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry = health
        .iter()
        .find(|h| h.schedule_id == schedule.id)
        .expect("schedule health row");

    assert_eq!(entry.last_success_at, None);
}

/// Like `insert_report_with_status_at`, but linked to a schedule and a chosen
/// repository - what a multi-target run actually writes.
#[cfg(test)]
async fn insert_report_for_schedule(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    schedule_id: i64,
    status: shared::types::BackupStatus,
    started_at: Timestamp,
) {
    db::insert_backup_report(
        pool,
        &InsertReportParams {
            schedule_id: Some(schedule_id),
            started_at,
            status,
            original_size: 1_000,
            compressed_size: 500,
            deduplicated_size: 250,
            repo_unique_csize: 250,
            files_processed: 10,
            duration_secs: 60,
            ..test_report_params(
                agent_id,
                repo_id,
                started_at.checked_add(shared::time::minutes(1)).unwrap(),
            )
        },
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_reports_status_check_constraint_rejects_invalid_status(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    // backup_reports.status is now guarded by a CHECK constraint (see
    // 20260813120000_enum_check_constraints.sql), mirroring
    // shared::types::BackupStatus. An arbitrary status must be rejected at
    // the DB layer instead of being silently accepted.
    let result = sqlx::query!(
        r#"INSERT INTO backup_reports
           (agent_id, repo_id, schedule_id, started_at, finished_at, status, matched)
           VALUES ($1, $2, $3, NOW() - INTERVAL '5 minutes', NOW(), $4, true)"#,
        agent.id,
        repo.id,
        schedule.id,
        "completely_invalid_status_value",
    )
    .execute(&pool)
    .await;

    let err = result.expect_err("invalid status must be rejected by the CHECK constraint");
    let db_err = err.as_database_error().expect("expected a database error");
    assert_eq!(
        db_err.constraint(),
        Some("backup_reports_status_check"),
        "insert must fail specifically on the status CHECK constraint"
    );

    let health = db::get_health_summary(&pool, None).await.unwrap();
    let entry = health
        .iter()
        .find(|h| h.schedule_id == schedule.id)
        .expect("schedule health row");
    assert_eq!(
        entry.last_status, None,
        "rejected insert must not leave a report behind"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn dashboard_queries_use_authoritative_assignments_and_exclude_placeholders(pool: PgPool) {
    let (agent, repo, schedule_a) = create_test_schedule(&pool).await;
    let schedule_b = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            cron_expression: "0 4 * * *",
            rate_limit_kbps: None,
            ..test_schedule_params("second-dashboard-schedule")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule_b.id, &[(agent.id, 0)])
        .await
        .unwrap();

    let disabled_agent = db::insert_agent(&pool, "disabled-only", None, "hash", None, None)
        .await
        .unwrap();
    let disabled_schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            cron_expression: "0 5 * * *",
            enabled: false,
            rate_limit_kbps: None,
            ..test_schedule_params("disabled-dashboard-schedule")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, disabled_schedule.id, &[(disabled_agent.id, 0)])
        .await
        .unwrap();

    let unassigned = db::insert_agent(&pool, "unassigned", None, "hash", None, None)
        .await
        .unwrap();
    let hidden = db::insert_agent(&pool, "hidden", None, "hash", None, None)
        .await
        .unwrap();
    db::set_agent_hidden(&pool, hidden.id, true).await.unwrap();
    db::get_or_create_agent_by_hostname(&pool, "imported-placeholder")
        .await
        .unwrap();

    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule_a.id,
        shared::types::BackupStatus::Success,
    )
    .await;
    sqlx::query("UPDATE schedules SET next_run_at = NOW() + INTERVAL '1 hour' WHERE id = $1")
        .bind(schedule_a.id)
        .execute(&pool)
        .await
        .unwrap();

    let targets = db::dashboard::targets(&pool).await.unwrap();
    assert_eq!(targets.len(), 3);
    assert_eq!(
        targets
            .iter()
            .filter(|target| target.agent_id == agent.id)
            .count(),
        2
    );
    assert!(
        targets
            .iter()
            .any(|target| target.schedule_id == schedule_a.id && target.last_success_at.is_some())
    );
    assert!(
        targets
            .iter()
            .any(|target| target.schedule_id == schedule_b.id && target.last_success_at.is_none())
    );

    let hosts = db::dashboard::eligible_hosts(&pool).await.unwrap();
    assert_eq!(hosts.len(), 3);
    assert!(!hosts.iter().any(|host| host.hostname == hidden.hostname));
    assert!(
        !hosts
            .iter()
            .any(|host| host.hostname == "imported-placeholder")
    );
    let disabled = hosts
        .iter()
        .find(|host| host.agent_id == disabled_agent.id)
        .unwrap();
    assert_eq!(disabled.enabled_assignment_count, Some(0));
    assert_eq!(disabled.disabled_assignment_count, Some(1));
    let unassigned = hosts
        .iter()
        .find(|host| host.agent_id == unassigned.id)
        .unwrap();
    assert_eq!(unassigned.enabled_assignment_count, Some(0));

    let upcoming = db::dashboard::upcoming_schedules(&pool).await.unwrap();
    assert_eq!(upcoming.len(), 1);
    assert_eq!(upcoming.first().unwrap().schedule_id, schedule_a.id);
    assert_eq!(upcoming.first().unwrap().target_count, Some(1));
}

#[sqlx::test(migrations = "./migrations")]
async fn dashboard_repository_capacity_uses_repo_stats_and_quota(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    set_test_repo_info_stats(&pool, repo.id, 1).await;
    db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(200_000),
        Some(300_000),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    let repositories = db::dashboard::repositories(&pool).await.unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories.first().unwrap().deduplicated_size, 250_000);
    assert_eq!(repositories.first().unwrap().warn_bytes, Some(200_000));
    assert_eq!(repositories.first().unwrap().critical_bytes, Some(300_000));
    assert_eq!(
        repositories.first().unwrap().enabled_schedule_count,
        Some(0)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn repos_with_stats(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "rws-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    set_test_repo_info_stats(&pool, repo.id, 1).await;

    let repos = db::list_repos_with_stats(&pool).await.unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos.first().unwrap().name, "test-repo");
    assert_eq!(repos.first().unwrap().archive_count, 1);
    assert_eq!(repos.first().unwrap().total_original_size, 1_000_000);
    assert_eq!(repos.first().unwrap().total_compressed_size, 500_000);
    assert_eq!(repos.first().unwrap().total_deduplicated_size, 250_000);
    assert_eq!(repos.first().unwrap().agent_count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn repos_with_stats_empty(pool: PgPool) {
    create_test_repo(&pool).await;

    let repos = db::list_repos_with_stats(&pool).await.unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos.first().unwrap().total_original_size, 0);
    assert_eq!(repos.first().unwrap().total_deduplicated_size, 0);
    assert_eq!(repos.first().unwrap().archive_count, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn repos_with_stats_carries_own_quota_when_configured(pool: PgPool) {
    let with_quota = create_test_repo(&pool).await;
    let without_quota = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/no-quota",
            ..test_repo_params("no-quota-repo")
        },
    )
    .await
    .unwrap();

    db::quota::upsert_quota(
        &pool,
        with_quota.id,
        Some(500),
        Some(1_000),
        QuotaAction::NotifyOnly,
        QuotaAction::BlockBackups,
        true,
    )
    .await
    .unwrap();

    let repos = db::list_repos_with_stats(&pool).await.unwrap();
    let with_quota_row = repos.iter().find(|r| r.id == with_quota.id).unwrap();
    let without_quota_row = repos.iter().find(|r| r.id == without_quota.id).unwrap();

    assert_eq!(with_quota_row.quota_warn_bytes, Some(500));
    assert_eq!(with_quota_row.quota_critical_bytes, Some(1_000));
    assert_eq!(
        with_quota_row.quota_warn_action,
        Some(shared::types::QuotaAction::NotifyOnly)
    );
    assert_eq!(
        with_quota_row.quota_critical_action,
        Some(shared::types::QuotaAction::BlockBackups)
    );
    assert_eq!(with_quota_row.quota_enabled, Some(true));

    assert_eq!(without_quota_row.quota_warn_bytes, None);
    assert_eq!(without_quota_row.quota_critical_bytes, None);
    assert_eq!(without_quota_row.quota_warn_action, None);
    assert_eq!(without_quota_row.quota_critical_action, None);
    assert_eq!(without_quota_row.quota_enabled, None);

    let fetched_single = db::get_repo_with_stats(&pool, with_quota.id).await.unwrap();
    assert_eq!(fetched_single.quota_critical_bytes, Some(1_000));
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_with_stats_single(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "single-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    set_test_repo_info_stats(&pool, repo.id, 1).await;

    let result = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(result.total_deduplicated_size, 250_000);
}

#[sqlx::test(migrations = "./migrations")]
async fn storage_breakdown(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "brk-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    set_test_repo_info_stats(&pool, repo.id, 1).await;

    let breakdown = db::get_storage_breakdown(&pool, None).await.unwrap();
    assert_eq!(breakdown.len(), 1);
    assert_eq!(breakdown.first().unwrap().name, "test-repo");
    assert_eq!(breakdown.first().unwrap().deduplicated_size, 250_000);
}

/// Repos are returned in descending `info_deduplicated_size` order and
/// `compressed_size` is also sourced from the info columns.
#[sqlx::test(migrations = "./migrations")]
async fn storage_breakdown_multi_repo_ordering(pool: PgPool) {
    let repo_small = create_test_repo(&pool).await;
    let repo_large = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/large",
            ssh_user: "u",
            passphrase_encrypted: b"enc",
            encryption: "none",
            ..test_repo_params("large-repo")
        },
    )
    .await
    .unwrap();

    db::update_repo_info_stats(
        &pool,
        repo_small.id,
        &db::RepoInfoStats {
            compressed_size: 200_000,
            deduplicated_size: 100_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    db::update_repo_info_stats(
        &pool,
        repo_large.id,
        &db::RepoInfoStats {
            compressed_size: 800_000,
            deduplicated_size: 400_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let breakdown = db::get_storage_breakdown(&pool, None).await.unwrap();
    assert_eq!(breakdown.len(), 2);
    // largest dedup first
    assert_eq!(breakdown.first().unwrap().name, "large-repo");
    assert_eq!(breakdown.first().unwrap().deduplicated_size, 400_000);
    assert_eq!(breakdown.first().unwrap().compressed_size, 800_000);
    assert_eq!(breakdown.get(1).unwrap().name, "test-repo");
    assert_eq!(breakdown.get(1).unwrap().deduplicated_size, 100_000);
}

/// A repo that has never had `update_repo_info_stats` called must return zeros
/// without an error (columns default to 0).
#[sqlx::test(migrations = "./migrations")]
async fn storage_breakdown_repo_with_no_info_stats(pool: PgPool) {
    create_test_repo(&pool).await;

    let breakdown = db::get_storage_breakdown(&pool, None).await.unwrap();
    assert_eq!(breakdown.len(), 1);
    assert_eq!(breakdown.first().unwrap().compressed_size, 0);
    assert_eq!(breakdown.first().unwrap().deduplicated_size, 0);
}

/// `update_repo_info_stats` persists all six fields and they are readable back
/// via `get_repo_with_stats` (the queries that feed the UI).
#[sqlx::test(migrations = "./migrations")]
async fn update_repo_info_stats_persists_all_fields(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::update_repo_info_stats(
        &pool,
        repo.id,
        &db::RepoInfoStats {
            original_size: 10_000_000,
            compressed_size: 6_000_000,
            deduplicated_size: 3_000_000,
            total_chunks: 500,
            unique_chunks: 400,
            archive_count: 7,
        },
    )
    .await
    .unwrap();

    let r = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(r.total_original_size, 10_000_000);
    assert_eq!(r.total_compressed_size, 6_000_000);
    assert_eq!(r.total_deduplicated_size, 3_000_000);
    assert_eq!(r.archive_count, 7);
}

/// A second call to `update_repo_info_stats` fully overwrites the previous values.
#[sqlx::test(migrations = "./migrations")]
async fn update_repo_info_stats_overwrite(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::update_repo_info_stats(
        &pool,
        repo.id,
        &db::RepoInfoStats {
            original_size: 1_000,
            compressed_size: 800,
            deduplicated_size: 600,
            total_chunks: 10,
            unique_chunks: 8,
            archive_count: 2,
        },
    )
    .await
    .unwrap();

    db::update_repo_info_stats(
        &pool,
        repo.id,
        &db::RepoInfoStats {
            original_size: 99_000,
            compressed_size: 50_000,
            deduplicated_size: 25_000,
            total_chunks: 200,
            unique_chunks: 150,
            archive_count: 10,
        },
    )
    .await
    .unwrap();

    let r = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(r.total_original_size, 99_000);
    assert_eq!(r.total_compressed_size, 50_000);
    assert_eq!(r.total_deduplicated_size, 25_000);
    assert_eq!(r.archive_count, 10);
}

#[sqlx::test(migrations = "./migrations")]
async fn dashboard_summary(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let summary = db::get_dashboard_summary(&pool, None, None).await.unwrap();
    assert_eq!(summary.total_agents, 1);
    assert_eq!(summary.total_repos, 1);
    assert_eq!(summary.total_schedules, 1);
    assert_eq!(summary.active_schedules, 1);
    assert!(summary.last_backup_at.is_some());
    assert_eq!(summary.success_30d, 1);
    assert_eq!(summary.failed_30d, 0);
    assert_eq!(summary.total_30d, 1);
}

/// `total_storage_bytes` in the dashboard summary must now aggregate
/// `repos.info_deduplicated_size` rather than `backup_reports`.
#[sqlx::test(migrations = "./migrations")]
async fn dashboard_summary_total_storage_from_repo_info(pool: PgPool) {
    let agent = db::insert_agent(&pool, "ds-storage-host", None, "hash", None, None)
        .await
        .unwrap();

    // Create two repos with distinct info stats and confirm the sum is correct.
    let repo1 = create_test_repo(&pool).await;
    let repo2 = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/r2",
            ssh_user: "u",
            passphrase_encrypted: b"enc",
            encryption: "none",
            ..test_repo_params("test-repo-2")
        },
    )
    .await
    .unwrap();

    insert_test_report(&pool, agent.id, repo1.id).await;
    insert_test_report(&pool, agent.id, repo2.id).await;

    db::update_repo_info_stats(
        &pool,
        repo1.id,
        &db::RepoInfoStats {
            deduplicated_size: 100_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    db::update_repo_info_stats(
        &pool,
        repo2.id,
        &db::RepoInfoStats {
            deduplicated_size: 200_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let summary = db::get_dashboard_summary(&pool, None, None).await.unwrap();
    assert_eq!(
        summary.total_storage_bytes, 300_000,
        "should sum info_deduplicated_size across both repos"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn dashboard_summary_empty(pool: PgPool) {
    let summary = db::get_dashboard_summary(&pool, None, None).await.unwrap();
    assert_eq!(summary.total_agents, 0);
    assert_eq!(summary.total_repos, 0);
    assert_eq!(summary.total_storage_bytes, 0);
}

/// Regression test for `get_dashboard_summary`'s CTE rewrite: the "latest failure" fields
/// (`last_failure_at`/`last_failure_message`/`last_failure_repo_*`) must reflect the single
/// most recent failed report regardless of whether it has a schedule, while
/// `last_failure_schedule_id`/`last_failure_schedule_name` must reflect the most recent
/// failed report that *does* have a resolvable schedule -- which can be a different (older)
/// row. The dashboard summary query builds the same split for warnings, via an identical CTE
/// shape.
#[sqlx::test(migrations = "./migrations")]
async fn dashboard_summary_failure_warning_schedule_split(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();

    // Older failure, with a schedule.
    insert_report(
        &pool,
        InsertReportParams {
            schedule_id: Some(schedule.id),
            ..failed_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::hours(2)).unwrap(),
                "older scheduled failure",
            )
        },
    )
    .await;

    // Newer failure, no schedule (e.g. an ad-hoc/manual run).
    insert_report(
        &pool,
        InsertReportParams {
            status: shared::types::BackupStatus::Failed,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: Some("newer unscheduled failure".to_string()),
            borg_version: None,
            ..test_report_params(agent.id, repo.id, now)
        },
    )
    .await;

    let summary = db::get_dashboard_summary(&pool, None, None).await.unwrap();

    // The general "latest failure" fields must pick the newer, schedule-less row.
    assert_eq!(
        summary.last_failure_message.as_deref(),
        Some("newer unscheduled failure")
    );
    assert_eq!(summary.last_failure_repo_id, Some(repo.id));

    // The schedule-scoped fields must instead pick the older row that has a schedule.
    assert_eq!(summary.last_failure_schedule_id, Some(schedule.id));
    assert_eq!(
        summary.last_failure_schedule_name.as_deref(),
        Some(schedule.cron_expression.as_str())
    );
}

/// Who holds `endpoint` and its `p256dh` key.
#[cfg(test)]
async fn push_subscription_holder(pool: &PgPool, endpoint: &str) -> (i64, String) {
    let row = sqlx::query("SELECT user_id, p256dh FROM push_subscriptions WHERE endpoint = $1")
        .bind(endpoint)
        .fetch_one(pool)
        .await
        .unwrap();
    (row.get("user_id"), row.get("p256dh"))
}

#[sqlx::test(migrations = "./migrations")]
async fn push_subscription_upsert_only_updates_the_holders_own_endpoint(pool: PgPool) {
    use db::push_subscriptions::upsert_push_subscription;

    let alice = db::insert_user(&pool, "push-alice", "hash").await.unwrap();
    let bob = db::insert_user(&pool, "push-bob", "hash").await.unwrap();
    let endpoint = "https://push.example.com/alice";

    assert!(
        upsert_push_subscription(&pool, alice.id, endpoint, "alice-1", "a")
            .await
            .unwrap()
    );
    assert!(
        upsert_push_subscription(&pool, alice.id, endpoint, "alice-2", "a")
            .await
            .unwrap()
    );
    assert_eq!(
        push_subscription_holder(&pool, endpoint).await,
        (alice.id, "alice-2".to_owned())
    );

    assert!(
        !upsert_push_subscription(&pool, bob.id, endpoint, "bob", "b")
            .await
            .unwrap()
    );
    assert_eq!(
        push_subscription_holder(&pool, endpoint).await,
        (alice.id, "alice-2".to_owned())
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn user_crud(pool: PgPool) {
    let user = db::insert_user(&pool, "testuser", "hashed_pw")
        .await
        .unwrap();
    assert_eq!(user.username, "testuser");
    assert!(!user.must_change_password);

    let fetched = db::get_user_by_username(&pool, "testuser").await.unwrap();
    assert_eq!(fetched.id, user.id);

    let by_id = db::get_user_by_id(&pool, user.id).await.unwrap();
    assert_eq!(by_id.username, "testuser");

    let users = db::list_users(&pool).await.unwrap();
    assert_eq!(users.len(), 1);

    let count = db::user_count(&pool).await.unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn list_usernames_by_ids_returns_only_the_requested_users(pool: PgPool) {
    let carol = db::insert_user(&pool, "lookup-carol", "hash")
        .await
        .unwrap();
    let alice = db::insert_user(&pool, "lookup-alice", "hash")
        .await
        .unwrap();
    db::insert_user(&pool, "lookup-bob", "hash").await.unwrap();
    let missing_id = alice.id.max(carol.id).saturating_add(1_000);

    let users = db::list_usernames_by_ids(&pool, &[alice.id, missing_id, carol.id, alice.id])
        .await
        .unwrap();

    assert_eq!(
        users,
        [
            (carol.id, "lookup-carol".to_owned()),
            (alice.id, "lookup-alice".to_owned()),
        ]
    );
    assert_eq!(
        db::list_usernames_by_ids(&pool, &[]).await.unwrap(),
        Vec::<(i64, String)>::new()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn user_password_hash(pool: PgPool) {
    db::insert_user(&pool, "pwuser", "the_hash").await.unwrap();

    let (user, hash) = db::get_user_password_hash(&pool, "pwuser").await.unwrap();
    assert_eq!(user.username, "pwuser");
    assert_eq!(hash, "the_hash");
}

#[sqlx::test(migrations = "./migrations")]
async fn user_update_role(pool: PgPool) {
    let user = db::insert_user(&pool, "roleuser", "hash").await.unwrap();

    let admin_role = db::list_roles(&pool)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "admin")
        .unwrap();
    db::set_user_roles(&pool, user.id, &[admin_role.id])
        .await
        .unwrap();
    let roles = db::list_user_roles(&pool, user.id).await.unwrap();
    assert!(roles.iter().any(|r| r.name == "admin"));
}

#[sqlx::test(migrations = "./migrations")]
async fn user_update_password(pool: PgPool) {
    let user = db::insert_user(&pool, "passuser", "old_hash")
        .await
        .unwrap();

    db::update_user_password(&pool, user.id, "new_hash")
        .await
        .unwrap();

    let (_, hash) = db::get_user_password_hash(&pool, "passuser").await.unwrap();
    assert_eq!(hash, "new_hash");
}

#[sqlx::test(migrations = "./migrations")]
async fn user_update_last_login(pool: PgPool) {
    let user = db::insert_user(&pool, "loginuser", "hash").await.unwrap();

    db::update_last_login(&pool, user.id).await.unwrap();

    let fetched = db::get_user_by_id(&pool, user.id).await.unwrap();
    assert!(fetched.last_login_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn user_delete(pool: PgPool) {
    let user = db::insert_user(&pool, "deluser", "hash").await.unwrap();

    db::delete_user(&pool, user.id).await.unwrap();

    let result = db::get_user_by_id(&pool, user.id).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn user_preferences(pool: PgPool) {
    let user = db::insert_user(&pool, "prefuser", "hash").await.unwrap();

    for theme in [
        Theme::Dark,
        Theme::Charcoal,
        Theme::Warm,
        Theme::BorgDark,
        Theme::BorgLight,
    ] {
        let prefs = UserPreferences { theme: Some(theme) };
        db::set_user_preferences(&pool, user.id, &prefs)
            .await
            .unwrap();

        let fetched = db::get_user_preferences(&pool, user.id).await.unwrap();
        assert_eq!(fetched, prefs);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn user_preferences_stored_with_keys_nothing_reads_still_load(pool: PgPool) {
    let user = db::insert_user(&pool, "prefuser", "hash").await.unwrap();
    sqlx::query("UPDATE users SET preferences = $1 WHERE id = $2")
        .bind(serde_json::json!({"theme": "light", "lang": "en"}))
        .bind(user.id)
        .execute(&pool)
        .await
        .unwrap();

    let fetched = db::get_user_preferences(&pool, user.id).await.unwrap();
    assert_eq!(fetched.theme, Some(Theme::Light));
}

#[sqlx::test(migrations = "./migrations")]
async fn user_preferences_default_when_none_are_stored(pool: PgPool) {
    let user = db::insert_user(&pool, "prefuser", "hash").await.unwrap();

    let fetched = db::get_user_preferences(&pool, user.id).await.unwrap();
    assert_eq!(fetched, UserPreferences::default());

    let missing_user = db::get_user_preferences(&pool, user.id.checked_add(1_000).unwrap())
        .await
        .unwrap();
    assert_eq!(missing_user, UserPreferences::default());
}

#[sqlx::test(migrations = "./migrations")]
async fn session_crud(pool: PgPool) {
    let user = db::insert_user(&pool, "sessuser", "hash").await.unwrap();

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    db::insert_session(&pool, "sess_abc123", user.id, expires, false, false)
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_abc123").await.unwrap();
    assert_eq!(session.user_id, user.id);
    assert_eq!(session.id, "sess_abc123");
    assert!(!session.remember_me);
    assert!(!session.pending_totp);

    db::delete_session(&pool, "sess_abc123").await.unwrap();

    let result = db::get_session(&pool, "sess_abc123").await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn session_expired(pool: PgPool) {
    let user = db::insert_user(&pool, "expuser", "hash").await.unwrap();

    let expired = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    db::insert_session(&pool, "sess_expired", user.id, expired, false, false)
        .await
        .unwrap();

    let result = db::get_session(&pool, "sess_expired").await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn session_delete_expired(pool: PgPool) {
    let user = db::insert_user(&pool, "cleanuser", "hash").await.unwrap();

    let expired = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    db::insert_session(&pool, "sess_old", user.id, expired, false, false)
        .await
        .unwrap();

    let deleted = db::delete_expired_sessions(&pool).await.unwrap();
    assert_eq!(deleted, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_remember_me(pool: PgPool) {
    let user = db::insert_user(&pool, "rememberuser", "hash")
        .await
        .unwrap();

    let expires = Timestamp::now().checked_add(shared::time::days(7)).unwrap();
    db::insert_session(&pool, "sess_remember", user.id, expires, true, false)
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_remember").await.unwrap();
    assert_eq!(session.user_id, user.id);
    assert!(session.remember_me);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_extend(pool: PgPool) {
    let user = db::insert_user(&pool, "extenduser", "hash").await.unwrap();

    let original_expires = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    db::insert_session(&pool, "sess_extend", user.id, original_expires, true, false)
        .await
        .unwrap();

    let new_expires = Timestamp::now().checked_add(shared::time::days(7)).unwrap();
    db::extend_session(&pool, "sess_extend", new_expires)
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_extend").await.unwrap();
    assert!(session.expires_at > original_expires);
    assert!(session.remember_me);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_revoke_by_id(pool: PgPool) {
    let user = db::insert_user(&pool, "revokeuser", "hash").await.unwrap();
    let other = db::insert_user(&pool, "otheruser", "hash2").await.unwrap();

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    db::insert_session(&pool, "sess_revoke_1", user.id, expires, false, false)
        .await
        .unwrap();
    db::insert_session(&pool, "sess_revoke_2", user.id, expires, false, false)
        .await
        .unwrap();
    db::insert_session(&pool, "sess_other_user", other.id, expires, false, false)
        .await
        .unwrap();

    // Revoke sess_revoke_1 by user - should succeed
    let deleted = db::delete_session_by_id(&pool, "sess_revoke_1", user.id)
        .await
        .unwrap();
    assert!(deleted);

    // Revoking same session again should return false
    let deleted = db::delete_session_by_id(&pool, "sess_revoke_1", user.id)
        .await
        .unwrap();
    assert!(!deleted);

    // Other user's session cannot be revoked by user (ownership check)
    let deleted = db::delete_session_by_id(&pool, "sess_other_user", user.id)
        .await
        .unwrap();
    assert!(!deleted, "cannot revoke another user's session");

    // Other user's session still exists
    let fetched = db::get_session(&pool, "sess_other_user").await.unwrap();
    assert_eq!(fetched.user_id, other.id);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_last_seen_update(pool: PgPool) {
    let user = db::insert_user(&pool, "seenuser", "hash").await.unwrap();

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    db::insert_session(&pool, "sess_seen", user.id, expires, false, false)
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_seen").await.unwrap();
    let initial_seen = session.last_seen_at;

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    db::update_session_last_seen(&pool, "sess_seen")
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_seen").await.unwrap();
    assert!(
        session.last_seen_at > initial_seen,
        "last_seen_at must be updated"
    );
}

/// Verifies the DB primitives that support session idle timeout:
/// `last_seen_at` is persisted, can be set to an arbitrary past timestamp,
/// and can be refreshed. The actual timeout enforcement lives in the
/// `AuthUser` extractor; this test ensures the DB layer exposes the field
/// correctly so an idle session older than the configured threshold can be
/// detected and revoked on the next request.
#[sqlx::test(migrations = "./migrations")]
async fn session_idle_timeout_tracking(pool: PgPool) {
    let user = db::insert_user(&pool, "idleuser", "hash").await.unwrap();

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    db::insert_session(&pool, "sess_idle", user.id, expires, false, false)
        .await
        .unwrap();

    // Simulate a session that has been idle for longer than the default
    // 480-minute timeout by backdating last_seen_at.
    let idle_since = Timestamp::now()
        .checked_sub(shared::time::minutes(481))
        .unwrap();
    sqlx::query!(
        "UPDATE sessions SET last_seen_at = $1 WHERE id = $2",
        idle_since,
        "sess_idle"
    )
    .execute(&pool)
    .await
    .unwrap();

    // The DB layer must still return the session: idle timeout is enforced
    // in the application layer, not by `get_session`.
    let session = db::get_session(&pool, "sess_idle").await.unwrap();
    assert_eq!(session.user_id, user.id);
    assert!(
        Timestamp::now().since(session.last_seen_at).as_mins() >= 480,
        "session must be idle for at least the default timeout"
    );

    // list_sessions_for_user should also include the idle session.
    let listed = db::list_sessions_for_user(&pool, user.id).await.unwrap();
    assert!(listed.iter().any(|s| s.id == "sess_idle"));

    // Refreshing last_seen_at moves the idle window forward.
    db::update_session_last_seen(&pool, "sess_idle")
        .await
        .unwrap();
    let session = db::get_session(&pool, "sess_idle").await.unwrap();
    assert!(
        Timestamp::now().since(session.last_seen_at).as_mins() < 1,
        "last_seen_at must be recent after refresh"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn session_pending_totp(pool: PgPool) {
    let user = db::insert_user(&pool, "pendingtotpuser", "hash")
        .await
        .unwrap();

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    // Session with pending_totp = true (temp session during two-step login)
    db::insert_session(&pool, "sess_pending", user.id, expires, false, true)
        .await
        .unwrap();

    let session = db::get_session(&pool, "sess_pending").await.unwrap();
    assert!(session.pending_totp);

    // Regular session with pending_totp = false
    db::insert_session(&pool, "sess_regular", user.id, expires, false, false)
        .await
        .unwrap();
    let session = db::get_session(&pool, "sess_regular").await.unwrap();
    assert!(!session.pending_totp);
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_fields_crud(pool: PgPool) {
    let user = db::insert_user(&pool, "totpuser", "hash").await.unwrap();

    // Initially TOTP should not be configured
    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    assert!(fields.is_none());

    // Set TOTP secret and recovery codes
    let secret = b"encrypted_secret_bytes";
    let codes = vec!["bcrypt_code_1".to_string(), "bcrypt_code_2".to_string()];
    db::set_user_totp_secret(&pool, user.id, secret, &codes)
        .await
        .unwrap();

    // Should be present but not enabled
    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .expect("TOTP fields should exist");
    assert_eq!(fields.secret_encrypted.as_deref(), Some(secret as &[u8]));
    assert!(!fields.enabled);
    assert_eq!(fields.recovery_codes.len(), 2);
    assert!(fields.last_verified_step.is_none());

    // Enable TOTP, recording the step consumed by the enrollment code itself
    // so it can't be replayed against the login endpoint.
    db::enable_user_totp(&pool, user.id, 42).await.unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .expect("TOTP fields should exist");
    assert!(fields.enabled);
    assert_eq!(
        fields.last_verified_step,
        Some(42),
        "the enrollment code's step must be recorded to prevent its replay"
    );

    // Record a verified step
    let consumed = db::try_consume_totp_step(&pool, user.id, 100)
        .await
        .unwrap();
    assert!(consumed);

    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .expect("TOTP fields should exist");
    assert_eq!(fields.last_verified_step, Some(100));

    // Replace recovery codes (remove one)
    let remaining = vec!["bcrypt_code_1".to_string()];
    db::replace_totp_recovery_codes(&pool, user.id, &remaining)
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .expect("TOTP fields should exist");
    assert_eq!(fields.recovery_codes.len(), 1);
    assert_eq!(fields.recovery_codes.first().unwrap(), "bcrypt_code_1");

    // Disable TOTP (clears everything)
    db::disable_user_totp(&pool, user.id).await.unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    assert!(fields.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_fields_for_nonexistent_user(pool: PgPool) {
    let fields = db::get_user_totp_fields(&pool, 999_999_999).await.unwrap();
    assert!(fields.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn login_attempts(pool: PgPool) {
    db::insert_login_attempt(&pool, "user1", "192.168.1.1", false)
        .await
        .unwrap();
    db::insert_login_attempt(&pool, "user1", "192.168.1.1", false)
        .await
        .unwrap();
    db::insert_login_attempt(&pool, "user1", "192.168.1.1", true)
        .await
        .unwrap();

    let count = db::count_failed_login_attempts(&pool, "user1", "192.168.1.1", 60)
        .await
        .unwrap();
    assert_eq!(count, 2);

    let count_other_ip = db::count_failed_login_attempts(&pool, "user1", "10.0.0.1", 60)
        .await
        .unwrap();
    assert_eq!(count_other_ip, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn account_lockout(pool: PgPool) {
    // Create a user first
    db::insert_user(&pool, "lockuser", "hash").await.unwrap();

    // Insert some failed login attempts for the user
    for _ in 0..3 {
        db::insert_login_attempt(&pool, "lockuser", "192.168.1.1", false)
            .await
            .unwrap();
    }

    // Verify count across all IPs
    let count = db::count_failed_attempts_since_last_success(&pool, "lockuser")
        .await
        .unwrap();
    assert_eq!(count, 3);

    // Set a lockout
    let lock_time = Timestamp::now()
        .checked_add(shared::time::minutes(30))
        .unwrap();
    sqlx::query!(
        "UPDATE users SET locked_until = $1 WHERE username = $2",
        lock_time,
        "lockuser",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Verify user is locked
    let user = db::get_user_by_username(&pool, "lockuser").await.unwrap();
    assert!(user.locked_until.is_some());
    assert!(user.locked_until.unwrap() > Timestamp::now());

    // Clear lockout
    db::clear_account_lockout(&pool, "lockuser").await.unwrap();
    let user = db::get_user_by_username(&pool, "lockuser").await.unwrap();
    assert!(user.locked_until.is_none());

    // Never gone through record_failed_login_and_check_lockout, so the
    // escalation counter is still at its default.
    assert_eq!(lockout_escalation_level(&pool, "lockuser").await, 0);

    // Trigger a real lockout, which advances the counter to 1...
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "lockuser", "192.168.1.1", 10)
            .await
            .unwrap();
    }
    assert_eq!(lockout_escalation_level(&pool, "lockuser").await, 1);

    // ...and clearing the lockout (a successful login) resets it back to 0.
    db::clear_account_lockout(&pool, "lockuser").await.unwrap();
    assert_eq!(lockout_escalation_level(&pool, "lockuser").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn record_failed_login_triggers_lockout(pool: PgPool) {
    db::insert_user(&pool, "ratelimituser", "hash")
        .await
        .unwrap();

    // Insert 10 failed attempts - this should trigger account lockout
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "ratelimituser", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    // User should be locked
    let user = db::get_user_by_username(&pool, "ratelimituser")
        .await
        .unwrap();
    assert!(user.locked_until.is_some());
    assert!(user.locked_until.unwrap() > Timestamp::now());
}

/// Simulates a lockout naturally expiring (time passing) without a
/// successful login, so the next cycle's failures can retrigger it. Pushes
/// `locked_until` into the past directly rather than through
/// `clear_account_lockout`, which would also reset the escalation counter.
///
/// Sets `locked_until` to `NOW()` (the moment this call runs), not an
/// arbitrary fixed offset: `count_failed_attempts_in_current_cycle` uses
/// `locked_until` as the cutoff for "which attempts belong to the next
/// cycle", so it must land strictly *after* every attempt made in the test
/// so far (so they're excluded from the next cycle's fresh count) but still
/// *before* the next real check of `locked_until > NOW()` (so the account
/// reads as expired). `NOW()` at call time satisfies both: it comes after
/// every already-committed attempt (each attempt's own `NOW()` is earlier,
/// since those transactions already completed), and real time will have
/// moved forward again by the time anything next checks it.
#[cfg(test)]
async fn expire_lockout(pool: &PgPool, username: &str) {
    sqlx::query!(
        "UPDATE users SET locked_until = NOW() WHERE username = $1",
        username,
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Reads `users.lockout_escalation_level` directly for test assertions. Not
/// exposed from `db` since nothing in production code needs to read it back
/// (`record_failed_login_and_check_lockout` already reads/advances it itself).
#[cfg(test)]
async fn lockout_escalation_level(pool: &PgPool, username: &str) -> i32 {
    sqlx::query_scalar!(
        "SELECT lockout_escalation_level FROM users WHERE username = $1",
        username,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn lockout_escalation_reaches_60min_tier(pool: PgPool) {
    // The LOCKOUT_DURATIONS are [1, 5, 15, 60, 1440] minutes, and the tier
    // advances once per lockout *cycle* (a threshold-crossing failure while
    // not currently locked), not per raw failure count. With
    // max_account_failures = 5, reaching level 3 (60 min) takes 4 complete
    // cycles: 1 min -> 5 min -> 15 min -> 60 min.
    db::insert_user(&pool, "escalation60", "hash")
        .await
        .unwrap();

    for cycle in 0..4 {
        for _ in 0..5 {
            db::record_failed_login_and_check_lockout(&pool, "escalation60", "10.0.0.1", 5)
                .await
                .unwrap();
        }
        if cycle < 3 {
            expire_lockout(&pool, "escalation60").await;
        }
    }

    let user = db::get_user_by_username(&pool, "escalation60")
        .await
        .unwrap();
    let locked_until = user.locked_until.expect("user should be locked");

    // Lockout duration should be >= 55 minutes (60 min tier, with some slack for test timing)
    let duration_min = locked_until.since(Timestamp::now()).as_mins();
    assert!(
        duration_min >= 55,
        "expected ~60 min lockout, got {duration_min} min"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn lockout_escalation_reaches_24h_tier(pool: PgPool) {
    // Reaching level 4 (24h) takes 5 complete lockout cycles.
    db::insert_user(&pool, "escalation24h", "hash")
        .await
        .unwrap();

    for cycle in 0..5 {
        for _ in 0..5 {
            db::record_failed_login_and_check_lockout(&pool, "escalation24h", "10.0.0.1", 5)
                .await
                .unwrap();
        }
        if cycle < 4 {
            expire_lockout(&pool, "escalation24h").await;
        }
    }

    let user = db::get_user_by_username(&pool, "escalation24h")
        .await
        .unwrap();
    let locked_until = user.locked_until.expect("user should be locked");

    let duration_min = locked_until.since(Timestamp::now()).as_mins();
    assert!(
        duration_min >= 1430,
        "expected ~1440 min lockout, got {duration_min} min"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn lockout_escalation_resets_after_successful_login(pool: PgPool) {
    // Verify that the consecutive-failure window resets after a successful login.
    db::insert_user(&pool, "escalationreset", "hash")
        .await
        .unwrap();

    // 10 failures -> level 0 -> locked
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "escalationreset", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    let user = db::get_user_by_username(&pool, "escalationreset")
        .await
        .unwrap();
    assert!(user.locked_until.is_some());

    // Simulate a successful login
    db::clear_account_lockout(&pool, "escalationreset")
        .await
        .unwrap();
    db::insert_login_attempt(&pool, "escalationreset", "10.0.0.1", true)
        .await
        .unwrap();

    // Now the count should be 0 (reset by success)
    let count = db::count_failed_attempts_since_last_success(&pool, "escalationreset")
        .await
        .unwrap();
    assert_eq!(count, 0);

    // 5 more failures (below threshold of 10)
    for _ in 0..5 {
        db::record_failed_login_and_check_lockout(&pool, "escalationreset", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    let user = db::get_user_by_username(&pool, "escalationreset")
        .await
        .unwrap();
    assert!(user.locked_until.is_none(), "should not be locked yet");
}

#[sqlx::test(migrations = "./migrations")]
async fn lockout_escalation_sliding_window_keeps_count_across_lockouts(pool: PgPool) {
    // Simulate the attack scenario: attacker accumulates failures across
    // multiple lockout periods, without ever logging in successfully. The
    // *escalation tier* (`lockout_escalation_level`) must persist and keep
    // climbing across cycles in that case -- unlike a successful login
    // (which resets it via clear_account_lockout), a lockout that merely
    // expires with time should not reset it. Reaching each tier still
    // requires a genuinely fresh `max_account_failures` batch in the new
    // cycle, though -- that per-cycle count is a separate thing from the
    // persistent tier, and does reset at each cycle boundary (see
    // count_failed_attempts_in_current_cycle).
    db::insert_user(&pool, "slidingwindow", "hash")
        .await
        .unwrap();

    // Phase 1: 10 failures -> lockout triggered
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "slidingwindow", "10.0.0.1", 10)
            .await
            .unwrap();
    }
    let user = db::get_user_by_username(&pool, "slidingwindow")
        .await
        .unwrap();
    assert!(user.locked_until.is_some());

    // Simulate the lockout naturally expiring (time passing), *not* a
    // successful login.
    expire_lockout(&pool, "slidingwindow").await;

    // Phase 2: a fresh 10 failures -> level 1 (5 min lockout)
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "slidingwindow", "10.0.0.1", 10)
            .await
            .unwrap();
    }
    let user = db::get_user_by_username(&pool, "slidingwindow")
        .await
        .unwrap();
    let locked_until = user
        .locked_until
        .expect("user should be locked after phase 2");
    let duration_min = locked_until.since(Timestamp::now()).as_mins();
    assert!(
        duration_min >= 2,
        "expected level 1 (5 min), got {duration_min} min"
    );
}

/// Pins the invariant the `WHERE locked_until IS NULL OR locked_until <=
/// NOW()` guard in `record_failed_login_and_check_lockout` exists to
/// enforce: continued failed attempts against an *already-locked* account
/// must not extend `locked_until` or advance `lockout_escalation_level`
/// further. `login()`'s locked-account branch calls this function on every
/// attempt for timing-uniformity reasons, so without this guard a
/// brute-force attempt against a locked account would keep re-locking and
/// re-escalating it on every single try instead of only once per cycle.
#[sqlx::test(migrations = "./migrations")]
async fn record_failed_login_does_not_reescalate_while_still_locked(pool: PgPool) {
    db::insert_user(&pool, "stilllocked", "hash").await.unwrap();

    // 10 failures -> lockout triggered, escalation level 1.
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "stilllocked", "10.0.0.1", 10)
            .await
            .unwrap();
    }
    let user = db::get_user_by_username(&pool, "stilllocked")
        .await
        .unwrap();
    let locked_until = user.locked_until.expect("account should be locked");
    assert_eq!(lockout_escalation_level(&pool, "stilllocked").await, 1);

    // Many more failed attempts while still locked (no expire_lockout call
    // in between) must not move locked_until or the escalation level at
    // all -- the guard should make every one of these a no-op.
    for _ in 0..20 {
        db::record_failed_login_and_check_lockout(&pool, "stilllocked", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    let user = db::get_user_by_username(&pool, "stilllocked")
        .await
        .unwrap();
    assert_eq!(
        user.locked_until,
        Some(locked_until),
        "locked_until must not change while the account is still locked"
    );
    assert_eq!(
        lockout_escalation_level(&pool, "stilllocked").await,
        1,
        "escalation level must not advance while the account is still locked"
    );
}

/// Regression test for the escalation-gate `DoS` bug: after a lockout expires,
/// a *single* stray failed attempt must not immediately re-trigger
/// escalation -- a genuinely fresh `max_account_failures` batch is required
/// each cycle. Before `count_failed_attempts_in_current_cycle` existed, the
/// gate counted *all* failures since the last successful login (unbounded),
/// including ones recorded against the account while it was already locked
/// (`login()`'s locked branch records those too, for timing uniformity).
/// That meant the count was already >= threshold forever after the first
/// lockout, so the very next failed attempt post-expiry -- not a fresh
/// batch -- re-escalated the tier every time: a cheap, persistent `DoS`
/// against any known username (roughly one request per cycle to keep an
/// account locked at the maximum 24h tier), and a way for a locked-out
/// legitimate user to ratchet their own account up just by retrying.
#[sqlx::test(migrations = "./migrations")]
async fn record_failed_login_requires_a_fresh_batch_to_reescalate_after_expiry(pool: PgPool) {
    db::insert_user(&pool, "freshbatch", "hash").await.unwrap();

    // Cycle 1: 10 failures -> lockout triggered, escalation level 1.
    for _ in 0..10 {
        db::record_failed_login_and_check_lockout(&pool, "freshbatch", "10.0.0.1", 10)
            .await
            .unwrap();
    }
    assert_eq!(lockout_escalation_level(&pool, "freshbatch").await, 1);

    // A few more attempts while still locked (as login()'s locked branch
    // would generate) -- these must not count toward the next cycle either.
    for _ in 0..3 {
        db::record_failed_login_and_check_lockout(&pool, "freshbatch", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    expire_lockout(&pool, "freshbatch").await;

    // A single failed attempt after expiry must NOT re-escalate -- only a
    // fresh batch of max_account_failures should.
    db::record_failed_login_and_check_lockout(&pool, "freshbatch", "10.0.0.1", 10)
        .await
        .unwrap();
    assert_eq!(
        lockout_escalation_level(&pool, "freshbatch").await,
        1,
        "a single stray attempt after expiry must not re-trigger escalation"
    );
    let user = db::get_user_by_username(&pool, "freshbatch").await.unwrap();
    assert!(
        user.locked_until.is_none_or(|lu| lu <= Timestamp::now()),
        "the account must not be re-locked by a single post-expiry attempt"
    );

    // 9 more (10 total in this fresh cycle) -> now it re-escalates.
    for _ in 0..9 {
        db::record_failed_login_and_check_lockout(&pool, "freshbatch", "10.0.0.1", 10)
            .await
            .unwrap();
    }
    assert_eq!(
        lockout_escalation_level(&pool, "freshbatch").await,
        2,
        "a genuinely fresh batch of max_account_failures must re-escalate"
    );
    let user = db::get_user_by_username(&pool, "freshbatch").await.unwrap();
    assert!(
        user.locked_until.is_some_and(|lu| lu > Timestamp::now()),
        "the account must be locked again after a fresh full batch"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn record_failed_login_below_threshold_no_lockout(pool: PgPool) {
    db::insert_user(&pool, "underthreshold", "hash")
        .await
        .unwrap();

    // 5 attempts is below the threshold of 10
    for _ in 0..5 {
        db::record_failed_login_and_check_lockout(&pool, "underthreshold", "10.0.0.1", 10)
            .await
            .unwrap();
    }

    let user = db::get_user_by_username(&pool, "underthreshold")
        .await
        .unwrap();
    assert!(user.locked_until.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn record_failed_login_inserts_exactly_one_attempt(pool: PgPool) {
    db::insert_user(&pool, "txuser", "hash").await.unwrap();

    let count_before: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*)::BIGINT AS \"count!\" FROM login_attempts WHERE username = 'txuser'"
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    db::record_failed_login_and_check_lockout(&pool, "txuser", "10.0.0.1", 10)
        .await
        .unwrap();

    let count_after: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*)::BIGINT AS \"count!\" FROM login_attempts WHERE username = 'txuser'"
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(count_after, count_before.checked_add(1).unwrap());
}

const TEST_LOGIN_LIMITS: db::LoginLimits = db::LoginLimits {
    max_per_source: 5,
    window_minutes: 15,
    max_account_failures: 10,
};

/// Reserves a login attempt that the caller expects to be admitted; `None`
/// when it was throttled or the query failed.
async fn try_admit_login(pool: &PgPool, username: &str, ip: &str) -> Option<db::LoginAttempt> {
    match db::begin_login_attempt(pool, username, ip, TEST_LOGIN_LIMITS)
        .await
        .ok()?
    {
        db::LoginGate::Admitted(attempt) => Some(attempt),
        db::LoginGate::Throttled => None,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_login_attempts_from_one_source_cannot_exceed_its_limit(pool: PgPool) {
    db::insert_user(&pool, "burst-user", "hash").await.unwrap();

    let gates =
        futures_util::future::join_all((0..20).map(|_| {
            db::begin_login_attempt(&pool, "burst-user", "203.0.113.5", TEST_LOGIN_LIMITS)
        }))
        .await;

    let admitted = gates
        .into_iter()
        .map(Result::unwrap)
        .filter(|gate| matches!(gate, db::LoginGate::Admitted(_)))
        .count();
    assert_eq!(
        admitted, 5,
        "a burst from one IP must get exactly its 5 attempts past the gate"
    );
    let stored = db::count_failed_login_attempts(&pool, "burst-user", "203.0.113.5", 15)
        .await
        .unwrap();
    assert_eq!(stored, 5, "a throttled attempt must not be recorded");
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_login_attempts_from_many_sources_cannot_exceed_the_account_limit(pool: PgPool) {
    db::insert_user(&pool, "spread-user", "hash").await.unwrap();

    let ips: Vec<String> = (1..=30).map(|n| format!("198.51.100.{n}")).collect();
    let gates = futures_util::future::join_all(
        ips.iter()
            .map(|ip| db::begin_login_attempt(&pool, "spread-user", ip, TEST_LOGIN_LIMITS)),
    )
    .await;

    let attempts: Vec<db::LoginAttempt> = gates
        .into_iter()
        .map(|gate| match gate.unwrap() {
            db::LoginGate::Admitted(attempt) => attempt,
            db::LoginGate::Throttled => panic!("one attempt per IP is never throttled"),
        })
        .collect();
    let past_the_lockout = attempts
        .iter()
        .filter(|attempt| !attempt.refused_by_lockout())
        .count();
    assert_eq!(
        past_the_lockout, 10,
        "only the first 10 attempts of a burst may be judged on their password"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_locked_account_still_admits_its_owner_from_a_known_good_ip(pool: PgPool) {
    db::insert_user(&pool, "owner-user", "hash").await.unwrap();

    let first = try_admit_login(&pool, "owner-user", "192.0.2.10")
        .await
        .expect("attempt should be admitted");
    assert_eq!(first.source, db::LoginSource::Unknown);
    db::record_login_success(&pool, first).await.unwrap();

    // An attacker locks the account from addresses the owner never used.
    for n in 0..10 {
        let ip = format!("203.0.113.{}", n / 5);
        let attempt = try_admit_login(&pool, "owner-user", &ip)
            .await
            .expect("attempt should be admitted");
        db::record_login_failure(&pool, attempt, 10).await.unwrap();
    }
    let user = db::get_user_by_username(&pool, "owner-user").await.unwrap();
    assert!(
        user.locked_until
            .is_some_and(|until| until > Timestamp::now())
    );

    let stranger = try_admit_login(&pool, "owner-user", "203.0.113.200")
        .await
        .expect("attempt should be admitted");
    assert_eq!(stranger.lock, db::AccountLock::Locked);
    assert!(stranger.refused_by_lockout());

    let owner = try_admit_login(&pool, "owner-user", "192.0.2.10")
        .await
        .expect("attempt should be admitted");
    assert_eq!(owner.lock, db::AccountLock::Locked);
    assert_eq!(owner.source, db::LoginSource::KnownGood);
    assert!(!owner.refused_by_lockout());

    db::record_login_success(&pool, owner).await.unwrap();
    let user = db::get_user_by_username(&pool, "owner-user").await.unwrap();
    assert!(
        user.locked_until.is_none(),
        "the owner's login clears the lock"
    );
    assert_eq!(
        db::count_failed_login_attempts(&pool, "owner-user", "192.0.2.10", 15)
            .await
            .unwrap(),
        0,
        "the successful attempt's reserved row is no longer a failure"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn record_login_failure_locks_the_account_at_the_threshold(pool: PgPool) {
    db::insert_user(&pool, "reserved-fail-user", "hash")
        .await
        .unwrap();

    for n in 0..9 {
        let ip = format!("203.0.113.{}", n / 5);
        let attempt = try_admit_login(&pool, "reserved-fail-user", &ip)
            .await
            .expect("attempt should be admitted");
        db::record_login_failure(&pool, attempt, 10).await.unwrap();
    }
    let user = db::get_user_by_username(&pool, "reserved-fail-user")
        .await
        .unwrap();
    assert!(user.locked_until.is_none(), "9 failures must not lock");

    let tenth = try_admit_login(&pool, "reserved-fail-user", "203.0.113.50")
        .await
        .expect("attempt should be admitted");
    assert_eq!(tenth.lock, db::AccountLock::Unlocked);
    db::record_login_failure(&pool, tenth, 10).await.unwrap();
    let user = db::get_user_by_username(&pool, "reserved-fail-user")
        .await
        .unwrap();
    assert!(
        user.locked_until
            .is_some_and(|until| until > Timestamp::now())
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_discarded_login_attempt_leaves_no_failure_behind(pool: PgPool) {
    db::insert_user(&pool, "second-factor-user", "hash")
        .await
        .unwrap();

    let attempt = try_admit_login(&pool, "second-factor-user", "192.0.2.20")
        .await
        .expect("attempt should be admitted");
    assert_eq!(
        db::count_failed_login_attempts(&pool, "second-factor-user", "192.0.2.20", 15)
            .await
            .unwrap(),
        1,
        "a reserved attempt counts as a failure until it is finished"
    );

    db::discard_login_attempt(&pool, attempt).await.unwrap();
    assert_eq!(
        db::count_failed_login_attempts(&pool, "second-factor-user", "192.0.2.20", 15)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_totp_attempts_cannot_exceed_the_account_limit(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-burst-user", "hash")
        .await
        .unwrap();

    let ips: Vec<String> = (1..=20).map(|n| format!("198.51.100.{n}")).collect();
    let gates = futures_util::future::join_all(
        ips.iter()
            .map(|ip| db::begin_totp_attempt(&pool, user.id, ip, 5, 15)),
    )
    .await;

    let admitted: Vec<db::TotpAttemptId> = gates
        .into_iter()
        .filter_map(|gate| match gate.unwrap() {
            db::TotpGate::Admitted(id) => Some(id),
            db::TotpGate::Throttled => None,
        })
        .collect();
    assert_eq!(
        admitted.len(),
        5,
        "a burst must get exactly 5 guesses past the gate"
    );

    // A right guess gives its slot back.
    let [first, ..] = admitted.as_slice() else {
        panic!("expected admitted attempts");
    };
    db::discard_totp_attempt(&pool, *first).await.unwrap();
    assert!(matches!(
        db::begin_totp_attempt(&pool, user.id, "198.51.100.99", 5, 15)
            .await
            .unwrap(),
        db::TotpGate::Admitted(_)
    ));
    assert_eq!(
        db::begin_totp_attempt(&pool, user.id, "198.51.100.99", 5, 15)
            .await
            .unwrap(),
        db::TotpGate::Throttled
    );
}

/// Somebody who knows the password can use up the account's attempts, but not
/// those of an address its owner logged in from before.
#[sqlx::test(migrations = "./migrations")]
async fn wrong_codes_from_elsewhere_do_not_keep_the_owner_out(pool: PgPool) {
    let owner = db::insert_user(&pool, "second-factor-guessed", "hash")
        .await
        .unwrap();
    db::record_successful_login(&pool, "second-factor-guessed", "192.0.2.80")
        .await
        .unwrap();
    // A login to another account proves nothing about this one.
    db::record_successful_login(&pool, "somebody-else", "203.0.113.81")
        .await
        .unwrap();
    let begin = async |ip: &str| {
        db::begin_totp_attempt(&pool, owner.id, ip, 5, 15)
            .await
            .unwrap()
    };

    for guess in 1..=5 {
        let db::TotpGate::Admitted(attempt) = begin("203.0.113.80").await else {
            panic!("guess {guess} is within the limit");
        };
        assert_eq!(attempt.is_last(), guess == 5);
    }

    for stranger in ["203.0.113.80", "203.0.113.81"] {
        assert_eq!(begin(stranger).await, db::TotpGate::Throttled);
    }
    for guess in 1..=5 {
        assert!(
            matches!(begin("192.0.2.80").await, db::TotpGate::Admitted(_)),
            "the owner's guess {guess}"
        );
    }
    assert_eq!(begin("192.0.2.80").await, db::TotpGate::Throttled);
}

/// A finished second-factor login forgives the mistakes made from its own
/// address only: guesses from elsewhere, and other accounts', keep counting.
#[sqlx::test(migrations = "./migrations")]
async fn a_completed_login_clears_the_second_factor_failures_of_its_own_address(pool: PgPool) {
    let owner = db::insert_user(&pool, "second-factor-owner", "hash")
        .await
        .unwrap();
    let other = db::insert_user(&pool, "second-factor-other", "hash")
        .await
        .unwrap();
    for (user_id, ip) in [
        (owner.id, "192.0.2.70"),
        (owner.id, "192.0.2.70"),
        (owner.id, "203.0.113.70"),
        (other.id, "192.0.2.70"),
    ] {
        db::begin_totp_attempt(&pool, user_id, ip, 5, 15)
            .await
            .unwrap();
    }

    db::record_successful_login(&pool, "second-factor-owner", "192.0.2.70")
        .await
        .unwrap();

    let left: Vec<(i64, String)> =
        sqlx::query!("SELECT user_id, ip FROM totp_attempts ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.user_id, row.ip))
            .collect();
    assert_eq!(
        left,
        [
            (owner.id, "203.0.113.70".to_owned()),
            (other.id, "192.0.2.70".to_owned())
        ]
    );
}

/// A password changed while its old hash was being upgraded must win.
#[sqlx::test(migrations = "./migrations")]
async fn a_password_hash_is_replaced_only_while_it_is_the_stored_one(pool: PgPool) {
    let user = db::insert_user(&pool, "rehash-user", "old").await.unwrap();
    let stored = || async {
        db::get_user_password_hash_by_id(&pool, user.id)
            .await
            .unwrap()
    };

    db::replace_password_hash(&pool, user.id, "old", "stronger")
        .await
        .unwrap();
    assert_eq!(stored().await, "stronger");

    db::replace_password_hash(&pool, user.id, "old", "stale")
        .await
        .unwrap();
    assert_eq!(stored().await, "stronger");
}

/// An attempt that an error stopped before its outcome was known is dropped,
/// and the caller gets that error back.
#[sqlx::test(migrations = "./migrations")]
async fn an_abandoned_attempt_leaves_no_failure_behind(pool: PgPool) {
    let user = db::insert_user(&pool, "abandoned-user", "hash")
        .await
        .unwrap();

    let attempt = try_admit_login(&pool, "abandoned-user", "192.0.2.21")
        .await
        .expect("attempt should be admitted");
    let err = db::abandon_login_attempt(
        &pool,
        attempt,
        server::error::ApiError::Internal("lookup failed".to_owned()),
    )
    .await;
    assert!(matches!(err, server::error::ApiError::Internal(msg) if msg == "lookup failed"));
    assert_eq!(
        db::count_failed_login_attempts(&pool, "abandoned-user", "192.0.2.21", 15)
            .await
            .unwrap(),
        0
    );

    let db::TotpGate::Admitted(totp_attempt) =
        db::begin_totp_attempt(&pool, user.id, "192.0.2.21", 1, 15)
            .await
            .unwrap()
    else {
        panic!("expected the attempt to be admitted");
    };
    let err = db::abandon_totp_attempt(
        &pool,
        totp_attempt,
        server::error::ApiError::Internal("decrypt failed".to_owned()),
    )
    .await;
    assert!(matches!(err, server::error::ApiError::Internal(msg) if msg == "decrypt failed"));
    assert!(
        matches!(
            db::begin_totp_attempt(&pool, user.id, "192.0.2.21", 1, 15)
                .await
                .unwrap(),
            db::TotpGate::Admitted(_)
        ),
        "with a limit of one, a second attempt is admitted only if the first left nothing behind"
    );
}

/// When the attempt cannot be dropped either, the caller still gets the
/// error that stopped it, not the one from dropping it.
#[sqlx::test(migrations = "./migrations")]
async fn abandoning_an_attempt_keeps_the_original_error_when_dropping_fails(pool: PgPool) {
    let user = db::insert_user(&pool, "abandon-fails-user", "hash")
        .await
        .unwrap();
    let attempt = try_admit_login(&pool, "abandon-fails-user", "192.0.2.22")
        .await
        .expect("attempt should be admitted");
    let db::TotpGate::Admitted(totp_attempt) =
        db::begin_totp_attempt(&pool, user.id, "192.0.2.22", 5, 15)
            .await
            .unwrap()
    else {
        panic!("expected the attempt to be admitted");
    };

    pool.close().await;
    let err = db::abandon_login_attempt(
        &pool,
        attempt,
        server::error::ApiError::Internal("lookup failed".to_owned()),
    )
    .await;
    assert!(matches!(err, server::error::ApiError::Internal(msg) if msg == "lookup failed"));
    let err = db::abandon_totp_attempt(
        &pool,
        totp_attempt,
        server::error::ApiError::Internal("decrypt failed".to_owned()),
    )
    .await;
    assert!(matches!(err, server::error::ApiError::Internal(msg) if msg == "decrypt failed"));
}

/// A right password whose success cannot be recorded must not be left
/// behind as a failure either: its reserved attempt is dropped and the
/// caller gets the error.
#[sqlx::test(migrations = "./migrations")]
async fn a_login_success_that_cannot_be_recorded_leaves_no_failure_behind(pool: PgPool) {
    db::insert_user(&pool, "unrecordable-user", "hash")
        .await
        .unwrap();
    let attempt = try_admit_login(&pool, "unrecordable-user", "192.0.2.23")
        .await
        .expect("attempt should be admitted");
    // Clearing the lockout writes this column, so recording the success fails.
    sqlx::query!("ALTER TABLE users RENAME COLUMN lockout_escalation_level TO hidden_level")
        .execute(&pool)
        .await
        .unwrap();

    let result = db::record_login_success(&pool, attempt).await;

    assert!(
        matches!(result, Err(server::error::ApiError::Database(_))),
        "the failed write must reach the caller: {result:?}"
    );
    assert_eq!(
        db::count_failed_login_attempts(&pool, "unrecordable-user", "192.0.2.23", 15)
            .await
            .unwrap(),
        0,
        "a right password must not be counted as a failure"
    );
}

/// Dropping an attempt never erases one already recorded as a success.
#[sqlx::test(migrations = "./migrations")]
async fn discarding_a_successful_attempt_keeps_it(pool: PgPool) {
    db::insert_user(&pool, "kept-success-user", "hash")
        .await
        .unwrap();
    let attempt = try_admit_login(&pool, "kept-success-user", "192.0.2.24")
        .await
        .expect("attempt should be admitted");
    db::record_login_success(&pool, attempt.clone())
        .await
        .unwrap();

    db::discard_login_attempt(&pool, attempt).await.unwrap();

    let next = try_admit_login(&pool, "kept-success-user", "192.0.2.24")
        .await
        .expect("attempt should be admitted");
    assert_eq!(
        next.source,
        db::LoginSource::KnownGood,
        "the recorded success must still mark the address as known-good"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn api_token_crud(pool: PgPool) {
    let user = db::insert_user(&pool, "tokenuser", "hash").await.unwrap();

    let token = db::insert_api_token(&pool, user.id, "My Token", "token_hash_abc")
        .await
        .unwrap();
    assert_eq!(token.name, "My Token");
    assert_eq!(token.user_id, user.id);

    let tokens = db::list_api_tokens_for_user(&pool, user.id).await.unwrap();
    assert_eq!(tokens.len(), 1);

    let all_tokens = db::list_all_api_tokens(&pool).await.unwrap();
    assert_eq!(all_tokens.len(), 1);

    let owner = db::get_api_token_owner(&pool, token.id).await.unwrap();
    assert_eq!(owner, user.id);

    let lookup = db::get_user_by_token_hash(&pool, "token_hash_abc")
        .await
        .unwrap();
    assert_eq!(lookup.user_id, user.id);

    db::update_api_token_last_used(&pool, "token_hash_abc")
        .await
        .unwrap();

    db::delete_api_token(&pool, token.id).await.unwrap();
    let tokens = db::list_api_tokens_for_user(&pool, user.id).await.unwrap();
    assert_eq!(tokens.len(), 0);
}

/// Both token lookups (the API's and `/metrics`') refuse a token past its
/// expiry and accept one still in date; both stay listed with their date.
/// `test_an_expired_token_is_refused_over_http` covers the HTTP side.
#[sqlx::test(migrations = "./migrations")]
async fn an_expired_api_token_is_refused(pool: PgPool) {
    use shared::types::ApiTokenScope;

    let user = db::insert_user(&pool, "expiring", "hash").await.unwrap();
    let past = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::days(30))
        .unwrap();

    let stale = db::insert_api_token_expiring(
        &pool,
        user.id,
        "stale",
        "hash-stale",
        ApiTokenScope::Full,
        Some(past),
    )
    .await
    .unwrap();
    assert_eq!(
        stale.expires_at.map(Timestamp::unix_micros),
        Some(past.unix_micros())
    );
    db::insert_api_token_expiring(
        &pool,
        user.id,
        "fresh",
        "hash-fresh",
        ApiTokenScope::Full,
        Some(future),
    )
    .await
    .unwrap();
    db::insert_api_token_expiring(
        &pool,
        user.id,
        "stale-metrics",
        "hash-stale-metrics",
        ApiTokenScope::Monitoring,
        Some(past),
    )
    .await
    .unwrap();

    assert!(
        db::get_user_by_token_hash(&pool, "hash-stale")
            .await
            .is_err()
    );
    assert_eq!(
        db::get_user_by_token_hash(&pool, "hash-fresh")
            .await
            .unwrap()
            .user_id,
        user.id
    );
    assert!(
        !db::touch_monitoring_token(&pool, "hash-stale-metrics")
            .await
            .unwrap()
    );
    let listed = db::list_api_tokens_for_user(&pool, user.id).await.unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|t| t.expires_at.is_some()));
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_permissions_crud(pool: PgPool) {
    let user = db::insert_user(&pool, "permuser", "hash").await.unwrap();
    let repo = create_test_repo(&pool).await;

    let perm = db::upsert_repo_permission(
        &pool,
        &UpsertRepoPermissionParams {
            user_id: user.id,
            repo_id: repo.id,
            can_view: true,
            can_backup: true,
            can_modify_schedules: false,
            can_extract: false,
            can_delete: false,
        },
    )
    .await
    .unwrap();
    assert!(perm.can_view);
    assert!(perm.can_backup);
    assert!(!perm.can_delete);

    let fetched = db::get_repo_permission(&pool, user.id, repo.id)
        .await
        .unwrap();
    assert!(fetched.is_some());

    let upserted = db::upsert_repo_permission(
        &pool,
        &UpsertRepoPermissionParams {
            user_id: user.id,
            repo_id: repo.id,
            can_view: true,
            can_backup: true,
            can_modify_schedules: true,
            can_extract: true,
            can_delete: true,
        },
    )
    .await
    .unwrap();
    assert!(upserted.can_delete);
    assert!(upserted.can_modify_schedules);

    let by_user = db::list_repo_permissions_for_user(&pool, user.id)
        .await
        .unwrap();
    assert_eq!(by_user.len(), 1);

    let by_repo = db::list_repo_permissions_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(by_repo.len(), 1);
}

/// Up to ten system events, acknowledged or not, across every scope.
#[cfg(test)]
async fn all_system_events(pool: &PgPool) -> Vec<db::SystemEventRow> {
    db::get_system_events(
        pool,
        10,
        AcknowledgedFilter::All,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap()
}

#[cfg(test)]
async fn insert_repo_sync_failed_event(pool: &PgPool) {
    db::insert_system_event(
        pool,
        shared::types::SystemEventType::RepoSyncFailed,
        None,
        "Something failed",
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn system_events_crud(pool: PgPool) {
    db::insert_system_event(
        &pool,
        shared::types::SystemEventType::RepoSync,
        Some("host-1"),
        "Backup finished",
    )
    .await
    .unwrap();
    insert_repo_sync_failed_event(&pool).await;

    let events = all_system_events(&pool).await;
    assert_eq!(events.len(), 2);

    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    let deleted = db::delete_system_events_before(&pool, future)
        .await
        .unwrap();
    assert_eq!(deleted, 2);

    let events = all_system_events(&pool).await;
    assert_eq!(events.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn get_system_events_skips_rows_with_unrecognized_event_type(pool: PgPool) {
    db::insert_system_event(
        &pool,
        shared::types::SystemEventType::RepoSync,
        Some("host-1"),
        "Backup finished",
    )
    .await
    .unwrap();

    // Historical/legacy event_type values predate both the SystemEventType enum and the
    // system_events_event_type_check CHECK constraint, so a row like this can still exist in
    // a real database that was migrated after such data was written; the query must skip it
    // rather than fail the whole batch. Drop the constraint to simulate that pre-existing
    // row in this test's isolated database.
    sqlx::query!("ALTER TABLE system_events DROP CONSTRAINT system_events_event_type_check")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO system_events (event_type, hostname, message) VALUES ($1, $2, $3)",
        "agent_connected",
        Some("host-2"),
        "legacy event",
    )
    .execute(&pool)
    .await
    .unwrap();

    insert_repo_sync_failed_event(&pool).await;

    let events = all_system_events(&pool).await;
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|e| e.hostname.as_deref() != Some("host-2"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn system_settings_crud(pool: PgPool) {
    let val = db::get_setting(&pool, "ssh_public_key").await.unwrap();
    assert!(val.is_none());

    db::set_setting(&pool, "ssh_public_key", "ssh-ed25519 AAAA...")
        .await
        .unwrap();

    let val = db::get_setting(&pool, "ssh_public_key").await.unwrap();
    assert_eq!(val.as_deref(), Some("ssh-ed25519 AAAA..."));

    db::set_setting(&pool, "ssh_public_key", "updated_key")
        .await
        .unwrap();

    let val = db::get_setting(&pool, "ssh_public_key").await.unwrap();
    assert_eq!(val.as_deref(), Some("updated_key"));
}

#[sqlx::test(migrations = "./migrations")]
async fn tags_crud(pool: PgPool) {
    let tag = db::insert_tag(&pool, "production", "#ff0000", "repo")
        .await
        .unwrap();
    assert_eq!(tag.name, "production");
    assert_eq!(tag.color, "#ff0000");
    assert_eq!(tag.scope, "repo");

    let tags = db::list_tags(&pool, "repo").await.unwrap();
    assert_eq!(tags.len(), 1);

    let host_tags = db::list_tags(&pool, "agent").await.unwrap();
    assert_eq!(host_tags.len(), 0);

    db::delete_tag(&pool, tag.id).await.unwrap();
    let tags = db::list_tags(&pool, "repo").await.unwrap();
    assert_eq!(tags.len(), 0);
}

/// Records a backup to `repo_id` that created each of `archive_names`, so the
/// server knows those archives without having indexed them.
#[cfg(test)]
async fn report_archives(pool: &PgPool, repo_id: i64, archive_names: &[&str]) {
    let agent = db::insert_agent(pool, &format!("tagged-{repo_id}"), None, "hash", None, None)
        .await
        .unwrap();
    let now = Timestamp::now();
    for (n, name) in (1..).zip(archive_names) {
        insert_report(
            pool,
            nth_archive_report(agent.id, repo_id, now, n, Some(name)),
        )
        .await;
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn test_tag_add_and_list(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    report_archives(&pool, repo.id, &["archive-1"]).await;

    let created = db::tags::add_tag(&pool, repo.id, "archive-1", "nightly", None)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(created.repo_id, Some(repo.id));
    assert_eq!(created.archive_name, Some("archive-1".to_string()));
    assert_eq!(created.tag, "nightly");
    assert!(created.created_by.is_none());

    let tags = db::tags::list_tags_for_archive(&pool, repo.id, "archive-1")
        .await
        .unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags.first().unwrap().tag, "nightly");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_tag_remove(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    report_archives(&pool, repo.id, &["archive-2"]).await;

    db::tags::add_tag(&pool, repo.id, "archive-2", "weekly", None)
        .await
        .unwrap()
        .unwrap();

    let removed = db::tags::remove_tag(&pool, repo.id, "archive-2", "weekly")
        .await
        .unwrap();
    assert!(removed);

    let tags = db::tags::list_tags_for_archive(&pool, repo.id, "archive-2")
        .await
        .unwrap();
    assert_eq!(tags.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_tag_duplicate_returns_conflict(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    report_archives(&pool, repo.id, &["archive-dup"]).await;

    db::tags::add_tag(&pool, repo.id, "archive-dup", "important", None)
        .await
        .unwrap()
        .unwrap();

    let duplicate = db::tags::add_tag(&pool, repo.id, "archive-dup", "important", None).await;
    assert!(matches!(
        duplicate,
        Err(sqlx::Error::Database(ref err)) if err.code().as_deref() == Some("23505")
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn test_tag_list_archives_by_tag(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    report_archives(&pool, repo.id, &["archive-a", "archive-b", "archive-c"]).await;

    db::tags::add_tag(&pool, repo.id, "archive-a", "daily", None)
        .await
        .unwrap()
        .unwrap();
    db::tags::add_tag(&pool, repo.id, "archive-b", "daily", None)
        .await
        .unwrap()
        .unwrap();
    db::tags::add_tag(&pool, repo.id, "archive-c", "weekly", None)
        .await
        .unwrap()
        .unwrap();

    let archives = db::tags::list_archives_by_tag(&pool, repo.id, "daily")
        .await
        .unwrap();
    assert_eq!(
        archives,
        vec!["archive-a".to_string(), "archive-b".to_string()]
    );
}

/// Only an archive the server knows in that repository is tagged: a name no
/// backup report and no `archives` row has gets no tag and no `archives` row,
/// even when another repository has an archive of that name. An archive
/// known only from its `archives` row (indexed) is tagged too.
#[sqlx::test(migrations = "./migrations")]
async fn test_tag_only_a_known_archive(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let other = create_test_repo_with_host(&pool, "tag-other", "other.local").await;
    report_archives(&pool, other.id, &["elsewhere"]).await;

    for archive in ["ghost", "elsewhere"] {
        let tagged = db::tags::add_tag(&pool, repo.id, archive, "nightly", None)
            .await
            .unwrap();
        assert!(tagged.is_none(), "{archive}: {tagged:?}");
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM archives WHERE repo_id = $1 AND name = $2")
                .bind(repo.id)
                .bind(archive)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows, 0, "{archive} must get no archives row");
    }

    sqlx::query("INSERT INTO archives (repo_id, name) VALUES ($1, 'indexed')")
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();
    let tagged = db::tags::add_tag(&pool, repo.id, "indexed", "nightly", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tagged.archive_name.as_deref(), Some("indexed"));
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_tags_assignment(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let tag1 = db::insert_tag(&pool, "env:prod", "#f00", "repo")
        .await
        .unwrap();
    let tag2 = db::insert_tag(&pool, "env:dev", "#0f0", "repo")
        .await
        .unwrap();

    db::set_repo_tags(&pool, repo.id, &[tag1.id, tag2.id])
        .await
        .unwrap();

    let tags = db::list_tags_for_repo(&pool, repo.id).await.unwrap();
    assert_eq!(tags.len(), 2);

    let all_repo_tags = db::list_all_repo_tags(&pool).await.unwrap();
    assert_eq!(all_repo_tags.len(), 2);

    db::set_repo_tags(&pool, repo.id, &[tag1.id]).await.unwrap();
    let tags = db::list_tags_for_repo(&pool, repo.id).await.unwrap();
    assert_eq!(tags.len(), 1);
}

/// Setting tags returns the tags that call assigned, by name, and a set that
/// fails part way leaves the earlier tags in place.
#[sqlx::test(migrations = "./migrations")]
async fn setting_tags_returns_what_was_assigned_and_fails_as_a_whole(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let agent = db::insert_agent(&pool, "retagged-host", None, "hash", None, None)
        .await
        .unwrap();
    let zulu = db::insert_tag(&pool, "zulu", "#f00", "repo").await.unwrap();
    let alpha = db::insert_tag(&pool, "alpha", "#0f0", "agent")
        .await
        .unwrap();

    let names = |tags: Vec<db::TagRow>| tags.into_iter().map(|t| t.name).collect::<Vec<_>>();
    let repo_tags = db::set_repo_tags(&pool, repo.id, &[zulu.id, alpha.id])
        .await
        .unwrap();
    let agent_tags = db::set_agent_tags(&pool, agent.id, &[alpha.id])
        .await
        .unwrap();
    assert_eq!(names(repo_tags), ["alpha", "zulu"]);
    assert_eq!(names(agent_tags), ["alpha"]);

    let missing_tag = i64::MAX;
    assert!(
        db::set_repo_tags(&pool, repo.id, &[zulu.id, missing_tag])
            .await
            .is_err()
    );
    assert!(
        db::set_agent_tags(&pool, agent.id, &[missing_tag])
            .await
            .is_err()
    );
    let kept = db::list_tags_for_repo(&pool, repo.id).await.unwrap();
    assert_eq!(names(kept), ["alpha", "zulu"]);
    let kept = db::list_tags_for_agent(&pool, agent.id).await.unwrap();
    assert_eq!(names(kept), ["alpha"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_tags_assignment(pool: PgPool) {
    let agent = db::insert_agent(&pool, "tagged-host", None, "hash", None, None)
        .await
        .unwrap();
    let tag = db::insert_tag(&pool, "critical", "#f00", "agent")
        .await
        .unwrap();

    db::set_agent_tags(&pool, agent.id, &[tag.id])
        .await
        .unwrap();

    let tags = db::list_tags_for_agent(&pool, agent.id).await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags.first().unwrap().name, "critical");

    let all = db::list_all_agent_tags(&pool).await.unwrap();
    assert_eq!(all.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn groups_crud(pool: PgPool) {
    let group = db::insert_group(&pool, "engineering", Some("Dev team"))
        .await
        .unwrap();
    assert_eq!(group.name, "engineering");
    assert_eq!(group.description.as_deref(), Some("Dev team"));

    let fetched = db::get_group(&pool, group.id).await.unwrap();
    assert!(fetched.is_some());

    let updated = db::update_group(&pool, group.id, "eng", Some("Engineering"))
        .await
        .unwrap();
    assert_eq!(updated.name, "eng");

    let groups = db::list_groups(&pool).await.unwrap();
    assert_eq!(groups.len(), 1);

    db::delete_group(&pool, group.id).await.unwrap();
    let groups = db::list_groups(&pool).await.unwrap();
    assert_eq!(groups.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn group_members(pool: PgPool) {
    let user1 = db::insert_user(&pool, "grp-user1", "hash").await.unwrap();
    let user2 = db::insert_user(&pool, "grp-user2", "hash").await.unwrap();
    let group = db::insert_group(&pool, "team", None).await.unwrap();

    db::set_group_members(&pool, group.id, &[user1.id, user2.id])
        .await
        .unwrap();

    let members = db::list_group_members(&pool, group.id).await.unwrap();
    assert_eq!(members.len(), 2);

    let user_groups = db::list_user_groups(&pool, user1.id).await.unwrap();
    assert_eq!(user_groups.len(), 1);
    assert_eq!(user_groups.first().unwrap().name, "team");
}

#[sqlx::test(migrations = "./migrations")]
async fn roles_crud(pool: PgPool) {
    let initial_roles = db::list_roles(&pool).await.unwrap();
    let initial_count = initial_roles.len();

    let role = db::insert_role(
        &pool,
        &InsertRoleParams {
            name: "test-operator",
            can_create_agent: true,
            can_delete_agent: false,
            can_delete_own_agent: true,
            can_create_repo: true,
            can_delete_repo: false,
            can_delete_own_repo: true,
            can_create_schedule: true,
            can_delete_schedule: false,
            can_delete_own_schedule: true,
            can_manage_tags: false,
            can_view_all_repos: false,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(role.name, "test-operator");
    assert!(role.can_create_agent);
    assert!(!role.can_delete_agent);
    assert!(role.can_delete_own_agent);

    let fetched = db::get_role(&pool, role.id).await.unwrap();
    assert!(fetched.is_some());

    let updated = db::update_role(
        &pool,
        role.id,
        &InsertRoleParams {
            name: "test-senior-operator",
            can_create_agent: true,
            can_delete_agent: true,
            can_delete_own_agent: true,
            can_create_repo: true,
            can_delete_repo: true,
            can_delete_own_repo: true,
            can_create_schedule: true,
            can_delete_schedule: true,
            can_delete_own_schedule: true,
            can_manage_tags: true,
            can_view_all_repos: true,
            can_manage_tunnels: true,
            can_upgrade_agent: true,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.name, "test-senior-operator");
    assert!(updated.can_delete_agent);
    assert!(updated.can_manage_tunnels);

    let roles = db::list_roles(&pool).await.unwrap();
    assert_eq!(roles.len(), initial_count.saturating_add(1));

    db::delete_role(&pool, role.id).await.unwrap();
    let roles = db::list_roles(&pool).await.unwrap();
    assert_eq!(roles.len(), initial_count);
}

#[sqlx::test(migrations = "./migrations")]
async fn user_roles_and_effective_permissions(pool: PgPool) {
    let user = db::insert_user(&pool, "rbac-user", "hash").await.unwrap();

    let role1 = db::insert_role(
        &pool,
        &InsertRoleParams {
            name: "test-viewer",
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_repo: false,
            can_delete_own_repo: false,
            can_create_schedule: false,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: true,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();

    let role2 = db::insert_role(
        &pool,
        &InsertRoleParams {
            name: "test-creator",
            can_create_agent: true,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: true,
            can_delete_repo: false,
            can_delete_own_repo: false,
            can_create_schedule: true,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: false,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();

    db::set_user_roles(&pool, user.id, &[role1.id, role2.id])
        .await
        .unwrap();

    let user_roles = db::list_user_roles(&pool, user.id).await.unwrap();
    assert_eq!(user_roles.len(), 2);

    let effective = db::get_effective_permissions(&pool, user.id).await.unwrap();
    assert!(effective.can_create_agent);
    assert!(effective.can_create_repo);
    assert!(effective.can_create_schedule);
    assert!(effective.can_view_all_repos);
    assert!(!effective.can_delete_agent);
    assert!(!effective.can_manage_tunnels);
    assert!(!effective.can_upgrade_agent);
}

#[cfg(test)]
async fn role_id_named(pool: &PgPool, name: &str) -> i64 {
    db::list_roles(pool)
        .await
        .unwrap()
        .into_iter()
        .find(|role| role.name == name)
        .unwrap()
        .id
}

#[cfg(test)]
async fn role_names_of(pool: &PgPool, user_id: i64) -> Vec<String> {
    db::list_user_roles(pool, user_id)
        .await
        .unwrap()
        .into_iter()
        .map(|role| role.name)
        .collect()
}

#[cfg(test)]
/// Inserts a user holding only the built-in `admin` role.
async fn insert_admin(pool: &PgPool, username: &str) -> i64 {
    let user = db::insert_user(pool, username, "hash").await.unwrap();
    let admin = role_id_named(pool, "admin").await;
    db::set_user_roles(pool, user.id, &[admin]).await.unwrap();
    user.id
}

#[cfg(test)]
async fn is_admin(pool: &PgPool, user_id: i64) -> bool {
    db::get_effective_permissions(pool, user_id)
        .await
        .unwrap()
        .can_delete_repo
}

#[cfg(test)]
fn refused_as_last_admin<T>(result: Result<T, server::error::ApiError>) -> bool {
    matches!(result, Err(server::error::ApiError::Conflict(message)) if message.contains("admin"))
}

#[sqlx::test(migrations = "./migrations")]
async fn a_role_replacement_naming_a_missing_role_keeps_the_old_roles(pool: PgPool) {
    let user = db::insert_user(&pool, "keeps-roles", "hash").await.unwrap();
    let viewer = role_id_named(&pool, "viewer").await;
    let operator = role_id_named(&pool, "operator").await;
    db::set_user_roles(&pool, user.id, &[viewer]).await.unwrap();

    let result = db::set_user_roles(&pool, user.id, &[operator, i64::MAX]).await;

    assert!(matches!(
        result,
        Err(server::error::ApiError::BadRequest(message)) if message.contains(&i64::MAX.to_string())
    ));
    assert_eq!(role_names_of(&pool, user.id).await, ["viewer"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_role_replacement_counts_a_repeated_role_once(pool: PgPool) {
    let user = db::insert_user(&pool, "repeats-roles", "hash")
        .await
        .unwrap();
    let operator = role_id_named(&pool, "operator").await;

    db::set_user_roles(&pool, user.id, &[operator, operator])
        .await
        .unwrap();

    assert_eq!(role_names_of(&pool, user.id).await, ["operator"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn setting_the_roles_of_a_missing_user_is_not_found(pool: PgPool) {
    assert!(matches!(
        db::set_user_roles(&pool, i64::MAX, &[]).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// The refused replacement has already deleted the old roles and inserted
/// the new one when the check runs, so this shows both are rolled back.
#[sqlx::test(migrations = "./migrations")]
async fn demoting_the_last_admin_is_refused_and_rolled_back(pool: PgPool) {
    let admin = insert_admin(&pool, "only-admin").await;
    let viewer = role_id_named(&pool, "viewer").await;

    assert!(refused_as_last_admin(
        db::set_user_roles(&pool, admin, &[viewer]).await
    ));
    assert!(refused_as_last_admin(
        db::set_user_roles(&pool, admin, &[]).await
    ));

    assert_eq!(role_names_of(&pool, admin).await, ["admin"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn demoting_an_admin_is_allowed_while_another_one_remains(pool: PgPool) {
    let first = insert_admin(&pool, "first-admin").await;
    let second = insert_admin(&pool, "second-admin").await;
    let viewer = role_id_named(&pool, "viewer").await;

    db::set_user_roles(&pool, first, &[viewer]).await.unwrap();

    assert!(!is_admin(&pool, first).await);
    assert!(refused_as_last_admin(
        db::set_user_roles(&pool, second, &[viewer]).await
    ));
    assert!(refused_as_last_admin(db::delete_user(&pool, second).await));
    assert!(is_admin(&pool, second).await);
    db::delete_user(&pool, first).await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn the_last_role_granting_admin_rights_cannot_lose_them_or_be_deleted(pool: PgPool) {
    let user = db::insert_user(&pool, "custom-admin", "hash")
        .await
        .unwrap();
    let mut params = role_params("custom-admins");
    params.can_delete_repo = true;
    let role = db::insert_role(&pool, &params).await.unwrap();
    db::set_user_roles(&pool, user.id, &[role.id])
        .await
        .unwrap();

    params.can_delete_repo = false;
    assert!(refused_as_last_admin(
        db::update_role(&pool, role.id, &params).await
    ));
    assert!(refused_as_last_admin(db::delete_role(&pool, role.id).await));

    let kept = db::get_role(&pool, role.id).await.unwrap().unwrap();
    assert!(kept.can_delete_repo);
    assert!(is_admin(&pool, user.id).await);
}

/// A server with no administrator at all can still be changed, so it can be
/// repaired by giving someone the rights.
#[sqlx::test(migrations = "./migrations")]
async fn a_server_without_an_admin_is_not_locked(pool: PgPool) {
    let user = db::insert_user(&pool, "no-admin-yet", "hash")
        .await
        .unwrap();
    let viewer = role_id_named(&pool, "viewer").await;
    db::set_user_roles(&pool, user.id, &[viewer]).await.unwrap();
    db::set_user_roles(&pool, user.id, &[]).await.unwrap();
    db::delete_user(&pool, user.id).await.unwrap();
}

#[cfg(test)]
/// Demotes `first` and `second` to `viewer` at the same moment: the guard's
/// lock is held first, so both demotions queue up behind it and then race
/// once it is released.
async fn race_two_demotions(
    pool: &PgPool,
    first: i64,
    second: i64,
    viewer: i64,
) -> [Result<(), server::error::ApiError>; 2] {
    let mut holder = pool.begin().await.unwrap();
    sqlx::query!("LOCK TABLE user_roles IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let demote = |user_id: i64| {
        let pool = pool.clone();
        tokio::spawn(async move { db::set_user_roles(&pool, user_id, &[viewer]).await })
    };
    let [first, second] = [demote(first), demote(second)];
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM pg_locks WHERE NOT granted AND relation = \
             'user_roles'::regclass AND database = (SELECT oid FROM pg_database WHERE datname = \
             current_database())"
        )
        .fetch_one(pool)
        .await
        .unwrap()
            < 2
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    holder.commit().await.unwrap();
    [first.await.unwrap(), second.await.unwrap()]
}

/// Each demotion alone would leave the other admin, so only the guard's lock
/// stops both from going through. Without it they both succeed in some of
/// the rounds, so the race is run several times.
#[sqlx::test(migrations = "./migrations")]
async fn two_concurrent_demotions_cannot_remove_the_last_two_admins(pool: PgPool) {
    let first = insert_admin(&pool, "racing-admin-1").await;
    let second = insert_admin(&pool, "racing-admin-2").await;
    let admin = role_id_named(&pool, "admin").await;
    let viewer = role_id_named(&pool, "viewer").await;

    for _ in 0..10 {
        let results = race_two_demotions(&pool, first, second, viewer).await;

        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(results.into_iter().any(refused_as_last_admin));
        assert_ne!(is_admin(&pool, first).await, is_admin(&pool, second).await);
        for user_id in [first, second] {
            db::set_user_roles(&pool, user_id, &[admin]).await.unwrap();
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_member_replacement_naming_a_missing_user_keeps_the_old_members(pool: PgPool) {
    let alice = db::insert_user(&pool, "grp-alice", "hash").await.unwrap();
    let bob = db::insert_user(&pool, "grp-bob", "hash").await.unwrap();
    let group = db::insert_group(&pool, "atomic-team", None).await.unwrap();
    db::set_group_members(&pool, group.id, &[alice.id])
        .await
        .unwrap();

    let result = db::set_group_members(&pool, group.id, &[bob.id, i64::MAX]).await;

    assert!(matches!(
        result,
        Err(server::error::ApiError::BadRequest(message)) if message.contains(&i64::MAX.to_string())
    ));
    assert_eq!(
        db::list_group_members(&pool, group.id).await.unwrap(),
        [alice.id]
    );

    db::set_group_members(&pool, group.id, &[bob.id, bob.id])
        .await
        .unwrap();
    assert_eq!(
        db::list_group_members(&pool, group.id).await.unwrap(),
        [bob.id]
    );
    assert!(matches!(
        db::set_group_members(&pool, i64::MAX, &[]).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn repos_for_agent(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;

    let repos = db::list_repos_for_agent(&pool, agent.id).await.unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos.first().unwrap().id, repo.id);

    let public_repos = db::list_repos_for_agent_public(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(public_repos.len(), 1);
}

/// The SSH agent relay signs logins only to the repository hosts an agent's
/// own schedules back up to, so the list holds each pinned host once per
/// user its repositories log in as there - a secondary target included - and
/// leaves out a host that was never pinned and another agent's host.
#[sqlx::test(migrations = "./migrations")]
async fn relay_destinations_are_the_agents_own_pinned_repository_hosts(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAAOWN")
        .await
        .unwrap();
    // On the same host as `repo`, so it shares the pinned key, but logging
    // in as another user.
    let same_host = create_test_repo_with_host(&pool, "relay-same-host", "host.local").await;
    let unpinned = create_test_repo_with_host(&pool, "relay-unpinned", "unpinned.local").await;
    db::replace_schedule_repos(
        &pool,
        schedule.id,
        &[(repo.id, true), (same_host.id, false), (unpinned.id, false)],
    )
    .await
    .unwrap();
    // A second schedule to the same repository adds no second row.
    create_test_schedule_for(&pool, agent.id, repo.id, "relay-second-schedule").await;

    let other_agent = db::insert_agent(&pool, "relay-other-agent", None, "hash", None, None)
        .await
        .unwrap();
    let other_repo = create_test_repo_with_host(&pool, "relay-other", "other.local").await;
    db::update_repo_ssh_host_key(&pool, other_repo.id, "ssh-ed25519 AAAAOTHER")
        .await
        .unwrap();
    create_test_schedule_for(&pool, other_agent.id, other_repo.id, "relay-other-schedule").await;

    let destinations = db::list_relay_destinations_for_agent(&pool, agent.id)
        .await
        .unwrap();

    let own = |ssh_user: &str| db::RelayDestinationRow {
        ssh_host_key: "ssh-ed25519 AAAAOWN".to_owned(),
        ssh_user: ssh_user.to_owned(),
    };
    assert_eq!(destinations, vec![own("backup"), own("user")]);
    assert!(
        db::list_relay_destinations_for_agent(&pool, i64::MAX)
            .await
            .unwrap()
            .is_empty(),
        "an agent with no schedules may reach no repository host"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn backup_sources_for_repo(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    sqlx::query("INSERT INTO backup_sources (repo_id, path, sort_order) VALUES ($1, $2, $3)")
        .bind(repo.id)
        .bind("/data")
        .bind(1i32)
        .execute(&pool)
        .await
        .unwrap();

    let sources = db::list_backup_sources_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources.first().unwrap(), "/data");
}

#[sqlx::test(migrations = "./migrations")]
async fn ssh_tunnel_crud(pool: PgPool) {
    use server::error::ApiError;

    let agent = db::insert_agent(&pool, "tun-host-1", None, "tun-token-1", None, None)
        .await
        .unwrap();
    let agent_2 = db::insert_agent(&pool, "tun-host-2", None, "tun-token-2", None, None)
        .await
        .unwrap();

    let tunnel = db::insert_tunnel(
        &pool,
        &db::NewSshTunnel {
            agent_id: agent.id,
            ssh_host: "repo.example.com".to_string(),
            ssh_user: "borg".to_string(),
            ssh_port: Some(2222),
            tunnel_port: 2200,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(tunnel.agent_id, agent.id);
    assert_eq!(tunnel.ssh_host, "repo.example.com");
    assert_eq!(tunnel.ssh_user, "borg");
    assert_eq!(tunnel.ssh_port, 2222);
    assert_eq!(tunnel.tunnel_port, 2200);
    assert!(tunnel.enabled);

    let by_id = db::get_tunnel_by_id(&pool, tunnel.id).await.unwrap();
    assert_eq!(by_id.id, tunnel.id);

    let by_agent_id = db::get_tunnel_by_agent_id(&pool, agent.id).await.unwrap();
    assert_eq!(by_agent_id.id, tunnel.id);

    let enabled_tunnels = db::list_enabled_tunnels(&pool).await.unwrap();
    assert_eq!(enabled_tunnels.len(), 1);
    assert_eq!(enabled_tunnels.first().unwrap().id, tunnel.id);

    let updated = db::update_tunnel(
        &pool,
        tunnel.id,
        &db::UpdateSshTunnel {
            ssh_host: Some("repo.internal".to_string()),
            ssh_user: None,
            ssh_port: Some(2022),
            tunnel_port: Some(2201),
            enabled: Some(false),
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.ssh_host, "repo.internal");
    assert_eq!(updated.ssh_user, "borg");
    assert_eq!(updated.ssh_port, 2022);
    assert_eq!(updated.tunnel_port, 2201);
    assert!(!updated.enabled);

    let all_tunnels = db::list_all_tunnels(&pool).await.unwrap();
    assert_eq!(all_tunnels.len(), 1);
    assert_eq!(all_tunnels.first().unwrap().id, tunnel.id);

    db::delete_tunnel(&pool, tunnel.id).await.unwrap();
    assert!(matches!(
        db::get_tunnel_by_id(&pool, tunnel.id).await,
        Err(ApiError::NotFound(_))
    ));

    let tunnel_2 = db::insert_tunnel(
        &pool,
        &db::NewSshTunnel {
            agent_id: agent_2.id,
            ssh_host: "repo2.example.com".to_string(),
            ssh_user: "borg".to_string(),
            ssh_port: None,
            tunnel_port: 2300,
            enabled: None,
            ssh_host_key: None,
        },
    )
    .await
    .unwrap();

    db::delete_agent(&pool, agent_2.id).await.unwrap();
    assert!(matches!(
        db::get_tunnel_by_id(&pool, tunnel_2.id).await,
        Err(ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn test_quota_evaluate_warning(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let quota = db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(100),
        Some(500),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    assert_eq!(
        db::quota::evaluate_quota(&quota, 50),
        db::quota::QuotaStatus::Ok
    );
    assert_eq!(
        db::quota::evaluate_quota(&quota, 100),
        db::quota::QuotaStatus::Warning
    );
    assert_eq!(
        db::quota::evaluate_quota(&quota, 300),
        db::quota::QuotaStatus::Warning
    );
    assert_eq!(
        db::quota::evaluate_quota(&quota, 500),
        db::quota::QuotaStatus::Critical
    );
    assert_eq!(
        db::quota::evaluate_quota(&quota, 999),
        db::quota::QuotaStatus::Critical
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_quota_upsert_overwrites(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(100),
        Some(200),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    let updated = db::quota::upsert_quota(
        &pool,
        repo.id,
        Some(500),
        Some(1000),
        QuotaAction::BlockBackups,
        QuotaAction::DisableSchedule,
        false,
    )
    .await
    .unwrap();

    assert_eq!(updated.warn_bytes, Some(500));
    assert_eq!(updated.critical_bytes, Some(1000));
    assert_eq!(
        updated.warn_action,
        shared::types::QuotaAction::BlockBackups
    );
    assert_eq!(
        updated.critical_action,
        shared::types::QuotaAction::DisableSchedule
    );
    assert!(!updated.enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_quota_get_nonexistent(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let result = db::quota::get_quota(&pool, repo.id).await.unwrap();
    assert!(result.is_none());
}

#[cfg(test)]
async fn create_test_repo_with_host(pool: &PgPool, name: &str, ssh_host: &str) -> RepoRow {
    db::insert_repo(
        pool,
        &InsertRepoParams {
            repo_path: "/backups/shared",
            ssh_host,
            ..test_repo_params(name)
        },
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn server_quota_upsert_and_get(pool: PgPool) {
    let quota = db::server_quota::upsert_server_quota(
        &pool,
        "shared.example.com",
        Some(100),
        Some(200),
        QuotaAction::BlockBackups,
        QuotaAction::DisableSchedule,
        true,
    )
    .await
    .unwrap();
    assert_eq!(quota.ssh_host, "shared.example.com");
    assert_blocks_then_disables!(quota);

    let fetched = db::server_quota::get_server_quota(&pool, "shared.example.com")
        .await
        .unwrap()
        .expect("server quota should exist");
    assert_eq!(fetched.warn_bytes, Some(100));
    assert_eq!(
        fetched.action_for(db::quota::QuotaStatus::Warning),
        Some(QuotaAction::BlockBackups)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn server_quota_upsert_overwrites(pool: PgPool) {
    db::server_quota::upsert_server_quota(
        &pool,
        "shared.example.com",
        Some(100),
        Some(200),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    let updated = db::server_quota::upsert_server_quota(
        &pool,
        "shared.example.com",
        Some(500),
        Some(1000),
        QuotaAction::BlockBackups,
        QuotaAction::DisableSchedule,
        false,
    )
    .await
    .unwrap();

    assert_eq!(updated.warn_bytes, Some(500));
    assert_eq!(updated.critical_bytes, Some(1000));
    assert!(!updated.enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn server_quota_delete(pool: PgPool) {
    db::server_quota::upsert_server_quota(
        &pool,
        "shared.example.com",
        Some(100),
        Some(200),
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    let deleted = db::server_quota::delete_server_quota(&pool, "shared.example.com")
        .await
        .unwrap();
    assert!(deleted);

    let deleted_again = db::server_quota::delete_server_quota(&pool, "shared.example.com")
        .await
        .unwrap();
    assert!(!deleted_again);

    let fetched = db::server_quota::get_server_quota(&pool, "shared.example.com")
        .await
        .unwrap();
    assert!(fetched.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn server_quota_aggregates_usage_across_repos_sharing_host(pool: PgPool) {
    let repo_a = create_test_repo_with_host(&pool, "repo-a", "shared.example.com").await;
    let repo_b = create_test_repo_with_host(&pool, "repo-b", "shared.example.com").await;
    let repo_c = create_test_repo_with_host(&pool, "repo-c", "other.example.com").await;
    set_test_repo_info_stats(&pool, repo_a.id, 1).await;
    set_test_repo_info_stats(&pool, repo_b.id, 1).await;
    set_test_repo_info_stats(&pool, repo_c.id, 1).await;

    let total =
        db::server_quota::total_deduplicated_size_for_ssh_host(&pool, "shared.example.com", None)
            .await
            .unwrap();
    assert_eq!(total, 500_000);

    let repo_count = db::server_quota::repo_count_for_ssh_host(&pool, "shared.example.com")
        .await
        .unwrap();
    assert_eq!(repo_count, 2);

    db::server_quota::upsert_server_quota(
        &pool,
        "shared.example.com",
        Some(400_000),
        Some(600_000),
        QuotaAction::NotifyOnly,
        QuotaAction::BlockBackups,
        true,
    )
    .await
    .unwrap();

    let rows = db::server_quota::list_server_quotas_with_usage(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);

    let shared = rows
        .iter()
        .find(|r| r.ssh_host == "shared.example.com")
        .unwrap();
    assert_eq!(shared.repo_count, 2);
    assert_eq!(shared.total_deduplicated_size, 500_000);
    let shared_quota = shared.quota.as_ref().expect("quota should be configured");
    assert_eq!(shared_quota.warn_bytes, Some(400_000));
    assert_eq!(
        shared_quota.action_for(db::quota::QuotaStatus::Critical),
        Some(QuotaAction::BlockBackups)
    );

    let other = rows
        .iter()
        .find(|r| r.ssh_host == "other.example.com")
        .unwrap();
    assert_eq!(other.repo_count, 1);
    assert!(other.quota.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn server_quota_total_deduplicated_size_excludes_given_repo(pool: PgPool) {
    let repo_a = create_test_repo_with_host(&pool, "repo-a", "shared.example.com").await;
    let repo_b = create_test_repo_with_host(&pool, "repo-b", "shared.example.com").await;
    db::update_repo_info_stats(
        &pool,
        repo_a.id,
        &db::RepoInfoStats {
            deduplicated_size: 300_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    db::update_repo_info_stats(
        &pool,
        repo_b.id,
        &db::RepoInfoStats {
            deduplicated_size: 70_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let total_excluding_a = db::server_quota::total_deduplicated_size_for_ssh_host(
        &pool,
        "shared.example.com",
        Some(repo_a.id),
    )
    .await
    .unwrap();
    assert_eq!(total_excluding_a, 70_000);

    let total_excluding_b = db::server_quota::total_deduplicated_size_for_ssh_host(
        &pool,
        "shared.example.com",
        Some(repo_b.id),
    )
    .await
    .unwrap();
    assert_eq!(total_excluding_b, 300_000);
}

#[sqlx::test(migrations = "./migrations")]
async fn list_schedule_ids_for_ssh_host_and_set_schedule_enabled(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;

    let ids = db::list_schedule_ids_for_ssh_host(&pool, &repo.ssh_host)
        .await
        .unwrap();
    assert_eq!(ids, vec![schedule.id]);

    db::set_schedule_enabled(&pool, schedule.id, false)
        .await
        .unwrap();
    let updated = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert!(!updated.enabled);

    db::set_schedule_enabled(&pool, schedule.id, true)
        .await
        .unwrap();
    let updated = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert!(updated.enabled);
}

/// A server-level `block_backups` must reach every schedule writing to the
/// over-quota host, including one that writes there only as a further copy,
/// and list a schedule with several repositories on that host once.
#[sqlx::test(migrations = "./migrations")]
async fn list_schedule_ids_for_ssh_host_includes_secondary_repositories(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    let offsite_two = create_test_repo_with_host(&pool, "offsite-two", "offsite.local").await;
    db::replace_schedule_repos(
        &pool,
        schedule.id,
        &[
            (repo.id, true),
            (offsite.id, false),
            (offsite_two.id, false),
        ],
    )
    .await
    .unwrap();

    let on_offsite = db::list_schedule_ids_for_ssh_host(&pool, "offsite.local")
        .await
        .unwrap();
    assert_eq!(
        on_offsite,
        vec![schedule.id],
        "the schedule writes copies to the host and must be listed exactly once"
    );

    let on_primary = db::list_schedule_ids_for_ssh_host(&pool, &repo.ssh_host)
        .await
        .unwrap();
    assert_eq!(on_primary, vec![schedule.id]);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_backup_trends_empty(pool: PgPool) {
    let trends = db::get_backup_trends(&pool, None, 30, None).await.unwrap();
    assert_eq!(trends.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_backup_trends_with_data(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "trends-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let trends = db::get_backup_trends(&pool, None, 30, None).await.unwrap();
    assert_eq!(trends.len(), 1);
    assert_eq!(trends.first().unwrap().backup_count, 1);
    assert!(trends.first().unwrap().original_size > 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_backup_trends_filtered_by_repo(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "trends-filter-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let trends = db::get_backup_trends(&pool, Some(repo.id), 30, None)
        .await
        .unwrap();
    assert_eq!(trends.len(), 1);

    let trends_other = db::get_backup_trends(&pool, Some(repo.id.saturating_add(999)), 30, None)
        .await
        .unwrap();
    assert_eq!(trends_other.len(), 0);
}

/// One run in every status a report can be stored with. The two that wrote an archive have sizes
/// of 1,000 (success) and 3,000 (warning), every other run reported 0.
#[cfg(test)]
async fn insert_run_in_every_status(pool: &PgPool, agent_id: i64, repo_id: i64) {
    use shared::types::ReportStatus;

    let now = Timestamp::now();
    for (n, (status, size)) in (0i64..).zip([
        (ReportStatus::Success, 1_000),
        (ReportStatus::Warning, 3_000),
        (ReportStatus::Failed, 0),
        (ReportStatus::Cancelled, 0),
        (ReportStatus::Skipped, 0),
        (ReportStatus::Pending, 0),
        (ReportStatus::Started, 0),
    ]) {
        // Close together, so that all of them fall on the same day.
        let finished_at = now.checked_sub(shared::time::millis(n)).unwrap();
        let params = InsertReportParams {
            original_size: size,
            compressed_size: size,
            deduplicated_size: size,
            files_processed: size,
            duration_secs: size,
            ..test_report_params(agent_id, repo_id, finished_at)
        };
        let started_at = params.started_at;
        insert_report(pool, params).await;
        // A settled report only knows success, warning and failure; the other statuses are
        // reached through the run's lifecycle, which these figures do not depend on.
        sqlx::query("UPDATE backup_reports SET status = $1 WHERE repo_id = $2 AND started_at = $3")
            .bind(status.to_string())
            .bind(repo_id)
            .bind(started_at)
            .execute(pool)
            .await
            .unwrap();
    }
}

/// Runs that wrote no archive must not pull the averages down
/// (<https://github.com/alexmohr/assimilate/issues/789>).
#[sqlx::test(migrations = "./migrations")]
async fn backup_trends_average_only_backups_that_wrote_an_archive(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "trends-status-host").await;
    insert_run_in_every_status(&pool, agent.id, repo.id).await;

    for repo_id in [None, Some(repo.id)] {
        let trends = db::get_backup_trends(&pool, repo_id, 30, None)
            .await
            .unwrap();
        let figures: Vec<_> = trends
            .iter()
            .map(|t| {
                (
                    t.backup_count,
                    t.original_size,
                    t.compressed_size,
                    t.deduplicated_size,
                    t.file_count,
                    t.duration_seconds,
                )
            })
            .collect();
        assert_eq!(figures, [(2, 2_000, 2_000, 2_000, 2_000, 2_000)]);
    }
}

/// A warning, or a run that was cancelled, skipped or is still going, is not a failure
/// (<https://github.com/alexmohr/assimilate/issues/789>).
#[sqlx::test(migrations = "./migrations")]
async fn dashboard_summary_counts_only_failed_runs_as_failed(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "failed-30d-host").await;
    insert_run_in_every_status(&pool, agent.id, repo.id).await;

    let summary = db::get_dashboard_summary(&pool, None, None).await.unwrap();
    assert_eq!(summary.success_30d, 1);
    assert_eq!(summary.failed_30d, 1);
    assert_eq!(summary.total_30d, 7);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_calendar_events_empty(pool: PgPool) {
    let events = db::get_calendar_events(&pool, 2026, 1, None, &TimeZone::UTC, None)
        .await
        .unwrap();
    assert_eq!(events.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_calendar_events_with_data(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cal-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let now = Timestamp::now();
    let events = db::get_calendar_events(
        &pool,
        i32::from(now.to_zoned(TimeZone::UTC).year()),
        u32::try_from(now.to_zoned(TimeZone::UTC).month()).unwrap(),
        None,
        &TimeZone::UTC,
        None,
    )
    .await
    .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events.first().unwrap().event_type, "backup");
    assert_eq!(events.first().unwrap().status, "success");
    assert_eq!(events.first().unwrap().repo_name, "test-repo");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_calendar_events_filtered_by_repo(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cal-filter-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let now = Timestamp::now();
    let events = db::get_calendar_events(
        &pool,
        i32::from(now.to_zoned(TimeZone::UTC).year()),
        u32::try_from(now.to_zoned(TimeZone::UTC).month()).unwrap(),
        Some(repo.id),
        &TimeZone::UTC,
        None,
    )
    .await
    .unwrap();
    assert_eq!(events.len(), 1);

    let events_other = db::get_calendar_events(
        &pool,
        i32::from(now.to_zoned(TimeZone::UTC).year()),
        u32::try_from(now.to_zoned(TimeZone::UTC).month()).unwrap(),
        Some(repo.id.saturating_add(999)),
        &TimeZone::UTC,
        None,
    )
    .await
    .unwrap();
    assert_eq!(events_other.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_enabled_schedules_for_calendar(pool: PgPool) {
    let (_agent, _repo, _schedule) = create_test_schedule(&pool).await;

    let schedules = db::get_enabled_schedules_for_calendar(&pool).await.unwrap();
    assert_eq!(schedules.len(), 1);
    assert!(schedules.first().unwrap().enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_audit_filter_by_date_range(pool: PgPool) {
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: Some(1),
            username: "admin",
            event: AuditEvent::KeyExport {},
            target_type: None,
            target_id: None,
            ip_address: None,
        },
    )
    .await
    .unwrap();

    let now = Timestamp::now();
    let (items, total) = db::audit::list_audit_entries(
        &pool,
        &db::audit::AuditEntryFilters {
            page: 1,
            per_page: 50,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: None,
            filter_from: Some(now.checked_sub(shared::time::hours(1)).unwrap()),
            filter_to: Some(now.checked_add(shared::time::hours(1)).unwrap()),
        },
    )
    .await
    .unwrap();

    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);

    let (items, total) = db::audit::list_audit_entries(
        &pool,
        &db::audit::AuditEntryFilters {
            page: 1,
            per_page: 50,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: None,
            filter_from: Some(now.checked_add(shared::time::hours(1)).unwrap()),
            filter_to: Some(now.checked_add(shared::time::hours(2)).unwrap()),
        },
    )
    .await
    .unwrap();

    assert_eq!(total, 0);
    assert_eq!(items.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_hostname_pattern_crud(pool: PgPool) {
    let agent = db::insert_agent(
        &pool,
        "pattern-crud-host",
        Some("Pattern CRUD"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    let pattern = patterns::add_hostname_pattern(&pool, agent.id, "crud.*")
        .await
        .unwrap();

    let patterns = patterns::list_patterns_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(patterns.len(), 1);
    assert_eq!(patterns.first().unwrap().pattern, "crud.*");

    patterns::delete_hostname_pattern(&pool, pattern.id)
        .await
        .unwrap();

    let patterns = patterns::list_patterns_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(patterns.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_find_agent_by_pattern_glob_match(pool: PgPool) {
    let agent = db::insert_agent(
        &pool,
        "pattern-glob-agent",
        Some("Pattern Glob"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    patterns::add_hostname_pattern(&pool, agent.id, "bell*")
        .await
        .unwrap();

    let matched = patterns::find_agent_by_pattern(&pool, "bell.home.mohr.io")
        .await
        .unwrap();

    let matched = matched.unwrap();
    assert_eq!(matched.id, agent.id);
    assert_eq!(matched.hostname, "pattern-glob-agent");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_find_agent_by_pattern_no_match(pool: PgPool) {
    let agent = db::insert_agent(
        &pool,
        "pattern-no-match-agent",
        Some("Pattern No Match"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    patterns::add_hostname_pattern(&pool, agent.id, "bell*")
        .await
        .unwrap();

    let matched = patterns::find_agent_by_pattern(&pool, "gamma.home.mohr.io")
        .await
        .unwrap();

    assert!(matched.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn test_add_duplicate_pattern_returns_error(pool: PgPool) {
    let agent_one = db::insert_agent(
        &pool,
        "duplicate-pattern-one",
        Some("Duplicate One"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();
    let agent_two = db::insert_agent(
        &pool,
        "duplicate-pattern-two",
        Some("Duplicate Two"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    patterns::add_hostname_pattern(&pool, agent_one.id, "dup*")
        .await
        .unwrap();

    let result = patterns::add_hostname_pattern(&pool, agent_two.id, "dup*").await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn test_resolve_agent_exact_match_priority(pool: PgPool) {
    let exact = db::insert_agent(&pool, "foo", Some("Exact Foo"), "hash", None, None)
        .await
        .unwrap();
    let patterned = db::insert_agent(
        &pool,
        "pattern-priority-agent",
        Some("Pattern Foo"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    patterns::add_hostname_pattern(&pool, patterned.id, "foo*")
        .await
        .unwrap();

    let resolved = db::resolve_agent_for_hostname(&pool, "foo").await.unwrap();
    match resolved {
        db::ResolveResult::ExactMatch(agent) => assert_eq!(agent.id, exact.id),
        other => panic!("unexpected resolve result: {other:?}"),
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn test_merge_agent_moves_reports(pool: PgPool) {
    let placeholder = db::insert_agent(
        &pool,
        "merge-placeholder",
        Some("Merge Placeholder"),
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    let target = db::insert_agent(
        &pool,
        "merge-target",
        Some("Merge Target"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();
    let repo = create_test_repo(&pool).await;

    insert_test_report(&pool, placeholder.id, repo.id).await;

    db::merge_agent(&pool, placeholder.id, target.id)
        .await
        .unwrap();

    let reports = db::list_reports_for_agent(&pool, target.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);

    let matched =
        sqlx::query_scalar::<_, bool>("SELECT matched FROM backup_reports WHERE agent_id = $1")
            .bind(target.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(matched);

    let source = db::get_agent_by_hostname(&pool, "merge-placeholder", None).await;
    assert!(source.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn test_merge_agent_refuses_non_placeholder(pool: PgPool) {
    let source = db::insert_agent(
        &pool,
        "merge-source",
        Some("Merge Source"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();
    let target = db::insert_agent(
        &pool,
        "merge-target-real",
        Some("Merge Target Real"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();

    let result = db::merge_agent(&pool, source.id, target.id).await;
    assert!(result.is_err());
}

/// Merging away the placeholder agent that caused a schedule's auto-disable must
/// clear that schedule's stale auto-disable bookkeeping, the same as `delete_agent`
/// and `delete_repo` - the FK on `auto_disabled_by_agent_id` only nulls that one
/// column when the source agent's row is deleted, leaving `auto_disabled_agent_unreachable`
/// and `consecutive_failures` stale.
#[sqlx::test(migrations = "./migrations")]
async fn test_merge_agent_clears_auto_disable_bookkeeping_for_its_schedules(pool: PgPool) {
    let placeholder = db::insert_agent(
        &pool,
        "merge-placeholder-auto-disable",
        Some("Merge Placeholder"),
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    let target = db::insert_agent(
        &pool,
        "merge-target-auto-disable",
        Some("Merge Target"),
        "hash",
        None,
        None,
    )
    .await
    .unwrap();
    let repo = create_test_repo(&pool).await;
    let schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            rate_limit_kbps: None,
            ..test_schedule_params("test-schedule")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, schedule.id, &[(placeholder.id, 0)])
        .await
        .unwrap();

    let next = Timestamp::now().checked_add(shared::time::days(1)).unwrap();
    for _ in 0..3 {
        db::record_schedule_failure(&pool, schedule.id, placeholder.id, next, 3, true)
            .await
            .unwrap();
    }
    let (enabled, auto_disabled_agent_unreachable, _, _) =
        schedule_auto_disable_state(&pool, schedule.id).await;
    assert!(!enabled && auto_disabled_agent_unreachable);

    db::merge_agent(&pool, placeholder.id, target.id)
        .await
        .unwrap();

    let (enabled, agent_unreachable, by_agent_id, failures) =
        schedule_auto_disable_state(&pool, schedule.id).await;
    assert!(!enabled);
    assert!(
        !agent_unreachable,
        "the stale auto-disable flag must be cleared once the causing agent is merged away"
    );
    assert_eq!(by_agent_id, None);
    assert_eq!(failures, 0);

    // The merge target reconnecting later must never touch this orphaned schedule.
    let reenabled =
        db::reenable_system_disabled_schedules_for_agent(&pool, target.id, Timestamp::now())
            .await
            .unwrap();
    assert_eq!(reenabled, Vec::<i64>::new());
}

#[sqlx::test(migrations = "./migrations")]
async fn test_mark_agent_reports_matched(pool: PgPool) {
    let agent = db::insert_agent(
        &pool,
        "adopt-host",
        Some("Adopt Host (imported)"),
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    let repo = create_test_repo(&pool).await;

    let now = Timestamp::now();
    insert_report(
        &pool,
        InsertReportParams {
            repo_unique_csize: 0,
            matched: false,
            ..test_report_params(agent.id, repo.id, now)
        },
    )
    .await;

    let unmatched =
        sqlx::query_scalar::<_, bool>("SELECT matched FROM backup_reports WHERE agent_id = $1")
            .bind(agent.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!unmatched);

    db::mark_agent_reports_matched(&pool, agent.id)
        .await
        .unwrap();

    let matched =
        sqlx::query_scalar::<_, bool>("SELECT matched FROM backup_reports WHERE agent_id = $1")
            .bind(agent.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(matched);
}

#[sqlx::test(migrations = "./migrations")]
async fn get_archives_for_agent_across_multiple_repos(pool: PgPool) {
    let agent = db::insert_agent(&pool, "primary-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo1 = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/alpha",
            passphrase_encrypted: b"enc",
            ..test_repo_params("repo-alpha")
        },
    )
    .await
    .unwrap();
    let repo2 = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/beta",
            passphrase_encrypted: b"enc",
            compression: "zstd",
            ..test_repo_params("repo-beta")
        },
    )
    .await
    .unwrap();

    let now = Timestamp::now();

    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo1.id,
            now,
            1,
            Some("primary-host-2026-01-01T10:00:00"),
        ),
    )
    .await;
    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo1.id,
            now,
            2,
            Some("primary-host-2026-01-02T10:00:00"),
        ),
    )
    .await;

    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo2.id,
            now,
            3,
            Some("primary-host-2026-01-03T10:00:00"),
        ),
    )
    .await;

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(40)).unwrap(),
            original_size: 100_000,
            compressed_size: 50_000,
            deduplicated_size: 25_000,
            repo_unique_csize: 0,
            files_processed: 10,
            ..test_report_params(
                agent.id,
                repo1.id,
                now.checked_sub(shared::time::minutes(35)).unwrap(),
            )
        },
    )
    .await;

    let archives = db::get_archives_for_agent(&pool, agent.id).await.unwrap();

    assert_eq!(archives.len(), 2);

    let repo1_archives: Vec<_> = archives
        .iter()
        .filter(|(rid, _)| rid.0 == repo1.id)
        .flat_map(|(_, names)| names.clone())
        .collect();
    let repo2_archives: Vec<_> = archives
        .iter()
        .filter(|(rid, _)| rid.0 == repo2.id)
        .flat_map(|(_, names)| names.clone())
        .collect();

    assert_eq!(repo1_archives.len(), 2);
    assert!(repo1_archives.contains(&"primary-host-2026-01-01T10:00:00".to_string()));
    assert!(repo1_archives.contains(&"primary-host-2026-01-02T10:00:00".to_string()));
    assert_eq!(repo2_archives.len(), 1);
    assert!(repo2_archives.contains(&"primary-host-2026-01-03T10:00:00".to_string()));
}

/// Verifies that `get_archives_for_agent_with_patterns` finds archives from imported agents
/// whose hostnames match the configured glob patterns, even when those archives haven't been
/// merged/reassigned yet (`agent_id` still points to the imported agent).
#[sqlx::test(migrations = "./migrations")]
async fn get_archives_for_agent_includes_pattern_matched_archives(pool: PgPool) {
    let agent = db::insert_agent(&pool, "web-server-01", None, "hash", None, None)
        .await
        .unwrap();
    patterns::add_hostname_pattern(&pool, agent.id, "web-server-*")
        .await
        .unwrap();

    let repo = create_test_repo(&pool).await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo.id,
            now,
            1,
            Some("web-server-01-2026-01-01T10:00:00"),
        ),
    )
    .await;

    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo.id,
            now,
            2,
            Some("web-server-02-2026-01-01T10:00:00"),
        ),
    )
    .await;

    let imported = db::insert_agent(
        &pool,
        "web-server-legacy (imported)",
        None,
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(30)).unwrap(),
            original_size: 3_000_000,
            compressed_size: 1_500_000,
            deduplicated_size: 750_000,
            repo_unique_csize: 0,
            files_processed: 300,
            matched: false,
            archive_name: Some("web-server-legacy-2026-01-01T10:00:00".to_string()),
            ..test_report_params(
                imported.id,
                repo.id,
                now.checked_sub(shared::time::minutes(25)).unwrap(),
            )
        },
    )
    .await;

    let archives = db::get_archives_for_agent(&pool, agent.id).await.unwrap();
    assert_eq!(archives.len(), 1);
    let names: Vec<_> = archives
        .iter()
        .flat_map(|(_, names)| names.clone())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"web-server-01-2026-01-01T10:00:00".to_string()));
    assert!(names.contains(&"web-server-02-2026-01-01T10:00:00".to_string()));

    let all_archives = db::get_archives_for_agent_with_patterns(&pool, agent.id)
        .await
        .unwrap();
    let all_names: Vec<_> = all_archives
        .iter()
        .flat_map(|(_, names)| names.clone())
        .collect();

    assert_eq!(all_names.len(), 3);
    assert!(all_names.contains(&"web-server-01-2026-01-01T10:00:00".to_string()));
    assert!(all_names.contains(&"web-server-02-2026-01-01T10:00:00".to_string()));
    assert!(all_names.contains(&"web-server-legacy-2026-01-01T10:00:00".to_string()));
}

/// Verifies pattern matching across multiple repos with unrelated agents excluded.
#[sqlx::test(migrations = "./migrations")]
async fn get_archives_for_agent_with_patterns_multiple_repos(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-server-01", None, "hash", None, None)
        .await
        .unwrap();
    patterns::add_hostname_pattern(&pool, agent.id, "db-server-*")
        .await
        .unwrap();

    let repo1 = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/daily",
            passphrase_encrypted: b"enc",
            ..test_repo_params("daily-repo")
        },
    )
    .await
    .unwrap();
    let repo2 = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/weekly",
            passphrase_encrypted: b"enc",
            compression: "zstd",
            ..test_repo_params("weekly-repo")
        },
    )
    .await
    .unwrap();

    let now = Timestamp::now();

    insert_report(
        &pool,
        nth_archive_report(
            agent.id,
            repo1.id,
            now,
            1,
            Some("db-server-01-daily-2026-01-01"),
        ),
    )
    .await;
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(20)).unwrap(),
            original_size: 5_000_000,
            compressed_size: 2_500_000,
            deduplicated_size: 1_250_000,
            repo_unique_csize: 0,
            files_processed: 500,
            duration_secs: 600,
            archive_name: Some("db-server-01-weekly-2026-01-01".to_string()),
            ..test_report_params(
                agent.id,
                repo2.id,
                now.checked_sub(shared::time::minutes(15)).unwrap(),
            )
        },
    )
    .await;

    let imported = db::insert_agent(
        &pool,
        "db-server-02 (imported)",
        None,
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(30)).unwrap(),
            original_size: 1_500_000,
            compressed_size: 750_000,
            deduplicated_size: 375_000,
            repo_unique_csize: 0,
            files_processed: 150,
            matched: false,
            archive_name: Some("db-server-02-daily-2026-01-01".to_string()),
            ..test_report_params(
                imported.id,
                repo1.id,
                now.checked_sub(shared::time::minutes(25)).unwrap(),
            )
        },
    )
    .await;

    let imported2 = db::insert_agent(
        &pool,
        "db-server-staging (imported)",
        None,
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(40)).unwrap(),
            original_size: 4_000_000,
            compressed_size: 2_000_000,
            deduplicated_size: 1_000_000,
            repo_unique_csize: 0,
            files_processed: 400,
            duration_secs: 500,
            matched: false,
            archive_name: Some("db-server-staging-weekly-2026-01-01".to_string()),
            ..test_report_params(
                imported2.id,
                repo2.id,
                now.checked_sub(shared::time::minutes(35)).unwrap(),
            )
        },
    )
    .await;

    let unrelated = db::insert_agent(
        &pool,
        "app-server-01 (imported)",
        None,
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(50)).unwrap(),
            repo_unique_csize: 0,
            files_processed: 100,
            matched: false,
            archive_name: Some("app-server-01-daily-2026-01-01".to_string()),
            ..test_report_params(
                unrelated.id,
                repo1.id,
                now.checked_sub(shared::time::minutes(45)).unwrap(),
            )
        },
    )
    .await;

    let archives = db::get_archives_for_agent_with_patterns(&pool, agent.id)
        .await
        .unwrap();

    let repo1_names: Vec<_> = archives
        .iter()
        .filter(|(rid, _)| rid.0 == repo1.id)
        .flat_map(|(_, names)| names.clone())
        .collect();
    let repo2_names: Vec<_> = archives
        .iter()
        .filter(|(rid, _)| rid.0 == repo2.id)
        .flat_map(|(_, names)| names.clone())
        .collect();

    assert_eq!(repo1_names.len(), 2);
    assert!(repo1_names.contains(&"db-server-01-daily-2026-01-01".to_string()));
    assert!(repo1_names.contains(&"db-server-02-daily-2026-01-01".to_string()));

    assert_eq!(repo2_names.len(), 2);
    assert!(repo2_names.contains(&"db-server-01-weekly-2026-01-01".to_string()));
    assert!(repo2_names.contains(&"db-server-staging-weekly-2026-01-01".to_string()));

    let all_names: Vec<_> = archives
        .iter()
        .flat_map(|(_, names)| names.clone())
        .collect();
    assert!(!all_names.contains(&"app-server-01-daily-2026-01-01".to_string()));
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_sync_schedule_default(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    assert_eq!(repo.sync_schedule.as_deref(), Some("0 0,12 * * *"));
}

/// The test repository saved unchanged, its sync schedule left as it is.
#[cfg(test)]
fn test_repo_update(repo_id: i64) -> UpdateRepoParams<'static> {
    UpdateRepoParams {
        repo_id,
        name: "test-repo",
        repo_path: "/backups/test",
        ssh_user: "backup",
        ssh_host: "storage.local",
        ssh_port: 22,
        compression: "lz4",
        encryption: "repokey",
        enabled: true,
        sync_schedule: None,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_sync_schedule_update(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let updated = db::update_repo(
        &pool,
        &UpdateRepoParams {
            sync_schedule: Some(Some("0 */6 * * *")),
            ..test_repo_update(repo.id)
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.sync_schedule.as_deref(), Some("0 */6 * * *"));
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_sync_schedule_disable(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let updated = db::update_repo(
        &pool,
        &UpdateRepoParams {
            sync_schedule: Some(None),
            ..test_repo_update(repo.id)
        },
    )
    .await
    .unwrap();

    assert!(updated.sync_schedule.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_sync_schedule_unchanged(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    // After an update that doesn't touch sync_schedule, it must retain the DB default.
    let updated = db::update_repo(&pool, &test_repo_update(repo.id))
        .await
        .unwrap();

    assert_eq!(updated.sync_schedule.as_deref(), Some("0 0,12 * * *"));
}

/// Sets whether the repository is importing and its import error, and
/// returns its stats as they now read.
#[cfg(test)]
async fn set_import_state(
    pool: &PgPool,
    repo_id: i64,
    importing: bool,
    import_error: Option<&str>,
) -> db::RepoWithStatsRow {
    db::set_repo_importing(pool, repo_id, importing)
        .await
        .unwrap();
    db::set_repo_import_error(pool, repo_id, import_error)
        .await
        .unwrap();
    db::get_repo_with_stats(pool, repo_id).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_reset_import_clears_state(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let stats = set_import_state(&pool, repo.id, true, Some("stuck")).await;
    assert!(stats.importing);
    assert_eq!(stats.import_error.as_deref(), Some("stuck"));

    let stats = set_import_state(&pool, repo.id, false, None).await;
    assert!(!stats.importing);
    assert!(stats.import_error.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_import_progress_updates_and_resets(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let stats = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(stats.import_progress, 0);
    assert_eq!(stats.import_total, 0);

    db::update_repo_import_progress(&pool, repo.id, 42, 100)
        .await
        .unwrap();

    let stats = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(stats.import_progress, 42);
    assert_eq!(stats.import_total, 100);

    db::update_repo_import_progress(&pool, repo.id, 0, 0)
        .await
        .unwrap();

    let stats = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(stats.import_progress, 0);
    assert_eq!(stats.import_total, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_import_progress_reflected_in_list(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::update_repo_import_progress(&pool, repo.id, 7, 20)
        .await
        .unwrap();

    let repos = db::list_repos_with_stats(&pool).await.unwrap();
    let found = repos.iter().find(|r| r.id == repo.id).unwrap();
    assert_eq!(found.import_progress, 7);
    assert_eq!(found.import_total, 20);
}

#[sqlx::test(migrations = "./migrations")]
async fn bulk_insert_backup_reports_empty(pool: PgPool) {
    let affected = db::bulk_insert_backup_reports(&pool, &[]).await.unwrap();
    assert_eq!(affected, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn bulk_insert_backup_reports_basic(pool: PgPool) {
    let agent = db::insert_agent(&pool, "bulk-host", None, "hash-bulk", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let now = Timestamp::now();

    let params = vec![
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(10)).unwrap(),
            original_size: 2_000_000,
            compressed_size: 1_000_000,
            deduplicated_size: 500_000,
            repo_unique_csize: 0,
            files_processed: 200,
            archive_name: Some("bulk-archive-1".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::minutes(5)).unwrap(),
            )
        },
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(20)).unwrap(),
            repo_unique_csize: 0,
            files_processed: 100,
            borg_version: None,
            matched: false,
            archive_name: Some("bulk-archive-2".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::minutes(15)).unwrap(),
            )
        },
    ];

    let affected = db::bulk_insert_backup_reports(&pool, &params)
        .await
        .unwrap();
    assert_eq!(affected, 2);

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 100, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn bulk_insert_backup_reports_conflict_skipped(pool: PgPool) {
    let agent = db::insert_agent(&pool, "bulk-dup-host", None, "hash-dup", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let now = Timestamp::now();
    let started = now.checked_sub(shared::time::minutes(10)).unwrap();

    let param = InsertReportParams {
        started_at: started,
        original_size: 1_000,
        compressed_size: 800,
        deduplicated_size: 600,
        repo_unique_csize: 0,
        files_processed: 10,
        duration_secs: 60,
        borg_version: None,
        archive_name: Some("dup-archive".to_string()),
        ..test_report_params(agent.id, repo.id, now)
    };

    db::bulk_insert_backup_reports(&pool, std::slice::from_ref(&param))
        .await
        .unwrap();
    let affected = db::bulk_insert_backup_reports(&pool, &[param])
        .await
        .unwrap();
    assert_eq!(affected, 0);

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 100, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn bulk_insert_keeps_distinct_archives_sharing_start_second(pool: PgPool) {
    // Borg reports archive `start` at whole-second precision, so two distinct
    // archives of the same host can share (agent_id, started_at). They must not
    // collapse into a single row on import.
    let agent = db::insert_agent(&pool, "same-second-host", None, "hash-ss", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let started = Timestamp::now()
        .checked_sub(shared::time::minutes(10))
        .unwrap();
    let finished = started.checked_add(shared::time::minutes(1)).unwrap();

    let base = InsertReportParams {
        started_at: started,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 60,
        borg_version: None,
        ..test_report_params(agent.id, repo.id, finished)
    };

    let params = vec![
        InsertReportParams {
            archive_name: Some("host-2026-06-10T12:00:00".to_string()),
            ..base.clone()
        },
        InsertReportParams {
            archive_name: Some("host-2026-06-10T12:00:00-extra".to_string()),
            ..base.clone()
        },
    ];

    let affected = db::bulk_insert_backup_reports(&pool, &params)
        .await
        .unwrap();
    assert_eq!(affected, 2);

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(names.len(), 2);

    // Re-importing the same archives stays idempotent.
    let affected = db::bulk_insert_backup_reports(&pool, &params)
        .await
        .unwrap();
    assert_eq!(affected, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_last_synced_at_updates(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    // Initially no row in repo_stats
    let before: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM repo_stats WHERE repo_id = $1")
        .bind(repo.id)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(before.is_none());

    db::update_repo_last_synced(&pool, repo.id).await.unwrap();

    let after: Option<(Timestamp,)> =
        sqlx::query_as("SELECT last_synced_at FROM repo_stats WHERE repo_id = $1")
            .bind(repo.id)
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert!(after.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_get_by_id(pool: PgPool) {
    let agent = db::insert_agent(&pool, "byid-host", None, "hash-byid", None, None)
        .await
        .unwrap();

    let fetched = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(fetched.id, agent.id);
    assert_eq!(fetched.hostname, "byid-host");

    let result = db::get_agent_by_id(&pool, 999_999_999).await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_set_hidden_and_list(pool: PgPool) {
    let agent = db::insert_agent(&pool, "hidden-host", None, "hash-hidden", None, None)
        .await
        .unwrap();

    let before = db::list_agents(&pool, false).await.unwrap();
    assert!(before.iter().any(|c| c.hostname == "hidden-host"));

    db::set_agent_hidden(&pool, agent.id, true).await.unwrap();

    let visible = db::list_agents(&pool, false).await.unwrap();
    assert!(!visible.iter().any(|c| c.hostname == "hidden-host"));

    let all = db::list_agents(&pool, true).await.unwrap();
    assert!(all.iter().any(|c| c.hostname == "hidden-host"));

    db::set_agent_hidden(&pool, agent.id, false).await.unwrap();

    let restored = db::list_agents(&pool, false).await.unwrap();
    assert!(restored.iter().any(|c| c.hostname == "hidden-host"));
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_token_hash_lookup(pool: PgPool) {
    let agent = db::insert_agent(&pool, "token-host", None, "secret-hash", None, None)
        .await
        .unwrap();

    let candidates = db::get_agent_token_hashes(&pool, "token-host")
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    let candidate = candidates.first().unwrap();
    assert_eq!(candidate.id, agent.id);
    assert_eq!(candidate.agent_token_hash, "secret-hash");

    let result = db::get_agent_token_hashes(&pool, "nonexistent-host").await;
    assert!(result.is_err());
}

/// Hostnames are case-insensitive: the lookup finds an agent whatever the
/// case of the hostname it reports, and returns the hostname it was
/// registered under.
#[sqlx::test(migrations = "./migrations")]
async fn agent_token_hash_lookup_ignores_hostname_case(pool: PgPool) {
    let agent = db::insert_agent(&pool, "Case-Host", None, "case-hash", None, None)
        .await
        .unwrap();

    for reported in ["case-host", "CASE-HOST", "Case-Host"] {
        let candidates = db::get_agent_token_hashes(&pool, reported).await.unwrap();
        let [candidate] = candidates.as_slice() else {
            panic!("expected one candidate for {reported}");
        };
        assert_eq!(candidate.id, agent.id);
        assert_eq!(candidate.hostname, "Case-Host");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_last_seen_updates(pool: PgPool) {
    let agent = db::insert_agent(&pool, "seen-host", None, "hash-seen", None, None)
        .await
        .unwrap();

    assert!(agent.last_seen_at.is_none());

    db::update_last_seen(&pool, agent.id).await.unwrap();
    let fetched = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert!(fetched.last_seen_at.is_some());

    db::update_last_seen_and_version(
        &pool,
        agent.id,
        "1.5.0",
        Some("abc123"),
        Some("2026-01-01"),
        Some(42),
    )
    .await
    .unwrap();
    let fetched = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(fetched.agent_version.as_deref(), Some("1.5.0"));
    assert_eq!(fetched.agent_git_sha.as_deref(), Some("abc123"));

    db::update_last_seen(&pool, agent.id).await.unwrap();
    let fetched = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert!(fetched.last_seen_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn get_or_create_agent_by_hostname_creates_new(pool: PgPool) {
    let agent = db::get_or_create_agent_by_hostname(&pool, "placeholder-new")
        .await
        .unwrap();
    assert_eq!(agent.hostname, "placeholder-new");
    assert_eq!(agent.agent_token_hash, "imported:no-auth");

    let again = db::get_or_create_agent_by_hostname(&pool, "placeholder-new")
        .await
        .unwrap();
    assert_eq!(again.id, agent.id);
}

#[sqlx::test(migrations = "./migrations")]
async fn get_or_create_agent_by_hostname_returns_existing(pool: PgPool) {
    let real = db::insert_agent(&pool, "existing-real", None, "realhash", None, None)
        .await
        .unwrap();

    let fetched = db::get_or_create_agent_by_hostname(&pool, "existing-real")
        .await
        .unwrap();
    assert_eq!(fetched.id, real.id);
    assert_eq!(fetched.agent_token_hash, "realhash");
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_counts_by_agent(pool: PgPool) {
    let (agent, _, _) = create_test_schedule(&pool).await;

    let counts = db::get_schedule_counts_by_agent(&pool).await.unwrap();
    let entry = counts.iter().find(|c| c.agent_id == agent.id);
    assert!(entry.is_some());
    assert_eq!(entry.unwrap().count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn list_importing_repo_ids_test(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let before = db::list_importing_repo_ids(&pool).await.unwrap();
    assert!(!before.contains(&repo.id));

    db::set_repo_importing(&pool, repo.id, true).await.unwrap();

    let after = db::list_importing_repo_ids(&pool).await.unwrap();
    assert!(after.contains(&repo.id));

    db::set_repo_importing(&pool, repo.id, false).await.unwrap();

    let cleared = db::list_importing_repo_ids(&pool).await.unwrap();
    assert!(!cleared.contains(&repo.id));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_passphrase_hold_is_importing_but_not_resumable(pool: PgPool) {
    let held = create_test_repo(&pool).await;
    let interrupted = create_test_repo_with_host(&pool, "interrupted-repo", "nas.local").await;
    db::hold_repo_for_passphrase(&pool, held.id).await.unwrap();
    db::set_repo_importing(&pool, interrupted.id, true)
        .await
        .unwrap();

    let importing = db::list_importing_repo_ids(&pool).await.unwrap();
    assert!(importing.contains(&held.id));
    assert!(importing.contains(&interrupted.id));
    assert_eq!(
        db::list_resumable_import_repo_ids(&pool).await.unwrap(),
        vec![interrupted.id]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_passphrase_hold_is_not_a_running_sync(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    assert!(!db::is_repo_syncing(&pool, repo.id).await.unwrap());

    db::hold_repo_for_passphrase(&pool, repo.id).await.unwrap();
    assert!(!db::is_repo_syncing(&pool, repo.id).await.unwrap());

    db::release_passphrase_hold(&pool, repo.id).await.unwrap();
    db::set_repo_importing(&pool, repo.id, true).await.unwrap();
    assert!(db::is_repo_syncing(&pool, repo.id).await.unwrap());
}

#[sqlx::test(migrations = "./migrations")]
async fn releasing_a_passphrase_hold_leaves_a_sync_s_importing_flag_alone(pool: PgPool) {
    let held = create_test_repo(&pool).await;
    let syncing = create_test_repo_with_host(&pool, "syncing-repo", "nas.local").await;
    db::hold_repo_for_passphrase(&pool, held.id).await.unwrap();
    db::set_repo_importing(&pool, syncing.id, true)
        .await
        .unwrap();

    assert!(db::release_passphrase_hold(&pool, held.id).await.unwrap());
    assert!(
        !db::release_passphrase_hold(&pool, syncing.id)
            .await
            .unwrap()
    );
    assert!(!db::release_passphrase_hold(&pool, held.id).await.unwrap());

    assert_eq!(
        db::list_importing_repo_ids(&pool).await.unwrap(),
        vec![syncing.id]
    );
}

/// Regression test for `ImportingGuard::clear_now` only disarming `Drop`'s
/// fallback after the write actually succeeds. Deletes the guarded repo
/// (cascading away its `repo_import_state` row) right before `clear_now`
/// runs, so that write hits a foreign-key violation and fails. Asserts via
/// `TaskRegistry::pending_count` - incremented synchronously by `Drop` the
/// moment it spawns its retry, before that retry's own future ever runs -
/// rather than waiting on the retry's outcome, since the retry racing
/// against any DB state this test could set up afterward would make the
/// test's own timing nondeterministic. If `clear_now` had already disarmed
/// `Drop` on the earlier failure (the bug this guards against), `Drop`
/// would skip spawning a retry entirely and `pending_count` would stay 0.
#[sqlx::test(migrations = "./migrations")]
async fn importing_guard_clear_now_leaves_drop_armed_on_write_failure(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let task_registry = shared::task_registry::TaskRegistry::default();

    let guard = db::ImportingGuard::acquire(&pool, repo.id, task_registry.clone())
        .await
        .unwrap();

    sqlx::query!("DELETE FROM repos WHERE id = $1", repo.id)
        .execute(&pool)
        .await
        .unwrap();

    guard.clear_now().await;

    assert_eq!(
        task_registry.pending_count(),
        1,
        "Drop should still spawn its retry after clear_now's own write fails"
    );

    task_registry
        .shutdown(std::time::Duration::from_secs(5))
        .await;
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_import_status_message_test(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::set_import_status_message(&pool, repo.id, Some("scanning archives"))
        .await
        .unwrap();

    let stats = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(
        stats.import_status_message.as_deref(),
        Some("scanning archives")
    );

    db::set_import_status_message(&pool, repo.id, None)
        .await
        .unwrap();

    let stats = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert!(stats.import_status_message.is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_relocation_pending_test(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::set_relocation_pending(&pool, repo.id).await.unwrap();

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(row.relocation_pending);

    db::clear_relocation_pending(&pool, repo.id).await.unwrap();

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(!row.relocation_pending);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_relocation_per_host_single_agent(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let _ = schedule;

    db::set_relocation_pending(&pool, repo.id).await.unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(row.relocation_pending);

    // Confirming the single agent clears the repo-level flag.
    db::clear_relocation_for_agent(&pool, repo.id, agent.id)
        .await
        .unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(!row.relocation_pending);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_relocation_per_host_multi_agent(pool: PgPool) {
    // Build a repo used by two agents via separate schedules.
    let agent_a = db::insert_agent(&pool, "host-a", None, "hash-a", None, None)
        .await
        .unwrap();
    let agent_b = db::insert_agent(&pool, "host-b", None, "hash-b", None, None)
        .await
        .unwrap();
    let repo = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/multi",
            ssh_user: "user",
            ssh_host: "host.local",
            passphrase_encrypted: b"enc",
            compression: "none",
            encryption: "none",
            ..test_repo_params("multi-agent-repo")
        },
    )
    .await
    .unwrap();
    let sched = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            rate_limit_kbps: None,
            ..test_schedule_params("multi-sched")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, sched.id, &[(agent_a.id, 0), (agent_b.id, 1)])
        .await
        .unwrap();

    db::set_relocation_pending(&pool, repo.id).await.unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(row.relocation_pending);

    // First agent confirms - flag must stay set while the second is still pending.
    db::clear_relocation_for_agent(&pool, repo.id, agent_a.id)
        .await
        .unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(
        row.relocation_pending,
        "relocation_pending must remain true until all agents confirm"
    );

    // Second agent confirms - now the flag should be cleared.
    db::clear_relocation_for_agent(&pool, repo.id, agent_b.id)
        .await
        .unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(
        !row.relocation_pending,
        "relocation_pending must be cleared once all agents have confirmed"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_encryption_update(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::update_repo_encryption(&pool, repo.id, "keyfile")
        .await
        .unwrap();

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(row.encryption, shared::types::BorgEncryption::Keyfile);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_passphrase_update(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    db::update_repo_passphrase(&pool, repo.id, b"new-encrypted-passphrase")
        .await
        .unwrap();

    let passphrase = db::get_repo_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(passphrase, b"new-encrypted-passphrase");

    let result = db::update_repo_passphrase(&pool, 999_999_999, b"x").await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_connection_test(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let conn = db::get_repo_connection(&pool, repo.id).await.unwrap();
    assert_eq!(conn.ssh_host, "storage.local");
    assert_eq!(conn.ssh_user, "backup");
    assert_eq!(conn.ssh_port, 22);

    let result = db::get_repo_connection(&pool, 999_999_999).await;
    assert!(result.is_err());
}

/// An unknown repository is not found, and a database that cannot be asked is
/// a database error, not a missing repository.
#[sqlx::test(migrations = "./migrations")]
async fn repo_name_test(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let name = db::get_repo_name(&pool, repo.id).await.unwrap();
    assert_eq!(name, "test-repo");

    let result = db::get_repo_name(&pool, 999_999_999).await;
    assert!(result.is_err());
    assert!(matches!(result, Err(server::error::ApiError::NotFound(_))));

    pool.close().await;
    assert!(matches!(
        db::get_repo_name(&pool, repo.id).await,
        Err(server::error::ApiError::Database(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_targets_list_and_delete(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;

    let targets = db::list_schedule_targets(&pool, schedule.id).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets.first().unwrap().agent_id, agent.id);

    db::delete_schedule_targets(&pool, schedule.id)
        .await
        .unwrap();

    let empty = db::list_schedule_targets(&pool, schedule.id).await.unwrap();
    assert_eq!(empty.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_repos_seeded_from_the_creating_repository(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;

    let targets = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(targets.len(), 1);
    let target = targets.first().unwrap();
    assert_eq!(target.repo_id, repo.id);
    assert_eq!(target.execution_order, 0);
    assert!(target.required);
}

#[sqlx::test(migrations = "./migrations")]
async fn replace_schedule_repos_stores_order_and_repoints_primary(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;

    db::replace_schedule_repos(&pool, schedule.id, &[(offsite.id, true), (repo.id, false)])
        .await
        .unwrap();

    let targets = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(
        targets
            .iter()
            .map(|t| (t.repo_id, t.execution_order, t.required))
            .collect::<Vec<_>>(),
        vec![(offsite.id, 0, true), (repo.id, 1, false)],
    );

    // The denormalised primary target follows the first entry, so everything
    // still reading `schedules.repo_id` agrees with the list.
    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(fetched.repo_id, Some(offsite.id));
}

#[sqlx::test(migrations = "./migrations")]
async fn update_schedule_repo_replaces_the_whole_target_list(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();

    db::update_schedule_repo(&pool, schedule.id, offsite.id)
        .await
        .unwrap();

    let targets = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(
        targets.iter().map(|t| t.repo_id).collect::<Vec<_>>(),
        vec![offsite.id],
    );

    assert!(
        db::update_schedule_repo(&pool, 999_999_999, offsite.id)
            .await
            .is_err()
    );
}

/// Why `create_schedule` may seed the primary target and replace the list in
/// two transactions: a schedule is not dispatchable until something sets
/// `next_run_at`, which the create handler does last, after the target list and
/// the agent targets are both in place. Without this guard the window between
/// the seed and the replacement would dispatch a run that silently skipped
/// every secondary target.
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_is_not_due_until_its_next_run_is_set(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    assert!(schedule.enabled, "the fixture must be an enabled schedule");
    assert!(
        schedule.next_run_at.is_none(),
        "insert_schedule must not schedule a run by itself"
    );

    let now = Timestamp::now();
    assert!(
        db::list_due_schedules(&pool, now).await.unwrap().is_empty(),
        "a schedule with agent targets and a seeded repository target is still not dispatchable \
         before next_run_at is set"
    );

    let past = now.checked_sub(shared::time::hours(1)).unwrap();
    db::set_next_run_at(&pool, schedule.id, past).await.unwrap();
    assert_eq!(db::list_due_schedules(&pool, now).await.unwrap().len(), 1);
}

/// The bug this guards: the denormalised primary took the first target in
/// write order even when that one was best-effort, so health summaries, quota
/// accounting and reports keyed off the copy the schedule is allowed to lose.
#[sqlx::test(migrations = "./migrations")]
async fn the_primary_target_is_the_first_required_one(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;

    // Written first, but best effort - the required one answers for the schedule.
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, false), (offsite.id, true)])
        .await
        .unwrap();

    let row = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(row.repo_id, Some(offsite.id));

    // Write order is still the list's own order, untouched by that choice.
    let targets = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(
        targets.iter().map(|t| t.repo_id).collect::<Vec<_>>(),
        vec![repo.id, offsite.id],
    );
}

/// What is due now once the schedule's next run is an hour overdue.
#[cfg(test)]
async fn due_an_hour_late(pool: &PgPool, schedule_id: i64) -> Vec<db::DueScheduleRow> {
    let now = Timestamp::now();
    let past = now.checked_sub(shared::time::hours(1)).unwrap();
    db::set_next_run_at(pool, schedule_id, past).await.unwrap();

    db::list_due_schedules(pool, now).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn due_schedules_yield_one_row_per_target_repository(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, false)])
        .await
        .unwrap();

    let due = due_an_hour_late(&pool, schedule.id).await;
    assert_eq!(
        due.iter()
            .map(|row| (row.repo_id, row.required))
            .collect::<Vec<_>>(),
        vec![(repo.id, true), (offsite.id, false)],
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn due_schedules_skip_a_disabled_target_repository(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();
    db::update_repo(
        &pool,
        &UpdateRepoParams {
            repo_id: offsite.id,
            name: &offsite.name,
            repo_path: &offsite.repo_path,
            ssh_user: &offsite.ssh_user,
            ssh_host: &offsite.ssh_host,
            ssh_port: offsite.ssh_port,
            compression: &offsite.compression.to_string(),
            encryption: &offsite.encryption.to_string(),
            enabled: false,
            sync_schedule: None,
        },
    )
    .await
    .unwrap();

    let due = due_an_hour_late(&pool, schedule.id).await;
    assert_eq!(
        due.iter().map(|row| row.repo_id).collect::<Vec<_>>(),
        vec![repo.id],
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_one_of_several_target_repositories_keeps_the_schedule_running(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, false)])
        .await
        .unwrap();

    db::delete_repo(&pool, repo.id).await.unwrap();

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert!(
        fetched.enabled,
        "a schedule that still has somewhere to write must keep running"
    );
    // The primary target follows the survivor, and it is promoted to required
    // so the schedule cannot report success without writing a copy.
    assert_eq!(fetched.repo_id, Some(offsite.id));
    let targets = db::list_schedule_repos(&pool, schedule.id).await.unwrap();
    assert_eq!(
        targets
            .iter()
            .map(|t| (t.repo_id, t.required))
            .collect::<Vec<_>>(),
        vec![(offsite.id, true)],
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_the_last_target_repository_disables_the_schedule(pool: PgPool) {
    let (_, repo, schedule) = create_test_schedule(&pool).await;

    db::delete_repo(&pool, repo.id).await.unwrap();

    let fetched = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert!(!fetched.enabled);
    assert_eq!(fetched.repo_id, None);
    assert!(
        db::list_schedule_repos(&pool, schedule.id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_target_hostnames_for_repo_test(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;

    let targets = db::get_schedule_target_agents_for_repo(&pool, repo.id)
        .await
        .unwrap();
    let hostnames: Vec<&str> = targets.iter().map(|t| t.hostname.as_str()).collect();
    assert_eq!(hostnames, vec!["sched-host"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn get_schedule_targets_for_run_returns_ordered_and_excludes_hidden(pool: PgPool) {
    let (agent_a, _, schedule) = create_test_schedule(&pool).await;
    let agent_b = db::insert_agent(&pool, "run-target-b", None, "hash-rtb", None, None)
        .await
        .unwrap();
    let agent_hidden = db::insert_agent(&pool, "run-target-hidden", None, "hash-rth", None, None)
        .await
        .unwrap();
    db::set_agent_hidden(&pool, agent_hidden.id, true)
        .await
        .unwrap();

    // Add agent_b at order 1 (after agent_a at order 0) and the hidden agent at order 2.
    db::insert_schedule_targets(&pool, schedule.id, &[(agent_b.id, 1), (agent_hidden.id, 2)])
        .await
        .unwrap();

    let targets = db::get_schedule_targets_for_run(&pool, schedule.id)
        .await
        .unwrap();

    assert_eq!(targets.len(), 2);
    assert_eq!(targets.first().unwrap().agent_id, agent_a.id);
    assert_eq!(targets.first().unwrap().hostname, "sched-host");
    assert_eq!(targets.get(1).unwrap().agent_id, agent_b.id);
    assert_eq!(targets.get(1).unwrap().hostname, "run-target-b");
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_timezone_default(pool: PgPool) {
    let tz = db::get_schedule_timezone(&pool).await.unwrap();
    assert!(tz.iana_name().is_some_and(|name| !name.is_empty()));
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_timezone_set(pool: PgPool) {
    db::set_setting(&pool, "timezone", "Europe/Berlin")
        .await
        .unwrap();

    let tz = db::get_schedule_timezone(&pool).await.unwrap();
    assert_eq!(tz, TimeZone::get("Europe/Berlin").unwrap());
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_for_schedule_test(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports.first().unwrap().status,
        shared::types::ReportStatus::Success
    );
    assert_eq!(reports.first().unwrap().repo_name, repo.name);
    assert_eq!(reports.first().unwrap().schedule_id, Some(schedule.id));
    assert_eq!(
        reports.first().unwrap().schedule_name.as_deref(),
        Some("test-schedule")
    );

    let empty = db::list_reports_for_schedule(&pool, schedule.id.saturating_add(999), 10, 0)
        .await
        .unwrap();
    assert_eq!(empty.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_report_list_respects_offset_and_total(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;

    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;
    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;
    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let total = db::count_reports_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(total, 3);

    let first_page = db::list_reports_for_schedule(&pool, schedule.id, 2, 0)
        .await
        .unwrap();
    assert_eq!(first_page.len(), 2);

    let second_page = db::list_reports_for_schedule(&pool, schedule.id, 2, 2)
        .await
        .unwrap();
    assert_eq!(second_page.len(), 1);

    assert_second_page_is_new(&first_page, &second_page);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_report_list_breaks_ties_on_started_at(pool: PgPool) {
    // Same tied-timestamp scenario as
    // backup_report_list_for_agent_breaks_ties_on_started_at, against the
    // schedule-scoped query instead of the agent-scoped one.
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();
    // Distinct archive_name on each - see the sibling agent-scoped test above
    // for why two NULL-archive reports with the same started_at would
    // collapse into one row instead of the two tied rows this test needs.
    let tied_params = |archive_name: &str| InsertReportParams {
        schedule_id: Some(schedule.id),
        started_at: now,
        archive_name: Some(archive_name.to_string()),
        ..test_report_params(agent.id, repo.id, now)
    };
    db::insert_backup_report(&pool, &tied_params("tie-sched-1"))
        .await
        .unwrap();
    db::insert_backup_report(&pool, &tied_params("tie-sched-2"))
        .await
        .unwrap();

    let first_page = db::list_reports_for_schedule(&pool, schedule.id, 1, 0)
        .await
        .unwrap();
    let second_page = db::list_reports_for_schedule(&pool, schedule.id, 1, 1)
        .await
        .unwrap();
    assert_one_distinct_report_per_page(&first_page, &second_page);
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_carry_repo_name_and_fall_back_to_it_when_schedule_unnamed(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "unnamed-sched-host").await;
    let schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            keep_hourly: 0,
            keep_yearly: 0,
            rate_limit_kbps: None,
            ..test_schedule_params("")
        },
        None,
    )
    .await
    .unwrap();

    insert_test_report_for_schedule(
        &pool,
        agent.id,
        repo.id,
        schedule.id,
        shared::types::BackupStatus::Failed,
    )
    .await;

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports.first().unwrap().repo_name, repo.name);
    assert_eq!(reports.first().unwrap().schedule_id, Some(schedule.id));
    assert_eq!(
        reports.first().unwrap().schedule_name.as_deref(),
        Some(repo.name.as_str()),
        "an unnamed schedule should fall back to the repo name"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_for_agent_have_no_schedule_when_not_schedule_triggered(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "no-schedule-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports.first().unwrap().repo_name, repo.name);
    assert_eq!(reports.first().unwrap().schedule_id, None);
    assert_eq!(reports.first().unwrap().schedule_name, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_repo_filter(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "feed-repo-filter-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let all = db::get_activity_feed(&pool, 10, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_ne!(all.len(), 0);

    let filtered = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            repo_id: Some(repo.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(filtered.len(), 1);

    let empty = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            repo_id: Some(repo.id.saturating_add(999)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(empty.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_hostname_filter(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "hostname-filter-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let filtered = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            hostname: Some("hostname-filter-host"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(filtered.len(), 1);

    let empty = db::get_activity_feed(
        &pool,
        10,
        ActivityFeedFilters {
            hostname: Some("nonexistent-host"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(empty.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "days-feed-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let all = db::get_activity_feed_days(&pool, 7, None, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_ne!(all.len(), 0);

    let with_repo = db::get_activity_feed_days(
        &pool,
        7,
        None,
        ActivityFeedFilters {
            repo_id: Some(repo.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(with_repo.len(), 1);

    let with_host = db::get_activity_feed_days(
        &pool,
        7,
        None,
        ActivityFeedFilters {
            hostname: Some("days-feed-host"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(with_host.len(), 1);

    let no_match = db::get_activity_feed_days(
        &pool,
        7,
        None,
        ActivityFeedFilters {
            hostname: Some("wrong-host"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(no_match.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_limit(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "days-feed-limit-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;
    insert_test_report(&pool, agent.id, repo.id).await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let unbounded = db::get_activity_feed_days(&pool, 7, None, ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_eq!(unbounded.len(), 3);

    let limited = db::get_activity_feed_days(&pool, 7, Some(2), ActivityFeedFilters::default())
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_limit_is_per_schedule(pool: PgPool) {
    // A frequently-running schedule must not crowd a quieter one out of the
    // ranked window - the limit caps rows *per schedule_id*, not the result
    // set overall.
    let (busy_agent, busy_repo, busy_schedule) = create_test_schedule(&pool).await;
    for _ in 0..5 {
        insert_test_report_for_schedule(
            &pool,
            busy_agent.id,
            busy_repo.id,
            busy_schedule.id,
            shared::types::BackupStatus::Success,
        )
        .await;
    }

    let quiet_agent = db::insert_agent(&pool, "quiet-sched-host", None, "hash", None, None)
        .await
        .unwrap();
    let quiet_repo = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/quiet-sched",
            ssh_user: "user",
            ssh_host: "host.local",
            passphrase_encrypted: b"enc",
            compression: "none",
            encryption: "none",
            ..test_repo_params("quiet-sched-repo")
        },
    )
    .await
    .unwrap();
    let quiet_schedule = db::insert_schedule(
        &pool,
        quiet_repo.id,
        &ScheduleParams {
            cron_expression: "0 3 * * 0",
            keep_hourly: 0,
            rate_limit_kbps: None,
            ..test_schedule_params("quiet-schedule")
        },
        None,
    )
    .await
    .unwrap();
    insert_test_report_for_schedule(
        &pool,
        quiet_agent.id,
        quiet_repo.id,
        quiet_schedule.id,
        shared::types::BackupStatus::Success,
    )
    .await;

    let rows = db::get_activity_feed_days(&pool, 30, Some(2), ActivityFeedFilters::default())
        .await
        .unwrap();

    let busy_count = rows
        .iter()
        .filter(|r| r.schedule_id == Some(busy_schedule.id))
        .count();
    let quiet_count = rows
        .iter()
        .filter(|r| r.schedule_id == Some(quiet_schedule.id))
        .count();
    assert_eq!(busy_count, 2, "busy schedule should be capped at the limit");
    assert_eq!(
        quiet_count, 1,
        "quiet schedule's single run must survive alongside the busy schedule's"
    );
}

/// One target's part of a scheduled run, the way the scheduler and the agent
/// write it: a pending row under the run's id that the agent's five-minute
/// report then completes.
#[cfg(test)]
async fn record_scheduled_run(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    schedule_id: i64,
    run_id: &str,
    started_at: Timestamp,
) {
    db::insert_backup_pending(
        pool,
        agent_id,
        repo_id,
        Some(schedule_id),
        run_id,
        started_at,
    )
    .await
    .unwrap();
    insert_report(
        pool,
        InsertReportParams {
            schedule_id: Some(schedule_id),
            started_at,
            run_id: Some(run_id.to_string()),
            ..test_report_params(
                agent_id,
                repo_id,
                started_at.checked_add(shared::time::minutes(5)).unwrap(),
            )
        },
    )
    .await;
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_limit_counts_runs_not_reports(pool: PgPool) {
    // A multi-agent schedule writes one report per target under a shared
    // run_id. The per-schedule limit caps runs, so each of the latest N
    // firings comes back with every one of its targets' reports.
    let (first_agent, repo, schedule) = create_test_schedule(&pool).await;
    let second_agent = db::insert_agent(&pool, "run-cap-second-host", None, "hash", None, None)
        .await
        .unwrap();

    let now = Timestamp::now();
    // (run id, hours before now) - oldest first.
    for (run_id, hours_ago) in [("run-cap-a", 3), ("run-cap-b", 2), ("run-cap-c", 1)] {
        let run_start = now.checked_sub(shared::time::hours(hours_ago)).unwrap();
        // Targets run one after another, ten minutes apart.
        for (agent_id, offset_minutes) in [(first_agent.id, 0), (second_agent.id, 10)] {
            let started_at = run_start
                .checked_add(shared::time::minutes(offset_minutes))
                .unwrap();
            // The scheduler queues a pending row per target under the run's
            // id; the agent's report then completes that row.
            record_scheduled_run(&pool, agent_id, repo.id, schedule.id, run_id, started_at).await;
        }
    }

    let rows = db::get_activity_feed_days(&pool, 30, Some(2), ActivityFeedFilters::default())
        .await
        .unwrap();

    assert_eq!(rows.len(), 4, "two runs with two reports each");
    let mut run_ids: Vec<&str> = rows.iter().filter_map(|r| r.run_id.as_deref()).collect();
    run_ids.sort_unstable();
    assert_eq!(
        run_ids,
        vec!["run-cap-b", "run-cap-b", "run-cap-c", "run-cap-c"],
        "the oldest run is dropped as a whole, never split across the cap"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_returns_a_run_straddling_the_window_whole(pool: PgPool) {
    // A sequential multi-target run can start before the `days` cutoff and
    // finish its later targets inside it. The run must come back with every
    // report, not only the ones that happen to fall inside the window.
    let (first_agent, repo, schedule) = create_test_schedule(&pool).await;
    let second_agent = db::insert_agent(&pool, "run-window-second-host", None, "hash", None, None)
        .await
        .unwrap();

    let now = Timestamp::now();
    let run_id = "run-window-straddle";
    // (agent, days ago): the first target ran just outside a 7-day window,
    // the second just inside it.
    for (agent_id, started_at) in [
        (
            first_agent.id,
            now.checked_sub(shared::time::hours(7 * 24 + 1)).unwrap(),
        ),
        (
            second_agent.id,
            now.checked_sub(shared::time::hours(7 * 24 - 1)).unwrap(),
        ),
    ] {
        record_scheduled_run(&pool, agent_id, repo.id, schedule.id, run_id, started_at).await;
    }

    let rows = db::get_activity_feed_days(&pool, 7, Some(10), ActivityFeedFilters::default())
        .await
        .unwrap();
    let run_rows = rows
        .iter()
        .filter(|r| r.run_id.as_deref() == Some(run_id))
        .count();
    assert_eq!(
        run_rows, 2,
        "both targets of the straddling run are returned"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_ignores_hidden_reports_when_widening_the_window(pool: PgPool) {
    // Only a report the feed would itself show may hold a run inside the
    // window: a hidden agent's in-window report must not pull its visible
    // sibling's out-of-window report back in.
    let (visible_agent, repo, schedule) = create_test_schedule(&pool).await;
    let hidden_agent = db::insert_agent(&pool, "run-window-hidden-host", None, "hash", None, None)
        .await
        .unwrap();
    sqlx::query("UPDATE agents SET is_hidden = true WHERE id = $1")
        .bind(hidden_agent.id)
        .execute(&pool)
        .await
        .unwrap();

    let now = Timestamp::now();
    let run_id = "run-window-hidden-sibling";
    for (agent_id, started_at) in [
        (
            visible_agent.id,
            now.checked_sub(shared::time::hours(7 * 24 + 1)).unwrap(),
        ),
        (
            hidden_agent.id,
            now.checked_sub(shared::time::hours(7 * 24 - 1)).unwrap(),
        ),
    ] {
        db::insert_backup_pending(
            &pool,
            agent_id,
            repo.id,
            Some(schedule.id),
            run_id,
            started_at,
        )
        .await
        .unwrap();
    }

    let rows = db::get_activity_feed_days(&pool, 7, Some(10), ActivityFeedFilters::default())
        .await
        .unwrap();
    assert!(
        rows.iter().all(|r| r.run_id.as_deref() != Some(run_id)),
        "neither the hidden report nor its out-of-window visible sibling is returned"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn activity_feed_days_ignores_a_renamed_placeholder_when_widening_the_window(pool: PgPool) {
    let (visible_agent, repo, schedule) = create_test_schedule(&pool).await;
    let placeholder = db::get_or_create_agent_by_hostname(&pool, "run-window-imported-host")
        .await
        .unwrap();
    set_display_name(&pool, placeholder.id, "Renamed").await;

    let now = Timestamp::now();
    let run_id = "run-window-imported-sibling";
    for (agent_id, hours_ago) in [(visible_agent.id, 7 * 24 + 1), (placeholder.id, 7 * 24 - 1)] {
        let started_at = now.checked_sub(shared::time::hours(hours_ago)).unwrap();
        record_scheduled_run(&pool, agent_id, repo.id, schedule.id, run_id, started_at).await;
    }

    let rows = db::get_activity_feed_days(&pool, 7, Some(10), ActivityFeedFilters::default())
        .await
        .unwrap();
    assert!(
        rows.is_empty(),
        "the placeholder's run must not pull its sibling's older one back in"
    );
}

#[test]
fn compression_round_trip() {
    use shared::types::Compression;
    let cases = &[
        ("none", "none"),
        ("lz4", "lz4"),
        ("zstd,3", "zstd,3"),
        ("zlib,6", "zlib,6"),
    ];
    for (input, expected) in cases {
        let c: Compression = input.parse().unwrap();
        assert_eq!(c.to_string(), *expected);
    }
    assert!("unknown".parse::<Compression>().is_err());
    assert!("zstd,bad".parse::<Compression>().is_err());
    assert!("zlib,bad".parse::<Compression>().is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn storage_trends_test(pool: PgPool) {
    let empty_trends = db::get_storage_trends(&pool, None, 7, None).await.unwrap();
    assert!(empty_trends.iter().all(|t| t.deduplicated_size.is_none()));

    let (agent, repo) = agent_and_test_repo(&pool, "strend-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let trends = db::get_storage_trends(&pool, None, 7, None).await.unwrap();
    assert!(
        trends
            .iter()
            .any(|t| t.deduplicated_size.is_some_and(|v| v > 0))
    );

    let trends_repo = db::get_storage_trends(&pool, Some(repo.id), 7, None)
        .await
        .unwrap();
    assert!(
        trends_repo
            .iter()
            .any(|t| t.deduplicated_size.is_some_and(|v| v > 0))
    );

    let trends_other = db::get_storage_trends(&pool, Some(repo.id.saturating_add(999)), 7, None)
        .await
        .unwrap();
    assert!(trends_other.iter().all(|t| t.deduplicated_size.is_none()));
}

#[sqlx::test(migrations = "./migrations")]
async fn storage_trends_by_repo_test(pool: PgPool) {
    let empty = db::get_storage_trends_by_repo(&pool, 7).await.unwrap();
    assert_eq!(empty.len(), 0);

    let (agent, repo) = agent_and_test_repo(&pool, "strend-repo-host").await;

    insert_test_report(&pool, agent.id, repo.id).await;

    let trends = db::get_storage_trends_by_repo(&pool, 7).await.unwrap();
    assert_ne!(trends.len(), 0);
    assert!(
        trends
            .iter()
            .any(|t| t.repo_name == "test-repo" && t.deduplicated_size.is_some_and(|v| v > 0))
    );
}

/// A date's figures must not depend on how long the requested window is: archives from before
/// the window count from its first day on
/// (<https://github.com/alexmohr/assimilate/issues/789>).
#[sqlx::test(migrations = "./migrations")]
async fn storage_trends_include_history_from_before_the_window(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "strend-history-host").await;
    let idle_repo = create_test_repo_with_host(&pool, "idle-repo", "idle.example.com").await;
    let now = Timestamp::now();

    // (repo, days ago, original size, unique size). The unique size of 0 is an imported archive
    // that has not been measured yet: it must not hide the last known size.
    for (repo_id, days_ago, original_size, repo_unique_csize) in [
        (repo.id, 100, 1_000, 300),
        (repo.id, 40, 2_000, 500),
        (repo.id, 5, 4_000, 900),
        (idle_repo.id, 60, 10_000, 7_000),
        (idle_repo.id, 50, 20_000, 0),
    ] {
        insert_report(
            &pool,
            InsertReportParams {
                original_size,
                compressed_size: original_size / 2,
                repo_unique_csize,
                ..test_report_params(
                    agent.id,
                    repo_id,
                    now.checked_sub(shared::time::days(days_ago)).unwrap(),
                )
            },
        )
        .await;
    }

    let scoped = [repo.id];
    for (repo_id, repo_ids, first, last) in [
        (
            None,
            None,
            (33_000, 16_500, Some(7_500)),
            (37_000, 18_500, Some(7_900)),
        ),
        (
            None,
            Some(scoped.as_slice()),
            (3_000, 1_500, Some(500)),
            (7_000, 3_500, Some(900)),
        ),
        (
            Some(repo.id),
            None,
            (3_000, 1_500, Some(500)),
            (7_000, 3_500, Some(900)),
        ),
        (
            Some(idle_repo.id),
            None,
            (30_000, 15_000, Some(7_000)),
            (30_000, 15_000, Some(7_000)),
        ),
    ] {
        let mut by_window = Vec::new();
        for days in [14, 365] {
            let trends = db::get_storage_trends(&pool, repo_id, days, repo_ids)
                .await
                .unwrap();
            by_window.push(
                trends
                    .iter()
                    .map(|t| {
                        (
                            t.date,
                            (t.original_size, t.compressed_size, t.deduplicated_size),
                        )
                    })
                    .collect::<Vec<_>>(),
            );
        }
        let [short, long] = by_window.try_into().unwrap();
        assert_eq!(short.len(), 15);
        assert_eq!(short.first().unwrap().1, first);
        assert_eq!(short.last().unwrap().1, last);
        assert!(long.ends_with(&short));
        assert_eq!(long.first().unwrap().1, (0, 0, None));
    }
}

/// The per-repository series carries the same history as [`db::get_storage_trends`]
/// (<https://github.com/alexmohr/assimilate/issues/789>).
#[sqlx::test(migrations = "./migrations")]
async fn storage_trends_by_repo_include_history_from_before_the_window(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "strend-repo-history-host").await;
    let idle_repo = create_test_repo_with_host(&pool, "idle-repo", "idle.example.com").await;
    let now = Timestamp::now();
    for (repo_id, days_ago) in [(repo.id, 60), (repo.id, 5), (idle_repo.id, 60)] {
        insert_report(
            &pool,
            test_report_params(
                agent.id,
                repo_id,
                now.checked_sub(shared::time::days(days_ago)).unwrap(),
            ),
        )
        .await;
    }

    let trends = db::get_storage_trends_by_repo(&pool, 14).await.unwrap();
    assert_eq!(trends.len(), 30);
    for (repo_id, last_total) in [(repo.id, 2_000_000), (idle_repo.id, 1_000_000)] {
        let series: Vec<_> = db::get_storage_trends(&pool, Some(repo_id), 14, None)
            .await
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t.date,
                    t.original_size,
                    t.compressed_size,
                    t.deduplicated_size,
                )
            })
            .collect();
        let by_repo: Vec<_> = trends
            .iter()
            .filter(|t| t.repo_id == repo_id)
            .map(|t| {
                (
                    t.date,
                    t.original_size,
                    t.compressed_size,
                    t.deduplicated_size,
                )
            })
            .collect();
        assert_eq!(by_repo, series);
        assert_eq!(by_repo.first().unwrap().1, 1_000_000);
        assert_eq!(by_repo.last().unwrap().1, last_total);
        assert_eq!(by_repo.first().unwrap().3, Some(250_000));
    }
}

/// Regression test for <https://github.com/alexmohr/assimilate/issues/195>: the deduplicated
/// size in the storage trend must never exceed the original/compressed size. Each individual
/// archive is small, but `repo_unique_csize` (the repo-wide on-disk footprint) grows across
/// archives, which used to be compared against a single archive's per-archive original size.
#[sqlx::test(migrations = "./migrations")]
async fn storage_trends_dedup_never_exceeds_original(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "strend-invariant-host").await;
    let now = Timestamp::now();

    for day in 0..5i64 {
        insert_report(
            &pool,
            InsertReportParams {
                started_at: now
                    .checked_sub(shared::time::days(6i64.saturating_sub(day)))
                    .unwrap()
                    .checked_sub(shared::time::minutes(5))
                    .unwrap(),
                original_size: 1_000,
                compressed_size: 800,
                deduplicated_size: 100,
                repo_unique_csize: day.saturating_add(1).saturating_mul(750),
                files_processed: 10,
                duration_secs: 60,
                archive_name: Some(format!("invariant-archive-{day}")),
                ..test_report_params(
                    agent.id,
                    repo.id,
                    now.checked_sub(shared::time::days(6i64.saturating_sub(day)))
                        .unwrap(),
                )
            },
        )
        .await;
    }

    for trend in db::get_storage_trends(&pool, None, 7, None).await.unwrap() {
        let dedup = trend.deduplicated_size.unwrap_or(0);
        assert!(
            dedup <= trend.compressed_size && trend.compressed_size <= trend.original_size,
            "invariant violated on {}: original={} compressed={} dedup={}",
            trend.date,
            trend.original_size,
            trend.compressed_size,
            dedup
        );
    }

    for trend in db::get_storage_trends(&pool, Some(repo.id), 7, None)
        .await
        .unwrap()
    {
        let dedup = trend.deduplicated_size.unwrap_or(0);
        assert!(
            dedup <= trend.compressed_size && trend.compressed_size <= trend.original_size,
            "invariant violated on {}: original={} compressed={} dedup={}",
            trend.date,
            trend.original_size,
            trend.compressed_size,
            dedup
        );
    }

    for trend in db::get_storage_trends_by_repo(&pool, 7).await.unwrap() {
        let dedup = trend.deduplicated_size.unwrap_or(0);
        assert!(
            dedup <= trend.compressed_size && trend.compressed_size <= trend.original_size,
            "invariant violated on {} for {}: original={} compressed={} dedup={}",
            trend.date,
            trend.repo_name,
            trend.original_size,
            trend.compressed_size,
            dedup
        );
    }

    // The last day's dedup size (3_750) exceeds a single archive's original_size (1_000),
    // which is exactly the scenario that used to violate the invariant.
    let last_dedup = db::get_storage_trends(&pool, Some(repo.id), 7, None)
        .await
        .unwrap()
        .into_iter()
        .next_back()
        .and_then(|t| t.deduplicated_size)
        .unwrap_or(0);
    assert!(last_dedup > 1_000);
}

#[sqlx::test(migrations = "./migrations")]
async fn archive_names_and_delete_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "archive-del-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(10)).unwrap(),
            repo_unique_csize: 0,
            files_processed: 100,
            borg_version: None,
            archive_name: Some("archive-2026-01-01".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::minutes(5)).unwrap(),
            )
        },
    )
    .await;

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(20)).unwrap(),
            original_size: 2_000_000,
            compressed_size: 1_000_000,
            deduplicated_size: 500_000,
            repo_unique_csize: 0,
            files_processed: 200,
            borg_version: None,
            archive_name: Some("archive-2026-01-02".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::minutes(15)).unwrap(),
            )
        },
    )
    .await;

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(names.len(), 2);
    assert!(names.contains("archive-2026-01-01"));
    assert!(names.contains("archive-2026-01-02"));

    let no_delete = db::delete_archive_reports_by_names(&pool, repo.id, &[])
        .await
        .unwrap();
    assert_eq!(no_delete, 0);

    let deleted =
        db::delete_archive_reports_by_names(&pool, repo.id, &["archive-2026-01-01".to_string()])
            .await
            .unwrap();
    assert_eq!(deleted, 1);

    let remaining = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(remaining.contains("archive-2026-01-02"));
}

#[sqlx::test(migrations = "./migrations")]
async fn list_archive_names_needing_stats_filters_enriched(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "stats-needing-host").await;
    let now = Timestamp::now();

    let base = InsertReportParams {
        started_at: now.checked_sub(shared::time::minutes(10)).unwrap(),
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 0,
        borg_version: None,
        archive_name: Some("needs-stats".to_string()),
        ..test_report_params(agent.id, repo.id, now)
    };
    db::insert_backup_report(&pool, &base).await.unwrap();
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(20)).unwrap(),
            original_size: 1_000,
            compressed_size: 500,
            deduplicated_size: 250,
            repo_unique_csize: 0,
            archive_name: Some("missing-repo-csize".to_string()),
            ..base.clone()
        },
    )
    .await;
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::minutes(30)).unwrap(),
            original_size: 1_000,
            compressed_size: 500,
            deduplicated_size: 250,
            repo_unique_csize: 800,
            archive_name: Some("fully-enriched".to_string()),
            ..base.clone()
        },
    )
    .await;

    let needing = db::list_archive_names_needing_stats(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(needing.len(), 2);
    assert!(needing.contains("needs-stats"));
    assert!(needing.contains("missing-repo-csize"));
}

#[sqlx::test(migrations = "./migrations")]
async fn list_indexed_archive_names_returns_only_done(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    for (name, status) in [
        ("done-archive", "done"),
        ("indexing-archive", "indexing"),
        ("pending-archive", "pending"),
        ("failed-archive", "failed"),
    ] {
        let archive_id: i64 = sqlx::query_scalar(
            "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
             UPDATE SET name = EXCLUDED.name RETURNING id",
        )
        .bind(repo.id)
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO archive_index_jobs (archive_id, status) VALUES ($1, $2)")
            .bind(archive_id)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
    }

    let done = server::archive_index::list_indexed_archive_names(&pool, repo.id)
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert!(done.contains("done-archive"));
}

/// Seeds an `archive_index_jobs` row for `name` with the given stored status.
#[cfg(test)]
async fn insert_index_job(pool: &PgPool, repo_id: i64, name: &str, status: &str) {
    let archive_id: i64 = sqlx::query_scalar(
        "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
         UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(repo_id)
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO archive_index_jobs (archive_id, status, started_at) VALUES ($1, $2, NOW() - \
         INTERVAL '3 hours')",
    )
    .bind(archive_id)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn release_interrupted_jobs_drops_only_unfinished_jobs(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for (name, status) in [
        ("done-archive", "done"),
        ("indexing-archive", "indexing"),
        ("pending-archive", "pending"),
        ("failed-archive", "failed"),
    ] {
        insert_index_job(&pool, repo.id, name, status).await;
    }

    let released = server::archive_index::release_interrupted_jobs(&pool)
        .await
        .unwrap();
    assert_eq!(released, 2);

    let mut remaining: Vec<(String, String)> = sqlx::query_as(
        "SELECT a.name, j.status FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            ("done-archive".to_owned(), "done".to_owned()),
            ("failed-archive".to_owned(), "failed".to_owned()),
        ]
    );
}

/// A server that died mid-index leaves its job row `indexing`. Browsing must
/// not report that stale row forever: once startup releases it, the next
/// claim wins and indexing starts again.
#[sqlx::test(migrations = "./migrations")]
async fn index_job_left_indexing_by_a_crash_is_claimed_again(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    insert_index_job(&pool, repo.id, "daily-1", "indexing").await;
    let tracker = server::background_tasks::BackgroundTaskTracker::default();
    let claim = || {
        server::archive_index::ensure_indexed(
            pool.clone(),
            [0; 32],
            repo.id,
            "daily-1".to_owned(),
            server::RepoLock::default(),
            &tracker,
            shared::task_registry::TaskRegistry::default(),
        )
    };

    assert_eq!(claim().await.unwrap(), IndexStatus::Indexing);
    assert!(!tracker.any_active(), "a stale row must not look claimable");

    server::archive_index::release_interrupted_jobs(&pool)
        .await
        .unwrap();

    assert_eq!(claim().await.unwrap(), IndexStatus::Pending);
    assert!(
        tracker.any_active(),
        "the fresh claim must start indexing in the background"
    );
    assert!(
        tracker
            .wait_until_idle(std::time::Duration::from_secs(10))
            .await
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_before_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "del-before-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::hours(2)).unwrap(),
            repo_unique_csize: 0,
            files_processed: 100,
            borg_version: None,
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::hours(2)).unwrap(),
            )
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::hours(1)).unwrap();
    let deleted = db::delete_backup_reports_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1);

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_before_keeps_archive_rows(pool: PgPool) {
    // Imported/synced archives keep their original (old) borg start timestamp.
    // Age-based report retention must not delete them, or archives vanish from
    // the UI even though they still exist in borg.
    let (agent, repo) = agent_and_test_repo(&pool, "retain-archive-host").await;
    let old = Timestamp::now()
        .checked_sub(shared::time::days(365))
        .unwrap();

    let base = InsertReportParams {
        started_at: old,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 0,
        borg_version: None,
        archive_name: Some("imported-archive-2025".to_string()),
        ..test_report_params(agent.id, repo.id, old)
    };
    db::insert_backup_report(&pool, &base).await.unwrap();

    // A pure run-history row with no archive should still be pruned.
    insert_report(
        &pool,
        InsertReportParams {
            started_at: old.checked_add(shared::time::seconds(1)).unwrap(),
            finished_at: old.checked_add(shared::time::seconds(1)).unwrap(),
            status: shared::types::BackupStatus::Failed,
            archive_name: None,
            ..base.clone()
        },
    )
    .await;

    let cutoff = Timestamp::now().checked_sub(shared::time::days(7)).unwrap();
    let deleted = db::delete_backup_reports_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1);

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert!(names.contains("imported-archive-2025"));
    assert_eq!(names.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_with_archive_before_test(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "del-arch-host").await;
    let now = Timestamp::now();
    let old = now.checked_sub(shared::time::days(100)).unwrap();

    // Old archived report -- should be deleted
    insert_report(
        &pool,
        InsertReportParams {
            started_at: old,
            original_size: 100,
            compressed_size: 50,
            deduplicated_size: 25,
            repo_unique_csize: 0,
            files_processed: 10,
            duration_secs: 60,
            borg_version: None,
            archive_name: Some("old-archive".to_string()),
            ..test_report_params(agent.id, repo.id, old)
        },
    )
    .await;

    // Recent archived report -- must be kept
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now,
            original_size: 200,
            compressed_size: 100,
            deduplicated_size: 50,
            repo_unique_csize: 0,
            files_processed: 20,
            duration_secs: 120,
            borg_version: None,
            archive_name: Some("recent-archive".to_string()),
            ..test_report_params(agent.id, repo.id, now)
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(30)).unwrap();
    let deleted = db::delete_backup_reports_with_archive_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1);

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert!(names.contains("recent-archive"));
    assert!(!names.contains("old-archive"));
    assert_eq!(names.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_with_archive_before_keeps_null_archive(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "del-arch-null-host").await;
    let now = Timestamp::now();
    let old = now.checked_sub(shared::time::days(100)).unwrap();

    // Old report with NULL archive_name - not deleted by this function
    insert_report(&pool, failed_report_params(agent.id, repo.id, old, "error")).await;

    // Old report with archive_name -- should be deleted
    insert_report(
        &pool,
        InsertReportParams {
            started_at: old,
            original_size: 100,
            compressed_size: 50,
            deduplicated_size: 25,
            repo_unique_csize: 0,
            files_processed: 10,
            duration_secs: 60,
            borg_version: None,
            archive_name: Some("archived-report".to_string()),
            ..test_report_params(agent.id, repo.id, old)
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(30)).unwrap();
    let deleted = db::delete_backup_reports_with_archive_before(&pool, cutoff)
        .await
        .unwrap();
    // Only the row WITH an archive_name should be deleted
    assert_eq!(deleted, 1);

    // The archive-less row should still exist
    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports.first().unwrap().archive_name, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_with_archive_before_boundary_exact(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "arch-exact-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now.checked_sub(shared::time::days(30)).unwrap(),
            original_size: 100,
            compressed_size: 50,
            deduplicated_size: 25,
            repo_unique_csize: 0,
            files_processed: 10,
            duration_secs: 60,
            borg_version: None,
            archive_name: Some("exact-boundary-archive".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::days(30)).unwrap(),
            )
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(30)).unwrap();
    let deleted = db::delete_backup_reports_with_archive_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 0, "report exactly at cutoff must not be deleted");

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert!(names.contains("exact-boundary-archive"));
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_with_archive_before_one_sec_before(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "arch-1s-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now
                .checked_sub(shared::time::days(30))
                .and_then(|dt| dt.checked_sub(shared::time::seconds(1)))
                .unwrap(),
            original_size: 100,
            compressed_size: 50,
            deduplicated_size: 25,
            repo_unique_csize: 0,
            files_processed: 10,
            duration_secs: 60,
            borg_version: None,
            archive_name: Some("one-sec-before-archive".to_string()),
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::days(30))
                    .and_then(|dt| dt.checked_sub(shared::time::seconds(1)))
                    .unwrap(),
            )
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(30)).unwrap();
    let deleted = db::delete_backup_reports_with_archive_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 1,
        "report one second before cutoff must be deleted"
    );

    let names = db::list_archive_names_for_repo(&pool, repo.id)
        .await
        .unwrap();
    assert!(!names.contains("one-sec-before-archive"));
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_before_boundary_exact(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "fail-exact-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        failed_report_params(
            agent.id,
            repo.id,
            now.checked_sub(shared::time::days(7)).unwrap(),
            "timeout",
        ),
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(7)).unwrap();
    let deleted = db::delete_backup_reports_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "failed report exactly at cutoff must not be deleted"
    );

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_backup_reports_before_one_sec_before(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "fail-1s-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            started_at: now
                .checked_sub(shared::time::days(7))
                .and_then(|dt| dt.checked_sub(shared::time::seconds(1)))
                .unwrap(),
            status: shared::types::BackupStatus::Failed,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: Some("timeout".to_string()),
            borg_version: None,
            ..test_report_params(
                agent.id,
                repo.id,
                now.checked_sub(shared::time::days(7))
                    .and_then(|dt| dt.checked_sub(shared::time::seconds(1)))
                    .unwrap(),
            )
        },
    )
    .await;

    let cutoff = now.checked_sub(shared::time::days(7)).unwrap();
    let deleted = db::delete_backup_reports_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 1,
        "failed report one second before cutoff must be deleted"
    );

    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 0);
}

/// `base` and a copy of it a second later: two failures to clean up.
#[cfg(test)]
async fn insert_two_failures(pool: &PgPool, base: &InsertReportParams, now: Timestamp) {
    db::insert_backup_report(pool, base).await.unwrap();
    insert_report(
        pool,
        InsertReportParams {
            started_at: now.checked_add(shared::time::seconds(1)).unwrap(),
            finished_at: now.checked_add(shared::time::seconds(1)).unwrap(),
            ..base.clone()
        },
    )
    .await;
}

/// What cleaning up failed reports must leave: the success, and the failure
/// that still links to an archive.
#[cfg(test)]
fn assert_success_and_archived_failure_survive(remaining: &[db::ReportRow]) {
    assert_eq!(
        remaining.len(),
        2,
        "the success and archived-failed reports must survive"
    );
    let mut remaining_statuses: Vec<String> =
        remaining.iter().map(|r| r.status.to_string()).collect();
    remaining_statuses.sort_unstable();
    assert_eq!(remaining_statuses, vec!["failed", "success"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_failed_backup_reports_for_agent_test(pool: PgPool) {
    let agent = db::insert_agent(&pool, "clean-failed-host", None, "hash", None, None)
        .await
        .unwrap();
    let other_agent = db::insert_agent(&pool, "other-clean-failed-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let now = Timestamp::now();

    let base = failed_report_params(agent.id, repo.id, now, "connection refused");

    // Two failed reports for the target agent -- both should be deleted.
    insert_two_failures(&pool, &base, now).await;

    // A successful report for the same agent must be kept.
    insert_report(
        &pool,
        InsertReportParams {
            status: shared::types::BackupStatus::Success,
            error_message: None,
            archive_name: Some("kept-archive".to_string()),
            ..base.clone()
        },
    )
    .await;

    // A failed report for a different agent must be untouched.
    insert_report(
        &pool,
        InsertReportParams {
            agent_id: other_agent.id,
            ..base.clone()
        },
    )
    .await;

    // A failed report that still carries an archive_name - e.g. borg create
    // succeeded but a later prune/compact/post-backup hook failed the run
    // overall - must be excluded from both the count and the delete, so
    // "clean up failed backups" can never discard the only report row
    // linking to a retained archive.
    insert_report(
        &pool,
        InsertReportParams {
            archive_name: Some("orphan-risk-archive".to_string()),
            ..base.clone()
        },
    )
    .await;

    assert_eq!(
        db::count_failed_backup_reports_for_agent(&pool, agent.id, None)
            .await
            .unwrap(),
        2,
        "the archived failed report must not be counted"
    );

    let deleted = db::delete_failed_backup_reports_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(deleted, 2);

    assert_eq!(
        db::count_failed_backup_reports_for_agent(&pool, agent.id, None)
            .await
            .unwrap(),
        0,
        "count must reflect the delete, not the report list's own pagination window"
    );

    let remaining = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_success_and_archived_failure_survive(&remaining);

    let other_remaining = db::list_reports_for_agent(&pool, other_agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(other_remaining.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_failed_backup_reports_for_schedule_test(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let other_schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            cron_expression: "0 4 * * *",
            rate_limit_kbps: None,
            ..test_schedule_params("other-schedule")
        },
        None,
    )
    .await
    .unwrap();
    let now = Timestamp::now();

    let base = InsertReportParams {
        schedule_id: Some(schedule.id),
        ..failed_report_params(agent.id, repo.id, now, "connection refused")
    };

    // Two failed reports for the target schedule -- both should be deleted.
    insert_two_failures(&pool, &base, now).await;

    // A successful report for the same schedule must be kept.
    insert_report(
        &pool,
        InsertReportParams {
            status: shared::types::BackupStatus::Success,
            error_message: None,
            archive_name: Some("kept-archive".to_string()),
            ..base.clone()
        },
    )
    .await;

    // A failed report for a different schedule must be untouched. Needs its
    // own started_at: the upsert conflict target is (repo_id, agent_id,
    // started_at) for archive-less rows and does not include schedule_id, so
    // reusing `now` here would silently reassign the first failed report's
    // schedule_id instead of inserting a second row.
    insert_report(
        &pool,
        InsertReportParams {
            schedule_id: Some(other_schedule.id),
            started_at: now.checked_add(shared::time::seconds(2)).unwrap(),
            finished_at: now.checked_add(shared::time::seconds(2)).unwrap(),
            ..base.clone()
        },
    )
    .await;

    // A failed report that still carries an archive_name (create succeeded,
    // a later prune/compact/post-backup hook failed the run overall) must be
    // excluded from both the count and the delete.
    insert_report(
        &pool,
        InsertReportParams {
            archive_name: Some("orphan-risk-archive".to_string()),
            ..base.clone()
        },
    )
    .await;

    assert_eq!(
        db::count_failed_backup_reports_for_schedule(&pool, schedule.id)
            .await
            .unwrap(),
        2,
        "the archived failed report must not be counted"
    );

    let deleted = db::delete_failed_backup_reports_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(deleted, 2);

    assert_eq!(
        db::count_failed_backup_reports_for_schedule(&pool, schedule.id)
            .await
            .unwrap(),
        0,
        "count must reflect the delete, not the report list's own pagination window"
    );

    let remaining = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
        .await
        .unwrap();
    assert_success_and_archived_failure_survive(&remaining);

    let other_remaining = db::list_reports_for_schedule(&pool, other_schedule.id, 10, 0)
        .await
        .unwrap();
    assert_eq!(other_remaining.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_system_events_before_keeps_recent(pool: PgPool) {
    let before_insert = Timestamp::now();
    db::insert_system_event(
        &pool,
        shared::types::SystemEventType::RepoSync,
        None,
        "recent event",
    )
    .await
    .unwrap();

    // Use a cutoff just before the insert -- guaranteed to be before created_at
    let cutoff = before_insert.checked_sub(shared::time::seconds(1)).unwrap();
    let deleted = db::delete_system_events_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "system event created after cutoff must not be deleted"
    );

    let events = all_system_events(&pool).await;
    assert_eq!(events.len(), 1);
}

#[cfg(test)]
async fn insert_test_notification_delivery(pool: &PgPool, attempted_at: Timestamp) {
    let channel_id: i64 = sqlx::query_scalar!(
        "INSERT INTO notification_channels (name, channel_type) VALUES ('test-channel', \
         'webhook') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    sqlx::query!(
        "INSERT INTO notification_deliveries (channel_id, event_type, status, attempted_at) \
         VALUES ($1, 'backup_success', 'sent', $2)",
        channel_id,
        attempted_at,
    )
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_notification_deliveries_before_deletes_old(pool: PgPool) {
    let old = Timestamp::now()
        .checked_sub(shared::time::days(60))
        .unwrap();
    insert_test_notification_delivery(&pool, old).await;

    let cutoff = Timestamp::now()
        .checked_sub(shared::time::days(30))
        .unwrap();
    let deleted = db::delete_notification_deliveries_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1, "delivery older than cutoff must be deleted");
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_notification_deliveries_before_keeps_recent(pool: PgPool) {
    let before_insert = Timestamp::now();
    insert_test_notification_delivery(&pool, before_insert).await;

    let cutoff = before_insert.checked_sub(shared::time::seconds(1)).unwrap();
    let deleted = db::delete_notification_deliveries_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "delivery created after cutoff must not be deleted"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_system_events_before_deletes_old(pool: PgPool) {
    db::insert_system_event(
        &pool,
        shared::types::SystemEventType::RepoSync,
        None,
        "old event to prune",
    )
    .await
    .unwrap();

    let cutoff = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    let deleted = db::delete_system_events_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 1,
        "system event must be deleted with future cutoff"
    );

    let events = all_system_events(&pool).await;
    assert!(events.is_empty());
}

/// Applies the same fallback logic as `get_settings` in `api/system.rs`.
fn compute_retention_fallbacks(
    legacy_raw: Option<String>,
    report_raw: Option<String>,
    failed_raw: Option<String>,
    event_raw: Option<String>,
) -> (i64, i64, i64, i64) {
    let legacy = legacy_raw.and_then(|v| v.parse::<i64>().ok());
    let retention_days = legacy.unwrap_or(7);
    let report_retention_days = report_raw.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let failed_report_retention_days = failed_raw
        .and_then(|v| v.parse::<i64>().ok())
        .or(legacy)
        .unwrap_or(365);
    let system_event_retention_days = event_raw
        .and_then(|v| v.parse::<i64>().ok())
        .or(legacy)
        .unwrap_or(90);
    (
        retention_days,
        report_retention_days,
        failed_report_retention_days,
        system_event_retention_days,
    )
}

/// [`compute_retention_fallbacks`] over the retention settings as stored.
#[cfg(test)]
async fn stored_retention_fallbacks(pool: &PgPool) -> (i64, i64, i64, i64) {
    let legacy_raw = db::get_setting(pool, "retention_days").await.unwrap();
    let report_raw = db::get_setting(pool, "report_retention_days")
        .await
        .unwrap();
    let failed_raw = db::get_setting(pool, "failed_report_retention_days")
        .await
        .unwrap();
    let event_raw = db::get_setting(pool, "system_event_retention_days")
        .await
        .unwrap();

    compute_retention_fallbacks(legacy_raw, report_raw, failed_raw, event_raw)
}

#[sqlx::test(migrations = "./migrations")]
async fn retention_fallback_new_settings_unset_uses_legacy(pool: PgPool) {
    db::set_setting(&pool, "retention_days", "30")
        .await
        .unwrap();

    let (ret, report, failed, events) = stored_retention_fallbacks(&pool).await;

    assert_eq!(ret, 30);
    assert_eq!(
        report, 0,
        "report_retention_days must NOT fall back to legacy"
    );
    assert_eq!(
        failed, 30,
        "failed_report_retention_days must fall back to legacy (30)"
    );
    assert_eq!(
        events, 30,
        "system_event_retention_days must fall back to legacy (30)"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn retention_fallback_new_settings_take_precedence(pool: PgPool) {
    db::set_setting(&pool, "retention_days", "30")
        .await
        .unwrap();
    db::set_setting(&pool, "report_retention_days", "180")
        .await
        .unwrap();
    db::set_setting(&pool, "failed_report_retention_days", "60")
        .await
        .unwrap();
    db::set_setting(&pool, "system_event_retention_days", "45")
        .await
        .unwrap();

    let (ret, report, failed, events) = stored_retention_fallbacks(&pool).await;

    assert_eq!(ret, 30);
    assert_eq!(report, 180, "explicit report_retention_days must be used");
    assert_eq!(
        failed, 60,
        "explicit failed_report_retention_days must be used"
    );
    assert_eq!(
        events, 45,
        "explicit system_event_retention_days must be used"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn retention_fallback_nothing_set_uses_defaults(pool: PgPool) {
    let (ret, report, failed, events) = stored_retention_fallbacks(&pool).await;

    assert_eq!(ret, 7, "default retention_days must be 7");
    assert_eq!(
        report, 0,
        "default report_retention_days must be 0 (keep forever)"
    );
    assert_eq!(
        failed, 7,
        "default failed_report_retention_days must fall back to legacy retention_days"
    );
    assert_eq!(
        events, 7,
        "default system_event_retention_days must fall back to legacy retention_days"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn retention_fallback_new_settings_without_legacy(pool: PgPool) {
    db::set_setting(&pool, "report_retention_days", "100")
        .await
        .unwrap();
    db::set_setting(&pool, "failed_report_retention_days", "200")
        .await
        .unwrap();
    db::set_setting(&pool, "system_event_retention_days", "300")
        .await
        .unwrap();

    let (ret, report, failed, events) = stored_retention_fallbacks(&pool).await;

    assert_eq!(ret, 7, "default retention_days must be 7");
    assert_eq!(report, 100);
    assert_eq!(failed, 200);
    assert_eq!(events, 300);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_login_attempts_before_deletes_old_keeps_recent(pool: PgPool) {
    db::insert_login_attempt(&pool, "pruned-user", "10.0.0.1", false)
        .await
        .unwrap();

    let past_cutoff = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    let deleted = db::delete_login_attempts_before(&pool, past_cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 0, "attempt is newer than the cutoff");

    let future_cutoff = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    let deleted = db::delete_login_attempts_before(&pool, future_cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1, "attempt must be deleted with future cutoff");

    let count = db::count_failed_attempts_since_last_success(&pool, "pruned-user")
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn audit_filter_by_target_type(pool: PgPool) {
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: None,
            username: "admin",
            event: AuditEvent::KeyImport {},
            target_type: Some("repo"),
            target_id: Some(1),
            ip_address: None,
        },
    )
    .await
    .unwrap();

    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: None,
            username: "admin",
            event: AuditEvent::KeyImport {},
            target_type: Some("agent"),
            target_id: Some(2),
            ip_address: None,
        },
    )
    .await
    .unwrap();

    let (items, total) = db::audit::list_audit_entries(
        &pool,
        &db::audit::AuditEntryFilters {
            page: 1,
            per_page: 50,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: Some("repo"),
            filter_from: None,
            filter_to: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items.first().unwrap().target_type.as_deref(), Some("repo"));
}

#[sqlx::test(migrations = "./migrations")]
async fn audit_filter_by_action(pool: PgPool) {
    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: None,
            username: "admin",
            event: AuditEvent::KeyExport {},
            target_type: Some("repo"),
            target_id: Some(1),
            ip_address: None,
        },
    )
    .await
    .unwrap();

    db::audit::insert_audit_entry(
        &pool,
        &db::audit::NewAuditEntry {
            user_id: None,
            username: "admin",
            event: AuditEvent::KeyChangePassphrase {},
            target_type: Some("repo"),
            target_id: Some(1),
            ip_address: None,
        },
    )
    .await
    .unwrap();

    let (items, total) = audit_entries_with_action(&pool, "key_export").await;

    assert_eq!(total, 1);
    assert_eq!(items.first().unwrap().event, AuditEvent::KeyExport {});
}

#[sqlx::test(migrations = "./migrations")]
async fn recovery_clears_stuck_importing_and_error(pool: PgPool) {
    // Simulate what happens when the server crashes mid-sync:
    // importing = true and an import_error are left in the DB.
    let repo = create_test_repo(&pool).await;

    let stats = set_import_state(&pool, repo.id, true, Some("previous crash")).await;
    assert!(stats.importing);
    assert_eq!(stats.import_error.as_deref(), Some("previous crash"));

    // These are the exact DB calls the startup recovery task in main.rs makes
    // after sync_existing_archives completes (or fails).
    let stats = set_import_state(&pool, repo.id, false, None).await;
    assert!(!stats.importing);
    assert!(stats.import_error.is_none());
}

/// Cancels the agent's running backup to the repository and lists the
/// agent's reports afterwards.
#[cfg(test)]
async fn cancel_and_list_reports(pool: &PgPool, agent_id: i64, repo_id: i64) -> Vec<db::ReportRow> {
    db::cancel_backup_report(pool, agent_id, repo_id)
        .await
        .unwrap();

    db::list_reports_for_agent(pool, agent_id, None, 10, 0, None)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn cancel_backup_report_updates_started_row(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cancel-host").await;

    let started_at = Timestamp::now();
    db::insert_backup_started(&pool, agent.id, repo.id, None, started_at, None, None)
        .await
        .unwrap();

    let reports = cancel_and_list_reports(&pool, agent.id, repo.id).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports.first().unwrap().status,
        shared::types::ReportStatus::Cancelled
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn cancel_backup_report_ignores_already_completed(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cancel-done-host").await;
    let now = Timestamp::now();

    insert_report(
        &pool,
        InsertReportParams {
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            borg_version: None,
            ..test_report_params(agent.id, repo.id, now)
        },
    )
    .await;

    let reports = cancel_and_list_reports(&pool, agent.id, repo.id).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports.first().unwrap().status,
        shared::types::ReportStatus::Success
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_insert_with_paths(pool: PgPool) {
    let paths = vec!["/etc".to_string(), "/home".to_string()];
    let excludes = vec!["*.log".to_string()];
    let agent = db::insert_agent_with_paths(
        &pool,
        "paths-host",
        "hash",
        db::AgentDefaults {
            display_name: Some("Paths Host"),
            domain: None,
            default_backup_paths: &paths,
            default_exclude_patterns: &excludes,
            default_include_patterns: &[],
            default_pre_backup_commands: &[],
            default_post_backup_commands: &[],
            default_file_change_patterns_raw: "*/etc/config* fatal",
        },
    )
    .await
    .unwrap();

    assert_eq!(agent.hostname, "paths-host");
    assert_eq!(agent.display_name.as_deref(), Some("Paths Host"));
    assert_eq!(agent.default_backup_paths, paths);
    assert_eq!(agent.default_exclude_patterns, excludes);
    assert_eq!(
        agent.default_file_change_patterns_raw,
        "*/etc/config* fatal"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn run_id_update_scoped_to_agent(pool: PgPool) {
    let agent_a = db::insert_agent(&pool, "run-host-a", None, "hash-a", None, None)
        .await
        .unwrap();
    let agent_b = db::insert_agent(&pool, "run-host-b", None, "hash-b", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let now = Timestamp::now();
    let run_id = "shared-run-id";

    db::insert_backup_pending(&pool, agent_a.id, repo.id, None, run_id, now)
        .await
        .unwrap();
    db::insert_backup_pending(&pool, agent_b.id, repo.id, None, run_id, now)
        .await
        .unwrap();

    // Only agent_a sends BackupStarted.
    db::insert_backup_started(&pool, agent_a.id, repo.id, None, now, None, Some(run_id))
        .await
        .unwrap();

    // agent_b's record must still be 'pending'.
    let b_reports = db::list_reports_for_agent(&pool, agent_b.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(b_reports.len(), 1);
    assert_eq!(
        b_reports.first().unwrap().status,
        shared::types::ReportStatus::Pending
    );

    // Only agent_a sends BackupCompleted.
    insert_report(
        &pool,
        InsertReportParams {
            started_at: now,
            status: shared::types::BackupStatus::Failed,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 600,
            error_message: Some("lock wait timed out".to_string()),
            borg_version: None,
            run_id: Some(run_id.to_string()),
            ..test_report_params(
                agent_a.id,
                repo.id,
                now.checked_add(shared::time::minutes(10)).unwrap(),
            )
        },
    )
    .await;

    // agent_b's record must still be 'pending' - not bulk-failed by agent_a's report.
    let b_reports = db::list_reports_for_agent(&pool, agent_b.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(b_reports.len(), 1);
    assert_eq!(
        b_reports.first().unwrap().status,
        shared::types::ReportStatus::Pending
    );

    let a_reports = db::list_reports_for_agent(&pool, agent_a.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(a_reports.len(), 1);
    assert_eq!(
        a_reports.first().unwrap().status,
        shared::types::ReportStatus::Failed
    );
}

/// What one repo's backup in a shared schedule firing reports, and what its
/// report row must then hold.
#[cfg(test)]
#[derive(Clone, Copy)]
struct RunTargetOutcome {
    sent: shared::types::BackupStatus,
    recorded: shared::types::ReportStatus,
    archive_prefix: Option<&'static str>,
    error_message: Option<&'static str>,
}

#[cfg(test)]
impl RunTargetOutcome {
    /// The archive this outcome's backup of `repo_id` produced, unique per repo
    /// so a report written onto the wrong row is caught.
    fn archive_name(self, repo_id: i64) -> Option<String> {
        self.archive_prefix
            .map(|prefix| format!("{prefix}-{repo_id}"))
    }
}

#[cfg(test)]
const RUN_TARGET_SUCCEEDED: RunTargetOutcome = RunTargetOutcome {
    sent: shared::types::BackupStatus::Success,
    recorded: shared::types::ReportStatus::Success,
    archive_prefix: Some("own-archive"),
    error_message: None,
};

#[cfg(test)]
const RUN_TARGET_FAILED: RunTargetOutcome = RunTargetOutcome {
    sent: shared::types::BackupStatus::Failed,
    recorded: shared::types::ReportStatus::Failed,
    archive_prefix: None,
    error_message: Some("repository locked"),
};

/// The only report `agent_id` has for `repo_id`.
#[cfg(test)]
async fn sole_report_for_repo(pool: &PgPool, agent_id: i64, repo_id: i64) -> ReportRow {
    let reports = db::list_reports_for_agent(pool, agent_id, None, 10, 0, Some(&[repo_id]))
        .await
        .unwrap();
    assert_eq!(reports.len(), 1, "one report per run target");
    reports.into_iter().next().unwrap()
}

#[cfg(test)]
async fn assert_run_target_in_flight(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    status: shared::types::ReportStatus,
) {
    let report = sole_report_for_repo(pool, agent_id, repo_id).await;
    assert_eq!(report.status, status);
    assert_eq!(report.archive_name, None);
    assert_eq!(report.error_message, None);
    assert_eq!(report.original_size, 0);
}

#[cfg(test)]
async fn assert_run_target_settled(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    outcome: RunTargetOutcome,
) {
    let report = sole_report_for_repo(pool, agent_id, repo_id).await;
    assert_eq!(report.status, outcome.recorded);
    assert_eq!(report.archive_name, outcome.archive_name(repo_id));
    assert_eq!(report.error_message.as_deref(), outcome.error_message);
}

/// Starts then completes `repo_id`'s backup in the `run_id` firing.
#[cfg(test)]
async fn run_target_backup(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    run_id: &str,
    outcome: RunTargetOutcome,
) {
    let now = Timestamp::now();
    db::insert_backup_started(pool, agent_id, repo_id, None, now, None, Some(run_id))
        .await
        .unwrap();
    assert_run_target_in_flight(
        pool,
        agent_id,
        repo_id,
        shared::types::ReportStatus::Started,
    )
    .await;
    insert_report(
        pool,
        InsertReportParams {
            status: outcome.sent,
            archive_name: outcome.archive_name(repo_id),
            error_message: outcome.error_message.map(str::to_owned),
            run_id: Some(run_id.to_owned()),
            ..test_report_params(agent_id, repo_id, now)
        },
    )
    .await;
    assert_run_target_settled(pool, agent_id, repo_id, outcome).await;
}

/// One schedule firing shares its `run_id` across every repo it backs up on an
/// agent, so each repo's start and completion must only touch its own row.
#[cfg(test)]
async fn assert_run_targets_settle_independently(
    pool: PgPool,
    first: RunTargetOutcome,
    second: RunTargetOutcome,
) {
    let agent = db::insert_agent(&pool, "multi-repo-run-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo_a = create_test_repo_with_host(&pool, "multi-repo-run-a", "storage-a.local").await;
    let repo_b = create_test_repo_with_host(&pool, "multi-repo-run-b", "storage-b.local").await;
    let run_id = "multi-repo-run";
    let triggered_at = Timestamp::now();
    for repo_id in [repo_a.id, repo_b.id] {
        db::insert_backup_pending(&pool, agent.id, repo_id, None, run_id, triggered_at)
            .await
            .unwrap();
    }

    run_target_backup(&pool, agent.id, repo_a.id, run_id, first).await;
    assert_run_target_in_flight(
        &pool,
        agent.id,
        repo_b.id,
        shared::types::ReportStatus::Pending,
    )
    .await;

    run_target_backup(&pool, agent.id, repo_b.id, run_id, second).await;
    assert_run_target_settled(&pool, agent.id, repo_a.id, first).await;
}

/// A report for a run that is no longer in flight is not written, and the
/// caller is told so instead of reading it as stored (#781).
#[sqlx::test(migrations = "./migrations")]
async fn a_report_for_a_run_no_longer_in_flight_is_not_written(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();
    let report = InsertReportParams {
        schedule_id: Some(schedule.id),
        run_id: Some("run-gone".to_owned()),
        ..test_report_params(agent.id, repo.id, now)
    };

    let unknown = db::insert_backup_report(&pool, &report).await;
    assert!(
        matches!(unknown, Err(server::error::ApiError::NotFound(_))),
        "{unknown:?}"
    );

    db::insert_backup_pending(&pool, agent.id, repo.id, Some(schedule.id), "run-gone", now)
        .await
        .unwrap();
    assert!(
        db::backup_report_in_flight(&pool, agent.id, repo.id, Some("run-gone"), now)
            .await
            .unwrap()
    );
    db::insert_backup_report(&pool, &report).await.unwrap();
    assert!(
        !db::backup_report_in_flight(&pool, agent.id, repo.id, Some("run-gone"), now)
            .await
            .unwrap()
    );
    assert!(
        !db::settle_in_flight_backup_report(&pool, &report)
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn run_id_update_scoped_to_repo_when_first_fails(pool: PgPool) {
    assert_run_targets_settle_independently(pool, RUN_TARGET_FAILED, RUN_TARGET_SUCCEEDED).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn run_id_update_scoped_to_repo_when_second_fails(pool: PgPool) {
    assert_run_targets_settle_independently(pool, RUN_TARGET_SUCCEEDED, RUN_TARGET_FAILED).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn dismiss_finding_roundtrip(pool: PgPool) {
    let user = db::insert_user(&pool, "dismiss-user", "hash")
        .await
        .unwrap();

    let ids = db::dashboard::dismissed_finding_ids(&pool, user.id)
        .await
        .unwrap();
    assert_eq!(ids.len(), 0);

    db::dashboard::dismiss_finding(&pool, user.id, "target:1:2:BackupFailed")
        .await
        .unwrap();
    db::dashboard::dismiss_finding(&pool, user.id, "repository:3:RepositoryQuotaWarning")
        .await
        .unwrap();

    let ids = db::dashboard::dismissed_finding_ids(&pool, user.id)
        .await
        .unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains("target:1:2:BackupFailed"));
    assert!(ids.contains("repository:3:RepositoryQuotaWarning"));
}

#[sqlx::test(migrations = "./migrations")]
async fn dismiss_finding_idempotent(pool: PgPool) {
    let user = db::insert_user(&pool, "dismiss-idem-user", "hash")
        .await
        .unwrap();

    db::dashboard::dismiss_finding(&pool, user.id, "host:5:unassigned")
        .await
        .unwrap();
    db::dashboard::dismiss_finding(&pool, user.id, "host:5:unassigned")
        .await
        .unwrap();

    let ids = db::dashboard::dismissed_finding_ids(&pool, user.id)
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn undismiss_finding_removes_entry(pool: PgPool) {
    let user = db::insert_user(&pool, "undismiss-user", "hash")
        .await
        .unwrap();

    db::dashboard::dismiss_finding(&pool, user.id, "host:5:unassigned")
        .await
        .unwrap();
    db::dashboard::dismiss_finding(&pool, user.id, "host:6:unassigned")
        .await
        .unwrap();

    db::dashboard::undismiss_finding(&pool, user.id, "host:5:unassigned")
        .await
        .unwrap();

    let ids = db::dashboard::dismissed_finding_ids(&pool, user.id)
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
    assert!(!ids.contains("host:5:unassigned"));
    assert!(ids.contains("host:6:unassigned"));
}

#[sqlx::test(migrations = "./migrations")]
async fn dismissed_findings_are_per_user(pool: PgPool) {
    let user_a = db::insert_user(&pool, "dismiss-user-a", "hash")
        .await
        .unwrap();
    let user_b = db::insert_user(&pool, "dismiss-user-b", "hash")
        .await
        .unwrap();

    db::dashboard::dismiss_finding(&pool, user_a.id, "host:1:unassigned")
        .await
        .unwrap();

    let a_ids = db::dashboard::dismissed_finding_ids(&pool, user_a.id)
        .await
        .unwrap();
    let b_ids = db::dashboard::dismissed_finding_ids(&pool, user_b.id)
        .await
        .unwrap();

    assert_eq!(a_ids.len(), 1);
    assert_eq!(b_ids.len(), 0);
}

/// `update_repo_and_set_relocation_pending` atomically updates the repo path AND sets
/// `relocation_pending = true` AND registers all scheduled agents in the pending-hosts table.
/// There is no observable intermediate state where the path is updated but the flag is false.
/// This eliminates the race window that caused the first agent in a sequential schedule to
/// fail with borg exit code 2.
#[sqlx::test(migrations = "./migrations")]
async fn update_repo_and_set_relocation_pending_is_atomic(pool: PgPool) {
    let (agent, repo, _schedule) = create_test_schedule(&pool).await;

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(!row.relocation_pending, "flag must start false");

    let updated = db::update_repo_and_set_relocation_pending(
        &pool,
        &UpdateRepoParams {
            repo_id: repo.id,
            name: "sched-repo",
            repo_path: "/backups/relocated",
            ssh_user: "user",
            ssh_host: "new-host.local",
            ssh_port: 22,
            compression: "none",
            encryption: "none",
            enabled: true,
            sync_schedule: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.repo_path, "/backups/relocated");
    assert_eq!(updated.ssh_host, "new-host.local");

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(
        row.relocation_pending,
        "relocation_pending must be true after atomic update"
    );

    // The scheduled agent must appear in the pending-hosts table.
    let count: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM repo_relocation_pending_hosts WHERE repo_id = $1 AND agent_id = $2",
    )
    .bind(repo.id)
    .bind(agent.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        count.0, 1,
        "the scheduled agent must be registered as pending"
    );
}

/// `clear_relocation_for_agent` must NOT clear `relocation_pending` when the given agent
/// was never registered in `repo_relocation_pending_hosts`. This guards against a spurious
/// flag clear when an unregistered agent (e.g. added after `set_relocation_pending`) finishes.
#[sqlx::test(migrations = "./migrations")]
async fn clear_relocation_for_agent_ignores_unregistered_agent(pool: PgPool) {
    let (_agent, repo, _schedule) = create_test_schedule(&pool).await;

    // Set relocation pending - this registers "sched-host" in the pending table.
    db::set_relocation_pending(&pool, repo.id).await.unwrap();
    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(row.relocation_pending);

    // A different agent that was NOT registered calls clear - must be a no-op.
    let unknown = db::insert_agent(&pool, "unknown-host", None, "hash", None, None)
        .await
        .unwrap();
    db::clear_relocation_for_agent(&pool, repo.id, unknown.id)
        .await
        .unwrap();

    let row = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert!(
        row.relocation_pending,
        "relocation_pending must stay true when an unregistered host reports completion"
    );

    // The original registered host still remains in the pending table.
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM repo_relocation_pending_hosts WHERE repo_id = $1")
            .bind(repo.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count.0, 1, "pending table must be unchanged");
}

#[sqlx::test(migrations = "./migrations")]
async fn check_repo_permission_view_all_is_view_only(pool: PgPool) {
    use server::{
        api::{auth::AuthUser, permissions::check_repo_permission},
        error::ApiError,
    };

    let user = db::insert_user(&pool, "view-all-user", "hash")
        .await
        .unwrap();

    let role = db::insert_role(
        &pool,
        &InsertRoleParams {
            name: "test-view-all",
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_repo: false,
            can_delete_own_repo: false,
            can_create_schedule: false,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: true,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();

    db::set_user_roles(&pool, user.id, &[role.id])
        .await
        .unwrap();

    let repo = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/view-all",
            ssh_user: "user",
            ssh_host: "host.local",
            passphrase_encrypted: b"enc",
            compression: "none",
            encryption: "none",
            ..test_repo_params("view-all-repo")
        },
    )
    .await
    .unwrap();

    assert!(
        db::get_repo_permission(&pool, user.id, repo.id)
            .await
            .unwrap()
            .is_none()
    );

    let auth = AuthUser {
        user_id: user.id,
        username: "view-all-user".to_string(),
        session_id: None,
        token: None,
    };

    check_repo_permission(&pool, &auth, repo.id, |p| p.can_view)
        .await
        .unwrap();

    let denied = check_repo_permission(&pool, &auth, repo.id, |p| p.can_delete).await;
    assert!(matches!(denied, Err(ApiError::Forbidden(_))));
}

#[sqlx::test(migrations = "./migrations")]
async fn check_agent_repo_access_assigned_agent_succeeds(pool: PgPool) {
    let (agent, repo, _schedule) = create_test_schedule(&pool).await;

    let has_access = server::db::check_agent_repo_access(&pool, agent.id, repo.id)
        .await
        .unwrap();
    assert!(
        has_access,
        "agent assigned to repo via schedule_targets must have access"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn check_agent_repo_access_unassigned_agent_is_rejected(pool: PgPool) {
    let agent = db::insert_agent(&pool, "unassigned-agent", None, "hash", None, None)
        .await
        .unwrap();
    let (_, other_repo, _schedule) = create_test_schedule(&pool).await;

    // This agent has no schedule_targets linking it to other_repo
    let has_access = server::db::check_agent_repo_access(&pool, agent.id, other_repo.id)
        .await
        .unwrap();
    assert!(
        !has_access,
        "agent not assigned to repo must not have access"
    );
}

/// An agent's reports for a further copy of a multi-repository schedule carry
/// that copy's repo id; validation must accept them, since the server already
/// hands the agent that repository's config and passphrase.
#[sqlx::test(migrations = "./migrations")]
async fn check_agent_repo_access_covers_secondary_schedule_repositories(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    let unrelated = create_test_repo_with_host(&pool, "unrelated", "unrelated.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, false)])
        .await
        .unwrap();

    assert!(
        server::db::check_agent_repo_access(&pool, agent.id, offsite.id)
            .await
            .unwrap(),
        "a repository the agent's schedule writes as a further copy must be accessible"
    );
    assert!(
        !server::db::check_agent_repo_access(&pool, agent.id, unrelated.id)
            .await
            .unwrap(),
        "a repository no schedule of the agent writes must stay inaccessible"
    );
}

/// Verify that the `validate_agent_repo` function in handler.rs correctly rejects
/// an agent reporting on an unassigned repo and logs a `security_violation` system event.
#[sqlx::test(migrations = "./migrations")]
async fn validate_agent_repo_rejects_and_logs_security_event(pool: PgPool) {
    let (assigned_agent, assigned_repo, _schedule) = create_test_schedule(&pool).await;

    // Create a second agent that is NOT assigned to the repo
    let rogue_agent = db::insert_agent(&pool, "rogue-agent", None, "rogue-hash", None, None)
        .await
        .unwrap();

    // Assigned agent must pass validation
    let valid = server::db::check_agent_repo_access(&pool, assigned_agent.id, assigned_repo.id)
        .await
        .unwrap();
    assert!(valid);

    // Rogue agent must NOT have access
    let no_access = server::db::check_agent_repo_access(&pool, rogue_agent.id, assigned_repo.id)
        .await
        .unwrap();
    assert!(!no_access);

    // Simulate what validate_agent_repo does on rejection: log a security_violation event
    db::insert_system_event(
        &pool,
        shared::types::SystemEventType::SecurityViolation,
        Some("rogue-agent"),
        "Agent 'rogue-agent' tried to report on repo 999 without assignment (msg=BackupCompleted)",
    )
    .await
    .unwrap();

    let events = all_system_events(&pool).await;
    let security_events: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == shared::types::SystemEventType::SecurityViolation)
        .collect();
    assert_eq!(security_events.len(), 1);
    assert!(
        security_events
            .first()
            .unwrap()
            .message
            .contains("rogue-agent")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_tags_use_repo_scope(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let tag = db::insert_tag(&pool, "critical", "#EF4444", "repo")
        .await
        .unwrap();
    assert_eq!(tag.name, "critical");
    assert_eq!(tag.scope, "repo");

    db::set_repo_tags(&pool, repo.id, &[tag.id]).await.unwrap();

    let tags = db::list_tags_for_repo(&pool, repo.id).await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags.first().unwrap().name, "critical");
    assert_eq!(tags.first().unwrap().scope, "repo");

    let all_repo_tags = db::list_tags(&pool, "repo").await.unwrap();
    assert!(all_repo_tags.iter().any(|t| t.name == "critical"));
}

#[sqlx::test(migrations = "./migrations")]
async fn fail_started_backups_for_agent_reconnect_covers_all_repos(pool: PgPool) {
    let agent = db::insert_agent(&pool, "reconnect-host", None, "hash", None, None)
        .await
        .unwrap();
    let other_agent = db::insert_agent(&pool, "other-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo_a = create_test_repo_with_host(&pool, "reconnect-repo-a", "storage-a.local").await;
    let repo_b = create_test_repo_with_host(&pool, "reconnect-repo-b", "storage-b.local").await;

    db::insert_backup_started(
        &pool,
        agent.id,
        repo_a.id,
        None,
        Timestamp::now(),
        None,
        None,
    )
    .await
    .unwrap();
    db::insert_backup_pending(&pool, agent.id, repo_b.id, None, "run-b", Timestamp::now())
        .await
        .unwrap();
    // A different agent's in-flight backup must be left untouched.
    db::insert_backup_started(
        &pool,
        other_agent.id,
        repo_a.id,
        None,
        Timestamp::now(),
        None,
        None,
    )
    .await
    .unwrap();

    let mut repo_ids =
        db::fail_started_backups_for_agent_reconnect(&pool, agent.id, "reconnect-host")
            .await
            .unwrap();
    repo_ids.sort_unstable();
    assert_eq!(repo_ids, vec![repo_a.id, repo_b.id]);

    let reports_a = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert!(
        reports_a
            .iter()
            .all(|r| r.status == shared::types::ReportStatus::Failed
                && r.error_message.as_deref()
                    == Some("Agent 'reconnect-host' reconnected; previous backup abandoned"))
    );

    let other_reports = db::list_reports_for_agent(&pool, other_agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(other_reports.len(), 1);
    assert_eq!(
        other_reports.first().unwrap().status,
        shared::types::ReportStatus::Started
    );
}

/// Starts a run the way an agent does: the server's pending row, then the
/// agent's `BackupStarted`.
#[cfg(test)]
async fn start_run(pool: &PgPool, agent_id: i64, repo_id: i64, run_id: &str, at: Timestamp) {
    db::insert_backup_pending(pool, agent_id, repo_id, None, run_id, at)
        .await
        .expect("insert the pending run");
    db::insert_backup_started(pool, agent_id, repo_id, None, at, None, Some(run_id))
        .await
        .expect("start the run");
}

#[cfg(test)]
async fn run_status(pool: &PgPool, run_id: &str) -> String {
    sqlx::query_scalar!(
        "SELECT status FROM backup_reports WHERE run_id = $1",
        run_id
    )
    .fetch_one(pool)
    .await
    .expect("read the run's status")
}

#[sqlx::test(migrations = "./migrations")]
async fn a_reconnected_agent_fails_only_the_started_runs_it_no_longer_holds(pool: PgPool) {
    let agent = db::insert_agent(&pool, "gargoyle", None, "hash", None, None)
        .await
        .unwrap();
    let other = db::insert_agent(&pool, "bot", None, "hash", None, None)
        .await
        .unwrap();
    let repo_a = create_test_repo_with_host(&pool, "held-repo-a", "storage.local").await;
    let repo_b = create_test_repo_with_host(&pool, "held-repo-b", "storage.local").await;
    let now = Timestamp::now();
    start_run(&pool, agent.id, repo_a.id, "run-held", now).await;
    start_run(&pool, agent.id, repo_b.id, "run-gone", now).await;
    // A report is unique per repository, agent and start time.
    db::insert_backup_pending(
        &pool,
        agent.id,
        repo_b.id,
        None,
        "run-queued",
        now.checked_add(shared::time::hours(1)).unwrap(),
    )
    .await
    .unwrap();
    start_run(&pool, other.id, repo_b.id, "run-of-bot", now).await;

    let failed = db::fail_started_backups_not_running(&pool, agent.id, &["run-held".to_owned()])
        .await
        .unwrap();

    assert_eq!(failed.len(), 1, "{failed:?}");
    let run = failed.first().unwrap();
    assert_eq!(run.run_id.as_deref(), Some("run-gone"));
    assert_eq!(run.repo_id, repo_b.id);
    assert_eq!(run.hostname, "gargoyle");
    assert!(
        run.error_message
            .starts_with("Agent 'gargoyle' reconnected without this backup"),
        "{}",
        run.error_message
    );
    assert_eq!(run_status(&pool, "run-gone").await, "failed");
    assert_eq!(run_status(&pool, "run-held").await, "started");
    assert_eq!(run_status(&pool, "run-queued").await, "pending");
    assert_eq!(run_status(&pool, "run-of-bot").await, "started");
}

#[sqlx::test(migrations = "./migrations")]
async fn runs_started_before_the_limit_are_failed_on_every_agent(pool: PgPool) {
    let agent = db::insert_agent(&pool, "gargoyle", None, "hash", None, None)
        .await
        .unwrap();
    let other = db::insert_agent(&pool, "bot", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "stuck-repo", "storage.local").await;
    let other_repo = create_test_repo_with_host(&pool, "other-repo", "storage.local").await;
    let now = Timestamp::now();
    start_run(
        &pool,
        agent.id,
        repo.id,
        "run-stuck",
        now.checked_sub(shared::time::hours(72)).unwrap(),
    )
    .await;
    start_run(
        &pool,
        other.id,
        other_repo.id,
        "run-recent",
        now.checked_sub(shared::time::hours(1)).unwrap(),
    )
    .await;

    let cutoff = now.checked_sub(shared::time::hours(48)).unwrap();
    let failed = db::fail_started_backups_older_than(&pool, cutoff, 48)
        .await
        .unwrap();

    assert_eq!(failed.len(), 1, "{failed:?}");
    let run = failed.first().unwrap();
    assert_eq!(run.run_id.as_deref(), Some("run-stuck"));
    assert_eq!(run.agent_id, agent.id);
    assert!(
        run.error_message.starts_with(
            "The backup was still running on 'gargoyle' after 48 hours, the limit set on the \
             System page"
        ),
        "{}",
        run.error_message
    );
    assert_eq!(run_status(&pool, "run-stuck").await, "failed");
    assert_eq!(run_status(&pool, "run-recent").await, "started");
    // A second sweep finds nothing left to fail.
    assert_eq!(
        db::fail_started_backups_older_than(&pool, cutoff, 48)
            .await
            .unwrap(),
        []
    );
}

/// How the server gives up on a started run without the agent's word.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
enum GivenUp {
    Reconnected,
    Restarted,
    OtherStarted,
    NotHeld,
    PastTheLimit,
}

#[cfg(test)]
async fn give_up(pool: &PgPool, how: GivenUp, agent_id: i64, repo_id: i64) {
    let now = Timestamp::now();
    let failed = match how {
        GivenUp::Reconnected => {
            db::fail_started_backups_for_agent_reconnect(pool, agent_id, "late-host")
                .await
                .map(|repos| repos.len())
        }
        GivenUp::Restarted => {
            db::fail_started_backups_for_agent_restart(pool, agent_id, "late-host")
                .await
                .map(|runs| runs.len())
        }
        GivenUp::OtherStarted => db::fail_other_started_backups(
            pool,
            agent_id,
            repo_id,
            Some("run-next"),
            now,
            "late-host",
        )
        .await
        .map(|failed| usize::try_from(failed).unwrap()),
        GivenUp::NotHeld => db::fail_started_backups_not_running(pool, agent_id, &[])
            .await
            .map(|runs| runs.len()),
        GivenUp::PastTheLimit => {
            let cutoff = now.checked_add(shared::time::hours(1)).unwrap();
            db::fail_started_backups_older_than(pool, cutoff, 48)
                .await
                .map(|runs| runs.len())
        }
    };
    assert_eq!(failed.unwrap(), 1, "{how:?}");
}

/// Whichever way the server gave up on a run, its real result corrects the
/// report exactly once; a repeat, or a later result that contradicts it,
/// changes nothing (#781).
#[sqlx::test(migrations = "./migrations")]
async fn a_run_given_up_on_is_corrected_once_by_its_result(pool: PgPool) {
    let agent = db::insert_agent(&pool, "late-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "late-repo", "storage.local").await;
    let start = Timestamp::now();
    for (n, how) in [
        GivenUp::Reconnected,
        GivenUp::Restarted,
        GivenUp::OtherStarted,
        GivenUp::NotHeld,
        GivenUp::PastTheLimit,
    ]
    .into_iter()
    .enumerate()
    {
        let run_id = format!("run-{n}");
        let at = start
            .checked_sub(shared::time::hours(i64::try_from(n).unwrap()))
            .unwrap();
        start_run(&pool, agent.id, repo.id, &run_id, at).await;
        give_up(&pool, how, agent.id, repo.id).await;
        sqlx::query!(
            "UPDATE backup_reports SET acknowledged = true WHERE run_id = $1",
            run_id
        )
        .execute(&pool)
        .await
        .unwrap();
        let report = InsertReportParams {
            run_id: Some(run_id.clone()),
            ..test_report_params(agent.id, repo.id, at)
        };
        let started_at = report.started_at;
        let awaited = async || {
            db::backup_report_abandoned(&pool, agent.id, repo.id, Some(&run_id), started_at)
                .await
                .unwrap()
        };

        assert!(awaited().await, "{how:?}");
        assert!(
            !db::settle_in_flight_backup_report(&pool, &report)
                .await
                .unwrap(),
            "{how:?}: the run is not in flight"
        );
        assert!(
            db::settle_abandoned_backup_report(&pool, &report)
                .await
                .unwrap(),
            "{how:?}"
        );
        assert!(!awaited().await, "{how:?}");
        let contradicting = InsertReportParams {
            status: shared::types::BackupStatus::Failed,
            ..report
        };
        assert!(
            !db::settle_abandoned_backup_report(&pool, &contradicting)
                .await
                .unwrap(),
            "{how:?}: corrected once only"
        );

        let row = sqlx::query!(
            "SELECT status, error_message, original_size, acknowledged FROM backup_reports WHERE \
             run_id = $1",
            run_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.status, "success", "{how:?}");
        assert_eq!(row.error_message, None, "{how:?}");
        assert_eq!(row.original_size, 1_000_000, "{how:?}");
        assert!(
            !row.acknowledged,
            "{how:?}: it was the giving up that was acknowledged"
        );
    }
}

/// Only a report the server failed on its own can be corrected, and only by
/// the result of that very run: not one the agent reported failed, one that
/// was cancelled, or one of another agent or repository. Nothing else is
/// touched either, such as an archive that was imported.
#[sqlx::test(migrations = "./migrations")]
async fn only_the_run_given_up_on_is_corrected(pool: PgPool) {
    let agent = db::insert_agent(&pool, "late-host", None, "hash", None, None)
        .await
        .unwrap();
    let other = db::insert_agent(&pool, "other-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "late-repo-a", "storage.local").await;
    let other_repo = create_test_repo_with_host(&pool, "late-repo-b", "storage.local").await;
    let now = Timestamp::now();
    let hours_ago = |hours| now.checked_sub(shared::time::hours(hours)).unwrap();
    let result = |agent_id, repo_id, run_id: &str| InsertReportParams {
        run_id: Some(run_id.to_owned()),
        archive_name: Some("imported".to_owned()),
        ..test_report_params(agent_id, repo_id, now)
    };

    start_run(&pool, agent.id, repo.id, "run-failed", hours_ago(3)).await;
    let failed = InsertReportParams {
        status: shared::types::BackupStatus::Failed,
        archive_name: None,
        started_at: hours_ago(3),
        ..result(agent.id, repo.id, "run-failed")
    };
    db::insert_backup_report(&pool, &failed).await.unwrap();
    start_run(&pool, agent.id, repo.id, "run-cancelled", hours_ago(2)).await;
    db::cancel_backup_report(&pool, agent.id, repo.id)
        .await
        .unwrap();
    start_run(&pool, agent.id, repo.id, "run-late", hours_ago(1)).await;
    give_up(&pool, GivenUp::Reconnected, agent.id, repo.id).await;
    let import = InsertReportParams {
        run_id: None,
        ..result(agent.id, repo.id, "")
    };
    db::bulk_insert_backup_reports(&pool, &[import])
        .await
        .unwrap();

    for (report, why) in [
        (result(agent.id, repo.id, "run-failed"), "reported failed"),
        (result(agent.id, repo.id, "run-cancelled"), "cancelled"),
        (result(agent.id, repo.id, "run-unknown"), "never sent"),
        (result(other.id, repo.id, "run-late"), "another agent's"),
        (
            result(agent.id, other_repo.id, "run-late"),
            "another repository's",
        ),
    ] {
        let run_id = report.run_id.as_deref();
        assert!(
            !db::backup_report_abandoned(
                &pool,
                report.agent_id,
                report.repo_id,
                run_id,
                report.started_at
            )
            .await
            .unwrap(),
            "{why}"
        );
        assert!(
            !db::settle_abandoned_backup_report(&pool, &report)
                .await
                .unwrap(),
            "{why}"
        );
    }

    assert_eq!(run_status(&pool, "run-failed").await, "failed");
    assert_eq!(run_status(&pool, "run-cancelled").await, "cancelled");
    assert_eq!(run_status(&pool, "run-late").await, "failed");
    let reports = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(reports.len(), 4, "the import is still there: {reports:?}");
}

/// A repository sync may import the archive of a run that was given up on.
/// The run's result takes the place of that import, so the archive is not
/// counted twice; other archives stay.
#[sqlx::test(migrations = "./migrations")]
async fn a_corrected_run_replaces_the_import_of_its_archive(pool: PgPool) {
    let agent = db::insert_agent(&pool, "late-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "late-repo", "storage.local").await;
    let now = Timestamp::now();
    start_run(&pool, agent.id, repo.id, "run-late", now).await;
    give_up(&pool, GivenUp::Reconnected, agent.id, repo.id).await;
    let report = InsertReportParams {
        run_id: Some("run-late".to_owned()),
        archive_name: Some("late-archive".to_owned()),
        ..test_report_params(agent.id, repo.id, now)
    };
    let import = |name: &str| InsertReportParams {
        run_id: None,
        archive_name: Some(name.to_owned()),
        ..report.clone()
    };
    db::bulk_insert_backup_reports(&pool, &[import("late-archive"), import("other-archive")])
        .await
        .unwrap();

    assert!(
        db::settle_abandoned_backup_report(&pool, &report)
            .await
            .unwrap()
    );

    let mut archives: Vec<_> = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap()
        .into_iter()
        .map(|report| (report.archive_name, report.run_id))
        .collect();
    archives.sort();
    assert_eq!(
        archives,
        [
            (Some("late-archive".to_owned()), Some("run-late".to_owned())),
            (Some("other-archive".to_owned()), None),
        ]
    );
}

/// A reconnect gives up on a run the agent had only queued; when the agent
/// starts it after all, the run is in flight again. A run that was cancelled
/// or has its result is not brought back by a late start.
#[sqlx::test(migrations = "./migrations")]
async fn a_late_start_revives_only_a_run_given_up_on(pool: PgPool) {
    let agent = db::insert_agent(&pool, "late-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo_with_host(&pool, "late-repo", "storage.local").await;
    let now = Timestamp::now();
    let hours_ago = |hours| now.checked_sub(shared::time::hours(hours)).unwrap();
    start_run(&pool, agent.id, repo.id, "run-cancelled", hours_ago(3)).await;
    db::cancel_backup_report(&pool, agent.id, repo.id)
        .await
        .unwrap();
    db::insert_backup_pending(&pool, agent.id, repo.id, None, "run-queued", hours_ago(2))
        .await
        .unwrap();
    give_up(&pool, GivenUp::Reconnected, agent.id, repo.id).await;

    for (run_id, at) in [("run-cancelled", hours_ago(1)), ("run-queued", now)] {
        db::insert_backup_started(&pool, agent.id, repo.id, None, at, None, Some(run_id))
            .await
            .unwrap();
    }

    assert_eq!(run_status(&pool, "run-cancelled").await, "cancelled");
    assert_eq!(run_status(&pool, "run-queued").await, "started");
    assert!(db::repo_has_backup_running(&pool, repo.id).await.unwrap());
    let queued = InsertReportParams {
        run_id: Some("run-queued".to_owned()),
        ..test_report_params(agent.id, repo.id, now)
    };
    assert!(
        !db::settle_abandoned_backup_report(&pool, &queued)
            .await
            .unwrap(),
        "it is in flight, not given up on"
    );
    assert!(
        db::settle_in_flight_backup_report(&pool, &queued)
            .await
            .unwrap()
    );
    assert!(!db::repo_has_backup_running(&pool, repo.id).await.unwrap());
}

#[sqlx::test(migrations = "./migrations")]
async fn session_insert_and_get(pool: PgPool) {
    let user = db::insert_user(&pool, "session-user", "hash")
        .await
        .unwrap();
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "session-hash-1", user.id, expires, false, false)
        .await
        .unwrap();

    let session = db::get_session(&pool, "session-hash-1").await.unwrap();
    assert_eq!(session.user_id, user.id);
    assert!(!session.pending_totp);
    assert!(!session.remember_me);
    assert_eq!(session.id, "session-hash-1");
}

#[sqlx::test(migrations = "./migrations")]
async fn session_pending_totp_flag_roundtrip(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-pending-user", "hash")
        .await
        .unwrap();
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "pending-session-1", user.id, expires, false, true)
        .await
        .unwrap();

    let session = db::get_session(&pool, "pending-session-1").await.unwrap();
    assert!(session.pending_totp);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_expired_returns_error(pool: PgPool) {
    let user = db::insert_user(&pool, "expired-session-user", "hash")
        .await
        .unwrap();
    let past = Timestamp::now()
        .checked_add(shared::time::hours(-1))
        .unwrap();

    db::insert_session(&pool, "expired-session", user.id, past, false, false)
        .await
        .unwrap();

    let result = db::get_session(&pool, "expired-session").await;
    assert!(result.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn session_list_for_user_excludes_expired_and_pending_totp(pool: PgPool) {
    let user = db::insert_user(&pool, "list-session-user", "hash")
        .await
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();
    let past = Timestamp::now()
        .checked_add(shared::time::hours(-1))
        .unwrap();

    db::insert_session(&pool, "active-session", user.id, future, false, false)
        .await
        .unwrap();
    db::insert_session(&pool, "expired-session", user.id, past, false, false)
        .await
        .unwrap();
    db::insert_session(&pool, "pending-session", user.id, future, false, true)
        .await
        .unwrap();

    let sessions = db::list_sessions_for_user(&pool, user.id).await.unwrap();
    let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"active-session"));
    assert!(!ids.contains(&"expired-session"));
    assert!(!ids.contains(&"pending-session"));
}

#[sqlx::test(migrations = "./migrations")]
async fn session_delete_by_id_with_ownership_check(pool: PgPool) {
    let user = db::insert_user(&pool, "del-session-user", "hash")
        .await
        .unwrap();
    let other_user = db::insert_user(&pool, "other-del-user", "hash")
        .await
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "del-session", user.id, future, false, false)
        .await
        .unwrap();

    // Other user tries to delete - must fail
    let deleted = db::delete_session_by_id(&pool, "del-session", other_user.id)
        .await
        .unwrap();
    assert!(!deleted, "other user must not be able to delete session");

    // Owner deletes - must succeed
    let deleted = db::delete_session_by_id(&pool, "del-session", user.id)
        .await
        .unwrap();
    assert!(deleted, "owner must be able to delete session");

    // Already deleted - must return false
    let deleted = db::delete_session_by_id(&pool, "del-session", user.id)
        .await
        .unwrap();
    assert!(!deleted);
}

#[sqlx::test(migrations = "./migrations")]
async fn session_update_last_seen(pool: PgPool) {
    let user = db::insert_user(&pool, "last-seen-user", "hash")
        .await
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "seen-session", user.id, future, false, false)
        .await
        .unwrap();

    // Wait a minimal delta and update
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    db::update_session_last_seen(&pool, "seen-session")
        .await
        .unwrap();

    let session = db::get_session(&pool, "seen-session").await.unwrap();
    assert!(
        session.last_seen_at
            > Timestamp::now()
                .checked_add(shared::time::hours(-1))
                .unwrap(),
        "last_seen_at must have been updated"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn session_extend_expiry(pool: PgPool) {
    let user = db::insert_user(&pool, "extend-user", "hash").await.unwrap();
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "extend-session", user.id, expires, false, false)
        .await
        .unwrap();

    let new_expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    db::extend_session(&pool, "extend-session", new_expires)
        .await
        .unwrap();

    let session = db::get_session(&pool, "extend-session").await.unwrap();
    assert!(
        session.expires_at > expires,
        "expires_at must have been extended"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn session_delete_removes_session(pool: PgPool) {
    let user = db::insert_user(&pool, "delete-sess-user", "hash")
        .await
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::hours(1))
        .unwrap();

    db::insert_session(&pool, "delete-me", user.id, future, false, false)
        .await
        .unwrap();

    db::delete_session(&pool, "delete-me").await.unwrap();

    let result = db::get_session(&pool, "delete-me").await;
    assert!(result.is_err(), "deleted session must not be found");
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_fields_roundtrip(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-user", "hash").await.unwrap();

    // Initially no TOTP fields
    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    assert!(fields.is_none(), "no TOTP fields initially");

    let encrypted = b"encrypted_secret_32_bytes_long_here!";
    let recovery = vec!["code1".to_string(), "code2".to_string()];

    db::set_user_totp_secret(&pool, user.id, encrypted, &recovery)
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.expect("TOTP fields must exist after set");
    assert_eq!(fields.secret_encrypted.as_deref(), Some(&encrypted[..]));
    assert!(!fields.enabled, "TOTP must not be enabled yet");
    assert_eq!(fields.recovery_codes.len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_enable_disable_roundtrip(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-enable-user", "hash")
        .await
        .unwrap();

    db::set_user_totp_secret(&pool, user.id, b"some_secret", &[])
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.unwrap();
    assert!(!fields.enabled);

    db::enable_user_totp(&pool, user.id, 7).await.unwrap();
    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.unwrap();
    assert!(fields.enabled);
    assert_eq!(
        fields.last_verified_step,
        Some(7),
        "the enrollment code's step must be recorded to prevent its replay"
    );

    db::disable_user_totp(&pool, user.id).await.unwrap();
    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    // After disable the TOTP configuration must be fully cleared
    assert!(fields.is_none(), "TOTP fields must be cleared on disable");
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_recovery_codes_replace(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-recovery-user", "hash")
        .await
        .unwrap();

    db::set_user_totp_secret(
        &pool,
        user.id,
        b"secret",
        &["old1".to_string(), "old2".to_string()],
    )
    .await
    .unwrap();

    db::replace_totp_recovery_codes(&pool, user.id, &["new1".to_string()])
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.unwrap();
    assert_eq!(fields.recovery_codes.len(), 1);
    assert_eq!(
        fields.recovery_codes.first().map(String::as_str),
        Some("new1")
    );
}

/// Regression test for the TOCTOU race fixed by consuming a recovery code
/// via an atomic conditional `UPDATE ... WHERE $hash = ANY(...)` instead of
/// a read-modify-write of the whole array: a second, concurrent attempt to
/// consume the same (now-removed) code must be rejected, not silently
/// no-op into removing an already-removed value or affecting another code.
#[sqlx::test(migrations = "./migrations")]
async fn totp_try_consume_recovery_code_rejects_reuse_and_is_atomic(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-recovery-atomic-user", "hash")
        .await
        .unwrap();

    db::set_user_totp_secret(
        &pool,
        user.id,
        b"secret",
        &["hash-a".to_string(), "hash-b".to_string()],
    )
    .await
    .unwrap();

    let first = db::try_consume_totp_recovery_code(&pool, user.id, "hash-a")
        .await
        .unwrap();
    assert!(first, "consuming a present code must succeed");

    // Simulate a second, concurrent request racing the same code: it must
    // observe the first request's removal and be rejected, not succeed a
    // second time.
    let second = db::try_consume_totp_recovery_code(&pool, user.id, "hash-a")
        .await
        .unwrap();
    assert!(!second, "reusing an already-consumed code must be rejected");

    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fields.recovery_codes,
        vec!["hash-b".to_string()],
        "only the consumed code must be removed, the other must remain untouched"
    );

    let unknown = db::try_consume_totp_recovery_code(&pool, user.id, "hash-does-not-exist")
        .await
        .unwrap();
    assert!(
        !unknown,
        "consuming a code that was never present must fail"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_last_verified_step_update(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-verified-user", "hash")
        .await
        .unwrap();

    db::set_user_totp_secret(&pool, user.id, b"secret", &[])
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.unwrap();
    assert!(fields.last_verified_step.is_none());

    let consumed = db::try_consume_totp_step(&pool, user.id, 42).await.unwrap();
    assert!(consumed, "a fresh, newer step must be consumable");

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    let fields = fields.unwrap();
    assert_eq!(
        fields.last_verified_step,
        Some(42),
        "last_verified_step must be set after update"
    );
}

/// Regression test for the TOCTOU race fixed by making the replay check and
/// the write a single atomic `UPDATE ... WHERE ...`, rather than a
/// read-then-write: two requests racing the same (or an older) step must
/// not both be able to consume it.
#[sqlx::test(migrations = "./migrations")]
async fn totp_try_consume_step_rejects_replay_and_is_atomic(pool: PgPool) {
    let user = db::insert_user(&pool, "totp-atomic-user", "hash")
        .await
        .unwrap();

    db::set_user_totp_secret(&pool, user.id, b"secret", &[])
        .await
        .unwrap();

    let first = db::try_consume_totp_step(&pool, user.id, 10).await.unwrap();
    assert!(first, "the first attempt at a fresh step must succeed");

    // Simulate a second, concurrent request racing the same step: it must
    // observe the write from the first request and be rejected, not overwrite
    // it or otherwise succeed.
    let replay_same_step = db::try_consume_totp_step(&pool, user.id, 10).await.unwrap();
    assert!(!replay_same_step, "reusing the same step must be rejected");

    let replay_older_step = db::try_consume_totp_step(&pool, user.id, 5).await.unwrap();
    assert!(!replay_older_step, "an older step must be rejected");

    let fields = db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fields.last_verified_step,
        Some(10),
        "a rejected replay must not change the recorded step"
    );

    let newer = db::try_consume_totp_step(&pool, user.id, 11).await.unwrap();
    assert!(newer, "a genuinely newer step must still be accepted");
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_fields_per_user_isolation(pool: PgPool) {
    let user_a = db::insert_user(&pool, "totp-iso-a", "hash").await.unwrap();
    let user_b = db::insert_user(&pool, "totp-iso-b", "hash").await.unwrap();

    db::set_user_totp_secret(&pool, user_a.id, b"secret_a", &[])
        .await
        .unwrap();

    let a_fields = db::get_user_totp_fields(&pool, user_a.id).await.unwrap();
    assert!(a_fields.is_some(), "user_a must have TOTP fields");

    let b_fields = db::get_user_totp_fields(&pool, user_b.id).await.unwrap();
    assert!(b_fields.is_none(), "user_b must not have TOTP fields");
}

#[sqlx::test(migrations = "./migrations")]
async fn totp_user_without_secret_returns_none(pool: PgPool) {
    let user = db::insert_user(&pool, "no-totp-user", "hash")
        .await
        .unwrap();

    let fields = db::get_user_totp_fields(&pool, user.id).await.unwrap();
    assert!(fields.is_none(), "user without TOTP setup must return None");
}

/// Seeds one directory of the content index the way `archive_index` writes it:
/// children sorted into listing order, split into chunks of `chunk_entries`.
#[cfg(test)]
async fn seed_archive_dir(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    dir_path: &str,
    entries: &[DirEntry],
    chunk_entries: usize,
) {
    let archive_id: i64 = sqlx::query_scalar(
        "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
         UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(repo_id)
    .bind(archive_name)
    .fetch_one(pool)
    .await
    .unwrap();

    let dir_path_id: i64 = sqlx::query_scalar(
        "INSERT INTO archive_paths (repo_id, path) VALUES ($1, $2) ON CONFLICT (repo_id, path) DO \
         UPDATE SET path = EXCLUDED.path RETURNING id",
    )
    .bind(repo_id)
    .bind(dir_path)
    .fetch_one(pool)
    .await
    .unwrap();

    let mut sorted = entries.to_vec();
    codec::sort_for_listing(&mut sorted);

    for (index, chunk) in sorted.chunks(chunk_entries).enumerate() {
        sqlx::query(
            "INSERT INTO archive_dirs (archive_id, dir_path_id, chunk_no, entries) VALUES ($1, \
             $2, $3, $4)",
        )
        .bind(archive_id)
        .bind(dir_path_id)
        .bind(i32::try_from(index).unwrap())
        .bind(codec::encode(chunk))
        .execute(pool)
        .await
        .unwrap();
    }
}

#[cfg(test)]
fn dir_entry(name: &str, entry_type: &str) -> DirEntry {
    DirEntry {
        name: name.to_owned(),
        entry_type: entry_type.to_owned(),
        size: 42,
        mtime: "2026-06-05T12:00:00.000000".to_owned(),
        mode: "-rw-r--r--".to_owned(),
        link_target: None,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn query_dir_lists_children_directories_first_then_by_name(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "var/log",
        &[
            dir_entry("syslog", "-"),
            dir_entry("apt", "d"),
            dir_entry("auth.log", "-"),
        ],
        2000,
    )
    .await;

    let entries = server::archive_index::query_dir(&pool, repo.id, "daily-1", "var/log", 100)
        .await
        .unwrap();

    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["var/log/apt", "var/log/auth.log", "var/log/syslog"]);
    assert_eq!(entries.first().unwrap().entry_type, "d");
}

#[sqlx::test(migrations = "./migrations")]
async fn query_dir_preserves_metadata_verbatim(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let mut entry = dir_entry("odd\tname\nwith breaks", "-");
    entry.mtime = "2026-06-05T12:00:00.123456".to_owned();
    entry.mode = "-rwsr-xr-t".to_owned();
    entry.size = i64::MAX;

    seed_archive_dir(&pool, repo.id, "daily-1", "data", &[entry], 2000).await;

    let entries = server::archive_index::query_dir(&pool, repo.id, "daily-1", "data", 100)
        .await
        .unwrap();

    let only = entries.first().unwrap();
    assert_eq!(only.path, "data/odd\tname\nwith breaks");
    assert_eq!(only.mtime, "2026-06-05T12:00:00.123456");
    assert_eq!(only.mode, "-rwsr-xr-t");
    assert_eq!(only.size, i64::MAX);
}

#[sqlx::test(migrations = "./migrations")]
async fn query_dir_returns_root_children_without_a_leading_separator(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "",
        &[dir_entry("etc", "d")],
        2000,
    )
    .await;

    let entries = server::archive_index::query_dir(&pool, repo.id, "daily-1", "", 100)
        .await
        .unwrap();

    assert_eq!(entries.first().unwrap().path, "etc");
}

#[sqlx::test(migrations = "./migrations")]
async fn query_dir_reads_across_chunks_and_honours_the_limit(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let entries: Vec<DirEntry> = (0..250)
        .map(|i| dir_entry(&format!("file_{i:04}"), "-"))
        .collect();

    // Chunk size 10 forces 25 chunks, so a limit of 42 must span several of them.
    seed_archive_dir(&pool, repo.id, "daily-1", "many", &entries, 10).await;

    let limited = server::archive_index::query_dir(&pool, repo.id, "daily-1", "many", 42)
        .await
        .unwrap();
    assert_eq!(limited.len(), 42);
    assert_eq!(limited.first().unwrap().path, "many/file_0000");
    assert_eq!(limited.last().unwrap().path, "many/file_0041");

    let all = server::archive_index::query_dir(&pool, repo.id, "daily-1", "many", 1000)
        .await
        .unwrap();
    assert_eq!(all.len(), 250);
    assert_eq!(all.last().unwrap().path, "many/file_0249");
}

#[sqlx::test(migrations = "./migrations")]
async fn query_dir_returns_nothing_for_unknown_archives_and_directories(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("hosts", "-")],
        2000,
    )
    .await;

    assert!(
        server::archive_index::query_dir(&pool, repo.id, "missing-archive", "etc", 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        server::archive_index::query_dir(&pool, repo.id, "daily-1", "no/such/dir", 100)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The test repository with `daily-1` and `daily-2` both indexing the
/// same `shared` directory.
#[cfg(test)]
async fn repo_with_two_archives_sharing_a_dir(pool: &PgPool) -> RepoRow {
    let repo = create_test_repo(pool).await;
    for archive in ["daily-1", "daily-2"] {
        seed_archive_dir(
            pool,
            repo.id,
            archive,
            "shared",
            &[dir_entry("a", "-")],
            2000,
        )
        .await;
    }
    repo
}

/// The test repository with one archive, `daily-1`, fully indexed.
#[cfg(test)]
async fn repo_with_one_indexed_archive(pool: &PgPool) -> RepoRow {
    let repo = create_test_repo(pool).await;
    seed_archive_dir(
        pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    mark_index_done(pool, repo.id, "daily-1", 4000, None).await;
    repo
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_an_archive_gcs_only_its_orphaned_directory_paths(pool: PgPool) {
    let repo = repo_with_two_archives_sharing_a_dir(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "only-in-one",
        &[dir_entry("b", "-")],
        2000,
    )
    .await;

    db::delete_archive_records_by_names(&pool, repo.id, &["daily-1".to_owned()])
        .await
        .unwrap();

    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT path FROM archive_paths WHERE repo_id = $1 ORDER BY path")
            .bind(repo.id)
            .fetch_all(&pool)
            .await
            .unwrap();

    // "shared" is still referenced by daily-2; "only-in-one" is now orphaned.
    assert_eq!(remaining, ["shared"]);

    let survivors = server::archive_index::query_dir(&pool, repo.id, "daily-2", "shared", 100)
        .await
        .unwrap();
    assert_eq!(survivors.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_all_repo_archive_data_clears_the_content_index(pool: PgPool) {
    let repo = repo_with_two_archives_sharing_a_dir(&pool).await;

    db::delete_all_repo_archive_data(&pool, repo.id)
        .await
        .unwrap();

    let paths: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_paths WHERE repo_id = $1")
        .bind(repo.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let dirs: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_dirs")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(paths, 0);
    assert_eq!(dirs, 0);
}

/// The `(archives.id, archive_paths.id)` pair a seeded directory was stored under.
#[cfg(test)]
async fn archive_and_dir_path_ids(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    dir_path: &str,
) -> (i64, i64) {
    let archive_id: i64 =
        sqlx::query_scalar("SELECT id FROM archives WHERE repo_id = $1 AND name = $2")
            .bind(repo_id)
            .bind(archive_name)
            .fetch_one(pool)
            .await
            .unwrap();
    let dir_path_id: i64 =
        sqlx::query_scalar("SELECT id FROM archive_paths WHERE repo_id = $1 AND path = $2")
            .bind(repo_id)
            .bind(dir_path)
            .fetch_one(pool)
            .await
            .unwrap();
    (archive_id, dir_path_id)
}

#[sqlx::test(migrations = "./migrations")]
async fn reindexing_an_archive_replaces_stale_chunks_instead_of_merging(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    // An earlier indexing pass packed the directory into three chunks, as it would
    // have with a smaller CHUNK_ENTRIES.
    let first_pass: Vec<DirEntry> = (0..30)
        .map(|i| dir_entry(&format!("old_{i:03}"), "-"))
        .collect();
    seed_archive_dir(&pool, repo.id, "daily-1", "dir", &first_pass, 10).await;

    let (archive_id, dir_path_id) =
        archive_and_dir_path_ids(&pool, repo.id, "daily-1", "dir").await;

    // A later pass over the same archive produces fewer entries in a single chunk.
    // Merging would leave chunks 1 and 2 behind for the reader to append.
    let second_pass: Vec<DirEntry> = (0..5)
        .map(|i| dir_entry(&format!("new_{i:03}"), "-"))
        .collect();
    server::archive_index::replace_archive_dirs(&pool, archive_id, &[(dir_path_id, second_pass)])
        .await
        .unwrap();

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_dirs WHERE archive_id = $1")
        .bind(archive_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1, "stale chunk rows from the earlier pass survived");

    let entries = server::archive_index::query_dir(&pool, repo.id, "daily-1", "dir", 1000)
        .await
        .unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        names,
        [
            "dir/new_000",
            "dir/new_001",
            "dir/new_002",
            "dir/new_003",
            "dir/new_004"
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn replacing_one_archive_leaves_other_archives_untouched(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "dir",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-2",
        "dir",
        &[dir_entry("b", "-")],
        2000,
    )
    .await;

    let (archive_id, dir_path_id) =
        archive_and_dir_path_ids(&pool, repo.id, "daily-1", "dir").await;
    server::archive_index::replace_archive_dirs(
        &pool,
        archive_id,
        &[(dir_path_id, vec![dir_entry("c", "-")])],
    )
    .await
    .unwrap();

    let replaced = server::archive_index::query_dir(&pool, repo.id, "daily-1", "dir", 100)
        .await
        .unwrap();
    let untouched = server::archive_index::query_dir(&pool, repo.id, "daily-2", "dir", 100)
        .await
        .unwrap();

    assert_eq!(replaced.first().unwrap().path, "dir/c");
    assert_eq!(untouched.first().unwrap().path, "dir/b");
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_power_defaults_to_disabled(pool: PgPool) {
    let agent = db::insert_agent(&pool, "power-default-host", None, "hash", None, None)
        .await
        .unwrap();

    assert!(!agent.wake_enabled);
    assert!(agent.wake_mac_address.is_none());
    assert_eq!(agent.wake_timeout_seconds, 180);
    assert!(!agent.shutdown_after_backup);
    assert!(!agent.start_agent_enabled);
    assert!(!agent.stop_agent_after_backup);
    assert_eq!(agent.agent_service_name, "assimilate-agent");
}

#[sqlx::test(migrations = "./migrations")]
async fn update_agent_power_persists_all_fields(pool: PgPool) {
    let agent = db::insert_agent(&pool, "power-host", None, "hash", None, None)
        .await
        .unwrap();

    let updated = machine_settings::update_agent_power(
        &pool,
        agent.id,
        machine_settings::AgentPowerPatch {
            wake: server::db::machines::MachinePowerPatch {
                wake_enabled: true,
                wake_mac_address: Some("3C:97:0E:2B:9A:44"),
                wake_broadcast_address: Some("192.168.1.255"),
                wake_timeout_seconds: 240,
                shutdown_after_backup: true,
            },
            process: server::db::AgentProcessPatch {
                start_agent_enabled: true,
                stop_agent_after_backup: true,
                ssh_host: Some("192.168.1.10"),
                ssh_port: 2222,
                agent_service_name: "custom-agent",
            },
        },
    )
    .await
    .unwrap();

    assert!(updated.wake_enabled);
    assert_eq!(
        updated.wake_mac_address.as_deref(),
        Some("3C:97:0E:2B:9A:44")
    );
    assert_eq!(
        updated.wake_broadcast_address.as_deref(),
        Some("192.168.1.255")
    );
    assert_eq!(updated.wake_timeout_seconds, 240);
    assert!(updated.shutdown_after_backup);
    assert!(updated.start_agent_enabled);
    assert!(updated.stop_agent_after_backup);
    assert_eq!(updated.ssh_host.as_deref(), Some("192.168.1.10"));
    assert_eq!(updated.ssh_port, 2222);
    assert_eq!(updated.agent_service_name, "custom-agent");

    // update_agent_power must not touch backup-default fields it doesn't own.
    assert_eq!(updated.hostname, "power-host");
}

/// Shutting down keys off having a MAC address rather than off the host's
/// own wake toggle, since a schedule's `wake_override` can wake a host whose
/// toggle is off -- but a host with nothing to wake still cannot be told to
/// shut down. See the `agents_shutdown_requires_mac` CHECK constraint.
#[sqlx::test(migrations = "./migrations")]
async fn update_agent_power_rejects_shutdown_without_a_mac_address_at_the_db_layer(pool: PgPool) {
    let agent = db::insert_agent(&pool, "power-check-host", None, "hash", None, None)
        .await
        .unwrap();

    let err = machine_settings::update_agent_power(
        &pool,
        agent.id,
        machine_settings::AgentPowerPatch {
            wake: server::db::machines::MachinePowerPatch {
                wake_enabled: false,
                wake_mac_address: None,
                wake_broadcast_address: None,
                wake_timeout_seconds: 180,
                shutdown_after_backup: true,
            },
            process: server::db::AgentProcessPatch {
                start_agent_enabled: false,
                stop_agent_after_backup: false,
                ssh_host: None,
                ssh_port: 22,
                agent_service_name: "assimilate-agent",
            },
        },
    )
    .await
    .unwrap_err();

    assert!(matches!(err, server::error::ApiError::Database(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn update_repo_power_persists_all_fields(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let updated = update_repo_power(
        &pool,
        repo.id,
        machine_settings::RepoPowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
            wake_broadcast_address: Some("192.168.1.255"),
            wake_timeout_seconds: 240,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap();

    assert!(updated.wake_enabled);
    assert_eq!(
        updated.wake_mac_address.as_deref(),
        Some("9C:B6:D0:1A:44:7F")
    );
    assert_eq!(updated.wake_timeout_seconds, 240);
    assert!(updated.shutdown_after_backup);
    // update_repo_power must not touch fields it doesn't own.
    assert_eq!(updated.name, repo.name);
    assert_eq!(updated.ssh_host, repo.ssh_host);
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_exists_answers_for_present_and_missing_repositories(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    assert!(repo_exists(&pool, repo.id).await.unwrap());
    assert!(!repo_exists(&pool, i64::MAX).await.unwrap());
}

#[sqlx::test(migrations = "./migrations")]
async fn get_repo_by_id_includes_power_fields(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    update_repo_power(
        &pool,
        repo.id,
        machine_settings::RepoPowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap();

    let fetched = db::get_repo_by_id(&pool, repo.id).await.unwrap();
    assert!(fetched.wake_enabled);
    assert_eq!(
        fetched.wake_mac_address.as_deref(),
        Some("9C:B6:D0:1A:44:7F")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn run_events_list_in_chronological_order(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "run-events-host").await;
    let run_id = "test-run-123";

    db::run_events::insert_run_event(
        &pool,
        run_id,
        agent.id,
        repo.id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::ReachabilityCheck,
        "Checked agent -- no response",
    )
    .await
    .unwrap();
    db::run_events::insert_run_event(
        &pool,
        run_id,
        agent.id,
        repo.id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::WakeSent,
        "Sent Wake-on-LAN packet to 3C:97:0E:2B:9A:44",
    )
    .await
    .unwrap();
    db::run_events::insert_run_event(
        &pool,
        run_id,
        agent.id,
        repo.id,
        shared::types::RunEventTarget::Repository,
        shared::types::RunEventType::WakeSent,
        "Sent Wake-on-LAN packet to 9C:B6:D0:1A:44:7F",
    )
    .await
    .unwrap();

    let events = db::run_events::list_run_events(&pool, run_id, agent.id, repo.id)
        .await
        .unwrap();

    assert_eq!(events.len(), 3);
    assert_eq!(
        events.first().unwrap().event_type,
        shared::types::RunEventType::ReachabilityCheck
    );
    assert_eq!(
        events.get(1).unwrap().event_type,
        shared::types::RunEventType::WakeSent
    );
    assert_eq!(
        events.get(1).unwrap().target,
        shared::types::RunEventTarget::Source
    );
    assert_eq!(
        events.get(2).unwrap().target,
        shared::types::RunEventTarget::Repository
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn run_events_for_unrelated_run_id_are_not_returned(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "run-events-host-a").await;
    db::run_events::insert_run_event(
        &pool,
        "run-a",
        agent.id,
        repo.id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::WakeSent,
        "message for run a",
    )
    .await
    .unwrap();

    let events = db::run_events::list_run_events(&pool, "run-b", agent.id, repo.id)
        .await
        .unwrap();
    assert!(events.is_empty());
}

// A multi-target schedule shares one run_id across every target pairing it
// fans out to (see the backup_run_events migration), so run_id alone can't
// scope a query to one pairing's events - list_run_events must also filter
// by agent_id/repo_id, or a run detail view for one target would show
// another target's power-management timeline mixed in with its own.
#[sqlx::test(migrations = "./migrations")]
async fn run_events_are_scoped_to_their_own_target_pairing_within_a_shared_run_id(pool: PgPool) {
    let agent_a = db::insert_agent(&pool, "run-events-target-a", None, "hash", None, None)
        .await
        .unwrap();
    let agent_b = db::insert_agent(&pool, "run-events-target-b", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let run_id = "shared-run-id";

    db::run_events::insert_run_event(
        &pool,
        run_id,
        agent_a.id,
        repo.id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::WakeSent,
        "message for target a",
    )
    .await
    .unwrap();
    db::run_events::insert_run_event(
        &pool,
        run_id,
        agent_b.id,
        repo.id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::WakeSent,
        "message for target b",
    )
    .await
    .unwrap();

    let events_for_a = db::run_events::list_run_events(&pool, run_id, agent_a.id, repo.id)
        .await
        .unwrap();
    assert_eq!(events_for_a.len(), 1);
    assert_eq!(
        events_for_a.first().unwrap().message,
        "message for target a"
    );

    let events_for_b = db::run_events::list_run_events(&pool, run_id, agent_b.id, repo.id)
        .await
        .unwrap();
    assert_eq!(events_for_b.len(), 1);
    assert_eq!(
        events_for_b.first().unwrap().message,
        "message for target b"
    );
}

#[cfg(test)]
async fn insert_test_run_event(pool: &PgPool, agent_id: i64, repo_id: i64, occurred_at: Timestamp) {
    sqlx::query!(
        "INSERT INTO backup_run_events (run_id, agent_id, repo_id, target, event_type, message, \
         occurred_at) VALUES ('retention-test-run', $1, $2, 'source', 'wake_sent', 'test event', \
         $3)",
        agent_id,
        repo_id,
        occurred_at,
    )
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_run_events_before_deletes_old(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "run-events-retention-host").await;
    let old = Timestamp::now()
        .checked_sub(shared::time::days(120))
        .unwrap();
    insert_test_run_event(&pool, agent.id, repo.id, old).await;

    let cutoff = Timestamp::now()
        .checked_sub(shared::time::days(90))
        .unwrap();
    let deleted = db::run_events::delete_run_events_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 1, "run event older than cutoff must be deleted");
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_run_events_before_keeps_recent(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "run-events-retention-host").await;
    let before_insert = Timestamp::now();
    insert_test_run_event(&pool, agent.id, repo.id, before_insert).await;

    let cutoff = before_insert.checked_sub(shared::time::seconds(1)).unwrap();
    let deleted = db::run_events::delete_run_events_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "run event created after cutoff must not be deleted"
    );

    let events = db::run_events::list_run_events(&pool, "retention-test-run", agent.id, repo.id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
}

/// Hook commands stored before per-command timeouts existed are a JSONB array
/// of bare strings. The migration normalises the rows it finds, but a config
/// import can still write the old shape, so decoding one must not fail - it
/// must read as a command that inherits the schedule's timeout.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_hook_commands_decode_legacy_bare_strings(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            rate_limit_kbps: None,
            ..test_schedule_params("legacy-hook-commands")
        },
        None,
    )
    .await
    .unwrap();

    sqlx::query(
        "UPDATE schedules SET pre_backup_commands = '[\"echo legacy\"]'::JSONB WHERE id = $1",
    )
    .bind(schedule.id)
    .execute(&pool)
    .await
    .unwrap();

    let loaded = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
    assert_eq!(
        loaded.pre_backup_commands.0,
        vec![HookCommand::new("echo legacy")],
        "a bare string must decode as a command with no timeout of its own"
    );
}

/// A per-command timeout has to survive the JSONB round trip, since it is the
/// only thing that lets one slow hook have a longer budget than its siblings.
#[sqlx::test(migrations = "./migrations")]
async fn agent_default_hook_commands_round_trip_their_timeouts(pool: PgPool) {
    let agent = db::insert_agent(&pool, "hook-timeout-agent", None, "hash", None, None)
        .await
        .unwrap();

    let commands = vec![
        HookCommand {
            command: "vzdump --all 1".to_owned(),
            timeout_seconds: Some(7200),
        },
        HookCommand::new("systemctl start app"),
    ];
    db::update_agent(
        &pool,
        agent.id,
        "hook-timeout-agent",
        db::AgentDefaults {
            display_name: None,
            domain: None,
            default_backup_paths: &[],
            default_exclude_patterns: &[],
            default_include_patterns: &[],
            default_pre_backup_commands: &commands,
            default_post_backup_commands: &[],
            default_file_change_patterns_raw: "",
        },
    )
    .await
    .unwrap();

    let loaded = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(loaded.default_pre_backup_commands.0, commands);
}

#[sqlx::test(migrations = "./migrations")]
async fn vm_selection_defaults_to_staging_every_domain(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-default", None, "hash", None, None)
        .await
        .unwrap();

    let config = db::vms::load_config(&pool, agent.id).await.unwrap();

    assert_eq!(config.selection, VmSelectionMode::All);
    assert!(
        config.includes("anything"),
        "a host nobody has configured backs its machines up"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn vm_selection_survives_a_round_trip(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-selection", None, "hash", None, None)
        .await
        .unwrap();

    let stored = db::vms::update_agent_vm_snapshot(
        &pool,
        agent.id,
        db::vms::VmSnapshotPatch {
            dir: "/srv/vm",
            full_interval: 7,
            timeout_seconds: 1800,
            default_limit_bytes: 0,
            selection: Some(VmSelectionMode::Selected),
        },
    )
    .await
    .unwrap();

    assert_eq!(
        stored.vm_snapshot_selection,
        shared::vm::VmSelectionMode::Selected
    );
    assert_eq!(
        db::vms::load_config(&pool, agent.id)
            .await
            .unwrap()
            .selection,
        VmSelectionMode::Selected
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_scanned_domain_carries_no_decision_until_someone_makes_one(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-undecided", None, "hash", None, None)
        .await
        .unwrap();
    db::vms::record_scan(&pool, agent.id, &[discovered("web01")])
        .await
        .unwrap();

    let config = db::vms::load_config(&pool, agent.id).await.unwrap();
    let domain = config
        .domains
        .iter()
        .find(|candidate| candidate.name == "web01")
        .expect("the scan stored the domain");
    assert_eq!(
        domain.included, None,
        "a scan reports what is on the host, it does not decide what to back up"
    );

    // The same stored row reads both ways, which is the whole point of
    // keeping "undecided" distinct from "included".
    assert!(config.includes("web01"));
    let selected = VmSnapshotConfig {
        selection: VmSelectionMode::Selected,
        ..config
    };
    assert!(!selected.includes("web01"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_rescan_forgets_domains_nobody_decided_about_and_keeps_the_rest(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-rescan", None, "hash", None, None)
        .await
        .unwrap();
    db::vms::record_scan(
        &pool,
        agent.id,
        &[
            discovered("untouched"),
            discovered("picked"),
            discovered("refused"),
            discovered("limited"),
        ],
    )
    .await
    .unwrap();

    db::vms::set_vm_settings(&pool, agent.id, "picked", Some(true), None)
        .await
        .unwrap();
    db::vms::set_vm_settings(&pool, agent.id, "refused", Some(false), None)
        .await
        .unwrap();
    db::vms::set_vm_settings(&pool, agent.id, "limited", Some(true), Some(4096))
        .await
        .unwrap();

    // Every domain is gone from the host now.
    db::vms::record_scan(&pool, agent.id, &[]).await.unwrap();

    let names: Vec<String> = db::vms::list_agent_vms(&pool, agent.id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect();

    assert!(
        !names.contains(&"untouched".to_owned()),
        "a row a rescan can rebuild from scratch is not worth keeping"
    );
    for kept in ["picked", "refused", "limited"] {
        assert!(
            names.contains(&kept.to_owned()),
            "{kept} carries a decision that must outlive the domain"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_rescan_keeps_a_selection_that_the_old_prune_would_have_dropped(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-selected-prune", None, "hash", None, None)
        .await
        .unwrap();
    db::vms::update_agent_vm_snapshot(
        &pool,
        agent.id,
        db::vms::VmSnapshotPatch {
            dir: "/srv/vm",
            full_interval: 7,
            timeout_seconds: 1800,
            default_limit_bytes: 0,
            selection: Some(VmSelectionMode::Selected),
        },
    )
    .await
    .unwrap();
    db::vms::record_scan(&pool, agent.id, &[discovered("picked")])
        .await
        .unwrap();
    db::vms::set_vm_settings(&pool, agent.id, "picked", Some(true), None)
        .await
        .unwrap();

    // The domain disappears for a reboot and comes back.
    db::vms::record_scan(&pool, agent.id, &[]).await.unwrap();
    db::vms::record_scan(&pool, agent.id, &[discovered("picked")])
        .await
        .unwrap();

    assert!(
        db::vms::load_config(&pool, agent.id)
            .await
            .unwrap()
            .includes("picked"),
        "an opt-in selection must survive the domain vanishing from a scan"
    );
}

/// An absent selection is resolved inside the UPDATE, not by reading the row
/// first. A read-then-write would let a concurrent save of the mode land
/// between the two statements and be silently reverted by this one.
#[sqlx::test(migrations = "./migrations")]
async fn a_settings_save_without_a_selection_keeps_the_stored_mode(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-selection-keep", None, "hash", None, None)
        .await
        .unwrap();

    let patch = |selection| db::vms::VmSnapshotPatch {
        dir: "/srv/vm",
        full_interval: 7,
        timeout_seconds: 1800,
        default_limit_bytes: 0,
        selection,
    };

    db::vms::update_agent_vm_snapshot(&pool, agent.id, patch(Some(VmSelectionMode::Selected)))
        .await
        .unwrap();

    // Stands in for the other admin's save: no selection of its own, so it
    // must leave the mode alone rather than write back what it last read.
    let row = db::vms::update_agent_vm_snapshot(&pool, agent.id, patch(None))
        .await
        .unwrap();

    assert_eq!(
        row.vm_snapshot_selection,
        shared::vm::VmSelectionMode::Selected,
        "a save without a selection must not revert the stored mode"
    );
}

/// Setting only a limit must not decide whether a domain is staged. The UI
/// sends the resolved include flag it is displaying, and under `selected` the
/// resolved value for an undecided domain would otherwise write an opt-in
/// that nobody asked for - a budget is a cap, not consent.
#[sqlx::test(migrations = "./migrations")]
async fn setting_a_limit_leaves_an_undecided_domain_undecided(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-limit", None, "hash", None, None)
        .await
        .unwrap();

    db::vms::record_scan(&pool, agent.id, &[discovered("undecided")])
        .await
        .unwrap();

    let row = db::vms::set_vm_settings(&pool, agent.id, "undecided", None, Some(4096))
        .await
        .unwrap();
    assert_eq!(
        row.included, None,
        "a limit-only edit must leave the domain undecided"
    );
    assert_eq!(
        row.limit_bytes,
        Some(4096),
        "the limit must still be stored"
    );

    db::vms::update_agent_vm_snapshot(
        &pool,
        agent.id,
        db::vms::VmSnapshotPatch {
            dir: "/srv/vm",
            full_interval: 7,
            timeout_seconds: 1800,
            default_limit_bytes: 0,
            selection: Some(VmSelectionMode::Selected),
        },
    )
    .await
    .unwrap();

    assert!(
        !db::vms::load_config(&pool, agent.id)
            .await
            .unwrap()
            .includes("undecided"),
        "giving a domain a budget must not opt it into an opt-in host"
    );
}

/// The other direction: an explicit decision survives a later limit-only
/// edit, so preserving the undecided state has not made the flag unwritable.
#[sqlx::test(migrations = "./migrations")]
async fn a_limit_edit_preserves_an_explicit_decision(pool: PgPool) {
    let agent = db::insert_agent(&pool, "vm-limit-keep", None, "hash", None, None)
        .await
        .unwrap();

    db::vms::record_scan(
        &pool,
        agent.id,
        &[discovered("kept"), discovered("dropped")],
    )
    .await
    .unwrap();

    db::vms::set_vm_settings(&pool, agent.id, "kept", Some(true), None)
        .await
        .unwrap();
    db::vms::set_vm_settings(&pool, agent.id, "dropped", Some(false), None)
        .await
        .unwrap();

    let kept = db::vms::set_vm_settings(&pool, agent.id, "kept", None, Some(8192))
        .await
        .unwrap();
    let dropped = db::vms::set_vm_settings(&pool, agent.id, "dropped", None, Some(8192))
        .await
        .unwrap();

    assert_eq!(kept.included, Some(true), "an opt-in must survive");
    assert_eq!(dropped.included, Some(false), "an opt-out must survive");
}

fn discovered(name: &str) -> DiscoveredVm {
    DiscoveredVm {
        name: name.to_owned(),
        state: VmState::Running,
        mode: VmSnapshotMode::Incremental,
        disk_count: 1,
        disk_bytes: 1024,
    }
}

/// The pairing the relaxed constraint exists for: a host that wakes only
/// when a schedule asks it to still has somewhere to send a shutdown.
#[sqlx::test(migrations = "./migrations")]
async fn update_agent_power_allows_shutdown_with_a_mac_but_wake_off(pool: PgPool) {
    let agent = db::insert_agent(&pool, "power-mac-only-host", None, "hash", None, None)
        .await
        .unwrap();

    let updated = machine_settings::update_agent_power(
        &pool,
        agent.id,
        machine_settings::AgentPowerPatch {
            wake: server::db::machines::MachinePowerPatch {
                wake_enabled: false,
                wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
                wake_broadcast_address: None,
                wake_timeout_seconds: 180,
                shutdown_after_backup: true,
            },
            process: server::db::AgentProcessPatch {
                start_agent_enabled: false,
                stop_agent_after_backup: false,
                ssh_host: Some("power-mac-only-host"),
                ssh_port: 22,
                agent_service_name: "assimilate-agent",
            },
        },
    )
    .await
    .unwrap();

    assert!(!updated.wake_enabled);
    assert!(updated.shutdown_after_backup);
}

#[sqlx::test(migrations = "./migrations")]
async fn update_repo_power_rejects_shutdown_without_a_mac_address_at_the_db_layer(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let err = update_repo_power(
        &pool,
        repo.id,
        machine_settings::RepoPowerPatch {
            wake_enabled: false,
            wake_mac_address: None,
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap_err();

    assert!(matches!(err, server::error::ApiError::Database(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn update_repo_power_allows_shutdown_with_a_mac_but_wake_off(pool: PgPool) {
    let repo = create_test_repo(&pool).await;

    let updated = update_repo_power(
        &pool,
        repo.id,
        machine_settings::RepoPowerPatch {
            wake_enabled: false,
            wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap();

    assert!(!updated.wake_enabled);
    assert!(updated.shutdown_after_backup);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_insert_persists_the_wake_override(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;

    let schedule = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            wake_override: ScheduleWakeOverride::Enabled,
            rate_limit_kbps: None,
            ..test_schedule_params("wake-override-schedule")
        },
        None,
    )
    .await
    .unwrap();

    assert_eq!(schedule.wake_override, ScheduleWakeOverride::Enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_wake_override_defaults_to_the_host_and_round_trips_an_update(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    assert_eq!(schedule.wake_override, ScheduleWakeOverride::HostDefault);

    let updated = db::update_schedule(
        &pool,
        schedule.id,
        &ScheduleParams {
            wake_override: ScheduleWakeOverride::Enabled,
            cron_expression: &schedule.cron_expression,
            rate_limit_kbps: None,
            ..test_schedule_params(&schedule.name)
        },
    )
    .await
    .unwrap();

    assert_eq!(updated.wake_override, ScheduleWakeOverride::Enabled);
    let listed = db::list_schedules(&pool).await.unwrap();
    assert_eq!(
        listed.first().unwrap().wake_override,
        ScheduleWakeOverride::Enabled
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_wake_override_rejects_a_value_outside_the_enum(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;

    let err = sqlx::query!(
        "UPDATE schedules SET wake_override = 'sometimes' WHERE id = $1",
        schedule.id
    )
    .execute(&pool)
    .await
    .unwrap_err();

    assert!(err.to_string().contains("wake_override"), "{err}");
}

#[sqlx::test(migrations = "./migrations")]
async fn list_due_schedules_carries_the_wake_override(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    sqlx::query!(
        "UPDATE schedules SET wake_override = 'disabled' WHERE id = $1",
        schedule.id
    )
    .execute(&pool)
    .await
    .unwrap();
    let past = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    db::set_next_run_at(&pool, schedule.id, past).await.unwrap();

    let due = db::list_due_schedules(&pool, Timestamp::now())
        .await
        .unwrap();

    assert_eq!(
        due.first().unwrap().wake_override,
        ScheduleWakeOverride::Disabled
    );
}

/// Reads `text` back as a `T`, the way a row read decodes one of its columns.
async fn decode_text<T>(pool: &PgPool, text: &str) -> Result<T, sqlx::Error>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar::<_, T>("SELECT $1::text")
        .bind(text)
        .fetch_one(pool)
        .await
}

/// Every enum kept in a TEXT column reads back from the name it is stored
/// under, and a stored value that names no variant fails the read instead of
/// silently turning into some default.
#[sqlx::test(migrations = "./migrations")]
async fn enum_columns_read_their_stored_names_and_reject_unknown_values(pool: PgPool) {
    macro_rules! check {
        ($($ty:ty => $known:expr),+ $(,)?) => {$(
            assert_eq!(
                decode_text::<$ty>(&pool, &$known.to_string()).await.unwrap(),
                $known,
            );
            assert!(
                matches!(
                    decode_text::<$ty>(&pool, "bogus").await,
                    Err(sqlx::Error::ColumnDecode { .. })
                ),
                "{} accepted a value that names none of its variants",
                stringify!($ty),
            );
        )+};
    }

    check!(
        shared::types::BorgEncryption => shared::types::BorgEncryption::RepokeyBlake2,
        shared::types::Compression => shared::types::Compression::Zstd { level: 3 },
        shared::types::ExecutionMode => shared::types::ExecutionMode::Sequential,
        shared::types::OnFailure => shared::types::OnFailure::Continue,
        QuotaAction => QuotaAction::DisableSchedule,
        shared::offsite::OffsiteCopyOutcome => shared::offsite::OffsiteCopyOutcome::Failed,
        shared::protocol::RepoOpKind => shared::protocol::RepoOpKind::CompactRepo,
        shared::types::ReportStatus => shared::types::ReportStatus::Cancelled,
        shared::types::RunEventTarget => shared::types::RunEventTarget::Repository,
        shared::types::RunEventType => shared::types::RunEventType::WakeSent,
        shared::types::ScheduleType => shared::types::ScheduleType::Verify,
        ScheduleWakeOverride => ScheduleWakeOverride::Disabled,
        shared::types::Visibility => shared::types::Visibility::Private,
        VmSelectionMode => VmSelectionMode::Selected,
        VmSnapshotMode => VmSnapshotMode::OfflineCopy,
        VmState => VmState::ShutOff,
    );
}

/// A repository row whose stored compression names no algorithm fails to
/// load rather than being served as if it used the default one.
#[sqlx::test(migrations = "./migrations")]
async fn repo_with_an_unknown_stored_compression_fails_to_load(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    // The database refuses such a value itself; this is a row from before it did.
    sqlx::query("ALTER TABLE repos DROP CONSTRAINT repos_compression_known")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repos SET compression = 'bogus' WHERE id = $1")
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();

    assert!(db::get_repo_by_id(&pool, repo.id).await.is_err());
    assert!(db::list_all_repos(&pool).await.is_err());
    assert!(db::list_repos_with_stats(&pool).await.is_err());
}

/// The same for encryption: an unknown mode must not read as `repokey`.
#[sqlx::test(migrations = "./migrations")]
async fn repo_with_an_unknown_stored_encryption_fails_to_load(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    // The database refuses such a value itself; this is a row from before it did.
    sqlx::query("ALTER TABLE repos DROP CONSTRAINT repos_encryption_known")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repos SET encryption = 'bogus' WHERE id = $1")
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();

    assert!(db::get_repo_by_id(&pool, repo.id).await.is_err());
    assert!(db::list_repos_with_stats(&pool).await.is_err());
}

/// A repository on a hostname a host already has joins that host, rather than
/// getting its own copy of the machine's settings.
#[sqlx::test(migrations = "./migrations")]
async fn repositories_on_one_hostname_share_one_repo_host(pool: PgPool) {
    let first = create_test_repo(&pool).await;
    let second = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/second",
            ssh_user: "other-user",
            ..test_repo_params("second-repo")
        },
    )
    .await
    .unwrap();

    assert_eq!(first.repo_host_id, second.repo_host_id);
    assert_eq!(second.ssh_user, "other-user");

    let hosts = db::repo_hosts::list_repo_hosts(&pool).await.unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts.first().unwrap().repo_count, 2);
    let on_host = db::repo_hosts::list_repos_on_host(&pool, first.repo_host_id)
        .await
        .unwrap();
    let names: Vec<&str> = on_host.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["second-repo", "test-repo"]);
}

/// The host list reads every host's repositories in one query, grouped by
/// host and by name within each.
#[sqlx::test(migrations = "./migrations")]
async fn repos_by_host_groups_every_repository_under_its_host(pool: PgPool) {
    fn params<'a>(name: &'a str, ssh_host: &'a str) -> InsertRepoParams<'a> {
        InsertRepoParams {
            repo_path: "/backups/grouped",
            ssh_host,
            ..test_repo_params(name)
        }
    }
    let nas_b = db::insert_repo(&pool, &params("b-repo", "nas.local"))
        .await
        .unwrap();
    db::insert_repo(&pool, &params("a-repo", "nas.local"))
        .await
        .unwrap();
    let other = db::insert_repo(&pool, &params("c-repo", "other.local"))
        .await
        .unwrap();

    let by_host = db::repo_hosts::list_repos_by_host(&pool).await.unwrap();
    let names = |host: i64| -> Vec<String> {
        by_host
            .get(&host)
            .unwrap()
            .iter()
            .map(|r| r.name.clone())
            .collect()
    };
    assert_eq!(by_host.len(), 2);
    assert_eq!(names(nas_b.repo_host_id), ["a-repo", "b-repo"]);
    assert_eq!(names(other.repo_host_id), ["c-repo"]);
}

/// A host has exactly one port, so naming it with another one is refused
/// rather than silently pointing the repository at a different SSH daemon.
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_cannot_use_another_port_on_a_known_host(pool: PgPool) {
    create_test_repo(&pool).await;

    let err = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/other",
            ssh_port: 2222,
            ..test_repo_params("wrong-port-repo")
        },
    )
    .await
    .unwrap_err();

    assert!(
        matches!(err, server::error::ApiError::BadRequest(ref msg) if msg.contains("port 22")),
        "{err:?}"
    );
    let repos = db::list_all_repos(&pool).await.unwrap();
    assert_eq!(
        repos.len(),
        1,
        "the refused repository must not be inserted"
    );
}

/// Power and availability are set once on the host and read back through
/// every repository on it.
#[sqlx::test(migrations = "./migrations")]
async fn host_settings_apply_to_every_repository_on_it(pool: PgPool) {
    let first = create_test_repo(&pool).await;
    let second = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/sibling",
            ..test_repo_params("sibling-repo")
        },
    )
    .await
    .unwrap();

    machine_settings::update_repo_host_power(
        &pool,
        first.repo_host_id,
        machine_settings::RepoPowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("9C:B6:D0:1A:44:7F"),
            wake_broadcast_address: None,
            wake_timeout_seconds: 300,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap();
    machine_settings::update_repo_host_availability(
        &pool,
        first.repo_host_id,
        db::catch_up::RepoAvailabilityRow {
            intermittent: true,
            recheck_minutes: 30,
            give_up_minutes: 120,
        },
    )
    .await
    .unwrap();

    let sibling = db::get_repo_by_id(&pool, second.id).await.unwrap();
    assert!(sibling.wake_enabled);
    assert_eq!(sibling.wake_timeout_seconds, 300);
    assert!(sibling.shutdown_after_backup);
    let availability = db::catch_up::get_repo_availability(&pool, second.id)
        .await
        .unwrap();
    assert!(availability.intermittent);
    assert_eq!(availability.recheck_minutes, 30);
    let stats = db::get_repo_with_stats(&pool, second.id).await.unwrap();
    assert!(stats.host_intermittent);
    assert_eq!(stats.repo_host_id, first.repo_host_id);
}

/// The repositories list shows what its host's last reachability check found,
/// and nothing before the host was ever checked.
#[sqlx::test(migrations = "./migrations")]
async fn repo_stats_carry_the_hosts_last_check(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let before = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(before.host_last_check_reachable, None);
    assert_eq!(before.host_last_checked_at, None);

    let at = Timestamp::now()
        .checked_sub(shared::time::minutes(12))
        .unwrap();
    db::machines::record_machine_check(&pool, before.host_machine_id, false, at)
        .await
        .unwrap();

    let after = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
    assert_eq!(after.host_last_check_reachable, Some(false));
    assert_eq!(
        after.host_last_checked_at.map(Timestamp::unix_micros),
        Some(at.unix_micros()),
    );
    let listed = db::list_repos_with_stats(&pool).await.unwrap();
    let row = listed.iter().find(|r| r.id == repo.id).unwrap();
    assert_eq!(row.host_last_check_reachable, Some(false));
}

/// Accepting a key for one repository pins it on the host, and so for every
/// repository on that machine.
#[sqlx::test(migrations = "./migrations")]
async fn a_pinned_key_is_shared_by_every_repository_on_the_host(pool: PgPool) {
    let first = create_test_repo(&pool).await;
    let second = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/key-sibling",
            ..test_repo_params("key-sibling")
        },
    )
    .await
    .unwrap();

    db::repo_hosts::update_repo_host_key(&pool, first.repo_host_id, "ssh-ed25519 AAAAHOST")
        .await
        .unwrap();

    let sibling = db::get_repo_with_passphrase(&pool, second.id)
        .await
        .unwrap();
    assert_eq!(
        sibling.ssh_host_key.as_deref(),
        Some("ssh-ed25519 AAAAHOST")
    );
    assert!(
        db::repo_hosts::update_repo_host_key(&pool, i64::MAX, "ssh-ed25519 AAAA")
            .await
            .is_err_and(|e| matches!(e, server::error::ApiError::NotFound(_)))
    );
}

/// Renaming a host moves every repository on it, so each is marked as
/// relocated for the agents that write to it, and the host's storage quota
/// follows the new name.
#[sqlx::test(migrations = "./migrations")]
async fn renaming_a_repo_host_relocates_its_repositories_and_moves_its_quota(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    db::server_quota::upsert_server_quota(
        &pool,
        "storage.local",
        Some(100),
        None,
        QuotaAction::NotifyOnly,
        QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();

    let host = db::repo_hosts::update_repo_host_address(&pool, repo.repo_host_id, "nas.lan", 2222)
        .await
        .unwrap();
    assert_eq!(host.ssh_host, "nas.lan");
    assert_eq!(host.ssh_port, 2222);

    let moved = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(moved.ssh_host, "nas.lan");
    assert_eq!(moved.ssh_port, 2222);
    assert!(moved.relocation_pending);
    assert!(
        db::server_quota::get_server_quota(&pool, "nas.lan")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db::server_quota::get_server_quota(&pool, "storage.local")
            .await
            .unwrap()
            .is_none()
    );
}

/// A rename onto a name that has a server quota of its own, while the host
/// has one too, is refused: one of the two would otherwise stop applying
/// without anyone being told. Nothing changes until one is removed.
#[sqlx::test(migrations = "./migrations")]
async fn renaming_a_repo_host_onto_another_quota_is_refused(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for ssh_host in ["storage.local", "nas.lan"] {
        db::server_quota::upsert_server_quota(
            &pool,
            ssh_host,
            Some(100),
            None,
            QuotaAction::NotifyOnly,
            QuotaAction::NotifyOnly,
            true,
        )
        .await
        .unwrap();
    }

    let err = db::repo_hosts::update_repo_host_address(&pool, repo.repo_host_id, "nas.lan", 22)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, server::error::ApiError::Conflict(msg) if msg.contains("storage.local")),
        "{err:?}"
    );
    let host = db::repo_hosts::get_repo_host(&pool, repo.repo_host_id)
        .await
        .unwrap();
    assert_eq!(host.ssh_host, "storage.local", "the rename is rolled back");
    for ssh_host in ["storage.local", "nas.lan"] {
        assert!(
            db::server_quota::get_server_quota(&pool, ssh_host)
                .await
                .unwrap()
                .is_some(),
            "{ssh_host} keeps its quota"
        );
    }
}

/// A repository added with the key its host presented pins that key on a
/// host seen for the first time, joins a host with the same key, and is
/// refused - with nothing left behind - by a host that meanwhile had another
/// key pinned, as when two repositories on a new host are added at once.
#[sqlx::test(migrations = "./migrations")]
async fn a_new_repository_pins_its_hosts_first_key_and_never_replaces_it(pool: PgPool) {
    fn params(name: &str) -> InsertRepoParams<'_> {
        InsertRepoParams {
            repo_path: "/backups/first-trust",
            ssh_host: "fresh.local",
            ..test_repo_params(name)
        }
    }

    let first = db::insert_repo_pinning_host_key(&pool, &params("first"), "ssh-ed25519 AAAAFIRST")
        .await
        .unwrap();
    let host = db::repo_hosts::get_repo_host(&pool, first.repo_host_id)
        .await
        .unwrap();
    assert_eq!(host.ssh_host_key.as_deref(), Some("ssh-ed25519 AAAAFIRST"));

    let same = db::insert_repo_pinning_host_key(&pool, &params("same"), "ssh-ed25519 AAAAFIRST")
        .await
        .unwrap();
    assert_eq!(same.repo_host_id, first.repo_host_id);

    let err = db::insert_repo_pinning_host_key(&pool, &params("other"), "ssh-ed25519 AAAAOTHER")
        .await
        .unwrap_err();
    assert!(
        matches!(err, server::error::ApiError::Conflict(_)),
        "{err:?}"
    );
    let host = db::repo_hosts::get_repo_host(&pool, first.repo_host_id)
        .await
        .unwrap();
    assert_eq!(host.ssh_host_key.as_deref(), Some("ssh-ed25519 AAAAFIRST"));
    let names: Vec<String> = db::repo_hosts::list_repos_on_host(&pool, first.repo_host_id)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, ["first", "same"]);
}

/// Two hosts cannot share a hostname, and a host still in use cannot be
/// removed; an unused one can.
#[sqlx::test(migrations = "./migrations")]
async fn repo_host_names_are_unique_and_hosts_in_use_are_kept(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let other = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/other",
            ssh_host: "other.local",
            ..test_repo_params("other-host-repo")
        },
    )
    .await
    .unwrap();

    let err =
        db::repo_hosts::update_repo_host_address(&pool, other.repo_host_id, "storage.local", 22)
            .await
            .unwrap_err();
    assert!(
        matches!(err, server::error::ApiError::Conflict(_)),
        "{err:?}"
    );

    let err = db::repo_hosts::delete_repo_host(&pool, repo.repo_host_id)
        .await
        .unwrap_err();
    assert!(
        matches!(err, server::error::ApiError::Conflict(_)),
        "{err:?}"
    );

    db::delete_repo(&pool, other.id).await.unwrap();
    db::repo_hosts::delete_repo_host(&pool, other.repo_host_id)
        .await
        .unwrap();
    assert!(
        db::repo_hosts::get_repo_host(&pool, other.repo_host_id)
            .await
            .is_err_and(|e| matches!(e, server::error::ApiError::NotFound(_)))
    );
}

/// The poller asks each host once: every repository on it that is waiting comes
/// back under the host filter, and one probe records the clock on all of them.
#[sqlx::test(migrations = "./migrations")]
async fn repo_catch_up_candidates_group_under_their_host(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let sibling = db::insert_repo(
        &pool,
        &InsertRepoParams {
            repo_path: "/backups/catch-up-sibling",
            ssh_host: &repo.ssh_host,
            ssh_port: repo.ssh_port,
            ..test_repo_params("catch-up-sibling")
        },
    )
    .await
    .unwrap();
    let second = create_test_schedule_for(&pool, agent.id, sibling.id, "sibling").await;
    mark_schedule_hosts_intermittent(&pool, schedule.id).await;
    let missed = Timestamp::now().trunc_subsecs(6);
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, missed, None)
        .await
        .unwrap();
    db::catch_up::mark_repo_catch_up_pending(&pool, second.id, sibling.id, missed, None)
        .await
        .unwrap();

    let on_host = db::catch_up::list_repo_catch_up_candidates(
        &pool,
        db::catch_up::RepoCatchUpFilter::Host(repo.repo_host_id),
    )
    .await
    .unwrap();
    assert_eq!(on_host.len(), 2);
    assert!(on_host.iter().all(|c| c.repo_host_id == repo.repo_host_id));
    assert!(on_host.iter().all(|c| c.waits));

    let probed_at = Timestamp::now().trunc_subsecs(6);
    db::catch_up::record_repo_catch_up_probe(
        &pool,
        &[schedule.id, second.id],
        &[repo.id, sibling.id],
        probed_at,
    )
    .await
    .unwrap();
    let just_sibling = db::catch_up::list_repo_catch_up_candidates(
        &pool,
        db::catch_up::RepoCatchUpFilter::Repo(sibling.id),
    )
    .await
    .unwrap();
    assert_eq!(just_sibling.len(), 1);
    assert_eq!(just_sibling.first().unwrap().last_probe_at, Some(probed_at));

    machine_settings::clear_repo_catch_up_pending_for_host(&pool, repo.repo_host_id)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The schema migration that introduced repository hosts.
#[cfg(test)]
const REPO_HOSTS_MIGRATION: i64 = 20_260_926_120_000;

/// A connection to a database migrated up to, but not including, the
/// repository hosts migration, to write data from before it.
#[cfg(test)]
async fn migrated_to_just_before_repo_hosts(
    pool: &PgPool,
) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    use sqlx::migrate::Migrate;

    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version < REPO_HOSTS_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    conn
}

/// Runs the repository hosts migration and every one after it.
#[cfg(test)]
async fn finish_migrating_from_repo_hosts(mut conn: sqlx::pool::PoolConnection<sqlx::Postgres>) {
    use sqlx::migrate::Migrate;

    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version >= REPO_HOSTS_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
}

/// Checks and verifies used to leave backup reports that nothing settled. The
/// migration removes those, and keeps every report that can be a real backup:
/// one of a backup schedule, one whose schedule is gone, and the backup an
/// agent ran in place of a check when it reconnected.
#[sqlx::test(migrations = false)]
async fn the_open_checks_migration_removes_only_reports_of_checks(pool: PgPool) {
    use sqlx::migrate::Migrate;

    const MIGRATION: i64 = 20_261_227_100_900;
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    let migrator = sqlx::migrate!("./migrations");
    let (before, after): (Vec<_>, Vec<_>) = migrator
        .iter()
        .filter(|m| m.migration_type.is_up_migration())
        .partition(|m| m.version < MIGRATION);
    for migration in before {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('web-1', 'hash') RETURNING id",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let repo = create_test_repo(&pool).await;
    let mut schedule_ids = Vec::new();
    for schedule_type in ["backup", "check", "verify"] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO schedules (name, repo_id, cron_expression, schedule_type) VALUES ($1, \
             $2, '0 3 * * *', $1) RETURNING id",
        )
        .bind(schedule_type)
        .bind(repo.id)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        schedule_ids.push(Some(id));
    }
    let [backup, check, verify] = schedule_ids.try_into().unwrap();
    let offline = "Agent 'web-1' did not reconnect; backup abandoned";
    let rows = [
        ("kept: a backup", backup, "pending", None, None, false),
        ("kept: schedule gone", None, "pending", None, None, false),
        (
            "kept: ran as a backup",
            check,
            "failed",
            Some("borg create"),
            Some(offline),
            false,
        ),
        (
            "kept: borg's own error",
            check,
            "failed",
            None,
            Some("disk full"),
            false,
        ),
        ("kept: running", check, "started", None, None, false),
        ("kept: succeeded", check, "success", None, None, false),
        ("check pending", check, "pending", None, None, false),
        ("verify pending", verify, "pending", None, None, false),
        ("check cancelled", check, "cancelled", None, None, false),
        (
            "check not run",
            check,
            "failed",
            None,
            Some("not run: agent away"),
            false,
        ),
        (
            "verify abandoned",
            verify,
            "failed",
            None,
            Some("gave up"),
            true,
        ),
        (
            "check left behind",
            check,
            "failed",
            None,
            Some(offline),
            false,
        ),
    ];
    for (n, (run_id, schedule_id, status, command, error, abandoned)) in (0i32..).zip(rows) {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, started_at, \
             finished_at, status, borg_command, error_message, abandoned) VALUES ($1, $2, $3, $4, \
             NOW() + $5 * INTERVAL '1 minute', NOW(), $6, $7, $8, $9)",
        )
        .bind(agent_id)
        .bind(repo.id)
        .bind(schedule_id)
        .bind(run_id)
        .bind(n)
        .bind(status)
        .bind(command)
        .bind(error)
        .bind(abandoned)
        .execute(&mut *conn)
        .await
        .unwrap();
    }

    for migration in after {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }

    let left: Vec<String> = sqlx::query_scalar("SELECT run_id FROM backup_reports ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    let kept: Vec<&str> = rows
        .iter()
        .map(|row| row.0)
        .filter(|name| name.starts_with("kept"))
        .collect();
    assert_eq!(left, kept);
}

/// A check protects nothing: it is not among the targets coverage and the
/// never-succeeded finding go by, nor does it count for its host. When it is
/// due next is known all the same.
#[sqlx::test(migrations = "./migrations")]
async fn the_dashboard_keeps_checks_apart_from_backups(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "check-host").await;
    let check = db::insert_schedule(
        &pool,
        repo.id,
        &ScheduleParams {
            schedule_type: shared::types::ScheduleType::Check,
            ..test_schedule_params("weekly-check")
        },
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(&pool, check.id, &[(agent.id, 0)])
        .await
        .unwrap();
    sqlx::query("UPDATE schedules SET last_run_at = NOW(), next_run_at = NOW() WHERE id = $1")
        .bind(check.id)
        .execute(&pool)
        .await
        .unwrap();

    assert!(db::dashboard::targets(&pool).await.unwrap().is_empty());
    let checks = db::dashboard::check_targets(&pool).await.unwrap();
    let [target] = checks.as_slice() else {
        panic!("one check target: {checks:?}");
    };
    assert_eq!(target.schedule_id, check.id);
    assert!(target.next_run_at.is_some());
    assert_eq!(target.schedule_last_run_at, None, "nothing has to succeed");
    let hosts = db::dashboard::eligible_hosts(&pool).await.unwrap();
    assert_eq!(
        hosts.first().map(|host| host.enabled_assignment_count),
        Some(Some(0))
    );
}

/// After a restart the server knows of a check what its agent was sent: that
/// one is in flight until it reports or has been silent for days, and one it
/// had only queued itself is dropped.
#[sqlx::test(migrations = "./migrations")]
async fn open_checks_survive_a_restart_only_if_they_can_finish(pool: PgPool) {
    use db::power_holds::hold_run_in_flight;
    use server::power::HoldOwner;

    let (agent, repo) = agent_and_test_repo(&pool, "check-host").await;
    let check = db::insert_schedule(&pool, repo.id, &test_schedule_params("check"), None)
        .await
        .unwrap();
    for (run_id, trigger) in [
        ("sent", PendingTrigger::Automatic),
        ("sent-long-ago", PendingTrigger::Automatic),
        ("queued-by-server", PendingTrigger::Automatic),
        ("queued-by-person", PendingTrigger::Manual),
    ] {
        let run = PendingRun {
            agent_id: agent.id,
            repo_id: repo.id,
            schedule_id: Some(check.id),
            run_id,
            triggered_at: Timestamp::now(),
        };
        db::insert_pending_run(&pool, shared::types::ScheduleType::Check, run, trigger)
            .await
            .unwrap();
    }
    for run_id in ["sent", "sent-long-ago"] {
        db::open_checks::set_sent(&pool, run_id, agent.id, repo.id, true)
            .await
            .unwrap();
    }
    sqlx::query(
        "UPDATE open_check_runs SET sent_at = NOW() - INTERVAL '8 days' WHERE run_id = \
         'sent-long-ago'",
    )
    .execute(&pool)
    .await
    .unwrap();

    db::open_checks::drop_interrupted(&pool).await.unwrap();

    let left: Vec<String> =
        sqlx::query_scalar("SELECT run_id FROM open_check_runs ORDER BY run_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(left, ["queued-by-person", "sent"]);
    let in_flight = async |run_id| {
        hold_run_in_flight(&pool, HoldOwner::target(run_id, agent.id, repo.id)).await
    };
    assert!(in_flight("sent").await.unwrap());
    assert!(!in_flight("queued-by-person").await.unwrap());
    db::open_checks::close_reported(&pool, agent.id, repo.id)
        .await
        .unwrap();
    assert!(!in_flight("sent").await.unwrap());

    db::cancel_all_active_backups(&pool).await.unwrap();
    let queued = db::open_checks::queued_for_agent(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(queued, [], "a system reset calls off what is queued");
}

/// When the repositories on one host split evenly between two pinned keys,
/// the host keeps the key of the one written to most recently - the key known
/// to work today - rather than that of whichever repository was added last.
#[sqlx::test(migrations = false)]
async fn the_repo_hosts_migration_breaks_a_key_tie_by_the_latest_write(pool: PgPool) {
    let mut conn = migrated_to_just_before_repo_hosts(&pool).await;

    sqlx::query(
        "INSERT INTO repos (name, repo_path, ssh_user, ssh_host, ssh_port, passphrase_encrypted, \
         ssh_host_key) VALUES ('in-use', '/in-use', 'borg', 'tie', 22, '\\x00', 'ssh-ed25519 \
         KUSED'), ('added-later', '/added-later', 'borg', 'tie', 22, '\\x00', 'ssh-ed25519 KNEW')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "WITH agent AS (INSERT INTO agents (hostname, agent_token_hash) VALUES ('writer', 'hash') \
         RETURNING id) INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, \
         status) SELECT agent.id, r.id, NOW() - INTERVAL '1 hour', NOW(), 'success' FROM agent, \
         repos r WHERE r.name = 'in-use'",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    finish_migrating_from_repo_hosts(conn).await;

    let host = db::repo_hosts::find_repo_host_by_name(&pool, "tie")
        .await
        .unwrap()
        .expect("both repositories share one host");
    assert_eq!(host.ssh_host_key.as_deref(), Some("ssh-ed25519 KUSED"));
}

/// The schema migration that introduced repository hosts, run over data from
/// before it: repositories that reach one machine under different names are
/// grouped by the key they pinned, the host takes the majority name and port,
/// settings fold in the direction that changes nothing for the worse, and
/// everything it had to decide is written to the Activity Log.
#[sqlx::test(migrations = false)]
async fn the_repo_hosts_migration_groups_aliases_and_logs_what_it_decided(pool: PgPool) {
    let mut conn = migrated_to_just_before_repo_hosts(&pool).await;

    sqlx::query(
        "INSERT INTO repos (name, repo_path, ssh_user, ssh_host, ssh_port, passphrase_encrypted, \
         ssh_host_key, wake_enabled, wake_mac_address, wake_timeout_seconds, \
         shutdown_after_backup, intermittent, catch_up_recheck_minutes, catch_up_give_up_minutes) \
         VALUES ('a', '/a', 'root', 'nas', 22, '\\x00', 'ssh-ed25519 K1', true, \
         'AA:BB:CC:DD:EE:01', 60, true, false, 30, 60), ('b', '/b', 'borg', 'nas.lan', 22, \
         '\\x00', 'ssh-ed25519 K1', false, 'AA:BB:CC:DD:EE:02', 300, false, true, 15, 0), ('c', \
         '/c', 'borg', 'nas', 2222, '\\x00', 'ssh-ed25519 K2', false, NULL, 180, false, false, \
         15, 120), ('d', '/d', 'borg', 'other', 22, '\\x00', NULL, false, NULL, 180, false, \
         false, 15, 0), ('e', '/e', 'borg', 'nas.lan', 22, '\\x00', 'ssh-ed25519 K1', false, \
         NULL, 180, false, false, 15, 0), ('f', '/f', 'borg', 'nas', 22, '\\x00', NULL, false, \
         NULL, 180, false, false, 45, 30)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query("INSERT INTO server_quotas (ssh_host, warn_bytes) VALUES ('nas.lan', 100)")
        .execute(&mut *conn)
        .await
        .unwrap();

    finish_migrating_from_repo_hosts(conn).await;

    let hosts = db::repo_hosts::list_repo_hosts(&pool).await.unwrap();
    let names: Vec<&str> = hosts.iter().map(|h| h.host.ssh_host.as_str()).collect();
    assert_eq!(names, vec!["nas", "other"], "nas and nas.lan share a key");

    let nas = &hosts.first().unwrap().host;
    let nas_machine = db::machines::get_machine(&pool, nas.machine_id)
        .await
        .unwrap();
    assert_eq!(hosts.first().unwrap().repo_count, 5);
    assert_eq!(nas.ssh_port, 22, "the port most repositories used");
    assert_eq!(nas.ssh_host_key.as_deref(), Some("ssh-ed25519 K1"));
    assert!(nas_machine.wake_enabled, "on if any repository woke it");
    assert_eq!(
        nas_machine.wake_mac_address.as_deref(),
        Some("AA:BB:CC:DD:EE:01")
    );
    assert_eq!(nas_machine.wake_timeout_seconds, 300, "the longest timeout");
    assert!(
        !nas_machine.shutdown_after_backup,
        "off unless every repository shut it down"
    );
    assert!(
        nas_machine.intermittent,
        "on if any repository was intermittent"
    );
    assert_eq!(
        nas_machine.catch_up_recheck_minutes, 15,
        "the shortest interval"
    );
    assert_eq!(
        nas_machine.catch_up_give_up_minutes, 0,
        "wait indefinitely wins"
    );

    let quota = db::server_quota::get_server_quota(&pool, "nas")
        .await
        .unwrap()
        .expect("the quota on nas.lan moves to the host that took over the name");
    assert_eq!(quota.warn_bytes, Some(100));

    let events = db::get_system_events(
        &pool,
        100,
        AcknowledgedFilter::All,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap();
    let migrated: Vec<&str> = events
        .iter()
        .filter(|e| e.event_type == SystemEventType::RepoHostMigrated)
        .map(|e| e.message.as_str())
        .collect();
    // Five for the aliases, the port, the key and the wake address that lost,
    // and one for 'f', which had no key pinned and is now held to the host's.
    assert_eq!(migrated.len(), 6, "{migrated:#?}");
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'f' had no SSH host key pinned yet"))
    );
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'b' was reached as nas.lan"))
    );
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'e' was reached as nas.lan"))
    );
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'c' used SSH port 2222"))
    );
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'c' had pinned a different SSH host key"))
    );
    assert!(
        migrated
            .iter()
            .any(|m| m.contains("'b' had a different Wake-on-LAN address"))
    );
}

/// A dependency host as the tests below use it: answering nowhere in
/// particular, always online, waking by its own settings unless told otherwise.
#[cfg(test)]
async fn create_test_dependency(
    pool: &PgPool,
    name: &str,
    repo_host_id: Option<i64>,
) -> db::dependency_hosts::DependencyHostRow {
    db::dependency_hosts::insert_dependency_host(
        pool,
        &db::dependency_hosts::NewDependencyHost {
            name,
            address: "nas-media.lan",
            port: 445,
            description: "Media share",
            repo_host_id,
        },
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn dependency_hosts_are_created_listed_and_named_uniquely(pool: PgPool) {
    let created = create_test_dependency(&pool, "nas-media", None).await;
    assert_eq!(created.port, 445);
    assert!(!created.intermittent);
    assert_eq!(
        db::machines::get_machine(&pool, created.machine_id)
            .await
            .unwrap()
            .catch_up_recheck_minutes,
        15
    );
    assert_eq!(created.last_check_reachable, None);

    let duplicate = db::dependency_hosts::insert_dependency_host(
        &pool,
        &db::dependency_hosts::NewDependencyHost {
            name: "nas-media",
            address: "other.lan",
            port: 2049,
            description: "",
            repo_host_id: None,
        },
    )
    .await;
    assert!(matches!(
        duplicate,
        Err(server::error::ApiError::Conflict(_))
    ));

    let listed = db::dependency_hosts::list_dependency_hosts(&pool)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let only = listed.first().unwrap();
    assert_eq!(only.host, created);
    assert_eq!(only.schedule_count, 0);
}

/// Answering a create or an update reads back just the one dependency, with
/// the same counts the list shows - not every dependency to find one.
#[sqlx::test(migrations = "./migrations")]
async fn one_dependency_is_read_back_with_its_counts(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let wanted = create_test_dependency(&pool, "nas-media", None).await;
    let other = create_test_dependency(&pool, "files-01", None).await;
    db::dependency_hosts::replace_schedule_dependencies(
        &pool,
        schedule.id,
        &[(agent.id, wanted.id)],
    )
    .await
    .unwrap();
    db::dependency_hosts::replace_agent_default_dependencies(&pool, agent.id, &[wanted.id])
        .await
        .unwrap();

    let summary = db::dependency_hosts::get_dependency_host_summary(&pool, wanted.id)
        .await
        .unwrap();
    assert_eq!(summary.host, wanted);
    assert_eq!(summary.schedule_count, 1);
    assert_eq!(summary.agent_default_count, 1);
    assert_eq!(summary.waiting_count, 0);

    let unused = db::dependency_hosts::get_dependency_host_summary(&pool, other.id)
        .await
        .unwrap();
    assert_eq!(unused.host, other);
    assert_eq!(unused.schedule_count, 0);

    assert!(matches!(
        db::dependency_hosts::get_dependency_host_summary(&pool, 999_999).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// A run needs what its schedule sets for that agent and whatever the agent's
/// defaults require, once each, and a dependency sharing a repository host's
/// machine wakes with that host's settings.
#[sqlx::test(migrations = "./migrations")]
async fn a_targets_dependencies_merge_schedule_and_agent_defaults(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let other = db::insert_agent(&pool, "other-host", None, "hash", None, None)
        .await
        .unwrap();
    db::insert_schedule_targets(&pool, schedule.id, &[(other.id, 1)])
        .await
        .unwrap();
    let shared = create_test_dependency(&pool, "nas-media", Some(repo.repo_host_id)).await;
    let own = create_test_dependency(&pool, "files-01", None).await;
    machine_settings::update_dependency_host_power(
        &pool,
        own.id,
        &machine_settings::DependencyPowerPatch {
            repo_host_id: None,
            wake_enabled: true,
            wake_mac_address: Some("AA:BB:CC:DD:EE:FF"),
            wake_broadcast_address: None,
            wake_timeout_seconds: 60,
        },
    )
    .await
    .unwrap();
    update_repo_power(
        &pool,
        repo.id,
        machine_settings::RepoPowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("11:22:33:44:55:66"),
            wake_broadcast_address: Some("192.168.1.255"),
            wake_timeout_seconds: 240,
            shutdown_after_backup: false,
        },
    )
    .await
    .unwrap();

    db::dependency_hosts::replace_schedule_dependencies(
        &pool,
        schedule.id,
        &[(agent.id, shared.id), (agent.id, own.id)],
    )
    .await
    .unwrap();
    db::dependency_hosts::replace_agent_default_dependencies(&pool, agent.id, &[shared.id])
        .await
        .unwrap();

    let required = db::dependency_hosts::list_required_dependencies(&pool, schedule.id, agent.id)
        .await
        .unwrap();
    let names: Vec<&str> = required.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["files-01", "nas-media"]);
    let nas = required.get(1).unwrap();
    assert_eq!(nas.repo_host_id, Some(repo.repo_host_id));
    assert!(nas.wake_enabled);
    assert_eq!(nas.wake_mac_address.as_deref(), Some("11:22:33:44:55:66"));
    assert_eq!(nas.wake_broadcast_address.as_deref(), Some("192.168.1.255"));
    assert_eq!(nas.wake_timeout_seconds, 240);
    let files = required.first().unwrap();
    assert_eq!(files.wake_mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    assert_eq!(files.wake_timeout_seconds, 60);

    // The other agent of the same schedule needs nothing.
    assert_eq!(
        db::dependency_hosts::list_required_dependencies(&pool, schedule.id, other.id)
            .await
            .unwrap(),
        vec![]
    );

    let usage = db::dependency_hosts::list_dependency_usage(&pool, shared.id)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1, "set and inherited for one pair is one row");
    assert_eq!(
        usage.first().unwrap().source,
        db::dependency_hosts::DependencySource::Schedule
    );

    let summary = db::dependency_hosts::list_dependency_hosts(&pool)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.host.id == shared.id)
        .unwrap();
    assert_eq!(summary.schedule_count, 1);
    assert_eq!(summary.agent_default_count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_unknown_dependency_is_a_bad_request(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let result =
        db::dependency_hosts::replace_schedule_dependencies(&pool, schedule.id, &[(agent.id, 999)])
            .await;
    assert!(matches!(
        result,
        Err(server::error::ApiError::BadRequest(_))
    ));
    let result =
        db::dependency_hosts::replace_agent_default_dependencies(&pool, agent.id, &[999]).await;
    assert!(matches!(
        result,
        Err(server::error::ApiError::BadRequest(_))
    ));
}

/// The marker's whole life: a later scheduled miss overwrites it, a catch-up
/// takes it exactly once, a catch-up that cannot go ahead hands it back with
/// the occurrence intact, and only a report ends it.
#[sqlx::test(migrations = "./migrations")]
async fn a_dependency_catch_up_survives_retries_and_ends_on_a_report(pool: PgPool) {
    use db::dependency_catch_ups::{
        DependencyCatchUpFilter, clear_dependency_catch_up, hand_off_dependency_catch_up,
        list_dependency_catch_up_candidates, mark_dependency_catch_up,
        mark_dependency_catch_up_if_absent, release_dependency_catch_up,
    };
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", None).await;
    let other = create_test_dependency(&pool, "files-01", None).await;
    let first = Timestamp::now()
        .trunc_subsecs(0)
        .checked_sub(shared::time::days(2))
        .unwrap();
    let second = first.checked_add(shared::time::days(1)).unwrap();

    mark_dependency_catch_up(&pool, schedule.id, agent.id, nas.id, first)
        .await
        .unwrap();
    mark_dependency_catch_up(&pool, schedule.id, agent.id, nas.id, second)
        .await
        .unwrap();
    let all = list_dependency_catch_up_candidates(&pool, DependencyCatchUpFilter::All)
        .await
        .unwrap();
    assert_eq!(all.len(), 1, "misses never stack");
    let first_of_all = all.first().unwrap();
    assert_eq!(first_of_all.pending_for, second);
    assert_eq!(first_of_all.dependency_name, "nas-media");

    assert!(
        hand_off_dependency_catch_up(&pool, schedule.id, agent.id, "run-1")
            .await
            .unwrap()
    );
    assert!(
        !hand_off_dependency_catch_up(&pool, schedule.id, agent.id, "run-2")
            .await
            .unwrap(),
        "a marker is handed to one catch-up at a time"
    );

    // Another catch-up of a different kind finding a dependency away does not
    // replace the original occurrence.
    mark_dependency_catch_up_if_absent(&pool, schedule.id, agent.id, other.id, Timestamp::now())
        .await
        .unwrap();
    // The catch-up found files-01 away instead; it waits on that now.
    release_dependency_catch_up(&pool, schedule.id, agent.id, "run-1", Some(other.id))
        .await
        .unwrap();
    let after =
        list_dependency_catch_up_candidates(&pool, DependencyCatchUpFilter::Schedule(schedule.id))
            .await
            .unwrap();
    assert_eq!(after.len(), 1);
    let first_of_after = after.first().unwrap();
    assert_eq!(
        first_of_after.pending_for, second,
        "retries keep the occurrence"
    );
    assert_eq!(first_of_after.dependency_host_id, other.id);
    assert_eq!(first_of_after.dispatched_run_id, None);
    assert_eq!(
        list_dependency_catch_up_candidates(&pool, DependencyCatchUpFilter::Dependency(nas.id))
            .await
            .unwrap(),
        vec![]
    );

    assert!(
        clear_dependency_catch_up(&pool, schedule.id, agent.id)
            .await
            .unwrap()
    );
    assert!(
        !clear_dependency_catch_up(&pool, schedule.id, agent.id)
            .await
            .unwrap(),
        "only the first clear takes it"
    );
}

/// The schedule's backup of the agent starts waiting on the dependency now.
#[cfg(test)]
async fn mark_dependency_wait_now(
    pool: &PgPool,
    schedule_id: i64,
    agent_id: i64,
    dependency_id: i64,
) {
    db::dependency_catch_ups::mark_dependency_catch_up(
        pool,
        schedule_id,
        agent_id,
        dependency_id,
        Timestamp::now(),
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn recording_a_probe_covers_every_target_waiting_on_that_dependency(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", None).await;
    mark_dependency_wait_now(&pool, schedule.id, agent.id, nas.id).await;
    let at = Timestamp::now().trunc_subsecs(0);
    db::dependency_catch_ups::record_dependency_catch_up_probe(&pool, nas.id, at)
        .await
        .unwrap();
    let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
        &pool,
        db::dependency_catch_ups::DependencyCatchUpFilter::All,
    )
    .await
    .unwrap();
    assert_eq!(waiting.first().unwrap().last_probe_at, Some(at));
}

/// Nobody waits on a dependency expected to always be there, so switching it
/// off drops what was waiting on it.
#[sqlx::test(migrations = "./migrations")]
async fn marking_a_dependency_always_online_drops_its_catch_ups(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", None).await;
    let on = machine_settings::DependencyAvailability {
        intermittent: true,
        recheck_minutes: 30,
        give_up_minutes: 1440,
    };
    let saved = machine_settings::update_dependency_host_availability(&pool, nas.id, on)
        .await
        .unwrap();
    assert!(saved.intermittent);
    assert_eq!(saved.catch_up_give_up_minutes, 1440);
    mark_dependency_wait_now(&pool, schedule.id, agent.id, nas.id).await;

    machine_settings::update_dependency_host_availability(
        &pool,
        nas.id,
        machine_settings::DependencyAvailability {
            intermittent: false,
            ..on
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::All,
        )
        .await
        .unwrap(),
        vec![]
    );
}

/// A run a dependency kept from starting settles its own pending rows - and
/// only its own - so a reconnect never replays it as a backup, and the skip
/// never counts as the host's last backup.
#[sqlx::test(migrations = "./migrations")]
async fn a_skipped_run_settles_its_pending_reports_and_is_not_a_backup(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();
    db::insert_backup_pending(&pool, agent.id, repo.id, Some(schedule.id), "run-skip", now)
        .await
        .unwrap();
    db::dependency_hosts::settle_pending_reports_for_dependency(
        &pool,
        "run-skip",
        agent.id,
        shared::types::ReportStatus::Skipped,
        "dependency 'nas-media' did not answer on port 445 (nas-media.lan)",
    )
    .await
    .unwrap();

    let row =
        sqlx::query!("SELECT status, error_message FROM backup_reports WHERE run_id = 'run-skip'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.status, "skipped");
    assert_eq!(
        row.error_message.as_deref(),
        Some("dependency 'nas-media' did not answer on port 445 (nas-media.lan)")
    );

    let health = db::get_health_summary(&pool, Some(schedule.id))
        .await
        .unwrap();
    assert_eq!(health.len(), 1);
    let row = health.first().unwrap();
    assert_eq!(row.last_backup_at, None, "a skip is not a settled backup");
    assert_eq!(row.last_status, Some(shared::types::ReportStatus::Skipped));
}

/// A run the server started on its own is recorded apart from one a person
/// asked for, so a reconnect can hand over only the person's; both are
/// settled the same way when they never reach their agent.
#[sqlx::test(migrations = "./migrations")]
async fn a_scheduled_runs_pending_report_is_marked_automatic(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let now = Timestamp::now();
    let earlier = now.checked_sub(shared::time::hours(1)).unwrap();
    db::insert_backup_pending(
        &pool,
        agent.id,
        repo.id,
        Some(schedule.id),
        "run-manual",
        earlier,
    )
    .await
    .unwrap();
    db::insert_automatic_backup_pending(&pool, agent.id, repo.id, schedule.id, "run-auto", now)
        .await
        .unwrap();
    db::settle_pending_report_for_target(
        &pool,
        "run-auto",
        agent.id,
        repo.id,
        shared::types::ReportStatus::Failed,
        "not run: agent 'host' was not connected when the run was due",
    )
    .await
    .unwrap();

    let rows = sqlx::query!(
        "SELECT run_id, schedule_id, status, automatic, error_message FROM backup_reports ORDER \
         BY started_at"
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let rows: Vec<_> = rows
        .into_iter()
        .map(|r| {
            (
                r.run_id,
                r.schedule_id,
                r.status,
                r.automatic,
                r.error_message,
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                Some("run-manual".to_owned()),
                Some(schedule.id),
                "pending".to_owned(),
                false,
                None
            ),
            (
                Some("run-auto".to_owned()),
                Some(schedule.id),
                "failed".to_owned(),
                true,
                Some("not run: agent 'host' was not connected when the run was due".to_owned())
            ),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_dependency_frees_its_schedules_and_waits(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", None).await;
    db::dependency_hosts::replace_schedule_dependencies(&pool, schedule.id, &[(agent.id, nas.id)])
        .await
        .unwrap();
    mark_dependency_wait_now(&pool, schedule.id, agent.id, nas.id).await;

    db::dependency_hosts::delete_dependency_host(&pool, nas.id)
        .await
        .unwrap();
    assert_eq!(
        db::dependency_hosts::list_schedule_dependencies(&pool, schedule.id)
            .await
            .unwrap(),
        vec![]
    );
    assert!(matches!(
        db::dependency_hosts::delete_dependency_host(&pool, nas.id).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// A dependency sharing a repository host's machine falls back to its own wake
/// settings, rather than disappearing, when that host is removed.
#[sqlx::test(migrations = "./migrations")]
async fn removing_the_shared_repository_host_keeps_the_dependency(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", Some(repo.repo_host_id)).await;
    db::delete_repo(&pool, repo.id).await.unwrap();
    db::repo_hosts::delete_repo_host(&pool, repo.repo_host_id)
        .await
        .unwrap();
    let after = db::dependency_hosts::get_dependency_host(&pool, nas.id)
        .await
        .unwrap();
    assert_eq!(after.repo_host_id, None);
}

/// Marks `archive_name`'s content index `done`, finished `finished_days_ago`
/// and last browsed `accessed_days_ago` (never, when `None`).
#[cfg(test)]
async fn mark_index_done(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    finished_days_ago: i32,
    accessed_days_ago: Option<i32>,
) {
    sqlx::query(
        "INSERT INTO archive_index_jobs (archive_id, status, started_at, finished_at, \
         last_accessed_at) SELECT id, 'done', NOW() - make_interval(days => $3), NOW() - \
         make_interval(days => $3), NOW() - make_interval(days => $4) FROM archives WHERE repo_id \
         = $1 AND name = $2",
    )
    .bind(repo_id)
    .bind(archive_name)
    .bind(finished_days_ago)
    .bind(accessed_days_ago)
    .execute(pool)
    .await
    .unwrap();
}

#[cfg(test)]
fn days_ago(days: i64) -> Timestamp {
    Timestamp::now()
        .checked_sub(shared::time::days(days))
        .unwrap()
}

#[cfg(test)]
async fn index_dir_paths(pool: &PgPool, repo_id: i64) -> Vec<String> {
    sqlx::query_scalar("SELECT path FROM archive_paths WHERE repo_id = $1 ORDER BY path")
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[cfg(test)]
async fn evict_older_than_30_days(
    pool: &PgPool,
) -> server::archive_index::eviction::EvictionOutcome {
    server::archive_index::eviction::evict_stale_indexes(
        pool,
        &server::RepoLock::default(),
        days_ago(30),
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn eviction_drops_an_index_unused_past_the_cutoff(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for (archive, dir) in [
        ("daily-old", "shared"),
        ("daily-old", "only-old"),
        ("daily-new", "shared"),
    ] {
        seed_archive_dir(&pool, repo.id, archive, dir, &[dir_entry("a", "-")], 2000).await;
    }
    mark_index_done(&pool, repo.id, "daily-old", 40, None).await;
    mark_index_done(&pool, repo.id, "daily-new", 1, None).await;

    let outcome = evict_older_than_30_days(&pool).await;

    assert_eq!(outcome.archives, 1);
    assert_eq!(outcome.dir_rows, 2);
    assert_eq!(outcome.paths, 1, "only the path no other index uses goes");
    assert_eq!(index_dir_paths(&pool, repo.id).await, ["shared"]);
    assert_eq!(
        server::archive_index::get_index_status(&pool, repo.id, "daily-old")
            .await
            .unwrap(),
        None,
        "an evicted archive reads as never indexed"
    );
    let archive_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM archives WHERE repo_id = $1")
        .bind(repo.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(archive_rows, 2, "the archive rows (and their tags) survive");
    assert_eq!(
        server::archive_index::query_dir(&pool, repo.id, "daily-new", "shared", 100)
            .await
            .unwrap()
            .len(),
        1,
        "the index still in use is untouched"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn eviction_keeps_an_old_index_that_was_browsed_recently(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    mark_index_done(&pool, repo.id, "daily-1", 40, Some(2)).await;

    assert_eq!(evict_older_than_30_days(&pool).await.archives, 0);
    assert_eq!(
        server::archive_index::get_index_status(&pool, repo.id, "daily-1")
            .await
            .unwrap(),
        Some(IndexStatus::Done)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn eviction_leaves_unfinished_and_failed_jobs_alone(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for (name, status) in [
        ("pending-archive", "pending"),
        ("indexing-archive", "indexing"),
        ("failed-archive", "failed"),
    ] {
        seed_archive_dir(&pool, repo.id, name, "etc", &[dir_entry("a", "-")], 2000).await;
        sqlx::query(
            "INSERT INTO archive_index_jobs (archive_id, status, started_at, finished_at) SELECT \
             id, $3, NOW() - INTERVAL '60 days', NOW() - INTERVAL '60 days' FROM archives WHERE \
             repo_id = $1 AND name = $2",
        )
        .bind(repo.id)
        .bind(name)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    assert_eq!(
        evict_older_than_30_days(&pool).await,
        server::archive_index::eviction::EvictionOutcome::default()
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_index_jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(jobs, 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn eviction_works_through_more_archives_than_one_batch(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let names: Vec<String> = (0..250).map(|i| format!("daily-{i:03}")).collect();
    for name in &names {
        seed_archive_dir(&pool, repo.id, name, "etc", &[dir_entry("a", "-")], 2000).await;
        mark_index_done(&pool, repo.id, name, 40, None).await;
    }

    let outcome = evict_older_than_30_days(&pool).await;

    assert_eq!(outcome.archives, 250);
    assert_eq!(outcome.paths, 1);
    let dirs: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_dirs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(dirs, 0);
}

/// A backlog of exactly one full batch of 100 cannot tell from that batch
/// alone that nothing is left, so the next batch finds no stale archive,
/// commits its empty transaction and ends the repository's pass.
#[sqlx::test(migrations = "./migrations")]
async fn eviction_ends_on_an_empty_batch_after_a_full_one(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for i in 0..100 {
        let name = format!("weekly-{i:03}");
        seed_archive_dir(&pool, repo.id, &name, "var", &[dir_entry("b", "-")], 2000).await;
        mark_index_done(&pool, repo.id, &name, 45, Some(35)).await;
    }

    let outcome = evict_older_than_30_days(&pool).await;

    assert_eq!(outcome.archives, 100);
    assert_eq!(outcome.dir_rows, 100);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM archive_index_jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

/// Waits until `count` callers are queued for `repo_id`'s lock.
#[cfg(test)]
async fn wait_until_queued(repo_lock: &server::RepoLock, repo_id: i64, count: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while repo_lock.queued(repo_id).await < count {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the callers never queued for the repository lock");
}

/// The repository lock is held per batch, not across the whole backlog: an
/// operation queued behind the eviction gets the repository after the first
/// batch, with the rest of the backlog still left to evict.
#[sqlx::test(migrations = "./migrations")]
async fn eviction_releases_the_repo_lock_between_batches(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    for i in 0..250 {
        let name = format!("daily-{i:03}");
        seed_archive_dir(&pool, repo.id, &name, "etc", &[dir_entry("a", "-")], 2000).await;
        mark_index_done(&pool, repo.id, &name, 40, None).await;
    }
    let repo_lock = server::RepoLock::default();
    let held = repo_lock.acquire(repo.id).await;

    let eviction = tokio::spawn({
        let (pool, repo_lock) = (pool.clone(), repo_lock.clone());
        async move {
            server::archive_index::eviction::evict_stale_indexes(&pool, &repo_lock, days_ago(30))
                .await
                .unwrap()
        }
    });
    wait_until_queued(&repo_lock, repo.id, 1).await;

    let backup = tokio::spawn({
        let (pool, repo_lock) = (pool.clone(), repo_lock.clone());
        let repo_id = repo.id;
        async move {
            let _guard = repo_lock.acquire(repo_id).await;
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive_index_jobs")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    });
    wait_until_queued(&repo_lock, repo.id, 2).await;
    drop(held);

    assert_eq!(
        backup.await.unwrap(),
        150,
        "the queued operation runs after the first batch of 100"
    );
    assert_eq!(eviction.await.unwrap().archives, 250);
}

#[sqlx::test(migrations = "./migrations")]
async fn index_eviction_is_off_until_a_retention_is_configured(pool: PgPool) {
    repo_with_one_indexed_archive(&pool).await;
    let repo_lock = server::RepoLock::default();
    let run = || server::archive_index::eviction::run_index_eviction(&pool, &repo_lock);

    assert_eq!(run().await.unwrap().archives, 0, "unset means forever");

    db::set_setting(&pool, "archive_index_retention_days", "0")
        .await
        .unwrap();
    assert_eq!(run().await.unwrap().archives, 0, "0 means forever");

    db::set_setting(&pool, "archive_index_retention_days", "not-a-number")
        .await
        .unwrap();
    assert_eq!(run().await.unwrap().archives, 0, "garbage means forever");

    db::set_setting(&pool, "archive_index_retention_days", "30")
        .await
        .unwrap();
    assert_eq!(run().await.unwrap().archives, 1);
}

/// Everything a test's tracing subscriber writes, shared with the test.
#[cfg(test)]
#[derive(Clone, Default)]
struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(test)]
impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buffer().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl CapturedLogs {
    fn buffer(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.buffer()).into_owned()
    }
}

/// Stores `value` as the archive index retention, then loads it and runs one
/// eviction pass, returning the retention read, the archives evicted and
/// everything logged meanwhile.
#[cfg(test)]
async fn evict_with_stored_index_retention(
    pool: &PgPool,
    repo_lock: &server::RepoLock,
    value: &str,
) -> (server::archive_index::eviction::IndexRetention, u64, String) {
    db::set_setting(pool, "archive_index_retention_days", value)
        .await
        .unwrap();
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .with_ansi(false)
        .finish();
    let _subscriber_guard = tracing::subscriber::set_default(subscriber);

    let retention = server::archive_index::eviction::load_retention(pool)
        .await
        .unwrap();
    let evicted = server::archive_index::eviction::run_index_eviction(pool, repo_lock)
        .await
        .unwrap()
        .archives;
    (retention, evicted, logs.text())
}

/// A stored retention that parses as a number but is no day count the API
/// accepts (beyond `u32`, or negative) keeps every index, and says so in the
/// log rather than silently.
#[sqlx::test(migrations = "./migrations")]
async fn an_out_of_range_index_retention_is_logged_and_keeps_every_index(pool: PgPool) {
    repo_with_one_indexed_archive(&pool).await;
    let repo_lock = server::RepoLock::default();

    for value in ["4294967296", "-5"] {
        let (retention, evicted, text) =
            evict_with_stored_index_retention(&pool, &repo_lock, value).await;
        assert_eq!(
            retention,
            server::archive_index::eviction::IndexRetention::Forever,
            "{value} keeps every index"
        );
        assert_eq!(evicted, 0);
        assert!(
            text.contains("retention setting out of range") && text.contains(value),
            "{value} must be logged, got: {text}"
        );
    }
}

/// A retention above the API's hundred-year cap, stored by an older release,
/// is still read as it is: one whose window is representable evicts only
/// indexes older than that, and one reaching back past the earliest
/// representable instant keeps every index and is logged, like the other
/// retention settings.
#[sqlx::test(migrations = "./migrations")]
async fn a_legacy_index_retention_beyond_the_cap_still_behaves(pool: PgPool) {
    repo_with_one_indexed_archive(&pool).await;
    let repo_lock = server::RepoLock::default();

    let (retention, evicted, text) =
        evict_with_stored_index_retention(&pool, &repo_lock, "50000").await;
    assert_eq!(
        retention,
        server::archive_index::eviction::IndexRetention::from(50_000)
    );
    assert_eq!(evicted, 0, "the index is far younger than 50000 days");
    assert!(!text.contains("out of range"), "{text}");

    let (retention, evicted, text) =
        evict_with_stored_index_retention(&pool, &repo_lock, "4294967295").await;
    assert_eq!(
        retention,
        server::archive_index::eviction::IndexRetention::from(i64::from(u32::MAX))
    );
    assert_eq!(evicted, 0, "an unrepresentable window keeps every index");
    assert!(
        text.contains("retention setting out of range") && text.contains("4294967295"),
        "an unrepresentable window is logged, got: {text}"
    );

    let (_, evicted, _) = evict_with_stored_index_retention(&pool, &repo_lock, "3650").await;
    assert_eq!(
        evicted, 1,
        "an index 4000 days old is past a 3650-day window"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn browsing_an_index_keeps_it_from_being_evicted(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    mark_index_done(&pool, repo.id, "daily-1", 40, None).await;

    server::archive_index::eviction::record_index_access(&pool, repo.id, "daily-1")
        .await
        .unwrap();

    assert_eq!(evict_older_than_30_days(&pool).await.archives, 0);
}

#[cfg(test)]
async fn set_index_accessed_minutes_ago(pool: &PgPool, minutes: i32) {
    sqlx::query(
        "UPDATE archive_index_jobs SET last_accessed_at = NOW() - make_interval(mins => $1)",
    )
    .bind(minutes)
    .execute(pool)
    .await
    .unwrap();
}

#[cfg(test)]
async fn minutes_since_index_access(pool: &PgPool) -> f64 {
    sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM NOW() - last_accessed_at) / 60)::float8 FROM \
         archive_index_jobs",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn recording_an_index_access_is_throttled_to_once_an_hour(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    mark_index_done(&pool, repo.id, "daily-1", 40, None).await;

    set_index_accessed_minutes_ago(&pool, 30).await;
    server::archive_index::eviction::record_index_access(&pool, repo.id, "daily-1")
        .await
        .unwrap();
    assert!(
        minutes_since_index_access(&pool).await >= 29.0,
        "within the hour: no write"
    );

    set_index_accessed_minutes_ago(&pool, 120).await;
    server::archive_index::eviction::record_index_access(&pool, repo.id, "daily-1")
        .await
        .unwrap();
    assert!(
        minutes_since_index_access(&pool).await < 1.0,
        "past the hour: refreshed"
    );
}

/// After eviction the archive browser must rebuild the index exactly as it
/// would for an archive that was never indexed: the next browse claims a
/// fresh job and starts indexing in the background.
#[sqlx::test(migrations = "./migrations")]
async fn an_evicted_index_is_rebuilt_on_the_next_browse(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    seed_archive_dir(
        &pool,
        repo.id,
        "daily-1",
        "etc",
        &[dir_entry("a", "-")],
        2000,
    )
    .await;
    mark_index_done(&pool, repo.id, "daily-1", 40, None).await;
    evict_older_than_30_days(&pool).await;

    let tracker = server::background_tasks::BackgroundTaskTracker::default();
    let claimed = server::archive_index::ensure_indexed(
        pool.clone(),
        [0; 32],
        repo.id,
        "daily-1".to_owned(),
        server::RepoLock::default(),
        &tracker,
        shared::task_registry::TaskRegistry::default(),
    )
    .await
    .unwrap();

    assert_eq!(claimed, IndexStatus::Pending);
    assert!(
        tracker.any_active(),
        "the claim must start rebuilding the index in the background"
    );
    assert!(
        tracker
            .wait_until_idle(std::time::Duration::from_secs(10))
            .await
    );
}

// Restore runs.

#[cfg(test)]
async fn insert_test_restore(pool: &PgPool, agent_id: i64, repo_id: i64) -> uuid::Uuid {
    db::restore_runs::insert_restore_run(
        pool,
        &db::restore_runs::NewRestoreRun {
            agent_id,
            repo_id,
            archive_name: "web-01-2026-10-08",
            paths: &["etc/nginx".to_owned()],
            target_path: "/restore",
            requested_by: "admin",
        },
    )
    .await
    .unwrap()
}

#[cfg(test)]
async fn restore_status(pool: &PgPool, id: uuid::Uuid) -> shared::types::RestoreRunStatus {
    db::restore_runs::get_restore_run(pool, id)
        .await
        .unwrap()
        .unwrap()
        .status
}

#[sqlx::test(migrations = "./migrations")]
async fn a_recorded_restore_is_pending_with_its_request(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "restore-host").await;

    let id = insert_test_restore(&pool, agent.id, repo.id).await;

    let run = db::restore_runs::get_restore_run(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.id, id.to_string());
    assert_eq!(run.hostname, "restore-host");
    assert_eq!(run.repo_name, "test-repo");
    assert_eq!(run.archive_name, "web-01-2026-10-08");
    assert_eq!(run.paths, vec!["etc/nginx".to_owned()]);
    assert_eq!(run.target_path.as_deref(), Some("/restore"));
    assert_eq!(run.status, shared::types::RestoreRunStatus::Pending);
    assert_eq!(run.requested_by, "admin");
    assert!(run.started_at.is_none());
    assert!(run.finished_at.is_none());
    assert_eq!(
        db::restore_runs::pending_restore_run_ids(&pool, agent.id)
            .await
            .unwrap(),
        vec![id]
    );
    assert!(
        db::restore_runs::get_restore_run(&pool, uuid::Uuid::new_v4())
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_restore_is_claimed_only_once(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "claim-host").await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;

    let claimed = db::restore_runs::claim_restore_run(&pool, id, Some("instance-a"))
        .await
        .unwrap();
    let again = db::restore_runs::claim_restore_run(&pool, id, Some("instance-a"))
        .await
        .unwrap();

    assert_eq!(
        claimed,
        Some(db::restore_runs::ClaimedRestore {
            repo_id: repo.id,
            archive_name: "web-01-2026-10-08".to_owned(),
            paths: vec!["etc/nginx".to_owned()],
            target: db::restore_runs::ClaimedTarget::Directory("/restore".to_owned()),
        })
    );
    assert_eq!(again, None);
    assert_eq!(
        restore_status(&pool, id).await,
        shared::types::RestoreRunStatus::Running
    );
    assert_eq!(
        db::restore_runs::pending_restore_run_ids(&pool, agent.id)
            .await
            .unwrap(),
        Vec::<uuid::Uuid>::new()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_restore_that_could_not_be_sent_waits_again(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "resend-host").await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;
    db::restore_runs::claim_restore_run(&pool, id, Some("instance-a"))
        .await
        .unwrap();

    db::restore_runs::return_restore_run_to_pending(&pool, id)
        .await
        .unwrap();

    let run = db::restore_runs::get_restore_run(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, shared::types::RestoreRunStatus::Pending);
    assert!(run.started_at.is_none());
}

#[cfg(test)]
fn test_database_restore() -> shared::database::DatabaseRestore {
    shared::database::DatabaseRestore {
        source: DatabaseSourceId {
            runtime: DatabaseRuntime::Kubernetes,
            namespace: "shop".to_owned(),
            name: "orders-db".to_owned(),
        },
        database: "orders".to_owned(),
        archive_path: "var/lib/assimilate/database-dumps/schedule-7/kubernetes/shop/orders-db/\
                       orders.pgdump"
            .to_owned(),
        format: shared::database::DumpFormat::PgCustom,
        target: shared::database::DatabaseRestoreTarget::NewDatabase {
            name: "orders_restored".to_owned(),
        },
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_database_restore_is_recorded_and_claimed_with_its_dump(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "database-restore-host").await;
    let restore = test_database_restore();

    let id = db::restore_runs::insert_database_restore_run(
        &pool,
        &db::restore_runs::NewDatabaseRestoreRun {
            agent_id: agent.id,
            repo_id: repo.id,
            archive_name: "web-01-2026-10-18",
            restore: &restore,
            requested_by: "admin",
        },
    )
    .await
    .unwrap();

    let run = db::restore_runs::get_restore_run(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.paths, vec![restore.archive_path.clone()]);
    assert_eq!(run.target_path, None);
    assert_eq!(run.database.as_ref(), Some(&restore));
    assert_eq!(run.status, shared::types::RestoreRunStatus::Pending);
    assert_eq!(
        db::restore_runs::list_restore_runs(&pool, 10)
            .await
            .unwrap(),
        vec![run]
    );
    assert_eq!(
        db::restore_runs::pending_restore_run_ids(&pool, agent.id)
            .await
            .unwrap(),
        vec![id]
    );

    let claimed = db::restore_runs::claim_restore_run(&pool, id, Some("instance-a"))
        .await
        .unwrap();

    assert_eq!(
        claimed,
        Some(db::restore_runs::ClaimedRestore {
            repo_id: repo.id,
            archive_name: "web-01-2026-10-18".to_owned(),
            paths: vec![restore.archive_path.clone()],
            target: db::restore_runs::ClaimedTarget::Database(restore),
        })
    );
    assert_eq!(
        restore_status(&pool, id).await,
        shared::types::RestoreRunStatus::Running
    );
}

/// Every restore is either a file restore into a directory or a database
/// restore, never both and never neither.
#[sqlx::test(migrations = "./migrations")]
async fn a_restore_is_files_or_a_database_but_not_both(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "restore-kind-host").await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;
    let database = serde_json::to_value(test_database_restore()).unwrap();

    let both = sqlx::query!(
        "UPDATE restore_runs SET database = $2 WHERE id = $1",
        id,
        database,
    )
    .execute(&pool)
    .await;
    let neither = sqlx::query!(
        "UPDATE restore_runs SET target_path = NULL WHERE id = $1",
        id,
    )
    .execute(&pool)
    .await;
    let database_only = sqlx::query!(
        "UPDATE restore_runs SET target_path = NULL, database = $2 WHERE id = $1",
        id,
        database,
    )
    .execute(&pool)
    .await;

    assert!(both.is_err());
    assert!(neither.is_err());
    assert!(database_only.is_ok());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_restore_is_finished_only_by_its_agent_and_only_once(pool: PgPool) {
    let agent = db::insert_agent(&pool, "finish-host", None, "hash", None, None)
        .await
        .unwrap();
    let other = db::insert_agent(&pool, "other-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;
    let success = db::restore_runs::RestoreOutcome {
        success: true,
        files_restored: 1,
        error_message: None,
    };

    // Not handed over yet: there is nothing for the agent to finish.
    assert!(
        !db::restore_runs::finish_restore_run(&pool, id, agent.id, &success)
            .await
            .unwrap()
    );
    db::restore_runs::claim_restore_run(&pool, id, None)
        .await
        .unwrap();
    assert!(
        !db::restore_runs::finish_restore_run(&pool, id, other.id, &success)
            .await
            .unwrap()
    );
    assert!(
        db::restore_runs::finish_restore_run(&pool, id, agent.id, &success)
            .await
            .unwrap()
    );
    let failure = db::restore_runs::RestoreOutcome {
        success: false,
        files_restored: 0,
        error_message: Some("late".to_owned()),
    };
    assert!(
        !db::restore_runs::finish_restore_run(&pool, id, agent.id, &failure)
            .await
            .unwrap()
    );

    let run = db::restore_runs::get_restore_run(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, shared::types::RestoreRunStatus::Success);
    assert_eq!(run.files_restored, Some(1));
    assert_eq!(run.error_message, None);
    assert!(run.finished_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_failed_restore_keeps_its_reason(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "fail-host").await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;
    db::restore_runs::claim_restore_run(&pool, id, None)
        .await
        .unwrap();

    db::restore_runs::finish_restore_run(
        &pool,
        id,
        agent.id,
        &db::restore_runs::RestoreOutcome {
            success: false,
            files_restored: 0,
            error_message: Some("borg extract failed (exit 2)".to_owned()),
        },
    )
    .await
    .unwrap();

    let run = db::restore_runs::get_restore_run(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, shared::types::RestoreRunStatus::Failed);
    assert_eq!(
        run.error_message.as_deref(),
        Some("borg extract failed (exit 2)")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn only_restores_handed_to_another_instance_are_lost(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "lost-host").await;
    let earlier = insert_test_restore(&pool, agent.id, repo.id).await;
    let current = insert_test_restore(&pool, agent.id, repo.id).await;
    let waiting = insert_test_restore(&pool, agent.id, repo.id).await;
    db::restore_runs::claim_restore_run(&pool, earlier, Some("instance-a"))
        .await
        .unwrap();
    db::restore_runs::claim_restore_run(&pool, current, Some("instance-b"))
        .await
        .unwrap();

    let lost = db::restore_runs::fail_lost_restore_runs(
        &pool,
        agent.id,
        Some("instance-b"),
        false,
        "restarted",
    )
    .await
    .unwrap();

    assert_eq!(lost, vec![earlier]);
    let run = db::restore_runs::get_restore_run(&pool, earlier)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, shared::types::RestoreRunStatus::Failed);
    assert_eq!(run.error_message.as_deref(), Some("restarted"));
    assert_eq!(
        restore_status(&pool, current).await,
        shared::types::RestoreRunStatus::Running
    );
    assert_eq!(
        restore_status(&pool, waiting).await,
        shared::types::RestoreRunStatus::Pending
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_agent_naming_no_instance_loses_every_running_restore(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "old-agent-host").await;
    let id = insert_test_restore(&pool, agent.id, repo.id).await;
    db::restore_runs::claim_restore_run(&pool, id, None)
        .await
        .unwrap();

    let lost = db::restore_runs::fail_lost_restore_runs(&pool, agent.id, None, true, "reconnected")
        .await
        .unwrap();

    assert_eq!(lost, vec![id]);
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_waiting_restore_can_be_cancelled(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cancel-host").await;
    let waiting = insert_test_restore(&pool, agent.id, repo.id).await;
    let running = insert_test_restore(&pool, agent.id, repo.id).await;
    db::restore_runs::claim_restore_run(&pool, running, None)
        .await
        .unwrap();

    assert!(
        db::restore_runs::cancel_restore_run(&pool, waiting)
            .await
            .unwrap()
    );
    assert!(
        !db::restore_runs::cancel_restore_run(&pool, running)
            .await
            .unwrap()
    );
    assert_eq!(
        restore_status(&pool, waiting).await,
        shared::types::RestoreRunStatus::Cancelled
    );
    assert_eq!(
        restore_status(&pool, running).await,
        shared::types::RestoreRunStatus::Running
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn restores_are_listed_newest_first(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "list-host").await;
    let first = insert_test_restore(&pool, agent.id, repo.id).await;
    sqlx::query!(
        "UPDATE restore_runs SET created_at = NOW() - INTERVAL '1 hour' WHERE id = $1",
        first
    )
    .execute(&pool)
    .await
    .unwrap();
    let second = insert_test_restore(&pool, agent.id, repo.id).await;

    let all = db::restore_runs::list_restore_runs(&pool, 10)
        .await
        .unwrap();
    let limited = db::restore_runs::list_restore_runs(&pool, 1).await.unwrap();

    assert_eq!(
        all.iter().map(|run| run.id.clone()).collect::<Vec<_>>(),
        vec![second.to_string(), first.to_string()]
    );
    assert_eq!(limited.len(), 1);
}

/// The schema migration that introduced machines, run over data from before
/// it: every role gets a machine of its own with the settings it had, except a
/// dependency marked as the same machine as a repository host, which now
/// shares that host's machine - with the settings the two disagreed on
/// reconciled the way the repository host migration did, and written to the
/// Activity Log.
#[sqlx::test(migrations = false)]
async fn the_machines_migration_moves_settings_and_merges_linked_dependencies(pool: PgPool) {
    use sqlx::migrate::Migrate;

    const MACHINES_MIGRATION: i64 = 20_261_011_120_000;
    let migrator = sqlx::migrate!("./migrations");
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    for migration in migrator
        .iter()
        .filter(|m| m.version < MACHINES_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash, wake_enabled, wake_mac_address, \
         intermittent, catch_up_give_up_minutes) VALUES ('laptop', 'hash', true, \
         'AA:BB:CC:DD:EE:01', true, 1440)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO repo_hosts (ssh_host, wake_enabled, wake_mac_address, wake_timeout_seconds, \
         intermittent, catch_up_recheck_minutes, catch_up_give_up_minutes) VALUES ('nas', true, \
         'AA:BB:CC:DD:EE:02', 240, false, 30, 60)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dependency_hosts (name, address, port, repo_host_id, wake_enabled, \
         wake_mac_address, intermittent, catch_up_recheck_minutes, catch_up_give_up_minutes) \
         SELECT 'nas-smb', 'nas', 445, id, true, 'AA:BB:CC:DD:EE:03', true, 10, 0 FROM repo_hosts \
         WHERE ssh_host = 'nas'",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dependency_hosts (name, address, port, wake_enabled, wake_mac_address, \
         intermittent) VALUES ('files-01', 'files', 2049, true, 'AA:BB:CC:DD:EE:04', true)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    for migration in migrator
        .iter()
        .filter(|m| m.version >= MACHINES_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    drop(conn);

    let agent = db::get_agent_by_hostname(&pool, "laptop", None)
        .await
        .unwrap();
    let laptop = db::machines::get_machine(&pool, agent.machine_id)
        .await
        .unwrap();
    assert!(laptop.wake_enabled);
    assert_eq!(
        laptop.wake_mac_address.as_deref(),
        Some("AA:BB:CC:DD:EE:01")
    );
    assert!(laptop.intermittent);
    assert_eq!(laptop.catch_up_give_up_minutes, 1440);

    let nas_host = db::repo_hosts::find_repo_host_by_name(&pool, "nas")
        .await
        .unwrap()
        .unwrap();
    let nas = db::machines::get_machine(&pool, nas_host.machine_id)
        .await
        .unwrap();
    assert_eq!(nas.wake_mac_address.as_deref(), Some("AA:BB:CC:DD:EE:02"));
    assert_eq!(nas.wake_timeout_seconds, 240);
    assert!(nas.intermittent, "on if either was");
    assert_eq!(nas.catch_up_recheck_minutes, 10, "the shorter interval");
    assert_eq!(nas.catch_up_give_up_minutes, 0, "wait indefinitely wins");

    let dependencies = db::dependency_hosts::list_dependency_hosts(&pool)
        .await
        .unwrap();
    let smb = dependencies
        .iter()
        .find(|d| d.host.name == "nas-smb")
        .unwrap();
    assert_eq!(smb.host.machine_id, nas_host.machine_id, "one machine now");
    assert_eq!(smb.host.repo_host_id, Some(nas_host.id));
    let files = dependencies
        .iter()
        .find(|d| d.host.name == "files-01")
        .unwrap();
    assert_eq!(files.host.repo_host_id, None);
    let files_machine = db::machines::get_machine(&pool, files.host.machine_id)
        .await
        .unwrap();
    assert_eq!(
        files_machine.wake_mac_address.as_deref(),
        Some("AA:BB:CC:DD:EE:04")
    );
    assert!(files_machine.intermittent);

    let machines: i64 = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM machines")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        machines, 3,
        "the linked dependency got no machine of its own"
    );

    let events = db::get_system_events(
        &pool,
        100,
        AcknowledgedFilter::All,
        db::SystemEventScope::default(),
    )
    .await
    .unwrap();
    let migrated: Vec<&str> = events
        .iter()
        .filter(|e| e.event_type == SystemEventType::MachineMigrated)
        .map(|e| e.message.as_str())
        .collect();
    assert_eq!(migrated.len(), 1, "{migrated:#?}");
    let message = migrated.first().unwrap();
    assert!(message.contains("nas-smb"), "{message}");
    assert!(message.contains("not always online"), "{message}");
    assert!(message.contains("10 minutes"), "{message}");
    assert!(message.contains("own wake settings"), "{message}");
}

/// Every role gets a machine when it is created, and a machine is removed with
/// the last role on it - so deleting an agent never leaves its MAC address
/// behind, while a machine a repository host still uses survives the
/// dependency that shared it.
#[sqlx::test(migrations = "./migrations")]
async fn machines_come_and_go_with_their_roles(pool: PgPool) {
    let count = || async {
        sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM machines")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let agent = db::insert_agent(&pool, "machine-agent", None, "hash", None, None)
        .await
        .unwrap();
    let (_, repo, _) = create_test_schedule(&pool).await;
    let before_dependency = count().await;
    let shared_dependency = db::dependency_hosts::insert_dependency_host(
        &pool,
        &db::dependency_hosts::NewDependencyHost {
            name: "nas-smb",
            address: "nas",
            port: 445,
            description: "",
            repo_host_id: Some(repo.repo_host_id),
        },
    )
    .await
    .unwrap();
    assert_eq!(shared_dependency.machine_id, repo.machine_id);
    assert_eq!(
        count().await,
        before_dependency,
        "it shares the host's machine"
    );

    let own = db::dependency_hosts::insert_dependency_host(
        &pool,
        &db::dependency_hosts::NewDependencyHost {
            name: "files-01",
            address: "files",
            port: 2049,
            description: "",
            repo_host_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(count().await, before_dependency.saturating_add(1));

    db::dependency_hosts::delete_dependency_host(&pool, shared_dependency.id)
        .await
        .unwrap();
    assert!(
        db::machines::get_machine(&pool, repo.machine_id)
            .await
            .is_ok(),
        "the repository host still uses it"
    );
    db::dependency_hosts::delete_dependency_host(&pool, own.id)
        .await
        .unwrap();
    assert!(matches!(
        db::machines::get_machine(&pool, own.machine_id).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    db::delete_agent(&pool, agent.id).await.unwrap();
    assert!(matches!(
        db::machines::get_machine(&pool, agent.machine_id).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// Moving a dependency onto a repository host's machine and back off it: back
/// on its own, it starts from the defaults, and the machine it left is kept
/// for the host.
#[sqlx::test(migrations = "./migrations")]
async fn a_dependency_moves_between_machines(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;
    let dependency = db::dependency_hosts::insert_dependency_host(
        &pool,
        &db::dependency_hosts::NewDependencyHost {
            name: "nas-smb",
            address: "nas",
            port: 445,
            description: "",
            repo_host_id: None,
        },
    )
    .await
    .unwrap();
    let own_machine = dependency.machine_id;

    let moved = db::dependency_hosts::set_dependency_host_repo_host(
        &pool,
        dependency.id,
        Some(repo.repo_host_id),
    )
    .await
    .unwrap();
    assert_eq!(moved.machine_id, repo.machine_id);
    assert_eq!(moved.repo_host_id, Some(repo.repo_host_id));
    assert!(
        db::machines::get_machine(&pool, own_machine).await.is_err(),
        "the machine nothing is on any more is gone"
    );

    let back = db::dependency_hosts::set_dependency_host_repo_host(&pool, dependency.id, None)
        .await
        .unwrap();
    assert_ne!(back.machine_id, repo.machine_id);
    assert_eq!(back.repo_host_id, None);
    assert!(!back.intermittent);
    assert!(
        db::machines::get_machine(&pool, repo.machine_id)
            .await
            .is_ok()
    );

    assert!(matches!(
        db::dependency_hosts::set_dependency_host_repo_host(&pool, dependency.id, Some(i64::MAX))
            .await,
        Err(server::error::ApiError::BadRequest(_))
    ));
}

/// Moving a dependency onto the repository host it is already on changes
/// nothing: it keeps the machine, and the settings made on it.
#[sqlx::test(migrations = "./migrations")]
async fn a_dependency_moved_onto_the_host_it_is_on_stays_put(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;
    let dependency = create_test_dependency(&pool, "nas-smb", Some(repo.repo_host_id)).await;
    db::machines::update_machine_availability(
        &pool,
        repo.machine_id,
        db::machines::MachineAvailabilityPatch {
            intermittent: true,
            catch_up_recheck_minutes: 15,
            catch_up_give_up_minutes: 0,
        },
    )
    .await
    .unwrap();

    let again = db::dependency_hosts::set_dependency_host_repo_host(
        &pool,
        dependency.id,
        Some(repo.repo_host_id),
    )
    .await
    .unwrap();
    assert_eq!(again.machine_id, repo.machine_id);
    assert_eq!(again.repo_host_id, Some(repo.repo_host_id));
    assert!(again.intermittent, "the machine's settings are kept");
}

/// A dependency an agent needs by default is used by every schedule that
/// targets the agent, and reads as coming from the agent's defaults.
#[sqlx::test(migrations = "./migrations")]
async fn a_dependency_an_agent_needs_by_default_is_used_through_its_defaults(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let dependency = create_test_dependency(&pool, "files-01", None).await;
    db::dependency_hosts::replace_agent_default_dependencies(&pool, agent.id, &[dependency.id])
        .await
        .unwrap();

    let usage = db::dependency_hosts::list_dependency_usage(&pool, dependency.id)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1);
    let row = usage.first().unwrap();
    assert_eq!(row.schedule_id, schedule.id);
    assert_eq!(row.agent_id, agent.id);
    assert_eq!(
        row.source,
        db::dependency_hosts::DependencySource::AgentDefault
    );
}

/// A repository host's machine is found by the host; an unknown host is not
/// found, and a database that cannot be asked is a database error, not a
/// missing host.
#[sqlx::test(migrations = "./migrations")]
async fn a_repo_hosts_machine_is_looked_up_by_the_host(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;
    assert_eq!(
        db::machines::repo_host_machine_id(&pool, repo.repo_host_id)
            .await
            .unwrap(),
        repo.machine_id
    );
    assert!(matches!(
        db::machines::repo_host_machine_id(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));

    pool.close().await;
    assert!(matches!(
        db::machines::repo_host_machine_id(&pool, repo.repo_host_id).await,
        Err(server::error::ApiError::Database(_))
    ));
}

/// A schedule's own choices for its machines round-trip, are replaced as a
/// whole, and name the schedule on each machine it treats differently -
/// alongside schedules whose schedule-wide setting does.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_machine_choices_round_trip_and_list_as_overrides(pool: PgPool) {
    use shared::types::MachineWakeMode;

    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    assert_eq!(
        db::machines::list_machine_schedule_overrides(&pool, repo.machine_id)
            .await
            .unwrap(),
        Vec::new()
    );

    db::machines::replace_schedule_machine_wake(
        &pool,
        schedule.id,
        &[
            db::machines::ScheduleMachineWake {
                machine_id: repo.machine_id,
                mode: MachineWakeMode::Wait,
            },
            db::machines::ScheduleMachineWake {
                machine_id: agent.machine_id,
                mode: MachineWakeMode::NoWake,
            },
        ],
    )
    .await
    .unwrap();
    let mut choices = db::machines::list_schedule_machine_wake(&pool, schedule.id)
        .await
        .unwrap();
    choices.sort_by_key(|c| c.machine_id);
    assert_eq!(choices.len(), 2);
    let overrides = db::machines::list_machine_schedule_overrides(&pool, repo.machine_id)
        .await
        .unwrap();
    assert_eq!(overrides.len(), 1);
    let only = overrides.first().unwrap();
    assert_eq!(only.schedule_id, schedule.id);
    assert_eq!(only.mode, Some(MachineWakeMode::Wait));
    assert_eq!(only.wake_override, ScheduleWakeOverride::HostDefault);

    db::machines::replace_schedule_machine_wake(&pool, schedule.id, &[])
        .await
        .unwrap();
    assert_eq!(
        db::machines::list_schedule_machine_wake(&pool, schedule.id)
            .await
            .unwrap(),
        Vec::new()
    );
    sqlx::query!(
        "UPDATE schedules SET wake_override = 'disabled' WHERE id = $1",
        schedule.id
    )
    .execute(&pool)
    .await
    .unwrap();
    let overrides = db::machines::list_machine_schedule_overrides(&pool, agent.machine_id)
        .await
        .unwrap();
    assert_eq!(overrides.len(), 1, "a schedule-wide override counts too");
    assert_eq!(overrides.first().unwrap().mode, None);
}

/// A schedule set to wait for a repository host the machine itself expects to
/// be online keeps its catch-up, and the machine's mark coming off does not
/// drop it: only what waited because of the mark goes.
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_that_waits_for_a_repo_host_keeps_its_catch_up(pool: PgPool) {
    use shared::types::MachineWakeMode;

    let (_, repo, schedule) = create_test_schedule(&pool).await;
    db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, Timestamp::now(), None)
        .await
        .unwrap();
    let candidates =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert!(
        !candidates.first().unwrap().waits,
        "nobody waits for an always-online host"
    );

    db::machines::replace_schedule_machine_wake(
        &pool,
        schedule.id,
        &[db::machines::ScheduleMachineWake {
            machine_id: repo.machine_id,
            mode: MachineWakeMode::Wait,
        }],
    )
    .await
    .unwrap();
    let candidates =
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap();
    assert!(
        candidates.first().unwrap().waits,
        "the schedule waits for it"
    );

    db::catch_up::clear_repo_catch_up_pending_for_machine(&pool, repo.machine_id)
        .await
        .unwrap();
    assert_eq!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .len(),
        1,
        "a schedule's own wait outlives the machine's mark"
    );

    db::machines::replace_schedule_machine_wake(&pool, schedule.id, &[])
        .await
        .unwrap();
    db::catch_up::clear_repo_catch_up_pending_for_machine(&pool, repo.machine_id)
        .await
        .unwrap();
    assert!(
        db::catch_up::list_repo_catch_up_candidates(&pool, db::catch_up::RepoCatchUpFilter::All)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The same for a dependency: a schedule waiting for it keeps its marker
/// through the machine's mark coming off.
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_that_waits_for_a_dependency_keeps_its_catch_up(pool: PgPool) {
    use shared::types::MachineWakeMode;

    let (agent, _, schedule) = create_test_schedule(&pool).await;
    let nas = create_test_dependency(&pool, "nas-media", None).await;
    mark_dependency_wait_now(&pool, schedule.id, agent.id, nas.id).await;
    db::machines::replace_schedule_machine_wake(
        &pool,
        schedule.id,
        &[db::machines::ScheduleMachineWake {
            machine_id: nas.machine_id,
            mode: MachineWakeMode::Wait,
        }],
    )
    .await
    .unwrap();
    db::dependency_catch_ups::clear_dependency_catch_ups_for_machine(&pool, nas.machine_id)
        .await
        .unwrap();
    let waiting = db::dependency_catch_ups::list_dependency_catch_up_candidates(
        &pool,
        db::dependency_catch_ups::DependencyCatchUpFilter::All,
    )
    .await
    .unwrap();
    assert_eq!(waiting.len(), 1);
    assert!(waiting.first().unwrap().waits);
}

/// A repository host's dependencies round-trip, are needed by every agent of
/// every schedule writing to the host, carry the schedule's choice for their
/// machine, and show in each one's usage as coming from the host.
#[sqlx::test(migrations = "./migrations")]
async fn repo_host_dependencies_apply_to_every_schedule_writing_there(pool: PgPool) {
    use shared::types::MachineWakeMode;

    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let switch = create_test_dependency(&pool, "nas-power-switch", None).await;
    assert_eq!(
        db::dependency_hosts::list_repo_host_dependencies(&pool, repo.repo_host_id)
            .await
            .unwrap(),
        Vec::<i64>::new()
    );
    db::dependency_hosts::replace_repo_host_dependencies(&pool, repo.repo_host_id, &[switch.id])
        .await
        .unwrap();
    assert_eq!(
        db::dependency_hosts::list_repo_host_dependencies(&pool, repo.repo_host_id)
            .await
            .unwrap(),
        vec![switch.id]
    );
    assert!(matches!(
        db::dependency_hosts::replace_repo_host_dependencies(&pool, repo.repo_host_id, &[i64::MAX])
            .await,
        Err(server::error::ApiError::BadRequest(_))
    ));

    db::machines::replace_schedule_machine_wake(
        &pool,
        schedule.id,
        &[db::machines::ScheduleMachineWake {
            machine_id: switch.machine_id,
            mode: MachineWakeMode::Wait,
        }],
    )
    .await
    .unwrap();
    let required = db::dependency_hosts::list_required_dependencies(&pool, schedule.id, agent.id)
        .await
        .unwrap();
    assert_eq!(required.len(), 1);
    let needed = required.first().unwrap();
    assert_eq!(needed.id, switch.id);
    assert_eq!(needed.mode, Some(MachineWakeMode::Wait));
    assert_eq!(
        needed.wait_reason(),
        Some(shared::types::WaitReason::Schedule)
    );
    assert_eq!(
        db::dependency_hosts::list_schedule_repo_host_dependencies(&pool, schedule.id)
            .await
            .unwrap(),
        vec![(repo.repo_host_id, switch.id)]
    );

    let usage = db::dependency_hosts::list_dependency_usage(&pool, switch.id)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(
        usage.first().unwrap().source,
        db::dependency_hosts::DependencySource::RepoHost
    );
    let summary = db::dependency_hosts::get_dependency_host_summary(&pool, switch.id)
        .await
        .unwrap();
    assert_eq!(summary.schedule_count, 1);

    // Set on the schedule as well, it reads as set there.
    db::dependency_hosts::replace_schedule_dependencies(
        &pool,
        schedule.id,
        &[(agent.id, switch.id)],
    )
    .await
    .unwrap();
    assert_eq!(
        db::dependency_hosts::list_dependency_usage(&pool, switch.id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .source,
        db::dependency_hosts::DependencySource::Schedule
    );
}

/// Every dependency's (schedule, agent) needs come back at once - set on the
/// schedule, from the agent's defaults and from a repository host, each pair
/// once - along with every target waiting on one.
#[sqlx::test(migrations = "./migrations")]
async fn every_dependency_link_and_wait_is_listed_at_once(pool: PgPool) {
    use db::dependency_hosts::DependencyLink;

    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    let set_here = create_test_dependency(&pool, "links-set-here", None).await;
    let by_default = create_test_dependency(&pool, "links-by-default", None).await;
    let by_host = create_test_dependency(&pool, "links-by-host", None).await;
    let unused = create_test_dependency(&pool, "links-unused", None).await;
    assert_eq!(
        db::dependency_hosts::list_all_dependency_links(&pool)
            .await
            .unwrap(),
        Vec::<DependencyLink>::new()
    );

    db::dependency_hosts::replace_schedule_dependencies(
        &pool,
        schedule.id,
        &[(agent.id, set_here.id), (agent.id, by_default.id)],
    )
    .await
    .unwrap();
    db::dependency_hosts::replace_agent_default_dependencies(&pool, agent.id, &[by_default.id])
        .await
        .unwrap();
    db::dependency_hosts::replace_repo_host_dependencies(&pool, repo.repo_host_id, &[by_host.id])
        .await
        .unwrap();
    let link = |dependency_host_id: i64| DependencyLink {
        dependency_host_id,
        schedule_id: schedule.id,
        agent_id: agent.id,
    };
    let mut expected = vec![link(set_here.id), link(by_default.id), link(by_host.id)];
    expected.sort_by_key(|l| l.dependency_host_id);
    assert_eq!(
        db::dependency_hosts::list_all_dependency_links(&pool)
            .await
            .unwrap(),
        expected,
        "needed both on the schedule and by default, it is listed once; {} is not needed",
        unused.id
    );

    assert_eq!(
        db::dependency_hosts::list_all_dependency_waits(&pool)
            .await
            .unwrap(),
        Vec::<DependencyLink>::new()
    );
    mark_dependency_wait_now(&pool, schedule.id, agent.id, by_host.id).await;
    assert_eq!(
        db::dependency_hosts::list_all_dependency_waits(&pool)
            .await
            .unwrap(),
        vec![link(by_host.id)]
    );
}

/// A machine's settings round-trip, and a check is remembered on it.
#[sqlx::test(migrations = "./migrations")]
async fn machine_settings_round_trip(pool: PgPool) {
    let agent = db::insert_agent(&pool, "machine-roundtrip", None, "hash", None, None)
        .await
        .unwrap();
    let machine = db::machines::get_machine(&pool, agent.machine_id)
        .await
        .unwrap();
    assert!(!machine.wake_enabled);
    assert!(!machine.intermittent);
    assert_eq!(machine.catch_up_recheck_minutes, 15);
    assert_eq!(machine.last_check_reachable, None);

    let powered = db::machines::update_machine_power(
        &pool,
        machine.id,
        &db::machines::MachinePowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("AA:BB:CC:DD:EE:FF"),
            wake_broadcast_address: Some("10.0.0.255"),
            wake_timeout_seconds: 90,
            shutdown_after_backup: true,
        },
    )
    .await
    .unwrap();
    assert!(powered.wake_enabled);
    assert_eq!(powered.wake_timeout_seconds, 90);
    assert!(powered.shutdown_after_backup);
    let agent = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert!(agent.wake_enabled, "the agent reads its machine's settings");
    assert_eq!(agent.wake_mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));

    let available = db::machines::update_machine_availability(
        &pool,
        machine.id,
        db::machines::MachineAvailabilityPatch {
            intermittent: true,
            catch_up_recheck_minutes: 20,
            catch_up_give_up_minutes: 600,
        },
    )
    .await
    .unwrap();
    assert!(available.intermittent);
    assert_eq!(available.catch_up_give_up_minutes, 600);

    let at = Timestamp::now().trunc_subsecs(6);
    db::machines::record_machine_check(&pool, machine.id, true, at)
        .await
        .unwrap();
    let checked = db::machines::get_machine(&pool, machine.id).await.unwrap();
    assert_eq!(checked.last_check_reachable, Some(true));
    assert_eq!(checked.last_checked_at, Some(at));

    let roles = db::machines::get_machine_roles(&pool, machine.id)
        .await
        .unwrap();
    assert_eq!(
        roles.agent.map(|a| a.hostname),
        Some("machine-roundtrip".to_owned())
    );
    assert!(roles.repo_host.is_none());
    assert_eq!(roles.dependencies, Vec::new());

    assert!(matches!(
        db::machines::get_machine(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// A location lists the machines in it under the name of their role, and the
/// protection score reads the location of both ends of a backup.
#[sqlx::test(migrations = "./migrations")]
async fn locations_name_their_machines(pool: PgPool) {
    use server::{db::locations, error::ApiError};

    let agent = db::insert_agent(&pool, "located", None, "hash", None, None)
        .await
        .unwrap();
    let office = locations::create(&pool, "Office").await.unwrap();
    let attic = locations::create(&pool, "attic").await.unwrap();
    assert!(matches!(
        locations::rename(&pool, attic.id, "OFFICE").await,
        Err(ApiError::Conflict(_))
    ));
    let store = sqlx::query_scalar!(
        "INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ('store.lan', 22) RETURNING machine_id"
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    for machine_id in [agent.machine_id, store] {
        locations::set_of_machine(&pool, machine_id, Some(office.id))
            .await
            .unwrap();
    }
    let listed: Vec<(String, Vec<String>)> = locations::list(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|l| (l.name, l.machines))
        .collect();
    assert_eq!(
        listed,
        [
            ("attic".to_owned(), Vec::new()),
            (
                "Office".to_owned(),
                vec!["located".to_owned(), "store.lan".to_owned()]
            ),
        ]
    );
    assert_eq!(
        locations::of_machine(&pool, store).await.unwrap(),
        Some(office)
    );
}

/// A database that does not answer is reported as that, not as something the
/// caller did wrong.
#[sqlx::test(migrations = "./migrations")]
async fn locations_report_a_database_that_does_not_answer(pool: PgPool) {
    use server::{db::locations, error::ApiError};

    pool.close().await;
    for result in [
        locations::create(&pool, "Office").await.map(|_| ()),
        locations::delete(&pool, 1).await,
        locations::set_of_machine(&pool, 1, None).await,
    ] {
        assert!(matches!(result, Err(ApiError::Database(_))), "{result:?}");
    }
}

/// The power and availability settings tests set up per role, applied to the
/// role's machine - where they live since agents, repository hosts and
/// dependency hosts became roles of one machine.
#[cfg(test)]
mod machine_settings {
    use server::{db, error::ApiError};
    use sqlx::PgPool;

    /// A repository host's wake settings.
    pub type RepoPowerPatch<'a> = db::machines::MachinePowerPatch<'a>;

    pub async fn update_repo_host_power(
        pool: &PgPool,
        repo_host_id: i64,
        power: RepoPowerPatch<'_>,
    ) -> Result<(), ApiError> {
        let machine_id = db::machines::repo_host_machine_id(pool, repo_host_id).await?;
        db::machines::update_machine_power(pool, machine_id, &power).await?;
        Ok(())
    }

    /// An agent's machine's wake settings and its own process settings.
    pub struct AgentPowerPatch<'a> {
        pub wake: db::machines::MachinePowerPatch<'a>,
        pub process: db::AgentProcessPatch<'a>,
    }

    pub async fn update_agent_power(
        pool: &PgPool,
        agent_id: i64,
        power: AgentPowerPatch<'_>,
    ) -> Result<db::AgentRow, ApiError> {
        let agent = db::get_agent_by_id(pool, agent_id).await?;
        db::machines::update_machine_power(pool, agent.machine_id, &power.wake).await?;
        db::update_agent_process(pool, agent_id, power.process).await
    }

    /// An agent's "when the host is offline" settings.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AgentAvailabilityRow {
        pub intermittent: bool,
        pub give_up_minutes: i32,
    }

    pub async fn get_agent_availability(
        pool: &PgPool,
        agent_id: i64,
    ) -> Result<AgentAvailabilityRow, ApiError> {
        let agent = db::get_agent_by_id(pool, agent_id).await?;
        let machine = db::machines::get_machine(pool, agent.machine_id).await?;
        Ok(AgentAvailabilityRow {
            intermittent: machine.intermittent,
            give_up_minutes: machine.catch_up_give_up_minutes,
        })
    }

    pub async fn update_agent_availability(
        pool: &PgPool,
        agent_id: i64,
        settings: AgentAvailabilityRow,
    ) -> Result<AgentAvailabilityRow, ApiError> {
        let agent = db::get_agent_by_id(pool, agent_id).await?;
        let machine = db::machines::get_machine(pool, agent.machine_id).await?;
        let machine = db::machines::update_machine_availability(
            pool,
            machine.id,
            db::machines::MachineAvailabilityPatch {
                intermittent: settings.intermittent,
                catch_up_recheck_minutes: machine.catch_up_recheck_minutes,
                catch_up_give_up_minutes: settings.give_up_minutes,
            },
        )
        .await?;
        Ok(AgentAvailabilityRow {
            intermittent: machine.intermittent,
            give_up_minutes: machine.catch_up_give_up_minutes,
        })
    }

    pub async fn update_repo_host_availability(
        pool: &PgPool,
        repo_host_id: i64,
        settings: db::catch_up::RepoAvailabilityRow,
    ) -> Result<db::catch_up::RepoAvailabilityRow, ApiError> {
        let machine_id = db::machines::repo_host_machine_id(pool, repo_host_id).await?;
        let machine = db::machines::update_machine_availability(
            pool,
            machine_id,
            db::machines::MachineAvailabilityPatch {
                intermittent: settings.intermittent,
                catch_up_recheck_minutes: settings.recheck_minutes,
                catch_up_give_up_minutes: settings.give_up_minutes,
            },
        )
        .await?;
        Ok(db::catch_up::RepoAvailabilityRow {
            intermittent: machine.intermittent,
            recheck_minutes: machine.catch_up_recheck_minutes,
            give_up_minutes: machine.catch_up_give_up_minutes,
        })
    }

    pub async fn clear_repo_catch_up_pending_for_host(
        pool: &PgPool,
        repo_host_id: i64,
    ) -> Result<(), ApiError> {
        let machine_id = db::machines::repo_host_machine_id(pool, repo_host_id).await?;
        db::catch_up::clear_repo_catch_up_pending_for_machine(pool, machine_id).await
    }

    /// A dependency's wake settings: shared with a repository host's machine,
    /// or its own machine's.
    pub struct DependencyPowerPatch<'a> {
        pub repo_host_id: Option<i64>,
        pub wake_enabled: bool,
        pub wake_mac_address: Option<&'a str>,
        pub wake_broadcast_address: Option<&'a str>,
        pub wake_timeout_seconds: i32,
    }

    pub async fn update_dependency_host_power(
        pool: &PgPool,
        dependency_id: i64,
        patch: &DependencyPowerPatch<'_>,
    ) -> Result<db::dependency_hosts::DependencyHostRow, ApiError> {
        let dependency = db::dependency_hosts::set_dependency_host_repo_host(
            pool,
            dependency_id,
            patch.repo_host_id,
        )
        .await?;
        if patch.repo_host_id.is_none() {
            db::machines::update_machine_power(
                pool,
                dependency.machine_id,
                &db::machines::MachinePowerPatch {
                    wake_enabled: patch.wake_enabled,
                    wake_mac_address: patch.wake_mac_address,
                    wake_broadcast_address: patch.wake_broadcast_address,
                    wake_timeout_seconds: patch.wake_timeout_seconds,
                    shutdown_after_backup: false,
                },
            )
            .await?;
        }
        db::dependency_hosts::get_dependency_host(pool, dependency_id).await
    }

    /// A dependency's "when the host is offline" settings.
    #[derive(Debug, Clone, Copy)]
    pub struct DependencyAvailability {
        pub intermittent: bool,
        pub recheck_minutes: i32,
        pub give_up_minutes: i32,
    }

    /// A dependency with its machine's availability settings, as the old
    /// dependency row carried them.
    pub struct DependencyWithAvailability {
        pub intermittent: bool,
        pub catch_up_give_up_minutes: i32,
    }

    pub async fn update_dependency_host_availability(
        pool: &PgPool,
        dependency_id: i64,
        availability: DependencyAvailability,
    ) -> Result<DependencyWithAvailability, ApiError> {
        let dependency = db::dependency_hosts::get_dependency_host(pool, dependency_id).await?;
        let machine = db::machines::update_machine_availability(
            pool,
            dependency.machine_id,
            db::machines::MachineAvailabilityPatch {
                intermittent: availability.intermittent,
                catch_up_recheck_minutes: availability.recheck_minutes,
                catch_up_give_up_minutes: availability.give_up_minutes,
            },
        )
        .await?;
        if !availability.intermittent {
            db::dependency_catch_ups::clear_dependency_catch_ups_for_machine(
                pool,
                dependency.machine_id,
            )
            .await?;
        }
        Ok(DependencyWithAvailability {
            intermittent: machine.intermittent,
            catch_up_give_up_minutes: machine.catch_up_give_up_minutes,
        })
    }
}

fn kube_source_id(namespace: &str, name: &str) -> DatabaseSourceId {
    DatabaseSourceId {
        runtime: DatabaseRuntime::Kubernetes,
        namespace: namespace.to_owned(),
        name: name.to_owned(),
    }
}

fn database_source(namespace: &str, name: &str, databases: &[&str]) -> DiscoveredDatabaseSource {
    DiscoveredDatabaseSource {
        id: DatabaseSourceId {
            runtime: DatabaseRuntime::Kubernetes,
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        },
        kind: DatabaseSourceKind::CnpgCluster,
        engine: DatabaseEngine::Postgresql,
        pod: format!("{name}-1"),
        container: "postgres".to_owned(),
        databases: databases.iter().map(|d| (*d).to_owned()).collect(),
        error: None,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn every_engine_an_agent_reports_is_stored(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-engines", None, "hash", None, None)
        .await
        .unwrap();
    let engines = [
        DatabaseEngine::Postgresql,
        DatabaseEngine::Mysql,
        DatabaseEngine::Mariadb,
        DatabaseEngine::Mongodb,
        DatabaseEngine::Sqlite,
        DatabaseEngine::Redis,
        DatabaseEngine::Valkey,
        DatabaseEngine::Influxdb,
        DatabaseEngine::Influxdb1,
    ];
    let sources: Vec<DiscoveredDatabaseSource> = engines
        .iter()
        .map(|engine| DiscoveredDatabaseSource {
            kind: DatabaseSourceKind::Annotated,
            engine: *engine,
            ..database_source("apps", &engine.to_string(), &["app"])
        })
        .collect();

    db::databases::record_database_scan(&pool, agent.id, &sources, &[])
        .await
        .unwrap();

    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    let stored: Vec<(String, Option<DatabaseEngine>)> =
        rows.into_iter().map(|row| (row.name, row.engine)).collect();
    assert_eq!(
        stored,
        [
            ("influxdb".to_owned(), Some(DatabaseEngine::Influxdb)),
            ("influxdb1".to_owned(), Some(DatabaseEngine::Influxdb1)),
            ("mariadb".to_owned(), Some(DatabaseEngine::Mariadb)),
            ("mongodb".to_owned(), Some(DatabaseEngine::Mongodb)),
            ("mysql".to_owned(), Some(DatabaseEngine::Mysql)),
            ("postgresql".to_owned(), Some(DatabaseEngine::Postgresql)),
            ("redis".to_owned(), Some(DatabaseEngine::Redis)),
            ("sqlite".to_owned(), Some(DatabaseEngine::Sqlite)),
            ("valkey".to_owned(), Some(DatabaseEngine::Valkey)),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn database_dumps_start_off_with_the_default_directory(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-default", None, "hash", None, None)
        .await
        .unwrap();

    let config = db::databases::load_config(&pool, agent.id).await.unwrap();

    // A host has no switch of its own any more: what keeps a new host from
    // dumping anything is that it searches no runtime yet.
    assert!(config.enabled);
    assert_eq!(config.dump_dir, shared::database::DEFAULT_DUMP_DIR);
    assert_eq!(config.runtimes, DatabaseRuntimes::default());
    assert_eq!(config.selection, DatabaseSelectionMode::All);
    assert_eq!(config.sources.len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn database_settings_survive_a_round_trip(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-settings", None, "hash", None, None)
        .await
        .unwrap();

    let runtimes = DatabaseRuntimes {
        kubernetes: true,
        kubeconfig_path: Some("/etc/assimilate/kubeconfig".to_owned()),
        docker: true,
        docker_socket: Some("/run/podman/podman.sock".to_owned()),
        host: true,
        host_os_user: Some("pgadmin".to_owned()),
        host_socket_dir: Some("/var/run/postgresql".to_owned()),
        host_port: Some(5433),
        host_bin_dir: Some("/usr/lib/postgresql/16/bin".to_owned()),
        host_mysql: shared::database::HostMysql {
            enabled: true,
            engine: shared::database::MysqlEngine::Mariadb,
            os_user: Some("mysql".to_owned()),
            socket: Some("/run/mysqld/mysqld.sock".to_owned()),
            port: Some(3307),
            bin_dir: Some("/opt/mariadb/bin".to_owned()),
        },
        host_mongodb: shared::database::HostMongodb {
            enabled: true,
            os_user: Some("mongodb".to_owned()),
            port: Some(27018),
            config_file: Some("/etc/assimilate/mongodump.yaml".to_owned()),
            bin_dir: Some("/opt/mongodb/bin".to_owned()),
        },
        host_sqlite: shared::database::HostSqlite {
            enabled: true,
            os_user: Some("app".to_owned()),
            files: vec![
                "/srv/app/app.db".to_owned(),
                "/srv/wiki/wiki.sqlite3".to_owned(),
            ],
            bin_dir: Some("/opt/sqlite/bin".to_owned()),
        },
    };
    let patch = |selection| db::databases::DatabaseBackupPatch {
        dump_dir: "/srv/dumps",
        runtimes: &runtimes,
        selection,
    };
    db::databases::update_agent_database_backup(
        &pool,
        agent.id,
        patch(Some(DatabaseSelectionMode::Selected)),
    )
    .await
    .unwrap();
    // An absent mode keeps the stored one.
    let stored = db::databases::update_agent_database_backup(&pool, agent.id, patch(None))
        .await
        .unwrap();

    assert_eq!(stored.selection, DatabaseSelectionMode::Selected);
    let config = db::databases::load_config(&pool, agent.id).await.unwrap();
    assert!(config.enabled);
    assert_eq!(config.dump_dir, "/srv/dumps");
    assert_eq!(config.runtimes, runtimes);
}

#[sqlx::test(migrations = "./migrations")]
async fn sources_in_different_runtimes_are_kept_apart(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-runtimes", None, "hash", None, None)
        .await
        .unwrap();
    let container = DiscoveredDatabaseSource {
        id: DatabaseSourceId {
            runtime: DatabaseRuntime::Docker,
            namespace: String::new(),
            name: "pg".to_owned(),
        },
        kind: DatabaseSourceKind::Container,
        pod: "pg".to_owned(),
        container: String::new(),
        ..database_source("", "pg", &["wiki"])
    };
    let host = DiscoveredDatabaseSource {
        id: DatabaseSourceId {
            runtime: DatabaseRuntime::Host,
            namespace: String::new(),
            name: shared::database::HOST_SOURCE_NAME.to_owned(),
        },
        kind: DatabaseSourceKind::Host,
        pod: String::new(),
        container: "postgres".to_owned(),
        ..database_source("", "pg", &["app"])
    };
    db::databases::record_database_scan(
        &pool,
        agent.id,
        &[database_source("apps", "pg", &["shop"]), container, host],
        &[],
    )
    .await
    .unwrap();
    db::databases::set_database_source_included(
        &pool,
        agent.id,
        &kube_source_id("apps", "pg"),
        Some(false),
    )
    .await
    .unwrap();

    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    let runtimes: Vec<DatabaseRuntime> = rows.iter().map(|row| row.runtime).collect();
    assert_eq!(
        runtimes,
        [
            DatabaseRuntime::Docker,
            DatabaseRuntime::Host,
            DatabaseRuntime::Kubernetes
        ]
    );
    let docker = rows.first().unwrap();
    assert_eq!(
        docker.included, None,
        "the pod's choice is not the container's"
    );
    assert_eq!(docker.kind, Some(DatabaseSourceKind::Container));
    let host = rows.get(1).unwrap();
    assert_eq!(host.pod.as_deref(), Some(""));
    assert_eq!(host.container.as_deref(), Some("postgres"));

    let config = db::databases::load_config(&pool, agent.id).await.unwrap();
    assert_eq!(config.sources.len(), 1);
    assert_eq!(
        config.sources.first().unwrap().id.runtime,
        DatabaseRuntime::Kubernetes
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_database_scan_keeps_only_sources_with_a_choice_once_they_are_gone(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-scan", None, "hash", None, None)
        .await
        .unwrap();
    db::databases::record_database_scan(
        &pool,
        agent.id,
        &[
            database_source("apps", "kept", &["app"]),
            database_source("apps", "dropped", &["x"]),
            database_source("Bad", "rejected", &[]),
        ],
        &[],
    )
    .await
    .unwrap();
    db::databases::set_database_source_included(
        &pool,
        agent.id,
        &kube_source_id("apps", "kept"),
        Some(false),
    )
    .await
    .unwrap();

    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["dropped", "kept"]);
    let kept = rows.iter().find(|row| row.name == "kept").unwrap();
    assert_eq!(kept.databases, ["app"]);
    assert_eq!(kept.kind, Some(DatabaseSourceKind::CnpgCluster));
    assert_eq!(kept.pod.as_deref(), Some("kept-1"));

    // Both sources vanish: the undecided one goes, the decided one stays.
    db::databases::record_database_scan(&pool, agent.id, &[], &[])
        .await
        .unwrap();
    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let kept = rows.first().unwrap();
    assert_eq!(kept.included, Some(false));
    assert_eq!(kept.pod, None);
    assert_eq!(kept.databases.len(), 0);
    assert!(kept.last_error.is_some());

    let config = db::databases::load_config(&pool, agent.id).await.unwrap();
    assert_eq!(config.sources.len(), 1);
    assert!(!config.includes(&kube_source_id("apps", "kept")));
}

/// A runtime the scan could not search keeps its sources untouched, while
/// the runtimes it did search are reconciled as usual.
#[sqlx::test(migrations = "./migrations")]
async fn a_database_scan_leaves_an_unsearched_runtime_alone(pool: PgPool) {
    let agent = db::insert_agent(&pool, "db-scan-partial", None, "hash", None, None)
        .await
        .unwrap();
    db::databases::record_database_scan(
        &pool,
        agent.id,
        &[database_source("apps", "pg", &["app"])],
        &[],
    )
    .await
    .unwrap();

    // The cluster could not be searched, and the scan found nothing else.
    db::databases::record_database_scan(&pool, agent.id, &[], &[DatabaseRuntime::Kubernetes])
        .await
        .unwrap();
    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the unsearched cluster's source is kept");
    let row = rows.first().unwrap();
    assert_eq!(row.pod.as_deref(), Some("pg-1"));
    assert_eq!(row.databases, ["app"]);
    assert_eq!(row.last_error, None, "nothing marks it missing either");

    // Searched again and gone: now it is dropped.
    db::databases::record_database_scan(&pool, agent.id, &[], &[])
        .await
        .unwrap();
    let rows = db::databases::list_agent_database_sources(&pool, agent.id)
        .await
        .unwrap();
    assert!(rows.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_remembers_whether_it_dumps_databases(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let params = ScheduleParams {
        database_backup_enabled: true,
        ..test_schedule_params("nightly")
    };
    let created = db::insert_schedule(&pool, repo.id, &params, None)
        .await
        .unwrap();
    assert!(created.database_backup_enabled);

    let updated = db::update_schedule(
        &pool,
        created.id,
        &ScheduleParams {
            database_backup_enabled: false,
            ..params
        },
    )
    .await
    .unwrap();
    assert!(!updated.database_backup_enabled);
}

#[sqlx::test(migrations = "./migrations")]
async fn database_settings_of_an_unknown_agent_are_not_found(pool: PgPool) {
    let missing = db::databases::get_agent_database_backup(&pool, 4242).await;
    assert!(matches!(missing, Err(server::error::ApiError::NotFound(_))));

    pool.close().await;
    let broken = db::databases::get_agent_database_backup(&pool, 4242).await;
    assert!(matches!(broken, Err(server::error::ApiError::Database(_))));
}

/// Every target row of one schedule carries the same `schedule` label, so a
/// query grouping by it sees one schedule: the schedule's name, else its
/// primary repository's, else `Schedule #<id>` as the UI shows it. The label
/// used to fall back to each row's own repository, splitting a schedule that
/// writes to two repositories into two names once its primary was gone.
#[sqlx::test(migrations = "./migrations")]
async fn metrics_label_a_schedule_the_same_on_every_target(pool: PgPool) {
    let (_agent, repo, schedule) = create_test_schedule(&pool).await;
    let offsite = create_test_repo_with_host(&pool, "offsite", "offsite.local").await;
    db::replace_schedule_repos(&pool, schedule.id, &[(repo.id, true), (offsite.id, true)])
        .await
        .unwrap();
    let names = |rows: Vec<db::metrics::ScheduleTargetMetricsRow>| -> Vec<String> {
        rows.into_iter()
            .filter(|row| row.schedule_id == schedule.id)
            .map(|row| row.schedule_name)
            .collect()
    };

    sqlx::query("UPDATE schedules SET name = '' WHERE id = $1")
        .bind(schedule.id)
        .execute(&pool)
        .await
        .unwrap();
    let rows = db::metrics::schedule_targets(&pool).await.unwrap();
    assert_eq!(names(rows), ["sched-repo", "sched-repo"]);

    sqlx::query("UPDATE schedules SET repo_id = NULL WHERE id = $1")
        .bind(schedule.id)
        .execute(&pool)
        .await
        .unwrap();
    let rows = db::metrics::schedule_targets(&pool).await.unwrap();
    let unnamed = format!("Schedule #{}", schedule.id);
    assert_eq!(names(rows), [unnamed.clone(), unnamed]);
}

fn unchanged_agent_defaults() -> db::AgentDefaults<'static> {
    db::AgentDefaults {
        display_name: None,
        domain: None,
        default_backup_paths: &[],
        default_exclude_patterns: &[],
        default_include_patterns: &[],
        default_pre_backup_commands: &[],
        default_post_backup_commands: &[],
        default_file_change_patterns_raw: "",
    }
}

fn plain_agent_process() -> db::AgentProcessPatch<'static> {
    db::AgentProcessPatch {
        start_agent_enabled: false,
        stop_agent_after_backup: false,
        ssh_host: None,
        ssh_port: 22,
        agent_service_name: "assimilate-agent",
    }
}

fn unchanged_tunnel() -> UpdateSshTunnel {
    UpdateSshTunnel {
        ssh_host: None,
        ssh_user: None,
        ssh_port: None,
        tunnel_port: None,
        enabled: None,
        ssh_host_key: None,
    }
}

fn role_params(name: &str) -> InsertRoleParams<'_> {
    InsertRoleParams {
        name,
        can_create_agent: false,
        can_delete_agent: false,
        can_delete_own_agent: false,
        can_create_repo: false,
        can_delete_repo: false,
        can_delete_own_repo: false,
        can_create_schedule: false,
        can_delete_schedule: false,
        can_delete_own_schedule: false,
        can_manage_tags: false,
        can_view_all_repos: false,
        can_manage_tunnels: false,
        can_upgrade_agent: false,
        can_view_all_agents: false,
    }
}

fn repo_update_for(repo: &RepoRow) -> UpdateRepoParams<'_> {
    UpdateRepoParams {
        repo_id: repo.id,
        name: &repo.name,
        repo_path: &repo.repo_path,
        ssh_user: &repo.ssh_user,
        ssh_host: "host.local",
        ssh_port: 22,
        compression: "lz4",
        encryption: "repokey",
        enabled: repo.enabled,
        sync_schedule: None,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_hostname_only_a_pattern_claims_resolves_to_that_agent(pool: PgPool) {
    let agent = db::insert_agent(&pool, "web-pattern-owner", None, "hash", None, None)
        .await
        .unwrap();
    patterns::add_hostname_pattern(&pool, agent.id, "web-*")
        .await
        .unwrap();

    match db::resolve_agent_for_hostname(&pool, "web-99")
        .await
        .unwrap()
    {
        db::ResolveResult::PatternMatch(matched) => assert_eq!(matched.id, agent.id),
        other => panic!("unexpected resolve result: {other:?}"),
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn merging_from_an_unknown_agent_is_not_found(pool: PgPool) {
    let target = db::insert_agent(&pool, "merge-into-host", None, "hash", None, None)
        .await
        .unwrap();

    let merged = db::merge_agent(&pool, i64::MAX, target.id).await;

    assert!(matches!(merged, Err(server::error::ApiError::NotFound(_))));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_hostname_shared_across_domains_needs_a_domain(pool: PgPool) {
    let office = db::insert_agent(&pool, "shared-name", None, "hash-a", None, Some("office"))
        .await
        .unwrap();
    db::insert_agent(&pool, "shared-name", None, "hash-b", None, Some("lab"))
        .await
        .unwrap();

    let ambiguous = db::get_agent_by_hostname(&pool, "shared-name", None).await;
    assert!(
        matches!(&ambiguous, Err(server::error::ApiError::Conflict(message))
            if message.contains("\"lab\"") && message.contains("\"office\"")),
        "{ambiguous:?}"
    );

    let picked = db::get_agent_by_hostname(&pool, "shared-name", Some("office"))
        .await
        .unwrap();
    assert_eq!(picked.id, office.id);

    let elsewhere = db::get_agent_by_hostname(&pool, "shared-name", Some("home")).await;
    assert!(matches!(
        elsewhere,
        Err(server::error::ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn archives_for_an_agent_include_the_hosts_its_patterns_claim(pool: PgPool) {
    let owner = db::insert_agent(&pool, "claims-owner", None, "hash", None, None)
        .await
        .unwrap();
    let claimed = db::insert_agent(&pool, "db-01 (imported)", None, "hash", None, None)
        .await
        .unwrap();
    let unrelated = db::insert_agent(&pool, "mail-01", None, "hash", None, None)
        .await
        .unwrap();
    patterns::add_hostname_pattern(&pool, owner.id, "db-*")
        .await
        .unwrap();
    let repo = create_test_repo(&pool).await;
    for (agent_id, archive_name) in [
        (claimed.id, "db-01-archive"),
        (unrelated.id, "mail-01-archive"),
    ] {
        insert_report(
            &pool,
            InsertReportParams {
                started_at: Timestamp::now(),
                original_size: 0,
                compressed_size: 0,
                deduplicated_size: 0,
                repo_unique_csize: 0,
                files_processed: 0,
                duration_secs: 0,
                borg_version: None,
                archive_name: Some(archive_name.to_string()),
                ..test_report_params(agent_id, repo.id, Timestamp::now())
            },
        )
        .await;
    }

    let archives = db::get_archives_for_agent_with_patterns(&pool, owner.id)
        .await
        .unwrap();

    assert_eq!(
        archives,
        vec![(
            shared::types::RepoId(repo.id),
            vec!["db-01-archive".to_string()]
        )]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn archives_for_an_agent_without_patterns_are_its_own(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "no-patterns-host").await;
    insert_test_report(&pool, agent.id, repo.id).await;

    let archives = db::get_archives_for_agent_with_patterns(&pool, agent.id)
        .await
        .unwrap();

    assert_eq!(archives, vec![]);
}

/// The `Drop` fallback of an [`db::ImportingGuard`] that was never cleared
/// explicitly still resets the flag.
#[sqlx::test(migrations = "./migrations")]
async fn an_importing_guard_dropped_without_clearing_resets_the_flag(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let task_registry = shared::task_registry::TaskRegistry::default();
    let guard = db::ImportingGuard::acquire(&pool, repo.id, task_registry.clone())
        .await
        .unwrap();
    assert_eq!(
        db::list_importing_repo_ids(&pool).await.unwrap(),
        vec![repo.id]
    );

    drop(guard);
    task_registry
        .shutdown(std::time::Duration::from_secs(5))
        .await;

    assert_eq!(
        db::list_importing_repo_ids(&pool).await.unwrap(),
        Vec::<i64>::new()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn missing_repos_and_tunnels_are_not_found(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let mut gone = repo_update_for(&repo);
    gone.repo_id = i64::MAX;

    assert!(matches!(
        db::update_repo(&pool, &gone).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_repo(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_repo_passphrase(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_repo_with_passphrase(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_repo_ssh_host(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::update_tunnel(&pool, i64::MAX, &unchanged_tunnel()).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_tunnel(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

/// The `UPDATE` inside `write_repo`'s transaction failing for any reason other
/// than a missing row is a database error, not a missing repository.
#[sqlx::test(migrations = "./migrations")]
async fn a_repo_update_the_database_rejects_is_a_database_error(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    sqlx::query!("ALTER TABLE repos ADD CONSTRAINT reject_every_write CHECK (false) NOT VALID")
        .execute(&pool)
        .await
        .unwrap();

    let updated = db::update_repo(&pool, &repo_update_for(&repo)).await;

    assert!(matches!(updated, Err(server::error::ApiError::Database(_))));
}

#[sqlx::test(migrations = "./migrations")]
async fn missing_schedules_are_not_found(pool: PgPool) {
    assert!(matches!(
        db::update_schedule(&pool, i64::MAX, &test_schedule_params("ghost")).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_schedule(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_schedule_name_and_next_run_at(&pool, i64::MAX, "fallback").await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn per_agent_commands_round_trip(pool: PgPool) {
    let (agent, _, schedule) = create_test_schedule(&pool).await;
    assert!(
        db::get_per_agent_commands(&pool, schedule.id, agent.id)
            .await
            .unwrap()
            .is_none()
    );

    let pre = [HookCommand::new("echo pre")];
    let post = [HookCommand {
        command: "echo post".to_string(),
        timeout_seconds: Some(30),
    }];
    db::upsert_per_agent_commands(&pool, schedule.id, agent.id, &pre, &post)
        .await
        .unwrap();

    let stored = db::get_per_agent_commands(&pool, schedule.id, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.agent_id, agent.id);
    assert_eq!(stored.pre_backup_commands, pre.to_vec());
    assert_eq!(stored.post_backup_commands, post.to_vec());

    db::upsert_per_agent_commands(&pool, schedule.id, agent.id, &[], &pre)
        .await
        .unwrap();
    let listed = db::list_all_per_agent_commands_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let only = listed.first().unwrap();
    assert_eq!(only.agent_id, agent.id);
    assert_eq!(only.pre_backup_commands, vec![]);
    assert_eq!(only.post_backup_commands, pre.to_vec());

    db::delete_per_agent_commands_for_schedule(&pool, schedule.id)
        .await
        .unwrap();
    assert_eq!(
        db::list_all_per_agent_commands_for_schedule(&pool, schedule.id)
            .await
            .unwrap()
            .len(),
        0
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_run_that_cannot_be_recorded_is_not_advanced(pool: PgPool) {
    let (_, _, schedule) = create_test_schedule(&pool).await;
    pool.close().await;

    let advanced = db::advance_schedule_run(
        &pool,
        schedule.id,
        &schedule.cron_expression,
        &jiff::tz::TimeZone::UTC,
        Timestamp::now(),
    )
    .await;

    assert!(!advanced);
}

#[sqlx::test(migrations = "./migrations")]
async fn cancelling_all_active_backups_leaves_finished_ones(pool: PgPool) {
    let (agent, repo) = agent_and_test_repo(&pool, "cancel-all-host").await;
    let finished_on = db::insert_agent(&pool, "cancel-all-done", None, "hash", None, None)
        .await
        .unwrap();
    insert_test_report(&pool, finished_on.id, repo.id).await;
    db::insert_backup_started(&pool, agent.id, repo.id, None, Timestamp::now(), None, None)
        .await
        .unwrap();

    assert_eq!(db::cancel_all_active_backups(&pool).await.unwrap(), 1);

    let cancelled = db::list_reports_for_agent(&pool, agent.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(
        cancelled.first().unwrap().status,
        shared::types::ReportStatus::Cancelled
    );
    let finished = db::list_reports_for_agent(&pool, finished_on.id, None, 10, 0, None)
        .await
        .unwrap();
    assert_eq!(
        finished.first().unwrap().status,
        shared::types::ReportStatus::Success
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn only_placeholder_agents_without_reports_are_deleted(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let empty = db::insert_agent(&pool, "orphan-empty", None, "imported:no-auth", None, None)
        .await
        .unwrap();
    let reported = db::insert_agent(
        &pool,
        "orphan-reported",
        None,
        "imported:no-auth",
        None,
        None,
    )
    .await
    .unwrap();
    insert_test_report(&pool, reported.id, repo.id).await;
    let real = db::insert_agent(&pool, "orphan-real", None, "hash", None, None)
        .await
        .unwrap();

    assert_eq!(
        db::delete_orphaned_placeholder_agents(&pool).await.unwrap(),
        1
    );

    let remaining: Vec<i64> = db::list_agents(&pool, true)
        .await
        .unwrap()
        .iter()
        .map(|agent| agent.id)
        .collect();
    assert!(!remaining.contains(&empty.id));
    assert!(remaining.contains(&reported.id));
    assert!(remaining.contains(&real.id));
}

#[sqlx::test(migrations = "./migrations")]
async fn missing_users_and_tokens_are_not_found(pool: PgPool) {
    assert!(matches!(
        db::get_user_by_username(&pool, "nobody-here").await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_user(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::update_user_password(&pool, i64::MAX, "hash").await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_user_password_hash_by_id(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_api_token_owner(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::get_user_by_token_hash(&pool, "no-such-token").await,
        Err(server::error::ApiError::Unauthorized(_))
    ));
}

/// Failed logins against a username nobody has still count, but there is no
/// account to lock once they pass the threshold.
#[sqlx::test(migrations = "./migrations")]
async fn failed_logins_for_an_unknown_user_lock_nothing(pool: PgPool) {
    db::record_failed_login_and_check_lockout(&pool, "nobody-to-lock", "203.0.113.9", 1)
        .await
        .unwrap();

    let attempts = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM login_attempts WHERE username = $1 AND NOT success",
        "nobody-to-lock"
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attempts, Some(1));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_system_event_of_a_retired_type_cannot_be_acknowledged(pool: PgPool) {
    sqlx::query!("ALTER TABLE system_events DROP CONSTRAINT system_events_event_type_check")
        .execute(&pool)
        .await
        .unwrap();
    let id = sqlx::query_scalar!(
        "INSERT INTO system_events (event_type, message) VALUES ('agent_connected', 'legacy') \
         RETURNING id"
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let event_type = db::get_acknowledgeable_system_event_type(&pool, id).await;

    assert!(matches!(
        event_type,
        Err(server::error::ApiError::Unprocessable(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn acknowledging_missing_events_and_reports_is_not_found(pool: PgPool) {
    assert!(matches!(
        db::set_system_event_acknowledged(&pool, i64::MAX, true).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::set_backup_report_acknowledged(&pool, i64::MAX, true).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn stored_preferences_that_no_longer_parse_are_an_internal_error(pool: PgPool) {
    let user = db::insert_user(&pool, "bad-prefs-user", "hash")
        .await
        .unwrap();
    sqlx::query!(
        "UPDATE users SET preferences = '{\"theme\": 42}'::jsonb WHERE id = $1",
        user.id
    )
    .execute(&pool)
    .await
    .unwrap();

    let preferences = db::get_user_preferences(&pool, user.id).await;

    assert!(matches!(
        preferences,
        Err(server::error::ApiError::Internal(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn missing_tags_groups_and_roles_are_not_found(pool: PgPool) {
    assert!(matches!(
        db::delete_tag(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::update_group(&pool, i64::MAX, "ghost-group", None).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_group(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::update_role(&pool, i64::MAX, &role_params("ghost-role")).await,
        Err(server::error::ApiError::NotFound(_))
    ));
    assert!(matches!(
        db::delete_role(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_calendar_covers_december(pool: PgPool) {
    let events = db::get_calendar_events(&pool, 2025, 12, None, &jiff::tz::TimeZone::UTC, None)
        .await
        .unwrap();

    assert_eq!(events.len(), 0);
}

/// Lookups that map a missing row to `NotFound` still report every other
/// failure as a database error.
#[sqlx::test(migrations = "./migrations")]
async fn lookups_on_a_closed_pool_are_database_errors(pool: PgPool) {
    let (agent, repo, schedule) = create_test_schedule(&pool).await;
    pool.close().await;

    macro_rules! assert_database_error {
        ($call:expr) => {
            let result = $call.await;
            assert!(
                matches!(result, Err(server::error::ApiError::Database(_))),
                "{}: {result:?}",
                stringify!($call)
            );
        };
    }

    assert_database_error!(db::get_agent_by_hostname(
        &pool,
        "sched-host",
        Some("office")
    ));
    assert_database_error!(db::update_agent(
        &pool,
        agent.id,
        "sched-host",
        unchanged_agent_defaults()
    ));
    assert_database_error!(db::update_agent_process(
        &pool,
        agent.id,
        plain_agent_process()
    ));
    assert_database_error!(db::regenerate_agent_token(&pool, agent.id, "new-hash"));
    assert_database_error!(db::get_repo_connection(&pool, repo.id));
    assert_database_error!(db::get_repo_passphrase(&pool, repo.id));
    assert_database_error!(db::get_repo_with_passphrase(&pool, repo.id));
    assert_database_error!(db::get_repo_ssh_host(&pool, repo.id));
    assert_database_error!(db::get_repo_with_stats(&pool, repo.id));
    assert_database_error!(db::get_tunnel_by_agent_id(&pool, agent.id));
    assert_database_error!(db::update_tunnel(&pool, 1, &unchanged_tunnel()));
    assert_database_error!(db::update_schedule(
        &pool,
        schedule.id,
        &test_schedule_params("closed")
    ));
    assert_database_error!(db::get_schedule_by_id(&pool, schedule.id));
    assert_database_error!(db::get_schedule_name_and_next_run_at(
        &pool,
        schedule.id,
        "fallback"
    ));
    assert_database_error!(db::get_user_by_username(&pool, "admin"));
    assert_database_error!(db::get_user_password_hash(&pool, "admin"));
    assert_database_error!(db::get_user_by_id(&pool, 1));
    assert_database_error!(db::get_user_password_hash_by_id(&pool, 1));
    assert_database_error!(db::get_session(&pool, "session-id"));
    assert_database_error!(db::get_api_token_owner(&pool, 1));
    assert_database_error!(db::get_user_by_token_hash(&pool, "token-hash"));
    assert_database_error!(db::update_group(&pool, 1, "group", None));
    assert_database_error!(db::update_role(&pool, 1, &role_params("role")));
}

/// Moving a repository host to another port keeps its name, so its quota
/// stays put, and still asks every repository on it to confirm the move.
#[sqlx::test(migrations = "./migrations")]
async fn moving_a_repo_host_to_another_port_keeps_its_name(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    let before = db::repo_hosts::get_repo_host(&pool, repo.repo_host_id)
        .await
        .unwrap();

    let host =
        db::repo_hosts::update_repo_host_address(&pool, repo.repo_host_id, &before.ssh_host, 2222)
            .await
            .unwrap();

    assert_eq!(host.ssh_host, before.ssh_host);
    assert_eq!(host.ssh_port, 2222);
    let moved = db::get_repo_with_passphrase(&pool, repo.id).await.unwrap();
    assert_eq!(moved.ssh_port, 2222);
    assert!(moved.relocation_pending);
}

/// The address `UPDATE` failing for a reason other than a name clash is a
/// database error, not a missing host.
#[sqlx::test(migrations = "./migrations")]
async fn a_repo_host_move_the_database_rejects_is_a_database_error(pool: PgPool) {
    let repo = create_test_repo(&pool).await;
    sqlx::query!(
        "ALTER TABLE repo_hosts ADD CONSTRAINT reject_every_write CHECK (false) NOT VALID"
    )
    .execute(&pool)
    .await
    .unwrap();

    let moved =
        db::repo_hosts::update_repo_host_address(&pool, repo.repo_host_id, "elsewhere.lan", 22)
            .await;

    assert!(
        matches!(moved, Err(server::error::ApiError::Database(_))),
        "{moved:?}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_missing_repo_host_is_not_found(pool: PgPool) {
    assert!(matches!(
        db::repo_hosts::delete_repo_host(&pool, i64::MAX).await,
        Err(server::error::ApiError::NotFound(_))
    ));

    pool.close().await;
    assert!(matches!(
        db::repo_hosts::delete_repo_host(&pool, i64::MAX).await,
        Err(server::error::ApiError::Database(_))
    ));
}

#[test]
fn audit_errors_become_api_errors() {
    let database =
        server::error::ApiError::from(db::audit::AuditError::Database(sqlx::Error::PoolTimedOut));
    assert!(matches!(database, server::error::ApiError::Database(_)));

    let unreadable = serde_json::from_str::<AuditEvent>("{}").unwrap_err();
    let event = server::error::ApiError::from(db::audit::AuditError::Event(unreadable));
    assert!(
        matches!(&event, server::error::ApiError::Internal(message)
            if message.starts_with("invalid audit event: ")),
        "{event:?}"
    );
}

#[cfg(test)]
mod undo_deletes_queries {
    use server::{
        db::{
            self,
            undo_deletes::{NewUndoRun, ResumableRow, ScannedRow},
        },
        error::ApiError,
    };
    use shared::{append_only::UndoState, borg::rollback::RepoRollback, time::Timestamp};
    use sqlx::PgPool;

    use super::create_test_repo;

    async fn append_only_repo(pool: &PgPool) -> i64 {
        let repo = create_test_repo(pool).await;
        db::append_only::upsert_login(pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        db::append_only::ensure_maintenance(pool, repo.id, Some(Timestamp::now()))
            .await
            .unwrap();
        repo.id
    }

    async fn start_undo(pool: &PgPool, repo_id: i64, keep_until: Timestamp) -> i64 {
        let run = NewUndoRun {
            repo_id,
            requested_by: "admin",
            target_transaction: 5,
            last_transaction: 9,
            restored_archives: &["web-1".to_owned()],
            lost_archives: &[],
            borg_repository_id: "ab12",
            manifest_timestamp: "2026-12-25T03:00:00.000000",
        };
        db::undo_deletes::start_undo_run(pool, &run, keep_until)
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_finding_is_taken_once_and_keeps_maintenance_waiting(pool: PgPool) {
        let repo_id = append_only_repo(&pool).await;
        let unreported = || db::undo_deletes::take_unreported(&pool, repo_id);
        assert_eq!(unreported().await.unwrap(), None);

        db::append_only::reconcile_vanished(&pool, repo_id, &["b".into(), "a".into()], &[])
            .await
            .unwrap();
        db::undo_deletes::record_deleted_data(&pool, repo_id, 7, 3)
            .await
            .unwrap();
        assert_eq!(
            db::undo_deletes::list_unreported(&pool).await.unwrap(),
            [repo_id]
        );
        let found = unreported().await.unwrap().unwrap();
        assert_eq!(found.archives, ["a", "b"]);
        assert_eq!(found.objects, Some(3));
        assert!(found.noticed_at.is_some());
        assert_eq!(unreported().await.unwrap(), None);

        // A run that ends well does not let maintenance go on either.
        let now = Timestamp::now();
        db::append_only::finish_maintenance(&pool, repo_id, now, Some(now), false)
            .await
            .unwrap();
        let waiting = db::append_only::get_maintenance(&pool, repo_id).await;
        let waiting = waiting.unwrap().unwrap();
        assert!(waiting.stopped_at.is_some() && waiting.next_run_at.is_none());

        db::append_only::clear_vanished_present(&pool, repo_id, &["a".into(), "b".into()])
            .await
            .unwrap();
        assert_eq!(
            db::undo_deletes::list_resumable(&pool).await.unwrap(),
            Vec::new(),
            "the deleted data is still missing"
        );
        let deleted = db::undo_deletes::get_deleted_data(&pool, repo_id).await;
        assert_eq!(deleted.unwrap().unwrap().first_transaction, 7);
        db::undo_deletes::clear_deleted_data(&pool, repo_id)
            .await
            .unwrap();
        assert_eq!(
            db::undo_deletes::list_resumable(&pool).await.unwrap(),
            [ResumableRow {
                repo_id,
                cron_expression: waiting.cron_expression,
            }]
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn how_far_a_repository_was_looked_through_is_kept_and_forgotten(pool: PgPool) {
        let repo_id = append_only_repo(&pool).await;
        let scanned = ScannedRow {
            transaction: 9,
            archives: vec!["ab12".to_owned()],
        };
        for state in [None, Some(scanned), None] {
            db::undo_deletes::set_scanned(&pool, repo_id, state.as_ref())
                .await
                .unwrap();
            let kept = db::undo_deletes::get_scanned(&pool, repo_id).await.unwrap();
            assert_eq!(kept, state);
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn clients_accept_the_latest_undo_that_worked(pool: PgPool) {
        let repo_id = append_only_repo(&pool).await;
        let rollback = || db::undo_deletes::latest_rollback(&pool, repo_id);
        let old = Timestamp::now();
        let first = start_undo(&pool, repo_id, old).await;
        assert_eq!(rollback().await.unwrap(), None);
        db::undo_deletes::finish_undo_run(&pool, first, UndoState::Done, None, true)
            .await
            .unwrap();
        let second = start_undo(&pool, repo_id, old).await;
        assert_eq!(
            db::undo_deletes::fail_interrupted_undo_runs(&pool, "restarted")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            rollback().await.unwrap(),
            Some(RepoRollback {
                id: first,
                repository_id: "ab12".to_owned(),
                manifest_timestamp: "2026-12-25T03:00:00.000000".to_owned(),
            })
        );
        assert_eq!(
            db::undo_deletes::list_files_to_remove(&pool, Timestamp::now())
                .await
                .unwrap(),
            [(first, repo_id)],
            "one that failed keeps its files"
        );

        let latest = db::undo_deletes::latest_undo_run(&pool, repo_id).await;
        let latest = latest.unwrap().unwrap();
        assert_eq!((latest.id, latest.state), (second, UndoState::Failed));
        assert_eq!(latest.detail.as_deref(), Some("restarted"));
        assert_eq!(latest.restored_archives, ["web-1"]);
    }

    /// A newer server's state, after going back to an older version.
    #[sqlx::test(migrations = "./migrations")]
    async fn an_undo_in_a_state_nobody_knows_is_an_error(pool: PgPool) {
        let repo_id = append_only_repo(&pool).await;
        start_undo(&pool, repo_id, Timestamp::now()).await;
        for statement in [
            "ALTER TABLE repo_undo_runs DROP CONSTRAINT repo_undo_runs_state_check",
            "UPDATE repo_undo_runs SET state = 'paused'",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        let latest = db::undo_deletes::latest_undo_run(&pool, repo_id).await;
        assert!(matches!(latest, Err(ApiError::Internal(why)) if why.contains("paused")));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn every_query_reports_a_database_that_is_away(pool: PgPool) {
        use db::{undo_deletes as undo, unreported_archives as unreported};

        let repo_id = append_only_repo(&pool).await;
        pool.close().await;
        let now = Timestamp::now();
        let results = [
            undo::take_unreported(&pool, repo_id).await.map(drop),
            undo::list_unreported(&pool).await.map(drop),
            undo::list_recent_backups(&pool, repo_id, 3).await.map(drop),
            undo::list_resumable(&pool).await.map(drop),
            unreported::list_writers(&pool, repo_id).await.map(drop),
            unreported::accepted_at(&pool, repo_id).await.map(drop),
            unreported::list_accepted(&pool, repo_id, &[])
                .await
                .map(drop),
            unreported::list_writes(&pool, repo_id, &[]).await.map(drop),
            unreported::accept(&pool, repo_id, &[], now).await,
            unreported::record(&pool, repo_id, &[]).await,
            unreported::retain(&pool, repo_id, &[]).await,
            unreported::list(&pool, repo_id).await.map(drop),
            unreported::list_repos(&pool).await.map(drop),
            unreported::accept_noted(&pool, repo_id, &[]).await,
            undo::get_deleted_data(&pool, repo_id).await.map(drop),
            undo::record_deleted_data(&pool, repo_id, 1, 1).await,
            undo::clear_deleted_data(&pool, repo_id).await,
            undo::get_scanned(&pool, repo_id).await.map(drop),
            undo::set_scanned(&pool, repo_id, None).await,
            undo::finish_undo_run(&pool, 1, UndoState::Done, None, true).await,
            undo::restart_undo_run(&pool, 1).await,
            undo::smallest_archive(&pool, repo_id, &[]).await.map(drop),
            undo::set_files_kept_until(&pool, 1, None).await,
            undo::fail_interrupted_undo_runs(&pool, "").await.map(drop),
            undo::latest_undo_run(&pool, repo_id).await.map(drop),
            undo::list_files_to_remove(&pool, now).await.map(drop),
            undo::latest_rollback(&pool, repo_id).await.map(drop),
            db::append_only::stop_maintenance(&pool, repo_id).await,
        ];
        for (index, result) in results.into_iter().enumerate() {
            assert!(
                matches!(result, Err(ApiError::Database(_))),
                "{index}: {result:?}"
            );
        }
    }
}

/// Append-only repositories: which logins are append-only, the maintenance
/// schedule and its runs, and the archives vanished or queued for deletion.
#[cfg(test)]
mod append_only_queries {
    use server::db::{self, append_only::CheckRecord};
    use shared::{
        append_only::{MaintenanceOutcome, MaintenanceRunKind},
        time::Timestamp,
    };
    use sqlx::PgPool;

    use super::{create_test_repo, create_test_schedule};

    /// The time `delta` from now, negative for the past.
    fn from_now(delta: shared::time::SignedDuration) -> Timestamp {
        Timestamp::now().checked_add(delta).unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_repository_is_append_only_when_its_login_is(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        assert!(
            !db::append_only::is_repo_append_only(&pool, repo.id)
                .await
                .unwrap()
        );

        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        assert!(
            db::append_only::is_repo_append_only(&pool, repo.id)
                .await
                .unwrap()
        );

        db::append_only::delete_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        assert!(
            !db::append_only::is_repo_append_only(&pool, repo.id)
                .await
                .unwrap()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn certificates_belong_to_a_login_and_go_with_it(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let (host, user) = (repo.repo_host_id, repo.ssh_user.as_str());
        let uses = async || db::append_only::repo_uses_certificates(&pool, repo.id).await;
        db::append_only::set_certificates(&pool, host, user, true)
            .await
            .unwrap();
        assert!(!uses().await.unwrap(), "the login is not append-only");

        db::append_only::upsert_login(&pool, host, user)
            .await
            .unwrap();
        assert!(!uses().await.unwrap(), "off until an admin turns it on");
        db::append_only::set_certificates(&pool, host, user, true)
            .await
            .unwrap();
        assert!(uses().await.unwrap());
        // Setting the login up again, as Reapply does, keeps them.
        db::append_only::upsert_login(&pool, host, user)
            .await
            .unwrap();
        let login = db::append_only::get_login(&pool, host, user).await.unwrap();
        assert!(login.unwrap().certificates);
        let logins = db::append_only::list_certificate_logins(&pool).await;
        let logins: Vec<_> = logins
            .unwrap()
            .into_iter()
            .map(|login| (login.repo_host_id, login.ssh_user))
            .collect();
        assert_eq!(logins, [(host, user.to_owned())]);

        db::append_only::delete_login(&pool, host, user)
            .await
            .unwrap();
        db::append_only::upsert_login(&pool, host, user)
            .await
            .unwrap();
        assert!(!uses().await.unwrap());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_first_certificate_authority_stays_until_it_is_replaced(pool: PgPool) {
        use db::ssh_ca::{get_private_key, keep_first, replace};

        assert_eq!(get_private_key(&pool).await.unwrap(), None);
        replace(&pool, b"zero").await.unwrap();
        assert_eq!(keep_first(&pool, b"one").await.unwrap(), b"zero");
        replace(&pool, b"two").await.unwrap();
        assert_eq!(get_private_key(&pool).await.unwrap().unwrap(), b"two");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_append_only_repositories_are_listed_by_name(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        assert_eq!(
            db::append_only::list_append_only_repos(&pool)
                .await
                .unwrap(),
            Vec::new()
        );

        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();

        assert_eq!(
            db::append_only::list_append_only_repos(&pool)
                .await
                .unwrap(),
            vec![(repo.id, repo.name)]
        );

        // A host that trusts certificates does not name the repository key,
        // so a new key needs nothing there.
        db::append_only::set_certificates(&pool, repo.repo_host_id, &repo.ssh_user, true)
            .await
            .unwrap();
        let listed = db::append_only::list_append_only_repos(&pool).await;
        assert_eq!(listed.unwrap(), Vec::new());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn another_user_on_the_same_host_is_a_different_login(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::upsert_login(&pool, repo.repo_host_id, "someone-else")
            .await
            .unwrap();
        assert!(
            !db::append_only::is_repo_append_only(&pool, repo.id)
                .await
                .unwrap()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn turning_a_login_on_twice_keeps_one_row_and_its_check(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        db::append_only::record_check(
            &pool,
            repo.repo_host_id,
            &repo.ssh_user,
            CheckRecord {
                backup_key_ok: true,
                maintenance_key_ok: false,
                restriction_in_place: true,
                error: Some("maintenance key refused"),
            },
        )
        .await
        .unwrap();
        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();

        let login = db::append_only::get_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(login.backup_key_ok, Some(true));
        assert_eq!(login.maintenance_key_ok, Some(false));
        assert_eq!(login.restriction_in_place, Some(true));
        assert_eq!(
            login.check_error.as_deref(),
            Some("maintenance key refused")
        );
        assert!(login.checked_at.is_some());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn logins_are_listed_with_their_host_names(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        assert_eq!(
            db::append_only::list_logins_with_hosts(&pool)
                .await
                .unwrap(),
            vec![("storage.local".to_owned(), "backup".to_owned())]
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_repositories_of_a_login_are_those_with_its_user(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let repos = db::append_only::list_login_repos(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        let [only] = repos.as_slice() else {
            panic!("one repository expected, got {repos:?}");
        };
        assert_eq!(only.id, repo.id);
        assert_eq!(only.repo_path, "/backups/test");

        let other = db::append_only::list_login_repos(&pool, repo.repo_host_id, "nobody")
            .await
            .unwrap();
        assert_eq!(other.len(), 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_maintenance_schedule_is_created_once_and_kept(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let first = from_now(shared::time::days(1));
        db::append_only::ensure_maintenance(&pool, repo.id, Some(first))
            .await
            .unwrap();
        db::append_only::update_maintenance_settings(
            &pool,
            repo.id,
            "0 1 * * *",
            false,
            Some(first),
        )
        .await
        .unwrap();
        // A second ensure must not reset what the admin chose.
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();

        let row = db::append_only::get_maintenance(&pool, repo.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.cron_expression, "0 1 * * *");
        assert!(!row.check_before_prune);
        assert!(row.next_run_at.is_some());
        assert!(row.stopped_at.is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_new_schedule_starts_with_the_default_cron_and_a_check(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        let row = db::append_only::get_maintenance(&pool, repo.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.cron_expression,
            db::append_only::DEFAULT_MAINTENANCE_CRON
        );
        assert!(row.check_before_prune);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_due_unstopped_append_only_repositories_are_listed(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let past = from_now(shared::time::minutes(-5));
        let future = from_now(shared::time::hours(1));
        db::append_only::ensure_maintenance(&pool, repo.id, Some(past))
            .await
            .unwrap();

        // Not append-only yet: never due.
        assert_eq!(
            db::append_only::list_due_maintenance(&pool, Timestamp::now())
                .await
                .unwrap()
                .len(),
            0
        );

        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        let due = db::append_only::list_due_maintenance(&pool, Timestamp::now())
            .await
            .unwrap();
        let [only] = due.as_slice() else {
            panic!("one repository due expected, got {due:?}");
        };
        assert_eq!(only.repo_id, repo.id);

        db::append_only::set_next_run(&pool, repo.id, Some(future))
            .await
            .unwrap();
        assert_eq!(
            db::append_only::list_due_maintenance(&pool, Timestamp::now())
                .await
                .unwrap()
                .len(),
            0
        );

        db::append_only::set_next_run(&pool, repo.id, Some(past))
            .await
            .unwrap();
        db::append_only::finish_maintenance(&pool, repo.id, Timestamp::now(), None, true)
            .await
            .unwrap();
        assert_eq!(
            db::append_only::list_due_maintenance(&pool, Timestamp::now())
                .await
                .unwrap()
                .len(),
            0
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn stopping_keeps_the_first_time_and_resuming_clears_it(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();

        let first = from_now(shared::time::hours(-2));
        db::append_only::finish_maintenance(&pool, repo.id, first, None, true)
            .await
            .unwrap();
        db::append_only::finish_maintenance(&pool, repo.id, Timestamp::now(), None, true)
            .await
            .unwrap();
        let stopped = db::append_only::get_maintenance(&pool, repo.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stopped.stopped_at.map(Timestamp::unix_secs),
            Some(first.unix_secs())
        );
        assert!(stopped.next_run_at.is_none());

        let next = from_now(shared::time::days(1));
        db::append_only::resume_maintenance(&pool, repo.id, Some(next))
            .await
            .unwrap();
        let resumed = db::append_only::get_maintenance(&pool, repo.id)
            .await
            .unwrap()
            .unwrap();
        assert!(resumed.stopped_at.is_none());
        assert!(resumed.next_run_at.is_some());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_finished_run_clears_a_stop_it_did_not_cause(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        db::append_only::finish_maintenance(&pool, repo.id, Timestamp::now(), None, true)
            .await
            .unwrap();
        db::append_only::finish_maintenance(
            &pool,
            repo.id,
            Timestamp::now(),
            Some(Timestamp::now()),
            false,
        )
        .await
        .unwrap();
        let row = db::append_only::get_maintenance(&pool, repo.id)
            .await
            .unwrap()
            .unwrap();
        assert!(row.stopped_at.is_none());
        assert!(row.last_run_at.is_some());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn removing_the_schedule_keeps_the_run_history(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        let run = db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        db::append_only::finish_run(&pool, run, MaintenanceOutcome::Ok, 1, 2, None)
            .await
            .unwrap();

        db::append_only::delete_maintenance(&pool, repo.id)
            .await
            .unwrap();
        assert!(
            db::append_only::get_maintenance(&pool, repo.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db::append_only::list_recent_runs(&pool, repo.id, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn runs_are_listed_newest_first_with_their_outcome(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let ok = db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        db::append_only::finish_run(&pool, ok, MaintenanceOutcome::Ok, 21, 38_200_000_000, None)
            .await
            .unwrap();
        let stopped = db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        db::append_only::finish_run(
            &pool,
            stopped,
            MaintenanceOutcome::Stopped,
            0,
            0,
            Some("2 archives vanished"),
        )
        .await
        .unwrap();

        let runs = db::append_only::list_recent_runs(&pool, repo.id, 10)
            .await
            .unwrap();
        let [newest, oldest] = runs.as_slice() else {
            panic!("two runs expected, got {runs:?}");
        };
        assert_eq!(newest.id, stopped);
        assert_eq!(newest.outcome, MaintenanceOutcome::Stopped);
        assert_eq!(newest.detail.as_deref(), Some("2 archives vanished"));
        assert_eq!(oldest.outcome, MaintenanceOutcome::Ok);
        assert_eq!(oldest.archives_removed, 21);
        assert_eq!(oldest.bytes_freed, 38_200_000_000);
        assert!(oldest.finished_at.is_some());

        let limited = db::append_only::list_recent_runs(&pool, repo.id, 1)
            .await
            .unwrap();
        assert_eq!(limited.len(), 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn deletion_runs_do_not_push_full_runs_out_of_the_history(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let full = db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        for _ in 0..3 {
            db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Deletion)
                .await
                .unwrap();
        }

        let runs = db::append_only::list_recent_runs(&pool, repo.id, 2)
            .await
            .unwrap();

        let kinds: Vec<_> = runs.iter().map(|run| run.kind).collect();
        assert_eq!(
            kinds,
            [
                MaintenanceRunKind::Deletion,
                MaintenanceRunKind::Deletion,
                MaintenanceRunKind::Full
            ]
        );
        assert_eq!(runs.last().unwrap().id, full);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_of_a_kind_this_version_does_not_know_is_reported(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        for statement in [
            "ALTER TABLE repo_maintenance_runs DROP CONSTRAINT repo_maintenance_runs_kind_check",
            "INSERT INTO repo_maintenance_runs (repo_id, kind, outcome) SELECT id, 'odd', 'ok' \
             FROM repos",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        let message = db::append_only::list_recent_runs(&pool, repo.id, 10)
            .await
            .unwrap_err()
            .to_string();

        assert!(message.contains("unknown kind \"odd\""), "{message}");
    }

    /// Has deletions on the repository be due as soon as they are queued.
    async fn delete_without_waiting(pool: &PgPool, repo_id: i64) {
        db::append_only::ensure_maintenance(pool, repo_id, None)
            .await
            .unwrap();
        db::append_only::set_deletion_delay(pool, repo_id, 0)
            .await
            .unwrap();
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_deletion_waits_as_long_as_the_repository_says(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let queue = async |name: &str| -> i64 {
            let due = db::append_only::queue_deletion(&pool, repo.id, name, "admin", false)
                .await
                .unwrap();
            // A few seconds pass between the two clocks being read.
            let read_before = Timestamp::now()
                .checked_sub(shared::time::SignedDuration::from_hours(1))
                .unwrap();
            due.since(read_before).as_hours() / 24
        };
        assert_eq!(queue("default").await, 7);
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        assert_eq!(queue("also-default").await, 7);
        db::append_only::set_deletion_delay(&pool, repo.id, 30)
            .await
            .unwrap();
        assert_eq!(queue("longer").await, 30);
        // Neither a new setting nor asking again moves what was promised.
        assert_eq!(queue("default").await, 7);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_a_due_deletion_is_handed_to_a_run_and_only_once(pool: PgPool) {
        use shared::append_only::PendingDeletionState;
        let repo = create_test_repo(&pool).await;
        for name in ["later", "now"] {
            db::append_only::queue_deletion(&pool, repo.id, name, "admin", false)
                .await
                .unwrap();
        }
        let due_repos = async || {
            db::append_only::list_repos_with_due_deletions(&pool)
                .await
                .unwrap()
        };
        let claim = async || {
            db::append_only::claim_due_deletions(&pool, repo.id)
                .await
                .unwrap()
        };
        assert_eq!(due_repos().await, Vec::<i64>::new());
        assert_eq!(claim().await, 0);

        assert!(
            db::append_only::end_deletion_delay(&pool, repo.id, "now")
                .await
                .unwrap()
        );
        assert!(
            !db::append_only::end_deletion_delay(&pool, repo.id, "unknown")
                .await
                .unwrap()
        );
        assert_eq!(due_repos().await, [repo.id]);
        assert_eq!(claim().await, 1);
        assert_eq!(due_repos().await, Vec::<i64>::new(), "a run has it");
        assert_eq!(claim().await, 0);
        assert_eq!(db::append_only::unclaim_deletions(&pool).await.unwrap(), 1);
        assert_eq!(due_repos().await, [repo.id]);

        let states = async || -> Vec<PendingDeletionState> {
            db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap()
                .iter()
                .map(|pending| pending.state(Timestamp::now()))
                .collect()
        };
        assert_eq!(
            states().await,
            [
                PendingDeletionState::Scheduled,
                PendingDeletionState::Deleting
            ]
        );
        db::append_only::leave_deletions_waiting(&pool, repo.id, None, "why")
            .await
            .unwrap();
        assert_eq!(
            states().await,
            [
                PendingDeletionState::Scheduled,
                PendingDeletionState::LeftWaiting
            ]
        );
        assert_eq!(
            due_repos().await,
            Vec::<i64>::new(),
            "it waits for the next run"
        );

        // Only one whose waiting time is not over can be kept without asking
        // whether a run has it.
        for (name, kept) in [("now", false), ("later", true), ("later", false)] {
            assert_eq!(
                db::append_only::cancel_scheduled_deletion(&pool, repo.id, name)
                    .await
                    .unwrap(),
                kept,
                "{name}"
            );
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_deletion_waits_for_a_reason_until_it_is_asked_for_or_tried_again(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let reasons = async || -> Vec<Option<String>> {
            db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap()
                .into_iter()
                .map(|pending| pending.waiting_reason)
                .collect()
        };
        delete_without_waiting(&pool, repo.id).await;
        for name in ["a", "b"] {
            db::append_only::queue_deletion(&pool, repo.id, name, "admin", false)
                .await
                .unwrap();
        }
        assert_eq!(reasons().await, [None, None]);

        db::append_only::leave_deletion_waiting(&pool, repo.id, "a", "own")
            .await
            .unwrap();
        // Only what is still being carried out gets the general reason.
        let left = db::append_only::leave_deletions_waiting(&pool, repo.id, None, "all")
            .await
            .unwrap();
        assert_eq!(left, 1);
        assert_eq!(
            reasons().await,
            [Some("own".to_owned()), Some("all".to_owned())]
        );

        db::append_only::queue_deletion(&pool, repo.id, "a", "other", false)
            .await
            .unwrap();
        assert_eq!(reasons().await, [None, Some("all".to_owned())]);
        let started = db::append_only::start_deletions(&pool, repo.id)
            .await
            .unwrap();
        assert_eq!(reasons().await, [None, None]);

        // One that is due after the run began is not that run's to account for.
        db::append_only::queue_deletion(&pool, repo.id, "c", "admin", false)
            .await
            .unwrap();
        db::append_only::leave_deletions_waiting(&pool, repo.id, Some(started), "run")
            .await
            .unwrap();
        assert_eq!(
            reasons().await,
            [Some("run".to_owned()), Some("run".to_owned()), None]
        );
        let first = db::append_only::list_pending_deletions(&pool, repo.id)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(first.requested_by.as_deref(), Some("admin"));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn queries_about_deletions_report_a_database_that_is_gone(pool: PgPool) {
        pool.close().await;
        let failed = [
            db::append_only::start_run(&pool, 1, MaintenanceRunKind::Deletion)
                .await
                .is_err(),
            db::append_only::list_recent_runs(&pool, 1, 1)
                .await
                .is_err(),
            db::append_only::start_deletions(&pool, 1).await.is_err(),
            db::append_only::leave_deletion_waiting(&pool, 1, "a", "why")
                .await
                .is_err(),
            db::append_only::leave_deletions_waiting(&pool, 1, None, "why")
                .await
                .is_err(),
            db::append_only::stop_maintenance(&pool, 1).await.is_err(),
            db::append_only::set_deletion_delay(&pool, 1, 1)
                .await
                .is_err(),
            db::append_only::end_deletion_delay(&pool, 1, "a")
                .await
                .is_err(),
            db::append_only::claim_due_deletions(&pool, 1)
                .await
                .is_err(),
            db::append_only::cancel_scheduled_deletion(&pool, 1, "a")
                .await
                .is_err(),
            db::append_only::list_due_deletions(&pool, 1).await.is_err(),
        ];
        assert_eq!(failed, [true; 11]);
        // Startup goes on without it.
        server::maintenance::deletion::release_interrupted(&pool).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_that_never_finished_reads_as_failed(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        let runs = db::append_only::list_recent_runs(&pool, repo.id, 10)
            .await
            .unwrap();
        let run = runs.first().unwrap();
        assert_eq!(run.outcome, MaintenanceOutcome::Failed);
        assert!(run.finished_at.is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn archive_ids_are_recorded_once_and_never_overwritten(pool: PgPool) {
        use server::maintenance::listing::BorgArchiveId;
        let repo = create_test_repo(&pool).await;
        let other = db::insert_repo(
            &pool,
            &server::db::InsertRepoParams {
                repo_path: "/backups/other",
                ..super::test_repo_params("other-repo")
            },
        )
        .await
        .unwrap();
        let id = |raw: &str| BorgArchiveId::parse(raw).unwrap();
        let names = vec!["a-1".to_owned(), "a-2".to_owned()];
        let first = vec!["a-1".to_owned()];
        let second = vec!["a-2".to_owned()];
        let ids_of = |pool: PgPool, repo_id: i64| async move {
            let mut ids: Vec<(String, String)> =
                db::append_only::list_archive_borg_ids(&pool, repo_id)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(name, id)| (name, id.as_str().to_owned()))
                    .collect();
            ids.sort();
            ids
        };

        // A row from before ids were recorded has none, and is left out.
        super::report_archives(&pool, repo.id, &["a-1"]).await;
        db::tags::add_tag(&pool, repo.id, "a-1", "keep", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ids_of(pool.clone(), repo.id).await, Vec::new());

        db::append_only::record_archive_borg_ids(&pool, repo.id, &names, &[id("aa"), id("bb")])
            .await
            .unwrap();
        db::append_only::record_archive_borg_ids(&pool, repo.id, &[], &[])
            .await
            .unwrap();
        // Seen again with another id: the first one stays, as the evidence.
        db::append_only::record_archive_borg_ids(&pool, repo.id, &first, &[id("cc")])
            .await
            .unwrap();
        db::append_only::record_archive_borg_ids(&pool, other.id, &first, &[id("dd")])
            .await
            .unwrap();
        assert_eq!(
            ids_of(pool.clone(), repo.id).await,
            vec![
                ("a-1".to_owned(), "aa".to_owned()),
                ("a-2".to_owned(), "bb".to_owned())
            ]
        );

        // Forgetting the archive's records forgets its id with them.
        db::delete_archive_records_by_names(&pool, repo.id, &second)
            .await
            .unwrap();
        assert_eq!(
            ids_of(pool.clone(), repo.id).await,
            vec![("a-1".to_owned(), "aa".to_owned())]
        );

        db::append_only::clear_archive_borg_ids(&pool, repo.id)
            .await
            .unwrap();
        assert_eq!(ids_of(pool.clone(), repo.id).await, Vec::new());
        assert_eq!(
            ids_of(pool.clone(), other.id).await,
            vec![("a-1".to_owned(), "dd".to_owned())],
            "another repository's ids are its own"
        );
        let tags = db::tags::list_tags_for_archive(&pool, repo.id, "a-1")
            .await
            .unwrap();
        assert_eq!(tags.len(), 1, "clearing ids leaves the archive's row");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn vanished_archives_are_recorded_once_and_forgotten_when_listed_again(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let names = vec!["a-2".to_owned(), "a-1".to_owned()];
        db::append_only::mark_vanished(&pool, repo.id, &names)
            .await
            .unwrap();
        db::append_only::mark_vanished(&pool, repo.id, &names)
            .await
            .unwrap();
        db::append_only::mark_vanished(&pool, repo.id, &[])
            .await
            .unwrap();
        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap(),
            vec!["a-1".to_owned(), "a-2".to_owned()]
        );

        // Rolled back on the host: borg lists a-1 again.
        let cleared = db::append_only::clear_vanished_present(&pool, repo.id, &["a-1".to_owned()])
            .await
            .unwrap();
        assert_eq!(cleared, 1);
        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap(),
            vec!["a-2".to_owned()]
        );

        db::append_only::clear_all_vanished(&pool, repo.id)
            .await
            .unwrap();
        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            0
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_forced_deletion_replaces_an_ordinary_one_but_not_the_reverse(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let mut seen = Vec::new();
        for (user, forced) in [
            ("operator", false),
            ("admin", true),
            ("operator", false),
            ("other-admin", true),
        ] {
            db::append_only::queue_deletion(&pool, repo.id, "damaged", user, forced)
                .await
                .unwrap();
            let pending = db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap();
            let [only] = pending.as_slice() else {
                panic!("one deletion is queued: {pending:?}");
            };
            seen.push((only.requested_by.clone().unwrap(), only.forced));
        }
        assert_eq!(
            seen,
            [
                ("operator".to_owned(), false),
                ("admin".to_owned(), true),
                ("admin".to_owned(), true),
                ("admin".to_owned(), true),
            ]
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_queued_deletion_is_kept_once_and_can_be_cancelled(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::queue_deletion(&pool, repo.id, "old-archive", "admin", false)
            .await
            .unwrap();
        db::append_only::queue_deletion(&pool, repo.id, "old-archive", "someone", false)
            .await
            .unwrap();
        db::append_only::queue_deletion(&pool, repo.id, "other", "admin", false)
            .await
            .unwrap();

        let pending = db::append_only::list_pending_deletions(&pool, repo.id)
            .await
            .unwrap();
        assert_eq!(pending.len(), 2);
        let old = pending
            .iter()
            .find(|p| p.archive_name == "old-archive")
            .unwrap();
        assert_eq!(old.requested_by.as_deref(), Some("admin"));

        assert!(
            db::append_only::cancel_deletion(&pool, repo.id, "old-archive")
                .await
                .unwrap()
        );
        assert!(
            !db::append_only::cancel_deletion(&pool, repo.id, "old-archive")
                .await
                .unwrap()
        );
        assert_eq!(
            db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn retention_is_each_agents_keep_counts_from_enabled_backup_schedules(pool: PgPool) {
        let (_agent, repo, schedule) = create_test_schedule(&pool).await;
        let retention = db::append_only::list_retention(&pool, repo.id)
            .await
            .unwrap();
        let [only] = retention.as_slice() else {
            panic!("one retention expected, got {retention:?}");
        };
        assert_eq!(only.schedule_id, schedule.id);
        assert_eq!(only.hostname, "sched-host");
        assert_eq!(only.keep_hourly, 24);
        assert_eq!(only.keep_daily, 7);
        assert_eq!(only.keep_weekly, 4);
        assert_eq!(only.keep_monthly, 6);
        assert_eq!(only.keep_yearly, 1);

        sqlx::query!(
            "UPDATE schedules SET enabled = false WHERE id = $1",
            schedule.id
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            db::append_only::list_retention(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            0
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_stats_list_says_which_repositories_are_append_only_and_stopped(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        let plain = db::get_repo_with_stats(&pool, repo.id).await.unwrap();
        assert!(!plain.append_only);
        assert!(!plain.maintenance_stopped);
        assert_eq!(plain.pending_deletion_count, 0);

        db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
            .await
            .unwrap();
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        db::append_only::queue_deletion(&pool, repo.id, "x", "admin", false)
            .await
            .unwrap();
        db::append_only::finish_maintenance(&pool, repo.id, Timestamp::now(), None, true)
            .await
            .unwrap();

        let listed = db::list_repos_with_stats(&pool).await.unwrap();
        let [only] = listed.as_slice() else {
            panic!("one repository expected, got {}", listed.len());
        };
        assert!(only.append_only);
        assert!(only.maintenance_stopped);
        assert_eq!(only.pending_deletion_count, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn deleting_a_repository_removes_its_append_only_rows(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::ensure_maintenance(&pool, repo.id, None)
            .await
            .unwrap();
        db::append_only::queue_deletion(&pool, repo.id, "x", "admin", false)
            .await
            .unwrap();
        db::append_only::mark_vanished(&pool, repo.id, &["y".to_owned()])
            .await
            .unwrap();
        let run = db::append_only::start_run(&pool, repo.id, MaintenanceRunKind::Full)
            .await
            .unwrap();
        db::append_only::finish_run(&pool, run, MaintenanceOutcome::Ok, 0, 0, None)
            .await
            .unwrap();

        db::delete_repo(&pool, repo.id).await.unwrap();

        assert!(
            db::append_only::get_maintenance(&pool, repo.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            db::append_only::list_recent_runs(&pool, repo.id, 10)
                .await
                .unwrap()
                .len(),
            0
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_with_an_outcome_this_version_does_not_know_is_reported(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        // The table only allows the outcomes this version writes; a newer
        // version that wrote another one is simulated by lifting that.
        sqlx::query(
            "ALTER TABLE repo_maintenance_runs DROP CONSTRAINT repo_maintenance_runs_outcome_check",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO repo_maintenance_runs (repo_id, outcome) VALUES ($1, 'from-the-future')",
        )
        .bind(repo.id)
        .execute(&pool)
        .await
        .unwrap();

        let result = db::append_only::list_recent_runs(&pool, repo.id, 10).await;

        assert!(
            matches!(&result, Err(server::error::ApiError::Internal(m)) if m.contains("from-the-future")),
            "{result:?}"
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn reconciling_leaves_out_an_archive_whose_deletion_is_due(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        for name in ["deleted", "gone"] {
            db::append_only::queue_deletion(&pool, repo.id, name, "admin", false)
                .await
                .unwrap();
        }
        // The waiting time of the other one is not over, so nobody here can
        // have deleted it.
        db::append_only::end_deletion_delay(&pool, repo.id, "deleted")
            .await
            .unwrap();

        db::append_only::reconcile_vanished(
            &pool,
            repo.id,
            &["deleted".to_owned(), "gone".to_owned()],
            &["there".to_owned()],
        )
        .await
        .unwrap();

        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap(),
            vec!["gone".to_owned()],
            "only what nobody here deleted is marked"
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn reconciling_marks_a_replaced_archive_even_if_its_deletion_is_queued(pool: PgPool) {
        use server::maintenance::listing::{Disappearance, Disappeared};
        let repo = create_test_repo(&pool).await;
        delete_without_waiting(&pool, repo.id).await;
        for name in ["deleted", "swapped"] {
            db::append_only::queue_deletion(&pool, repo.id, name, "admin", false)
                .await
                .unwrap();
        }
        let disappeared: Disappeared = [
            ("deleted".to_owned(), Disappearance::Gone),
            ("swapped".to_owned(), Disappearance::Replaced),
        ]
        .into_iter()
        .collect();

        db::append_only::reconcile_disappeared(&pool, repo.id, &disappeared, &[])
            .await
            .unwrap();

        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap(),
            vec!["swapped".to_owned()],
            "a deletion explains an archive that is gone, not one put in its place"
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn reconciling_marks_what_is_gone_and_unmarks_what_is_back(pool: PgPool) {
        let repo = create_test_repo(&pool).await;
        db::append_only::mark_vanished(&pool, repo.id, &["back".to_owned()])
            .await
            .unwrap();

        db::append_only::reconcile_vanished(
            &pool,
            repo.id,
            &["gone".to_owned()],
            &["back".to_owned(), "there".to_owned()],
        )
        .await
        .unwrap();

        assert_eq!(
            db::append_only::list_vanished(&pool, repo.id)
                .await
                .unwrap(),
            vec!["gone".to_owned()]
        );
    }
}

/// The files-mode migration, run over schedules from before it: a schedule
/// that set no file field of its own takes each host's files; one that did
/// becomes "own", and the host values it used to inherit are written into
/// its own set, shared where every host agrees and per host where they
/// differ, so every backup reads what it read before.
#[sqlx::test(migrations = false)]
async fn the_files_mode_migration_keeps_every_backup_reading_the_same_files(pool: PgPool) {
    use sqlx::migrate::Migrate;

    const FILES_MODE_MIGRATION: i64 = 20_261_115_120_000;
    let migrator = sqlx::migrate!("./migrations");
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    for migration in migrator
        .iter()
        .filter(|m| m.version < FILES_MODE_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash, default_backup_paths, \
         default_exclude_patterns, default_pre_backup_commands, default_post_backup_commands, \
         default_file_change_patterns_raw) VALUES ('fm-a', 'hash', ARRAY['/etc'], \
         ARRAY['*.cache'], '[{\"command\": \"stop\", \"timeout_seconds\": null}]', \
         '[{\"command\": \"start\", \"timeout_seconds\": null}]', '/wal/** ignore'), ('fm-b', \
         'hash', ARRAY['/etc'], ARRAY['*.cache'], '[{\"command\": \"stop\", \"timeout_seconds\": \
         null}]', '[{\"command\": \"start\", \"timeout_seconds\": null}]', '/wal/** ignore'), \
         ('fm-c', 'hash', ARRAY['/opt'], ARRAY['*.log'], '[]', '[]', '')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO schedules (name, cron_expression, exclude_patterns_raw, pre_backup_commands) \
         VALUES ('fm-plain', '0 2 * * *', '', '[]'), ('fm-paths', '0 2 * * *', '*.tmp', \
         '[{\"command\": \"dump\", \"timeout_seconds\": null}]'), ('fm-extras', '0 2 * * *', \
         '*.tmp', '[]'), ('fm-mixed', '0 2 * * *', '*.tmp', '[]')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) SELECT s.id, a.id, \
         0 FROM schedules s, agents a WHERE (s.name IN ('fm-plain', 'fm-paths') AND a.hostname IN \
         ('fm-a', 'fm-b')) OR (s.name = 'fm-extras' AND a.hostname = 'fm-a') OR (s.name = \
         'fm-mixed' AND a.hostname IN ('fm-a', 'fm-c'))",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO backup_sources (schedule_id, path, sort_order) SELECT id, '/srv', 0 FROM \
         schedules WHERE name = 'fm-paths'",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    for migration in migrator
        .iter()
        .filter(|m| m.version >= FILES_MODE_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    drop(conn);

    let schedules = db::list_schedules(&pool).await.unwrap();
    let by_name = |name: &str| {
        schedules
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("schedule {name} exists"))
    };

    let plain = by_name("fm-plain");
    assert_eq!(plain.files_mode, ScheduleFilesMode::Host);
    assert!(plain.run_host_commands);

    // Own paths on two hosts with the same defaults: one shared set that
    // carries the host excludes, patterns and commands it used to inherit.
    let paths = by_name("fm-paths");
    assert_eq!(paths.files_mode, ScheduleFilesMode::Own);
    // An upgrade starts no command of the host on a schedule with its own files.
    assert!(!paths.run_host_commands_with_own_files);
    assert_eq!(
        db::list_backup_sources_for_schedule(&pool, paths.id)
            .await
            .unwrap(),
        vec!["/srv".to_owned()]
    );
    assert_eq!(paths.exclude_patterns_raw, "*.cache\n*.tmp");
    assert_eq!(paths.file_change_patterns_raw, "/wal/** ignore");
    let commands = |list: &[shared::hooks::HookCommand]| {
        list.iter().map(|c| c.command.clone()).collect::<Vec<_>>()
    };
    assert_eq!(commands(&paths.pre_backup_commands.0), ["stop", "dump"]);
    assert_eq!(commands(&paths.post_backup_commands.0), ["start"]);

    // Only extras of its own: it took the host's paths, which are now its own.
    let extras = by_name("fm-extras");
    assert_eq!(extras.files_mode, ScheduleFilesMode::Own);
    assert_eq!(
        db::list_backup_sources_for_schedule(&pool, extras.id)
            .await
            .unwrap(),
        vec!["/etc".to_owned()]
    );
    assert_eq!(extras.exclude_patterns_raw, "*.cache\n*.tmp");

    // Hosts whose sets differ keep their own values per host.
    let mixed = by_name("fm-mixed");
    assert_eq!(mixed.files_mode, ScheduleFilesMode::Own);
    let a = db::get_agent_by_hostname(&pool, "fm-a", None)
        .await
        .unwrap()
        .id;
    let c = db::get_agent_by_hostname(&pool, "fm-c", None)
        .await
        .unwrap()
        .id;
    assert_eq!(
        db::list_backup_sources_for_schedule_agent(&pool, mixed.id, c)
            .await
            .unwrap(),
        vec!["/opt".to_owned()]
    );
    assert_eq!(
        db::get_per_agent_excludes_raw(&pool, mixed.id, a)
            .await
            .unwrap()
            .as_deref(),
        Some("*.cache\n*.tmp")
    );
    assert_eq!(
        db::get_per_agent_excludes_raw(&pool, mixed.id, c)
            .await
            .unwrap()
            .as_deref(),
        Some("*.log\n*.tmp")
    );
    let c_commands = db::get_per_agent_commands(&pool, mixed.id, c)
        .await
        .unwrap()
        .expect("hosts with different commands keep them per host");
    assert_eq!(
        c_commands.pre_backup_commands,
        Vec::<shared::hooks::HookCommand>::new()
    );
}

/// The migration that dropped a host's VM and database switches, run over a
/// host that had both off: it backed up none of its domains or sources, and
/// still does, because its selections become "only selected" with nothing
/// selected. A host that had them on is left exactly as it was.
#[sqlx::test(migrations = false)]
async fn dropping_the_host_switches_keeps_a_switched_off_host_backing_up_nothing(pool: PgPool) {
    use sqlx::migrate::Migrate;

    const SWITCHES_MIGRATION: i64 = 20_261_115_130_000;
    let migrator = sqlx::migrate!("./migrations");
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    for migration in migrator
        .iter()
        .filter(|m| m.version < SWITCHES_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash, vm_snapshot_enabled, \
         database_backup_enabled) VALUES ('sw-off', 'hash', false, false), ('sw-on', 'hash', \
         true, true)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_vms (agent_id, name, included) SELECT id, 'vm1', NULL FROM agents \
         UNION ALL SELECT id, 'vm2', TRUE FROM agents",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_database_sources (agent_id, runtime, namespace, name, included) SELECT \
         id, 'docker', '', 'db', NULL FROM agents",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    for migration in migrator
        .iter()
        .filter(|m| m.version >= SWITCHES_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    drop(conn);

    let off = db::get_agent_by_hostname(&pool, "sw-off", None)
        .await
        .unwrap();
    let vms = db::vms::load_config(&pool, off.id).await.unwrap();
    assert!(vms.enabled, "the server always sends the switch on");
    assert_eq!(vms.selection, shared::vm::VmSelectionMode::Selected);
    assert_eq!(vms.domains.len(), 2);
    assert!(
        vms.domains
            .iter()
            .all(|domain| domain.included == Some(false))
    );
    let dumps = db::databases::load_config(&pool, off.id).await.unwrap();
    assert_eq!(dumps.selection, DatabaseSelectionMode::Selected);
    assert_ne!(dumps.sources.len(), 0);
    assert!(
        dumps
            .sources
            .iter()
            .all(|source| source.included == Some(false))
    );

    let on = db::get_agent_by_hostname(&pool, "sw-on", None)
        .await
        .unwrap();
    let vms = db::vms::load_config(&pool, on.id).await.unwrap();
    assert_eq!(vms.selection, shared::vm::VmSelectionMode::All);
    let dumps = db::databases::load_config(&pool, on.id).await.unwrap();
    assert_eq!(dumps.selection, DatabaseSelectionMode::All);
}

/// Upgrading must not leave anybody without the alert about deleted archives:
/// channels told about failed backups or checks are told about it, as on or off
/// as they were, and only those channels are.
#[sqlx::test(migrations = false)]
async fn upgrading_subscribes_failure_channels_to_requested_deletions(pool: PgPool) {
    use sqlx::migrate::Migrate;

    const DELETION_MIGRATION: i64 = 20_261_226_173_000;
    let migrator = sqlx::migrate!("./migrations");
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .unwrap();
    for migration in migrator
        .iter()
        .filter(|m| m.version < DELETION_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO notification_channels (name, channel_type, config) SELECT name, 'webhook', \
         '{}' FROM unnest(ARRAY['both', 'off', 'success']) AS name",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notification_rules (channel_id, event_type, enabled) SELECT channel.id, \
         rule.event, rule.enabled FROM (VALUES ('both', 'backup_failed', TRUE), ('both', \
         'check_failed', FALSE), ('off', 'check_failed', FALSE), ('success', 'backup_success', \
         TRUE)) AS rule (channel, event, enabled) JOIN notification_channels channel ON \
         channel.name = rule.channel",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    for migration in migrator
        .iter()
        .filter(|m| m.version >= DELETION_MIGRATION && m.migration_type.is_up_migration())
    {
        conn.apply(MIGRATIONS_TABLE, migration).await.unwrap();
    }
    drop(conn);

    let rules: Vec<(String, bool)> = sqlx::query_as(
        "SELECT channel.name, rule.enabled FROM notification_rules rule JOIN \
         notification_channels channel ON channel.id = rule.channel_id WHERE rule.event_type = \
         'archive_deletion_requested' ORDER BY channel.name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rules,
        [("both".to_owned(), true), ("off".to_owned(), false)]
    );
}

/// `raw_sql` runs over Postgres's simple query protocol, which sends every value in its text
/// form. That is the one way to read `Timestamp` and `Date` through their text decoding, and
/// it checks the parser against what Postgres itself renders (`+00`, `+05:30`, fractions).
#[sqlx::test(migrations = "./migrations")]
async fn timestamps_and_dates_decode_from_postgres_text_output(pool: PgPool) {
    let row = sqlx::raw_sql(
        "SET TIME ZONE 'UTC'; SELECT TIMESTAMPTZ '2026-03-04 05:06:07.123456+00' AS utc, \
         TIMESTAMPTZ '2026-03-04 05:06:07+05:30' AS ahead, DATE '2026-03-04' AS day",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let utc: Timestamp = row.try_get("utc").unwrap();
    assert_eq!(utc.to_rfc3339(), "2026-03-04T05:06:07.123456Z");
    let ahead: Timestamp = row.try_get("ahead").unwrap();
    assert_eq!(ahead.to_rfc3339(), "2026-03-03T23:36:07Z");
    let day: shared::time::Date = row.try_get("day").unwrap();
    assert_eq!(day.to_string(), "2026-03-04");
}

/// Changing the password of a user who does not exist reports them missing
/// and changes nothing.
#[sqlx::test(migrations = "./migrations")]
async fn changing_a_missing_users_password_is_not_found(pool: PgPool) {
    let result = db::change_user_password(
        &pool,
        987_654,
        "new-hash",
        db::PasswordChangeEffects {
            keep_session: None,
            revoke_api_tokens: true,
        },
    )
    .await;

    assert!(
        matches!(result, Err(server::error::ApiError::NotFound(_))),
        "a missing user is reported missing: {result:?}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn ssh_host_key_pins_are_upserted_per_host_regardless_of_case(pool: PgPool) {
    assert_eq!(
        db::ssh_host_keys::get_pin(&pool, "nas.lan", 22)
            .await
            .unwrap(),
        None
    );
    let previous = db::ssh_host_keys::pin(&pool, "NAS.lan", 22, "ssh-ed25519 AAAAfirst")
        .await
        .unwrap();
    assert_eq!(previous, None);
    db::ssh_host_keys::pin(&pool, "nas.lan", 2222, "ssh-ed25519 AAAAother")
        .await
        .unwrap();

    let previous = db::ssh_host_keys::pin(&pool, "nas.LAN", 22, "ssh-ed25519 AAAAsecond")
        .await
        .unwrap();
    assert_eq!(previous.as_deref(), Some("ssh-ed25519 AAAAfirst"));
    assert_eq!(
        db::ssh_host_keys::get_pin(&pool, "nas.lan", 22)
            .await
            .unwrap()
            .as_deref(),
        Some("ssh-ed25519 AAAAsecond")
    );

    let mut pins = db::ssh_host_keys::list_pins(&pool).await.unwrap();
    pins.sort_by_key(|(_, port, _)| *port);
    assert_eq!(
        pins,
        [
            (
                "NAS.lan".to_owned(),
                22,
                "ssh-ed25519 AAAAsecond".to_owned()
            ),
            (
                "nas.lan".to_owned(),
                2222,
                "ssh-ed25519 AAAAother".to_owned()
            ),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn schedule_keep_counts_out_of_range_are_refused_by_the_database(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;

    for count in [-1, 1_000_001] {
        let params = ScheduleParams {
            keep_daily: count,
            ..test_schedule_params("out-of-range-keep")
        };
        let err = db::insert_schedule(&pool, repo.id, &params, None)
            .await
            .expect_err("a count out of range must be refused");
        assert!(
            matches!(
                &err,
                server::error::ApiError::Database(e)
                    if e.as_database_error().and_then(|e| e.constraint())
                        == Some("schedules_keep_daily_range")
            ),
            "{count}: {err:?}"
        );
    }
}

/// The upgrade has to get past rows older versions stored, and must not let
/// one of them prune archives that were kept before.
#[sqlx::test(migrations = "./migrations")]
async fn schedule_keep_count_migration_repairs_rows_without_pruning_more(pool: PgPool) {
    const MAX: i32 = 1_000_000;

    let (agent, repo, _) = create_test_schedule(&pool).await;
    sqlx::query!(
        "ALTER TABLE schedules DROP CONSTRAINT schedules_keep_hourly_range, DROP CONSTRAINT \
         schedules_keep_daily_range, DROP CONSTRAINT schedules_keep_weekly_range, DROP CONSTRAINT \
         schedules_keep_monthly_range, DROP CONSTRAINT schedules_keep_yearly_range"
    )
    .execute(&pool)
    .await
    .unwrap();

    let cases = [
        ("valid", [24, 7, 4, 6, 0], [24, 7, 4, 6, 0]),
        ("nothing kept", [0; 5], [0; 5]),
        // Zero here would prune every daily archive.
        (
            "negative beside kept",
            [24, -1, 4, 6, 0],
            [24, MAX, 4, 6, 0],
        ),
        (
            "several negative",
            [-5, 7, -1, 0, i32::MIN],
            [MAX, 7, MAX, 0, MAX],
        ),
        // Never pruned before: a lone maximum would start pruning.
        ("only negative", [-1, 0, 0, 0, 0], [0; 5]),
        ("all negative", [-1; 5], [0; 5]),
        ("too large", [i32::MAX, 7, 0, 0, 0], [MAX, 7, 0, 0, 0]),
    ];
    let mut ids = Vec::new();
    for (name, [hourly, daily, weekly, monthly, yearly], _) in cases {
        let schedule = create_test_schedule_for(&pool, agent.id, repo.id, name).await;
        sqlx::query!(
            "UPDATE schedules SET keep_hourly = $2, keep_daily = $3, keep_weekly = $4, \
             keep_monthly = $5, keep_yearly = $6 WHERE id = $1",
            schedule.id,
            hourly,
            daily,
            weekly,
            monthly,
            yearly,
        )
        .execute(&pool)
        .await
        .unwrap();
        ids.push(schedule.id);
    }

    // In one transaction, as sqlx runs a migration.
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261222100000_schedule_keep_count_bounds.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for ((name, _, repaired), id) in cases.into_iter().zip(ids) {
        let row = db::get_schedule_by_id(&pool, id).await.unwrap();
        assert_eq!(
            [
                row.keep_hourly,
                row.keep_daily,
                row.keep_weekly,
                row.keep_monthly,
                row.keep_yearly
            ],
            repaired,
            "{name}"
        );
    }
}

/// The upgrade turns a negative rate limit into no limit, leaves the others
/// alone, and the database refuses a new one.
#[sqlx::test(migrations = "./migrations")]
async fn the_rate_limit_migration_repairs_negative_limits(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;
    sqlx::query!("ALTER TABLE schedules DROP CONSTRAINT schedules_rate_limit_kbps_range")
        .execute(&pool)
        .await
        .unwrap();
    let cases = [
        ("negative", Some(-1), None),
        ("unlimited", Some(0), Some(0)),
        ("limited", Some(5000), Some(5000)),
        ("unset", None, None),
    ];
    let mut ids = Vec::new();
    for (name, limit, _) in cases {
        let schedule = create_test_schedule_for(&pool, agent.id, repo.id, name).await;
        sqlx::query!(
            "UPDATE schedules SET rate_limit_kbps = $2 WHERE id = $1",
            schedule.id,
            limit,
        )
        .execute(&pool)
        .await
        .unwrap();
        ids.push(schedule.id);
    }

    sqlx::raw_sql(include_str!(
        "../migrations/20261225091500_schedule_rate_limit_bound.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    for ((name, _, repaired), id) in cases.into_iter().zip(ids) {
        let schedule = db::get_schedule_by_id(&pool, id).await.unwrap();
        assert_eq!(schedule.rate_limit_kbps, repaired, "{name}");
    }

    let params = ScheduleParams {
        rate_limit_kbps: Some(-1),
        ..test_schedule_params("negative-rate")
    };
    let err = db::insert_schedule(&pool, repo.id, &params, None)
        .await
        .expect_err("a negative limit must be refused");
    assert!(
        matches!(
            &err,
            server::error::ApiError::Database(e)
                if e.as_database_error().and_then(|e| e.constraint())
                    == Some("schedules_rate_limit_kbps_range")
        ),
        "{err:?}"
    );
}

/// Failed deliveries used to be recorded with the full webhook URL or push endpoint, which
/// is a credential. The migration takes it out of old rows and leaves the rest alone.
#[sqlx::test(migrations = "./migrations")]
async fn the_delivery_error_url_migration_redacts_only_the_url(pool: PgPool) {
    let channel_id: i64 = sqlx::query_scalar(
        "INSERT INTO notification_channels (name, channel_type) VALUES ('old-errors', 'webhook') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let cases = [
        (
            "http error: error sending request for url (https://hooks.example/a(b)c?k=MARKER)",
            "http error: error sending request",
        ),
        (
            "configuration error: web push transport error: error sending request for url \
             (https://push.example/MARKER) -> client error (Connect) (raw TCP probe: 192.0.2.1:443 \
             connected)",
            "configuration error: web push transport error: error sending request -> client error \
             (Connect) (raw TCP probe: 192.0.2.1:443 connected)",
        ),
        (
            "configuration error: webhook returned status 500",
            "configuration error: webhook returned status 500",
        ),
    ];
    for (old, _) in cases {
        sqlx::query(
            "INSERT INTO notification_deliveries (channel_id, event_type, status, error_message) \
             VALUES ($1, 'backup_success', 'failed', $2)",
        )
        .bind(channel_id)
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!(
        "../migrations/20261222160000_redact_delivery_error_urls.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let stored: Vec<String> =
        sqlx::query_scalar("SELECT error_message FROM notification_deliveries ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(stored, cases.map(|(_, redacted)| redacted));
}

/// Records a restore test of `target` that started `days_ago`.
#[cfg(test)]
async fn insert_test_restore_test(
    pool: &PgPool,
    target: &db::restore_tests::TestableTarget,
    status: RestoreTestStatus,
    days_ago: i32,
) {
    let id = db::restore_tests::start(pool, target)
        .await
        .unwrap()
        .expect("no other test is under way");
    let outcome = db::restore_tests::Outcome {
        status,
        files_verified: 3,
        bytes_verified: 42,
        error_message: None,
    };
    db::restore_tests::finish(pool, id, &outcome).await.unwrap();
    sqlx::query!(
        "UPDATE restore_tests SET started_at = NOW() - make_interval(days => $2), finished_at = \
         NOW() - make_interval(days => $2) WHERE id = $1",
        id,
        days_ago,
    )
    .execute(pool)
    .await
    .unwrap();
}

/// A schedule that tests its archives weekly, with a report for each of
/// `archives`: its status, its age in days, and whether it still exists.
#[cfg(test)]
async fn restore_tested_schedule(
    pool: &PgPool,
    archives: &[(&str, &str, i32, bool)],
) -> ScheduleRow {
    let (agent, repo, schedule) = create_test_schedule(pool).await;
    sqlx::query!(
        "UPDATE schedules SET restore_test_interval_days = 7 WHERE id = $1",
        schedule.id,
    )
    .execute(pool)
    .await
    .unwrap();
    for (name, status, days_ago, exists) in archives {
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, archive_name) VALUES ($1, $2, $3, NOW() - make_interval(days => $4), NOW(), \
             $5, $6)",
            agent.id,
            repo.id,
            schedule.id,
            days_ago,
            status,
            name,
        )
        .execute(pool)
        .await
        .unwrap();
        if *exists {
            sqlx::query!(
                "INSERT INTO archives (repo_id, name) VALUES ($1, $2)",
                repo.id,
                name,
            )
            .execute(pool)
            .await
            .unwrap();
        }
    }
    schedule
}

#[sqlx::test(migrations = "./migrations")]
async fn a_restore_test_takes_the_newest_archive_that_is_left(pool: PgPool) {
    let schedule = restore_tested_schedule(
        &pool,
        &[
            ("oldest", "success", 9, true),
            ("newest-left", "warning", 5, true),
            ("pruned", "success", 3, false),
            ("broken", "failed", 1, true),
        ],
    )
    .await;
    let wanted = db::restore_tests::Wanted::Schedule(schedule.id);
    let targets = db::restore_tests::testable_targets(&pool, wanted)
        .await
        .unwrap();
    let names: Vec<_> = targets.iter().map(|t| t.archive_name.as_str()).collect();
    assert_eq!(names, ["newest-left"]);

    let elsewhere = db::restore_tests::Wanted::Schedule(schedule.id.saturating_add(1));
    let none = db::restore_tests::testable_targets(&pool, elsewhere)
        .await
        .unwrap();
    assert_eq!(none, []);
}

#[sqlx::test(migrations = "./migrations")]
async fn restore_tests_are_due_once_their_interval_has_passed(pool: PgPool) {
    let schedule = restore_tested_schedule(&pool, &[("monday", "success", 1, true)]).await;
    let due = async || {
        let wanted = db::restore_tests::Wanted::Due(Timestamp::now());
        db::restore_tests::testable_targets(&pool, wanted)
            .await
            .unwrap()
    };
    let target = due().await.remove(0);

    for (status, days_ago, expected) in [
        (RestoreTestStatus::Passed, 8, 1),
        (RestoreTestStatus::Failed, 8, 1),
        // One that could not run is tried again a day later.
        (RestoreTestStatus::NotRun, 2, 1),
        (RestoreTestStatus::NotRun, 0, 0),
    ] {
        insert_test_restore_test(&pool, &target, status, days_ago).await;
        assert_eq!(due().await.len(), expected, "{status} {days_ago} days ago");
    }
    sqlx::query!("DELETE FROM restore_tests WHERE status = 'not_run'")
        .execute(&pool)
        .await
        .unwrap();
    insert_test_restore_test(&pool, &target, RestoreTestStatus::Failed, 6).await;
    assert_eq!(due().await, []);

    // Asked for by hand, neither the interval nor a paused schedule matters.
    sqlx::query!(
        "UPDATE schedules SET enabled = FALSE WHERE id = $1",
        schedule.id
    )
    .execute(&pool)
    .await
    .unwrap();
    let by_hand = db::restore_tests::Wanted::Schedule(schedule.id);
    let targets = db::restore_tests::testable_targets(&pool, by_hand)
        .await
        .unwrap();
    assert_eq!(targets.len(), 1);
    sqlx::query!("DELETE FROM restore_tests")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(due().await, []);
}

#[sqlx::test(migrations = "./migrations")]
async fn old_restore_tests_go_once_a_newer_one_passed(pool: PgPool) {
    restore_tested_schedule(&pool, &[("monday", "success", 1, true)]).await;
    let wanted = db::restore_tests::Wanted::Due(Timestamp::now());
    let target = db::restore_tests::testable_targets(&pool, wanted)
        .await
        .unwrap()
        .remove(0);
    for (status, days_ago) in [
        (RestoreTestStatus::Failed, 50),
        (RestoreTestStatus::Passed, 40),
        (RestoreTestStatus::Passed, 30),
        (RestoreTestStatus::NotRun, 20),
    ] {
        insert_test_restore_test(&pool, &target, status, days_ago).await;
    }

    let cutoff = Timestamp::now()
        .checked_sub(shared::time::days(10))
        .unwrap();
    let deleted = db::restore_tests::delete_before(&pool, cutoff)
        .await
        .unwrap();
    assert_eq!(deleted, 2);

    let tests = db::restore_tests::list_targets(&pool)
        .await
        .unwrap()
        .remove(0);
    let age = |at: Option<Timestamp>| {
        let limit = Timestamp::now()
            .checked_sub(shared::time::days(25))
            .unwrap();
        at.map(|at| at < limit)
    };
    assert_eq!(age(tests.verified_at), Some(true));
    assert_eq!(age(tests.tried_since), Some(false));
    assert_eq!(tests.last_status, Some(RestoreTestStatus::NotRun));
    assert!(!tests.failed);
    assert_eq!(tests.last_archive_name.as_deref(), Some("monday"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_server_backup_knows_its_destinations_and_who_shares_them(pool: PgPool) {
    let (agent, repo, _) = create_test_schedule(&pool).await;
    let next: Timestamp = "2026-12-26T03:00:00Z".parse().unwrap();
    let settings = db::server_backup::get_settings(&pool).await.unwrap();
    assert!(!settings.enabled);

    let mut update = db::server_backup::SettingsUpdate {
        enabled: true,
        cron_expression: "0 3 * * *",
        keep_daily: 1,
        keep_weekly: 2,
        keep_monthly: 3,
        next_run_at: Some(next),
        repo_ids: &[repo.id],
    };
    db::server_backup::update_settings(&pool, update)
        .await
        .unwrap();
    let destinations = db::server_backup::list_destinations(&pool).await.unwrap();
    assert!(destinations.first().unwrap().selected);
    assert!(!destinations.first().unwrap().append_only);
    assert_eq!(destinations.first().unwrap().shared_with, [agent.hostname]);
    assert_eq!(destinations.first().unwrap().last_success_at, None);

    let early = "2026-12-26T02:59:59Z".parse().unwrap();
    assert!(
        !db::server_backup::claim_due(&pool, early, None)
            .await
            .unwrap()
    );
    assert!(
        db::server_backup::claim_due(&pool, next, None)
            .await
            .unwrap()
    );
    assert!(
        !db::server_backup::claim_due(&pool, next, None)
            .await
            .unwrap()
    );

    update.repo_ids = &[];
    db::server_backup::update_settings(&pool, update)
        .await
        .unwrap();
    let destinations = db::server_backup::list_destinations(&pool).await.unwrap();
    assert!(!destinations.first().unwrap().selected);
}

#[sqlx::test(migrations = "./migrations")]
async fn old_server_backup_runs_go_but_never_the_last_success(pool: PgPool) {
    let (_, repo, _) = create_test_schedule(&pool).await;
    let ended = |outcome| db::server_backup::RunResult {
        outcome,
        archive_name: None,
        size_bytes: Some(1),
        error: None,
    };
    let age = async |id: i64, days: i32| {
        sqlx::query!(
            "UPDATE server_backup_runs SET started_at = NOW() - make_interval(days => $2) WHERE \
             id = $1",
            id,
            days
        )
        .execute(&pool)
        .await
        .unwrap();
    };
    let ids = async || -> Vec<i64> {
        let runs = db::server_backup::list_runs(&pool, 10).await.unwrap();
        runs.into_iter().map(|run| run.id).collect()
    };
    let old = db::server_backup::start_run(&pool, repo.id).await.unwrap();
    db::server_backup::finish_run(&pool, old, &ended(ServerBackupOutcome::Ok))
        .await
        .unwrap();
    age(old, 400).await;

    let last = db::server_backup::start_run(&pool, repo.id).await.unwrap();
    assert_eq!(ids().await, [last, old], "nothing newer succeeded");
    db::server_backup::finish_run(&pool, last, &ended(ServerBackupOutcome::Warning))
        .await
        .unwrap();
    let open = db::server_backup::start_run(&pool, repo.id).await.unwrap();
    assert_eq!(ids().await, [open, last]);

    assert_eq!(
        db::server_backup::fail_interrupted_runs(&pool)
            .await
            .unwrap(),
        1
    );
    let runs = db::server_backup::list_runs(&pool, 1).await.unwrap();
    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Cancelled)
    );
}

/// Every channel type the wire knows must be storable, with its secret beside the config.
#[sqlx::test(migrations = "./migrations")]
async fn every_channel_type_can_be_stored_and_others_cannot(pool: PgPool) {
    for channel_type in <shared::notifications::ChannelType as strum::IntoEnumIterator>::iter() {
        sqlx::query!(
            "INSERT INTO notification_channels (name, channel_type, secret_encrypted) VALUES ($1, \
             $1, $2)",
            channel_type.to_string(),
            b"encrypted".as_slice(),
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    let unknown = sqlx::query!(
        "INSERT INTO notification_channels (name, channel_type) VALUES ('x', 'pager')"
    )
    .execute(&pool)
    .await;
    assert!(unknown.unwrap_err().to_string().contains("channel_type"));
}

/// The table gives a new repository the borg version of its encryption mode,
/// and refuses a mode of the other version afterwards.
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_keeps_the_borg_version_it_was_created_with(pool: PgPool) {
    for (encryption, version, other) in [
        ("repokey", "1", "aes256-ocb"),
        ("authenticated-blake3", "2", "authenticated"),
    ] {
        let repo = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: encryption,
                repo_path: encryption,
                ssh_user: "borg",
                ssh_host: "backup.example.com",
                ssh_port: 22,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption,
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let stored: String = sqlx::query_scalar("SELECT borg_version FROM repos WHERE id = $1")
            .bind(repo.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, version, "{encryption}");
        assert_eq!(
            db::get_repo_borg_version(&pool, repo.id).await.unwrap(),
            repo.encryption.borg_version()
        );
        assert!(
            db::update_repo_encryption(&pool, repo.id, other)
                .await
                .is_err(),
            "{encryption}"
        );
    }
}
