// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::Uri,
    response::Response,
};
use futures_util::StreamExt as _;
use shared::types::IndexStatus;
use sqlx::PgPool;

use super::*;
use crate::{
    AppState,
    api::{
        archive_databases::list_archive_databases,
        archive_growth::{get_archive_growth, recompute_archive_growth},
        archives::{
            ContentEntry, ContentsQuery, ExtractQuery, archive_info, extract_file, list_contents,
        },
        auth::AuthUser,
        diff::{DiffQuery, diff_archives},
        export::{ExportQuery, export_archive},
        file_diff::{FileDiffQuery, LiveFileDiffQuery, diff_file, diff_file_live},
        restore::{DownloadFilesRequest, download_files},
        search::{CrossSearchQuery, SearchQuery, cross_archive_search, search_archive},
    },
    archive_index::{self, tree::tests::store_index},
    db,
    test_support::{
        TEST_CLIENT_IP, audit_events, build_test_state, insert_extractor, install_fake_borg,
    },
};

/// How many more reads `user_id` may start on `repo_id` right now.
fn free(reads: &ArchiveReads, user_id: i64, repo_id: i64) -> usize {
    fill(reads, user_id, repo_id).len()
}

/// Takes every read `user_id` may still start on `repo_id`.
fn fill(reads: &ArchiveReads, user_id: i64, repo_id: i64) -> Vec<RepoHold> {
    std::iter::from_fn(|| reads.admit(user_id, repo_id).ok()).collect()
}

fn refusal(reads: &ArchiveReads, user_id: i64, repo_id: i64) -> String {
    match reads.admit(user_id, repo_id) {
        Err(ApiError::TooManyRequests(message)) => message,
        Err(other) => panic!("refused for another reason: {other:?}"),
        Ok(_) => panic!("admitted over the limit"),
    }
}

#[test]
fn a_user_is_refused_past_their_limit_whatever_the_repository() {
    let reads = ArchiveReads::default();
    let mut held: Vec<RepoHold> = (1..=8)
        .map(|repo_id| reads.admit(1, repo_id).unwrap())
        .collect();

    assert!(refusal(&reads, 1, 9).starts_with("you already have 8 "));
    assert!(reads.admit(2, 9).is_ok(), "another user is not affected");

    held.pop();
    assert!(reads.admit(1, 9).is_ok(), "a finished read makes room");
}

#[test]
fn a_repository_is_refused_past_its_limit_whoever_asks() {
    let reads = ArchiveReads::default();
    let held = [fill(&reads, 1, 7), fill(&reads, 2, 7)];

    assert!(refusal(&reads, 3, 7).starts_with("16 archive listings"));
    assert_eq!(
        free(&reads, 3, 8),
        MAX_READS_PER_USER,
        "a read the repository refused does not count against the user"
    );

    drop(held);
    assert_eq!(free(&reads, 3, 7), MAX_READS_PER_USER);
}

/// A repository with one archive `nightly`, reported by a backup, and a user
/// who may view and download it.
struct Fixture {
    state: AppState,
    user: AuthUser,
    repo_id: i64,
}

async fn fixture(pool: PgPool) -> Fixture {
    let state = build_test_state(pool, b"archive-reads-test-key");
    let (user, repo_id) = insert_extractor(&state, "archive-reader").await;
    let agent = db::insert_agent(&state.pool, "reads-host", None, "hash", None, None)
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
         archive_name) VALUES ($1, $2, now() - make_interval(hours => $3), now() - \
         make_interval(hours => $3), 'success', $4)",
        agent.id,
        repo_id,
        1,
        "nightly",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    Fixture {
        state,
        user,
        repo_id,
    }
}

impl Fixture {
    fn state(&self) -> State<AppState> {
        State(self.state.clone())
    }

    fn archive(&self, name: &str) -> Path<(i64, String)> {
        Path((self.repo_id, name.to_owned()))
    }

    fn free(&self) -> usize {
        free(&self.state.archive_reads, self.user.user_id, self.repo_id)
    }

    async fn contents(&self, archive: &str, query: &str) -> Result<Vec<String>, ApiError> {
        list_contents(
            self.state(),
            self.user.clone(),
            self.archive(archive),
            parse(query),
        )
        .await
        .map(|Json(contents)| contents.entries.into_iter().map(|e| e.path).collect())
    }

    /// One page of `nightly`'s folder `srv`, and whether the folder holds more.
    async fn page(&self, query: &str) -> (Vec<String>, bool) {
        let Json(contents) = list_contents(
            self.state(),
            self.user.clone(),
            self.archive("nightly"),
            parse(&format!("path=srv{query}")),
        )
        .await
        .unwrap();
        let paths = contents.entries.into_iter().map(|e| e.path).collect();
        (paths, contents.truncated)
    }

    /// Marks the index of `nightly` as failed, so its listing asks borg.
    async fn fail_index(&self) {
        let archive_id = archive_index::ensure_index_job(&self.state.pool, self.repo_id, "nightly")
            .await
            .unwrap();
        archive_index::supervise_index_job(&self.state.pool, archive_id, "nightly", async {
            Err(ApiError::Internal("borg went away".to_owned()))
        })
        .await;
    }

    async fn extract(&self) -> Response {
        extract_file(
            self.state(),
            self.user.clone(),
            TEST_CLIENT_IP,
            self.archive("nightly"),
            parse::<ExtractQuery>("path=etc/hosts"),
        )
        .await
        .unwrap()
    }

    async fn archive_rows(&self, name: &str) -> Option<i64> {
        archive_index::archive_id(&self.state.pool, self.repo_id, name)
            .await
            .unwrap()
    }
}

/// `query` read the way the router reads it.
fn parse<T: serde::de::DeserializeOwned>(query: &str) -> Query<T> {
    let uri: Uri = format!("/?{query}").parse().unwrap();
    Query::try_from_uri(&uri).unwrap()
}

fn is_refused<T: serde::de::DeserializeOwned>(query: &str) -> bool {
    let uri: Uri = format!("/?{query}").parse().unwrap();
    Query::<T>::try_from_uri(&uri).is_err()
}

fn assert_too_many<T>(what: &str, result: Result<T, ApiError>) {
    let error = result.err();
    assert!(
        matches!(error, Some(ApiError::TooManyRequests(_))),
        "{what}: {error:?}"
    );
}

/// Every request that would start a borg to read an archive is refused while
/// the user has as many of them running as they may, before borg starts and
/// before anything is recorded as downloaded.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn every_archive_read_is_refused_over_the_limit(pool: PgPool) {
    let fx = fixture(pool.clone()).await;
    fx.fail_index().await;
    let held = fill(&fx.state.archive_reads, fx.user.user_id, fx.repo_id);
    assert_eq!(held.len(), MAX_READS_PER_USER);
    let user = || fx.user.clone();
    let nightly = || fx.archive("nightly");

    assert_too_many("info", archive_info(fx.state(), user(), nightly()).await);
    assert_too_many("contents", fx.contents("nightly", "").await);
    assert_too_many(
        "databases",
        list_archive_databases(fx.state(), user(), nightly()).await,
    );
    let query = parse::<SearchQuery>("pattern=*.conf");
    assert_too_many(
        "search",
        search_archive(fx.state(), user(), nightly(), query).await,
    );
    let query = parse::<CrossSearchQuery>("pattern=*.conf");
    assert_too_many(
        "search across archives",
        cross_archive_search(fx.state(), user(), Path(fx.repo_id), query).await,
    );
    let query = parse::<DiffQuery>("archive1=nightly&archive2=weekly");
    assert_too_many(
        "diff",
        diff_archives(fx.state(), user(), Path(fx.repo_id), query).await,
    );
    let query = parse::<ExtractQuery>("path=etc/hosts");
    assert_too_many(
        "extract",
        extract_file(fx.state(), user(), TEST_CLIENT_IP, nightly(), query).await,
    );
    let query = parse::<ExportQuery>("");
    assert_too_many(
        "export",
        export_archive(fx.state(), user(), TEST_CLIENT_IP, nightly(), query).await,
    );
    let paths = Json(DownloadFilesRequest {
        paths: vec!["etc".to_owned()],
    });
    assert_too_many(
        "download",
        download_files(fx.state(), user(), TEST_CLIENT_IP, nightly(), paths).await,
    );
    let query = parse::<FileDiffQuery>("path=etc/hosts&against=weekly");
    assert_too_many(
        "file diff",
        diff_file(fx.state(), user(), TEST_CLIENT_IP, nightly(), query).await,
    );
    let query = parse::<LiveFileDiffQuery>("path=etc/hosts");
    assert_too_many(
        "live file diff",
        diff_file_live(fx.state(), user(), TEST_CLIENT_IP, nightly(), query).await,
    );

    assert_eq!(audit_events(&pool).await, Vec::new());
}

/// Reading an archive's details gives its place back when it is done.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn archive_details_count_only_while_borg_runs(pool: PgPool) {
    let fx = fixture(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg(
        r#"#!/bin/sh
echo '{"archives":[{"stats":{"nfiles":3}}]}'
"#,
    )
    .await;

    let nightly = fx.archive("nightly");
    let Json(info) = archive_info(fx.state(), fx.user.clone(), nightly)
        .await
        .unwrap();

    assert_eq!(info.nfiles, 3);
    assert_eq!(fx.free(), MAX_READS_PER_USER);
}

/// Comparing a file reads two archives at once, so it needs room for both.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_file_diff_needs_room_for_both_versions(pool: PgPool) {
    let fx = fixture(pool).await;
    let mut held = fill(&fx.state.archive_reads, fx.user.user_id, fx.repo_id);
    held.pop();

    let query = parse::<FileDiffQuery>("path=etc/hosts&against=weekly");
    let nightly = fx.archive("nightly");
    let result = diff_file(fx.state(), fx.user.clone(), TEST_CLIENT_IP, nightly, query).await;

    assert_too_many("file diff", result);
    assert_eq!(fx.free(), 1, "the refused comparison keeps no room");
}

/// Writes for as long as someone reads.
const ENDLESS: &str = "#!/bin/sh\nexec cat /dev/zero\n";

/// Reads the start of `response`, checks that the download still counts as
/// one running read, then hangs up and waits until it no longer does.
async fn assert_counted_while_streaming(fx: &Fixture, response: Response<Body>) {
    let mut body = response.into_body().into_data_stream();
    assert!(!body.next().await.unwrap().unwrap().is_empty());
    assert_eq!(fx.free(), MAX_READS_PER_USER - 1);

    drop(body);
    tokio::time::timeout(Duration::from_secs(30), async {
        while fx.free() != MAX_READS_PER_USER {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read stops counting once borg is gone");
}

/// A download counts until borg is gone, not only until its response starts.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_download_counts_for_as_long_as_it_streams(pool: PgPool) {
    let fx = fixture(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg(ENDLESS).await;

    let response = fx.extract().await;
    assert_counted_while_streaming(&fx, response).await;

    let query = parse::<ExportQuery>("");
    let nightly = fx.archive("nightly");
    let response = export_archive(fx.state(), fx.user.clone(), TEST_CLIENT_IP, nightly, query)
        .await
        .unwrap();
    assert_counted_while_streaming(&fx, response).await;

    let nightly = fx.archive("nightly");
    let paths = Json(DownloadFilesRequest {
        paths: vec!["etc".to_owned()],
    });
    let response = download_files(fx.state(), fx.user.clone(), TEST_CLIENT_IP, nightly, paths)
        .await
        .unwrap();
    assert_counted_while_streaming(&fx, response).await;
}

/// A borg that ignores the request to stop still counts after the client is
/// gone, so hanging up and asking again cannot pile up borgs.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_read_counts_until_borg_has_exited(pool: PgPool) {
    let fx = fixture(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (borg_dir, _guard) = install_fake_borg(
        "#!/bin/sh\ntrap '' TERM PIPE\nhead -c 200000 /dev/zero 2>/dev/null\nwhile [ ! -e \
         \"$0.stop\" ]; do sleep 0.05; done\n",
    )
    .await;

    drop(fx.extract().await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.free(), MAX_READS_PER_USER - 1);

    tokio::fs::write(borg_dir.path().join("borg.stop"), "")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while fx.free() != MAX_READS_PER_USER {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read stops counting once borg is gone");
}

/// A made-up archive name gets neither a row, an index job nor a borg.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unknown_archive_is_not_indexed(pool: PgPool) {
    let fx = fixture(pool).await;
    let user = || fx.user.clone();

    let browsed = fx.contents("made-up", "").await.err();
    let growth = get_archive_growth(fx.state(), user(), fx.archive("made-up")).await;
    let again = recompute_archive_growth(fx.state(), user(), fx.archive("made-up")).await;

    for error in [browsed, growth.err(), again.err()] {
        assert!(
            matches!(&error, Some(ApiError::NotFound(m)) if m == "archive made-up not found"),
            "{error:?}"
        );
    }
    assert_eq!(fx.archive_rows("made-up").await, None);
    assert!(!fx.state.background_task_tracker.any_active());
}

/// An archive a backup reported is indexed on the first browse, although it
/// has no row of its own yet.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_reported_archive_is_indexed_when_browsed(pool: PgPool) {
    let fx = fixture(pool).await;
    assert_eq!(fx.archive_rows("nightly").await, None);
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) =
        install_fake_borg("#!/bin/sh\nprintf '{\"type\":\"-\",\"path\":\"etc/hosts\"}\\n'\n").await;

    assert_eq!(fx.contents("nightly", "").await.unwrap(), [""; 0]);
    assert!(
        fx.state
            .background_task_tracker
            .wait_until_idle(Duration::from_secs(10))
            .await
    );

    let status = archive_index::get_index_status(&fx.state.pool, fx.repo_id, "nightly").await;
    assert_eq!(status.unwrap(), Some(IndexStatus::Done));
    assert_eq!(
        fx.contents("nightly", "path=etc").await.unwrap(),
        ["etc/hosts"]
    );
}

/// Listing straight from borg stops borg at the entries asked for, however
/// much more the archive holds.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_listing_from_borg_stops_at_its_limit(pool: PgPool) {
    let fx = fixture(pool).await;
    fx.fail_index().await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg(
        "#!/bin/sh\ni=0\nwhile :; do\n  i=$((i + 1))\n  printf 'not \
         json\\n{\"type\":\"-\",\"path\":\"etc/d%s/a\"}\\n{\"type\":\"-\",\"path\":\"etc/d%s/b\"}\\
         \
         \n' $i $i\ndone\n",
    )
    .await;

    let listed = tokio::time::timeout(
        Duration::from_secs(30),
        fx.contents("nightly", "path=etc/&limit=3"),
    )
    .await
    .expect("an endless listing is cut short")
    .unwrap();

    assert_eq!(listed, ["etc/d1", "etc/d2", "etc/d3"]);
}

/// The paths of the files `names` numbers in the folder `srv`.
fn numbered(names: std::ops::Range<u32>) -> Vec<String> {
    names.map(|n| format!("srv/f{n:04}")).collect()
}

/// A folder with more entries than one answer holds is read in pages, which
/// between them give every entry once.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_large_indexed_folder_is_read_in_pages(pool: PgPool) {
    let fx = fixture(pool).await;
    // More than one chunk of the index, so a page also crosses into the next.
    let stored = numbered(0..2300)
        .into_iter()
        .map(|path| ContentEntry {
            entry_type: "-".to_owned(),
            path,
            size: 1,
            mtime: String::new(),
            mode: String::new(),
            link: None,
        })
        .collect();
    let archive_id = archive_index::get_or_create_archive_id(&fx.state.pool, fx.repo_id, "nightly")
        .await
        .unwrap();
    store_index(&fx.state.pool, fx.repo_id, archive_id, stored).await;
    archive_index::ensure_index_job(&fx.state.pool, fx.repo_id, "nightly")
        .await
        .unwrap();
    sqlx::query!(
        "UPDATE archive_index_jobs SET status = 'done' WHERE archive_id = $1",
        archive_id
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();

    assert_eq!(fx.page("").await, (numbered(0..1000), true));
    assert_eq!(fx.page("&offset=1000").await, (numbered(1000..2000), true));
    assert_eq!(fx.page("&offset=2000").await, (numbered(2000..2300), false));
    assert_eq!(fx.page("&limit=2300").await, (numbered(0..2300), false));
    assert_eq!(fx.page("&limit=2299").await, (numbered(0..2299), true));
    assert_eq!(fx.page("&offset=2300").await, (Vec::new(), false));
}

/// The same pages come from borg when the archive has no usable index.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_large_folder_listed_by_borg_is_read_in_pages(pool: PgPool) {
    let fx = fixture(pool).await;
    fx.fail_index().await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_borg_dir, _guard) = install_fake_borg(
        "#!/bin/sh\nprintf '{\"type\":\"d\",\"path\":\"srv\"}\\n'\nfor i in 0 1 2 3 4; do\n  \
         printf '{\"type\":\"-\",\"path\":\"srv/f000%s\"}\\n' $i\ndone\n",
    )
    .await;

    assert_eq!(fx.page("&limit=2").await, (numbered(0..2), true));
    assert_eq!(fx.page("&limit=2&offset=2").await, (numbered(2..4), true));
    assert_eq!(fx.page("&limit=2&offset=4").await, (numbered(4..5), false));
}

#[test]
fn a_listing_offset_out_of_range_is_refused() {
    assert!(!is_refused::<ContentsQuery>("offset=10000000"));
    assert!(is_refused::<ContentsQuery>("offset=10000001"));
    assert!(is_refused::<ContentsQuery>("offset=-1"));
}

#[test]
fn a_limit_out_of_range_is_refused() {
    assert!(!is_refused::<ContentsQuery>("limit=10000"));
    assert!(is_refused::<ContentsQuery>("limit=10001"));
    assert!(is_refused::<ContentsQuery>("limit=0"));
    let archives = "archive1=a&archive2=b";
    assert!(!is_refused::<DiffQuery>(&format!(
        "{archives}&limit=1000&offset=10000"
    )));
    assert!(is_refused::<DiffQuery>(&format!("{archives}&limit=1001")));
    assert!(is_refused::<DiffQuery>(&format!("{archives}&offset=10001")));
    assert!(is_refused::<DiffQuery>(&format!("{archives}&offset=-1")));
}
