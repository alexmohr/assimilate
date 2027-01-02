// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a sync asks borg for: one listing for the archives it knows nothing
//! about, and nothing at all about the others.

use std::{collections::HashMap, time::Duration};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{
    listed_metadata::MetadataListing,
    refresh_after_deletion, sync_existing_archives,
    test_helpers::{REPO_URL, install_fake_script, missing_borg},
};
use crate::{
    AppState,
    api::{
        archives::{DeleteArchiveQuery, delete_archive},
        audit_trail::ClientIp,
    },
    db,
    test_support::{
        build_test_state, formatted_logs_while, insert_agent_schedule, insert_auth_user,
        insert_test_repo, logged, make_admin, warnings_while,
    },
};

const HOSTNAME: &str = "web1";

/// Logs its arguments, and prints the file its command names next to it:
/// `list`, `metadata` for a listing with `--format`, `archive-info` or
/// `repo-info`. A file that is not there is a failure. Every other command
/// succeeds.
const FAKE_BORG: &str = r#"#!/bin/sh
echo "$*" >> "$0.calls"
case "$*" in
  list*--format*) out=metadata ;;
  list*) out=list ;;
  info*::*) out=archive-info ;;
  info*) out=repo-info ;;
  *) exit 0 ;;
esac
if [ ! -e "$0.$out" ]; then
  echo "no $out here" >&2
  exit 2
fi
cat "$0.$out"
"#;

/// A plain listing's entry of an archive.
fn listed(name: &str, id: &str, start: &str) -> Value {
    json!({"name": name, "id": id, "start": start})
}

/// The same entry in a listing with metadata.
fn with_metadata(entry: &Value, end: &str) -> Value {
    json!({
        "name": entry["name"],
        "id": entry["id"],
        "start": entry["start"],
        "hostname": HOSTNAME,
        "end": end,
    })
}

struct Fixture {
    state: AppState,
    agent_id: i64,
    repo_id: i64,
    borg: tempfile::TempDir,
    _guard: crate::borg::TestBinaryOverrideGuard,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"sync-info-calls-key-material");
        let repo_id = insert_test_repo(&state, "sync-info-calls").await;
        let agent = db::insert_agent(&state.pool, HOSTNAME, None, "hash", None, None)
            .await
            .unwrap();
        let (borg, guard) = install_fake_script(FAKE_BORG).await;
        let fixture = Self {
            state,
            agent_id: agent.id,
            repo_id,
            borg,
            _guard: guard,
        };
        let cache = json!({"stats": {"total_size": 900, "total_csize": 800, "unique_csize": 700}});
        fixture.serve("repo-info", &json!({"cache": cache})).await;
        let stats = json!({"original_size": 9, "compressed_size": 8, "deduplicated_size": 7});
        let info = json!({
            "archives": [{"hostname": HOSTNAME, "end": "2026-06-01T10:09:00", "stats": stats}],
            "cache": cache,
        });
        fixture.serve("archive-info", &info).await;
        fixture
    }

    async fn serve(&self, file: &str, output: &Value) {
        let path = self.borg.path().join(format!("borg.{file}"));
        tokio::fs::write(path, output.to_string()).await.unwrap();
    }

    async fn serve_archives(&self, file: &str, archives: &[Value]) {
        self.serve(file, &json!({"archives": archives})).await;
    }

    /// Runs a full sync with everything it starts, and returns how many
    /// archives it imported and the borg commands it took.
    async fn sync(&self) -> (u64, Vec<String>) {
        let (imported, _) = sync_existing_archives(
            &self.state.pool,
            &self.state.encryption_key,
            self.repo_id,
            &self.state.ui_broadcast,
            &self.state.background_task_tracker,
            &self.state.task_registry,
        )
        .await
        .unwrap();
        self.settle().await;
        (imported, self.calls().await)
    }

    /// Waits for everything running in the background.
    async fn settle(&self) {
        self.state
            .background_task_tracker
            .assert_idle(Duration::from_secs(20))
            .await;
    }

    /// Asserts that the totals on record are the ones borg reports, with
    /// `archives` archives.
    async fn assert_measured(&self, archives: i64) {
        let repo = db::get_repo_with_stats(&self.state.pool, self.repo_id)
            .await
            .unwrap();
        assert_eq!(repo.archive_count, archives);
        // What the repository's quota is checked against.
        let measured = db::quota::measured_deduplicated_size(&self.state.pool, self.repo_id)
            .await
            .unwrap();
        assert_eq!(measured, 700);
    }

    /// The borg commands since the last call of this.
    async fn calls(&self) -> Vec<String> {
        let log = self.borg.path().join("borg.calls");
        let calls = tokio::fs::read_to_string(&log).await.unwrap();
        tokio::fs::remove_file(log).await.unwrap();
        calls.lines().map(str::to_owned).collect()
    }

    async fn record(&self, name: &str, started_at: &str, finished_at: &str) {
        let report = db::InsertReportParams {
            agent_id: self.agent_id,
            repo_id: self.repo_id,
            schedule_id: None,
            started_at: started_at.parse().unwrap(),
            finished_at: finished_at.parse().unwrap(),
            status: shared::types::BackupStatus::Success,
            original_size: 9,
            compressed_size: 8,
            deduplicated_size: 7,
            repo_unique_csize: 6,
            files_processed: 1,
            duration_secs: 0,
            error_message: None,
            warnings: Vec::new(),
            borg_version: None,
            matched: true,
            archive_name: Some(name.to_owned()),
            borg_command: None,
            run_id: None,
            failed_command_source: None,
        };
        db::bulk_insert_backup_reports(&self.state.pool, &[report])
            .await
            .unwrap();
    }

    /// The start and end of every recorded archive, by name and start.
    async fn recorded(&self) -> Vec<(String, String, String)> {
        let reports =
            db::list_reports_for_agent(&self.state.pool, self.agent_id, None, 100, 0, None)
                .await
                .unwrap();
        let mut rows: Vec<_> = reports
            .into_iter()
            .map(|report| {
                (
                    report.archive_name.unwrap_or_default(),
                    report.started_at.to_string(),
                    report.finished_at.to_string(),
                )
            })
            .collect();
        rows.sort();
        rows
    }
}

/// How many of `calls` read the metadata or stats of a single archive.
fn archive_infos(calls: &[String]) -> usize {
    calls
        .iter()
        .filter(|call| call.starts_with("info ") && call.contains("::"))
        .count()
}

fn row(name: &str, start: &str, end: &str) -> (String, String, String) {
    (name.to_owned(), start.to_owned(), end.to_owned())
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_full_sync_reads_metadata_in_one_listing_and_only_once(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    let archives = [
        listed("a-1", "01", "2026-06-01T10:00:00.000000"),
        listed("a-2", "02", "2026-06-02T10:00:00.000000"),
        listed("a-3", "03", "2026-06-03T10:00:00.000000"),
    ];
    let [one, two, three] = &archives;
    fx.serve_archives("list", &archives).await;
    let metadata = [
        with_metadata(one, "2026-06-01T10:05:00.000000"),
        with_metadata(two, "2026-06-02T10:05:00.000000"),
        with_metadata(three, "2026-06-03T10:05:00.000000"),
    ];
    fx.serve_archives("metadata", &metadata).await;

    let (imported, calls) = fx.sync().await;

    assert_eq!(imported, 3);
    let listings: Vec<&String> = calls.iter().filter(|c| c.starts_with("list ")).collect();
    assert_eq!(listings.len(), 2, "{calls:?}");
    assert!(
        listings
            .iter()
            .any(|c| c.contains("--format {hostname}{end} --last 3 ")),
        "{calls:?}"
    );
    // One per archive for the sizes, which a listing cannot tell.
    assert_eq!(archive_infos(&calls), 3, "{calls:?}");
    let expected = [
        row("a-1", "2026-06-01T10:00:00Z", "2026-06-01T10:05:00Z"),
        row("a-2", "2026-06-02T10:00:00Z", "2026-06-02T10:05:00Z"),
        row("a-3", "2026-06-03T10:00:00Z", "2026-06-03T10:05:00Z"),
    ];
    assert_eq!(fx.recorded().await, expected);

    let (imported, calls) = fx.sync().await;

    assert_eq!(imported, 0);
    assert_eq!(calls.len(), 2, "one list, one info: {calls:?}");
    assert_eq!(archive_infos(&calls), 0, "{calls:?}");
    assert_eq!(fx.recorded().await, expected);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_full_sync_reads_only_archives_without_complete_records(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    // As the agent reported it: borg started within the run's first second.
    fx.record("a-1", "2026-06-01T10:00:00.7Z", "2026-06-01T10:05:00.2Z")
        .await;
    // Imported when its end time could not be read.
    fx.record("a-2", "2026-06-02T10:00:00Z", "2026-06-02T10:00:00Z")
        .await;
    // Deleted since, and created again under its name.
    fx.record("a-3", "2026-05-03T10:00:00Z", "2026-05-03T10:05:00Z")
        .await;
    let archives = [
        listed("a-1", "01", "2026-06-01T10:00:00.000000"),
        listed("a-2", "02", "2026-06-02T10:00:00.000000"),
        listed("a-3", "03", "2026-06-03T10:00:00.000000"),
    ];
    let [_, two, three] = &archives;
    fx.serve_archives("list", &archives).await;
    let metadata = [
        with_metadata(two, "2026-06-02T10:05:00.000000"),
        with_metadata(three, "2026-06-03T10:05:00.000000"),
    ];
    fx.serve_archives("metadata", &metadata).await;

    let (imported, calls) = fx.sync().await;

    assert_eq!(imported, 2);
    assert!(calls.iter().any(|c| c.contains(" --last 2 ")), "{calls:?}");
    assert!(!calls.iter().any(|c| c.ends_with("::a-1")), "{calls:?}");
    assert_eq!(
        fx.recorded().await,
        [
            row("a-1", "2026-06-01T10:00:00.7Z", "2026-06-01T10:05:00.2Z"),
            row("a-2", "2026-06-02T10:00:00Z", "2026-06-02T10:05:00Z"),
            row("a-3", "2026-05-03T10:00:00Z", "2026-05-03T10:05:00Z"),
            row("a-3", "2026-06-03T10:00:00Z", "2026-06-03T10:05:00Z"),
        ]
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_sync_reads_archive_by_archive_what_the_listing_does_not_tell(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    let archive = listed("a-1", "01", "2026-06-01T10:00:00.000000");
    fx.serve_archives("list", std::slice::from_ref(&archive))
        .await;

    let mut synced = None;
    let warnings = warnings_while(async { synced = Some(fx.sync().await) }).await;

    let (imported, calls) = synced.expect("ran");
    assert_eq!(imported, 1);
    assert!(calls.iter().any(|c| c.ends_with("::a-1")), "{calls:?}");
    assert!(logged(&warnings, "could not list archive metadata"));
    assert_eq!(
        fx.recorded().await,
        [row("a-1", "2026-06-01T10:00:00Z", "2026-06-01T10:09:00Z")]
    );
}

/// The server lost the run that wrote the archive. While another run of the
/// schedule goes on, nobody can tell yet whether the archive is its own.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_sync_credits_an_archive_to_the_schedule_it_names(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    let schedule_id =
        insert_agent_schedule(&fx.state.pool, fx.repo_id, fx.agent_id, "weekly").await;
    let name = format!("{HOSTNAME}-s{schedule_id}-2026-06-01T10:00:00");
    let archive = listed(&name, "01", "2026-06-01T10:00:00.000000");
    fx.serve_archives("list", std::slice::from_ref(&archive))
        .await;
    fx.serve_archives(
        "metadata",
        &[with_metadata(&archive, "2026-06-01T10:05:00.000000")],
    )
    .await;
    let credited = || async {
        sqlx::query_scalar!(
            "SELECT schedule_id FROM backup_reports WHERE archive_name = $1",
            name
        )
        .fetch_one(&fx.state.pool)
        .await
        .unwrap()
    };
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, started_at, \
         finished_at, status) VALUES ($1, $2, $3, 'run', NOW(), NOW(), 'started')",
        fx.agent_id,
        fx.repo_id,
        schedule_id,
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();

    let (imported, _) = fx.sync().await;
    assert_eq!(imported, 1);
    assert_eq!(credited().await, None);

    sqlx::query!("UPDATE backup_reports SET status = 'failed' WHERE run_id = 'run'")
        .execute(&fx.state.pool)
        .await
        .unwrap();
    let (imported, _) = fx.sync().await;
    assert_eq!(imported, 0);
    assert_eq!(credited().await, Some(schedule_id));
}

/// Two borgs that both create a repository's cache can break each other and
/// leave the cache locked, so the first one to open it has to be alone.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_sync_reads_sizes_only_once_the_repository_is_measured(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    let measuring = "  info*) sleep 1; echo measured >> \"$0.calls\"; out=repo-info ;;";
    let slow = FAKE_BORG.replace("  info*) out=repo-info ;;", measuring);
    assert!(slow.contains(measuring));
    tokio::fs::write(fx.borg.path().join("borg"), slow)
        .await
        .unwrap();
    let archives = [
        listed("a-1", "01", "2026-06-01T10:00:00.000000"),
        listed("a-2", "02", "2026-06-02T10:00:00.000000"),
    ];
    fx.serve_archives("list", &archives).await;
    let metadata = archives
        .each_ref()
        .map(|entry| with_metadata(entry, "2026-06-03T10:05:00.000000"));
    fx.serve_archives("metadata", &metadata).await;
    // Without sizes from the first sync, the second one asks for them again.
    let sizes = fx.borg.path().join("borg.archive-info");
    tokio::fs::remove_file(sizes).await.unwrap();

    for expected in [2, 0] {
        let (imported, calls) = fx.sync().await;

        assert_eq!(imported, expected);
        let (before, after) = calls.split_at(
            calls
                .iter()
                .position(|c| c == "measured")
                .expect("measured"),
        );
        assert_eq!(archive_infos(before), 0, "{calls:?}");
        assert_eq!(archive_infos(after), 2, "{calls:?}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refresh_after_a_deletion_reads_no_archive(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    for name in ["a-1", "a-2", "gone"] {
        fx.record(name, "2026-06-01T10:00:00Z", "2026-06-01T10:05:00Z")
            .await;
    }
    let start = "2026-06-01T10:00:00.000000";
    let archives = [
        listed("a-1", "01", start),
        listed("a-2", "02", start),
        listed("not-recorded", "03", start),
    ];
    fx.serve_archives("list", &archives).await;

    refresh_after_deletion(
        &fx.state.pool,
        &fx.state.encryption_key,
        fx.repo_id,
        &fx.state.ui_broadcast,
        &fx.state.task_registry,
    )
    .await
    .unwrap();

    let calls = fx.calls().await;
    assert_eq!(calls.len(), 2, "one list, one info: {calls:?}");
    assert_eq!(archive_infos(&calls), 0, "{calls:?}");
    let known = db::list_archive_names_for_repo(&fx.state.pool, fx.repo_id)
        .await
        .unwrap();
    assert_eq!(known, ["a-1", "a-2"].map(str::to_owned).into());
    // Every archive borg lists counts.
    fx.assert_measured(3).await;
}

/// The archives that are left did not change, so a deletion asks borg about
/// none of them: only the repository itself is measured again.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn deleting_an_archive_reads_none_of_the_remaining_ones(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let fx = Fixture::new(pool).await;
    let start = "2026-06-01T10:00:00Z";
    for name in ["a-1", "a-2", "a-3", "unwanted"] {
        fx.record(name, start, "2026-06-01T10:05:00Z").await;
    }
    let left = ["a-1", "a-2", "a-3"].map(|name| listed(name, "01", start));
    fx.serve_archives("list", &left).await;
    let user = insert_auth_user(&fx.state.pool, "deleter").await;
    make_admin(&fx.state.pool, user.user_id).await;

    let (status, _) = delete_archive(
        State(fx.state.clone()),
        user,
        ClientIp::default(),
        Path((fx.repo_id, "unwanted".to_owned())),
        Query(DeleteArchiveQuery { force: false }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    fx.settle().await;

    let calls = fx.calls().await;
    let commands: Vec<&str> = calls.iter().filter_map(|c| c.split(' ').next()).collect();
    assert_eq!(commands, ["delete", "list", "info", "compact"], "{calls:?}");
    assert_eq!(archive_infos(&calls), 0, "{calls:?}");
    fx.assert_measured(3).await;
    assert_eq!(fx.recorded().await.len(), 3);
}

/// Fills in the hostname and end time of `archive` from a repository holding
/// just that one.
async fn fill_in(archive: &Value, timeout: Duration) -> Value {
    let listing = MetadataListing {
        borg_repo: REPO_URL,
        env: &HashMap::new(),
        timeout,
        archives: std::slice::from_ref(archive),
        task_registry: &shared::task_registry::TaskRegistry::default(),
    };
    Value::Array(listing.fill_in(&[archive]).await)
}

#[tokio::test]
async fn metadata_is_taken_only_from_the_same_archive() {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let archive = listed("a-1", "01", "2026-06-01T10:00:00");
    let timeout = Duration::from_secs(30);
    let same = with_metadata(&archive, "2026-06-01T10:05:00");
    let other = with_metadata(
        &listed("a-1", "02", "2026-06-01T11:00:00"),
        "2026-06-01T11:05",
    );

    for (entry, expected) in [(&same, &same), (&other, &archive)] {
        let output = json!({"archives": [entry]});
        let (_dir, _guard) =
            install_fake_script(&format!("#!/bin/sh\nprintf '%s' '{output}'\n")).await;
        assert_eq!(fill_in(&archive, timeout).await, json!([expected]));
    }

    // Nothing is missing, so borg, which is not even there, is not asked.
    let _guard = missing_borg();
    let mut filled = None;
    let warnings = warnings_while(async { filled = Some(fill_in(&same, timeout).await) }).await;
    assert_eq!(filled, Some(json!([same])));
    assert!(warnings.is_empty());
}

#[tokio::test]
async fn a_metadata_listing_that_fails_leaves_the_archives_as_they_are() {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let archive = listed("a-1", "01", "2026-06-01T10:00:00");
    let long = Duration::from_secs(30);
    for (script, timeout, error) in [
        ("sleep 5", Duration::from_millis(200), "timed out after 0s"),
        ("echo boom >&2; exit 2", long, "boom"),
        ("printf 'not json'", long, "malformed JSON"),
        ("printf '{}'", long, "no archives in the listing"),
    ] {
        let (_dir, _guard) = install_fake_script(&format!("#!/bin/sh\n{script}\n")).await;
        assert_left_alone(&archive, timeout, error).await;
    }
    let _guard = missing_borg();
    assert_left_alone(&archive, long, "failed to execute borg").await;
}

/// Asserts that filling in `archive` changes nothing and logs `error`.
async fn assert_left_alone(archive: &Value, timeout: Duration, error: &str) {
    let (filled, logs) = formatted_logs_while(fill_in(archive, timeout)).await;
    assert_eq!(filled, json!([archive]));
    assert!(logs.contains(error), "{error}: {logs}");
}
