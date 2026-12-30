// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's work on a borg 2 repository, with the real borg 2 that
//! `ASSIMILATE_TEST_BORG2` names.

use std::io::Read as _;

use shared::responses::ArchiveInfoResponse;

use super::*;
use crate::ssh::append_only_tests::{Fixture, HostOptions};

async fn start(pool: sqlx::PgPool) -> Server {
    Box::pin(Server::start_with(pool, CommandLine::V2)).await
}

/// What the handlers return, for the repository of the test.
impl Server {
    async fn info(&self, name: &str) -> Result<Json<ArchiveInfoResponse>, ApiError> {
        let archive = self.archive(name);
        archives::archive_info(self.state(), self.user.clone(), archive).await
    }

    /// The paths and sizes right under `path`.
    async fn contents(&self, name: &str, path: &str) -> Vec<(String, i64)> {
        let path = query(json!({ "path": path }));
        let archive = self.archive(name);
        let listed = archives::list_contents(self.state(), self.user.clone(), archive, path).await;
        let entries = listed.unwrap().0.entries.into_iter();
        entries.map(|entry| (entry.path, entry.size)).collect()
    }

    async fn search(&self, name: &str, pattern: &str) -> Vec<String> {
        let pattern = query(json!({ "pattern": pattern }));
        let archive = self.archive(name);
        let found = search::search_archive(self.state(), self.user.clone(), archive, pattern).await;
        let items = found.unwrap().0.items.into_iter();
        items.map(|item| item.path).collect()
    }

    /// The names in the repository itself.
    async fn in_repository(&self) -> Vec<String> {
        let names = ["repo-list", "--format", "{name}{NL}"];
        let output = self.host_borg(&names).output().await.unwrap();
        let names = String::from_utf8(output.stdout).unwrap();
        names.lines().map(str::to_owned).collect()
    }
}

const FILE: &str = "etc/app.conf";

#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn a_synced_repository_can_be_read(pool: sqlx::PgPool) {
    let server = start(pool).await;
    server.back_up(OLDEST, "one\n").await;
    server.back_up(NEWEST, "one\ntwo\n").await;
    server.sync().await;
    assert_eq!(server.listed().await, [NEWEST, OLDEST]);

    let info = server.info(NEWEST).await.unwrap().0;
    // Borg 2 counts the metadata too.
    assert_eq!(info.nfiles, 1, "{info:?}");
    assert!(info.original_size > 8, "{info:?}");
    assert_eq!(server.contents(NEWEST, "etc").await, [(FILE.to_owned(), 8)]);
    assert_eq!(server.search(NEWEST, "**/*.conf").await, [FILE]);

    let (state, user, ip) = (server.state(), server.user.clone(), TEST_CLIENT_IP);
    let file = query(json!({ "path": FILE }));
    let extracted = archives::extract_file(state, user, ip, server.archive(NEWEST), file).await;
    assert_eq!(body(extracted.unwrap()).await, b"one\ntwo\n");

    let (state, user, everything) = (server.state(), server.user.clone(), query(json!({})));
    let exported = export::export_archive(state, user, ip, server.archive(NEWEST), everything);
    let exported = body(exported.await.unwrap()).await;
    let mut tar = String::new();
    lz4_flex::frame::FrameDecoder::new(exported.as_slice())
        .read_to_string(&mut tar)
        .unwrap();
    assert!(tar.contains(FILE) && tar.contains("one\ntwo\n"), "{tar}");

    let (state, user) = (server.state(), server.user.clone());
    let compared = query(json!({ "archive1": OLDEST, "archive2": NEWEST }));
    let changes = diff::diff_archives(state, user, Path(server.repo_id), compared).await;
    assert_eq!(changes.unwrap().0.modified, [FILE]);

    server.host.shutdown().await;
}

/// Borg 2 reads a name such as `sh:web-*` as a search. It must not delete the
/// archives that finds.
#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_is_deleted_by_its_literal_name(pool: sqlx::PgPool) {
    let server = start(pool).await;
    for name in [OLDEST, NEWEST] {
        server.back_up(name, name).await;
    }
    server.sync().await;

    for (name, left) in [("sh:web-*", vec![OLDEST, NEWEST]), (OLDEST, vec![NEWEST])] {
        let (status, _) = archives::delete_archive(
            server.state(),
            server.user.clone(),
            TEST_CLIENT_IP,
            server.archive(name),
            query(json!({})),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        server.idle().await;
        assert_eq!(server.in_repository().await, left, "after deleting {name}");
    }

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn an_incomplete_archive_is_set_aside(pool: sqlx::PgPool) {
    let server = start(pool).await;
    server.back_up(OLDEST, "one\n").await;
    server.sync().await;
    let agents = db::list_agents(&server.state.pool, true).await.unwrap();
    // `--timestamp` does not change when borg 2 says the archive was started.
    let Json(info) = server.info(OLDEST).await.unwrap();
    let started_at = info.start.parse().unwrap();
    let (pool, repo_id) = (&server.state.pool, server.repo_id);
    let agent_id = agents.first().unwrap().id;
    db::incomplete_archives::mark_run_incomplete(pool, agent_id, repo_id, None, started_at)
        .await
        .unwrap();

    let renamed = incomplete::set_aside_unmarked(&server.state, repo_id).await;
    assert_eq!(renamed, [shared::archive_names::set_aside_name(OLDEST)]);
    assert_eq!(server.in_repository().await, renamed);
    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn a_changed_passphrase_brings_a_key_that_can_be_imported(pool: sqlx::PgPool) {
    let server = start(pool).await;
    let old_key = server.export_key().await;
    server.change_passphrase("correct horse").await;
    let refused = server.set_passphrase(PASSPHRASE).await.unwrap_err();
    assert!(refused.to_string().contains("passphrase"), "{refused}");

    let key = server.export_key().await;
    assert!(key.starts_with("BORG_KEY ") && key != old_key, "{key}");
    let imported = server.import_key(&key).await;
    assert_eq!(imported.status(), StatusCode::NO_CONTENT);

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn a_missing_archive_is_recognised_and_a_lock_is_broken(pool: sqlx::PgPool) {
    let server = start(pool).await;
    server.back_up(OLDEST, "one\n").await;

    let missing = server.info(NEWEST).await;
    assert!(matches!(missing, Err(ApiError::NotFound(_))), "{missing:?}");

    let locks = server.dir.path().join("repo/locks");
    let left_behind = locks.join("left-behind");
    tokio::fs::write(&left_behind, "").await.unwrap();
    let (state, admin, repo) = (server.state(), server.admin(), Path(server.repo_id));
    let broken = repos::break_lock(state, admin, TEST_CLIENT_IP, repo).await;
    assert!(broken.is_ok(), "{broken:?}");
    assert!(!tokio::fs::try_exists(&left_behind).await.unwrap());

    server.host.shutdown().await;
}

/// The version of a repository that is added is told by its directory, and
/// both borgs keep to their own.
#[ignore = "requires DATABASE_URL, ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
#[sqlx::test(migrations = "./migrations")]
async fn an_existing_repository_is_added_as_what_it_is(pool: sqlx::PgPool) {
    let server = start(pool).await;
    server.back_up(OLDEST, "one\n").await;
    let host = Fixture::start(HostOptions::default()).await;
    let path = server.repo_path();
    for dir in ["archives", "config", "keys", "packs"] {
        host.put(&format!("{path}/{dir}/x"), Vec::new(), 1);
    }

    let request = request(json!({
        "name": "added",
        "repo_path": path,
        "ssh_user": "borg",
        "ssh_host": "127.0.0.1",
        "ssh_port": host.port,
        "passphrase": PASSPHRASE,
    }));
    // The server has not seen the repository yet.
    tokio::fs::remove_dir_all(server.dir.path().join("base"))
        .await
        .unwrap();
    // The host of the first repository listens on another port.
    db::delete_repo(&server.state.pool, server.repo_id)
        .await
        .unwrap();
    sqlx::query!("DELETE FROM repo_hosts")
        .execute(&server.state.pool)
        .await
        .unwrap();
    let (status, Json(added)) = host
        .scoped(Box::pin(repos::create_repo(
            server.state(),
            server.admin(),
            TEST_CLIENT_IP,
            request,
        )))
        .await
        .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(added.borg_version, CommandLine::V2);
    assert_eq!(added.encryption, BorgEncryption::Aes256Ocb);
    server.idle().await;
    let Json(listed) = archives::list_archives(server.state(), server.user.clone(), Path(added.id))
        .await
        .unwrap();
    let names: Vec<_> = listed.iter().map(|archive| archive.name.as_str()).collect();
    assert_eq!(names, [OLDEST]);

    server.host.shutdown().await;
}
