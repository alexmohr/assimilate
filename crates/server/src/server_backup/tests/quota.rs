// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{server_backup::ServerBackupQuotaBlock, types::QuotaAction};

use super::*;
use crate::test_support::{insert_agent_schedule, logged, schedule_enabled, warnings_while};

/// The threshold every quota here has, and sizes on either side of it.
const LIMIT: i64 = 1000;
const BELOW: i64 = 400;
const ABOVE: i64 = 1500;

/// [`BORG`] in front of repositories that hold `size` bytes.
fn borg_measuring(size: i64) -> String {
    let info = format!(r#"info) echo '{{"cache":{{"stats":{{"unique_csize":{size}}}}}}}' ;;"#);
    BORG.replace("esac", &format!("{info}\nesac"))
}

impl Fixture {
    async fn repo_quota(&self, repo_id: i64, action: QuotaAction, enabled: bool) {
        db::quota::upsert_quota(
            &self.state.pool,
            repo_id,
            None,
            Some(LIMIT),
            QuotaAction::NotifyOnly,
            action,
            enabled,
        )
        .await
        .unwrap();
    }

    /// Notes the size a sync would have measured, with three archives.
    async fn synced(&self, repo_id: i64, deduplicated_size: i64) {
        let stats = db::RepoInfoStats {
            deduplicated_size,
            archive_count: 3,
            ..db::RepoInfoStats::default()
        };
        db::update_repo_info_stats(&self.state.pool, repo_id, &stats)
            .await
            .unwrap();
    }

    async fn agent_schedule(&self, repo_id: i64) -> i64 {
        let pool = &self.state.pool;
        let agent = db::insert_agent(pool, "web-1", None, "hash", None, None)
            .await
            .unwrap();
        insert_agent_schedule(pool, repo_id, agent.id, "nightly").await
    }

    /// Has a channel hear of every warning and failure.
    async fn listen(&self) {
        let pool = &self.state.pool;
        let channel = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES \
             ('hook', 'webhook', $1, true) RETURNING id",
            serde_json::json!({ "url": "http://127.0.0.1:1/unreachable" }),
        )
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO notification_rules (channel_id, event_type, enabled) SELECT $1, kind, \
             true FROM UNNEST(ARRAY['backup_warning', 'backup_failed']) AS kind",
            channel
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// What the channel was sent. Nothing can be sent after this.
    async fn heard(&self) -> Vec<(String, String)> {
        let state = &self.state;
        let idle = state.background_task_tracker.wait_until_idle(WAIT).await;
        assert!(idle, "the notifications must be on their way");
        assert_eq!(state.task_registry.shutdown(WAIT).await, 0);
        sqlx::query!(
            "SELECT event_type, payload::TEXT AS \"payload!\" FROM notification_deliveries"
        )
        .fetch_all(&state.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|sent| (sent.event_type, sent.payload))
        .collect()
    }

    /// How the latest run into the repository called `name` ended.
    async fn latest(&self, name: &str) -> (Option<ServerBackupOutcome>, Option<String>) {
        let runs = self.runs().await;
        let run = runs.into_iter().find(|run| run.repo_name == name).unwrap();
        (run.outcome, run.error)
    }

    async fn over_quota(&self, name: &str) -> Option<ServerBackupQuotaBlock> {
        let status = status::response(&self.state).await.unwrap();
        let repo = status.repos.into_iter().find(|repo| repo.name == name);
        repo.unwrap().over_quota
    }
}

const WAIT: Duration = Duration::from_secs(30);

fn skipped(block: ServerBackupQuotaBlock) -> (Option<ServerBackupOutcome>, Option<String>) {
    let error = format!("skipped: {block}");
    (Some(ServerBackupOutcome::Failed), Some(error))
}

const WRITTEN: (Option<ServerBackupOutcome>, Option<String>) =
    (Some(ServerBackupOutcome::Ok), None);

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_quota_that_only_notifies_is_told_of_once_and_stops_nothing(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE)).await;
    let repo_id = *server.choose(&["vault"]).await.first().unwrap();
    server
        .repo_quota(repo_id, QuotaAction::NotifyOnly, true)
        .await;
    let schedule = server.agent_schedule(repo_id).await;
    server.synced(repo_id, BELOW).await;
    server.listen().await;

    server.run().await;

    let measured = sqlx::query!(
        "SELECT deduplicated_size, archive_count FROM repo_stats WHERE repo_id = $1",
        repo_id
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(
        (measured.deduplicated_size, measured.archive_count),
        (ABOVE, 3)
    );
    assert_eq!(server.over_quota("vault").await, None);
    let heard = server.heard().await;
    let [(event, payload)] = heard.as_slice() else {
        panic!("expected one notification: {heard:?}");
    };
    assert_eq!(event, "backup_failed");
    assert!(payload.contains("Repository quota critical"), "{payload}");
    assert!(payload.contains(HOSTNAME), "{payload}");

    server.run().await;
    assert_eq!(server.latest("vault").await, WRITTEN);
    assert!(schedule_enabled(&server.state.pool, schedule).await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_full_repository_gets_no_more_backups_until_it_has_room_again(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE)).await;
    let repo_ids = server.choose(&["full", "roomy"]).await;
    let full = *repo_ids.first().unwrap();
    server
        .repo_quota(full, QuotaAction::BlockBackups, true)
        .await;
    let schedule = server.agent_schedule(full).await;

    // The backup that crosses the threshold is itself still made.
    server.run().await;
    assert_eq!(server.latest("full").await, WRITTEN);
    assert!(!schedule_enabled(&server.state.pool, schedule).await);
    assert_eq!(
        server.over_quota("full").await,
        Some(ServerBackupQuotaBlock::Repository)
    );
    assert_eq!(server.over_quota("roomy").await, None);

    server.listen().await;
    server.run().await;
    assert_eq!(
        server.latest("full").await,
        skipped(ServerBackupQuotaBlock::Repository)
    );
    assert_eq!(server.latest("roomy").await, WRITTEN);

    sqlx::query!(
        "UPDATE server_backup_runs SET finished_at = NOW() - INTERVAL '3 days' WHERE repo_id = $1",
        full
    )
    .execute(&server.state.pool)
    .await
    .unwrap();
    let kinds: Vec<FindingKind> = server
        .findings(&HashSet::new())
        .await
        .into_iter()
        .map(|(_, kind)| kind)
        .collect();
    assert!(
        kinds.contains(&FindingKind::ServerBackupMissing),
        "{kinds:?}"
    );

    server.synced(full, BELOW).await;
    server.run().await;
    assert_eq!(server.latest("full").await, WRITTEN);

    let heard = server.heard().await;
    let skips = heard
        .iter()
        .filter(|(_, payload)| payload.contains("skipped: the repository is over"));
    assert_eq!(skips.count(), 1, "{heard:?}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn disabling_the_schedule_that_crossed_it_stops_the_servers_backup_alone(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE)).await;
    let repo_id = *server.choose(&["vault"]).await.first().unwrap();
    server
        .repo_quota(repo_id, QuotaAction::DisableSchedule, true)
        .await;
    let schedule = server.agent_schedule(repo_id).await;

    server.run().await;
    server.run().await;

    assert_eq!(
        server.latest("vault").await,
        skipped(ServerBackupQuotaBlock::Repository)
    );
    assert!(schedule_enabled(&server.state.pool, schedule).await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_hosts_quota_counts_the_server_backup_with_its_other_repositories(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(BELOW)).await;
    let pool = &server.state.pool;
    let repo_id = *server.choose(&["vault"]).await.first().unwrap();
    let sibling = insert_test_repo(&server.state, "sibling").await;
    let schedule = server.agent_schedule(sibling).await;
    let host = db::get_repo_ssh_host(pool, repo_id).await.unwrap();
    assert_eq!(db::get_repo_ssh_host(pool, sibling).await.unwrap(), host);
    db::server_quota::upsert_server_quota(
        pool,
        &host,
        None,
        Some(LIMIT),
        QuotaAction::NotifyOnly,
        QuotaAction::BlockBackups,
        true,
    )
    .await
    .unwrap();
    // Neither is over the limit alone.
    server.synced(sibling, LIMIT - BELOW).await;
    server.listen().await;

    server.run().await;
    assert_eq!(server.latest("vault").await, WRITTEN);
    assert!(!schedule_enabled(pool, schedule).await);
    assert_eq!(
        server.over_quota("vault").await,
        Some(ServerBackupQuotaBlock::Host)
    );

    server.run().await;
    assert_eq!(
        server.latest("vault").await,
        skipped(ServerBackupQuotaBlock::Host)
    );
    let heard = server.heard().await;
    assert!(
        heard
            .iter()
            .any(|(_, payload)| payload.contains("Server quota critical for host")),
        "{heard:?}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_quota_that_is_off_is_not_measured_for(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE)).await;
    let repo_id = *server.choose(&["vault"]).await.first().unwrap();
    server
        .repo_quota(repo_id, QuotaAction::BlockBackups, false)
        .await;

    server.run().await;
    server.run().await;

    assert_eq!(server.latest("vault").await, WRITTEN);
    let calls = server.noted("calls").await;
    assert!(
        !calls.lines().any(|call| call.starts_with("info")),
        "{calls}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_quota_that_cannot_be_read_keeps_no_backup_from_being_made(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE)).await;
    server.choose(&["vault"]).await;
    sqlx::query!("ALTER TABLE repo_quotas RENAME TO repo_quotas_hidden")
        .execute(&server.state.pool)
        .await
        .unwrap();

    let warnings = warnings_while(async {
        server.run().await;
    })
    .await;

    assert_eq!(server.latest("vault").await, WRITTEN);
    for warning in [
        "could not check a server backup's storage quotas",
        "could not read a server backup's storage quotas",
    ] {
        assert!(logged(&warnings, warning), "{warning}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_size_that_cannot_be_measured_or_stored_is_logged(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &borg_measuring(ABOVE).replace("FAIL", "info")).await;
    let repo_id = *server.choose(&["vault"]).await.first().unwrap();
    let env = HashMap::new();
    let measure =
        || crate::api::repos::measure_repo_size(&server.state, "ssh://host/./vault", &env, repo_id);

    let warnings = warnings_while(measure()).await;
    assert!(logged(&warnings, "borg info (repo stats) failed"));

    write_script(&server.borg.path().join("borg"), &borg_measuring(ABOVE)).await;
    server.state.pool.close().await;
    let warnings = warnings_while(measure()).await;
    assert!(logged(
        &warnings,
        "failed to persist the repository's measured size"
    ));
}
