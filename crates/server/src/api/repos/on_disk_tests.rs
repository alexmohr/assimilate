// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Deleting and renaming a repository's directory on its host.

use super::*;
use crate::{
    borg::acquire_test_binary_gate,
    ssh::append_only_tests::{Fixture, HostOptions, StuckCommands, Unreported},
    test_support::{TEST_CLIENT_IP, build_test_state, insert_auth_user, install_fake_borg},
};

struct Stored {
    state: AppState,
    host: Fixture,
    repo_id: i64,
    admin: AuthUser,
}

impl Stored {
    /// A repository stored with the path `repo_path`, on a host that has the
    /// `files`.
    async fn new(pool: PgPool, repo_path: &str, files: &[(&str, &str)]) -> Self {
        let state = build_test_state(pool, b"repository-on-disk-key-material");
        let host = Fixture::start(HostOptions::default()).await;
        host.put("/srv/other", Vec::new(), 1);
        for (path, text) in files {
            host.put(path, text.as_bytes().to_vec(), 1);
        }
        let passphrase = encrypt_passphrase("secret", &state.encryption_key).unwrap();
        let repo = db::insert_repo(
            &state.pool,
            &InsertRepoParams {
                name: "on-disk",
                repo_path,
                ssh_user: "on-disk",
                ssh_host: "127.0.0.1",
                ssh_port: i32::from(host.port),
                passphrase_encrypted: &passphrase,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let admin = insert_auth_user(&state.pool, "on-disk-admin").await;
        Self {
            state,
            host,
            repo_id: repo.id,
            admin,
        }
    }

    async fn destroy(&self) -> Result<StatusCode, ApiError> {
        self.host
            .scoped(Box::pin(destroy_repo(
                State(self.state.clone()),
                RequireAdmin(self.admin.clone()),
                TEST_CLIENT_IP,
                Path(self.repo_id),
            )))
            .await
    }

    async fn migrate(&self) -> Result<Json<MigrateEncryptionResponse>, ApiError> {
        self.host
            .scoped(Box::pin(migrate_encryption(
                State(self.state.clone()),
                RequireAdmin(self.admin.clone()),
                TEST_CLIENT_IP,
                Path(self.repo_id),
                ApiJson(MigrateEncryptionRequest {
                    target_encryption: BorgEncryption::RepokeyBlake2,
                }),
            )))
            .await
    }

    /// Whether the repository still is on record here.
    async fn is_stored(&self) -> bool {
        db::get_repo_by_id(&self.state.pool, self.repo_id)
            .await
            .is_ok()
    }

    async fn assert_nothing_destroyed(&self, reason: &str) {
        let error = self.destroy().await.unwrap_err();
        assert!(matches!(&error, ApiError::Conflict(_)), "{error:?}");
        let message = error.to_string();
        assert!(message.contains(reason), "{message}");
        assert!(message.contains("Nothing was deleted."), "{message}");
        assert!(message.contains("\"Remove repository\""), "{message}");
        assert_eq!(self.host.commands(), Vec::<String>::new());
        assert!(self.is_stored().await);
    }
}

const CONFIG: &str = "[repository]\nversion = 1\n";

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn destroying_deletes_the_directory_borg_opens(pool: PgPool) {
    // Stored without the leading slash, which borg adds.
    let files = [
        ("/backups/web/config", CONFIG),
        ("/backups/web/data/0/1", "x"),
    ];
    let stored = Stored::new(pool, "backups/web", &files).await;

    assert_eq!(stored.destroy().await.unwrap(), StatusCode::NO_CONTENT);

    assert_eq!(stored.host.commands(), ["rm -rf '/backups/web'"]);
    assert!(!stored.is_stored().await);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn destroying_deletes_a_directory_in_the_logins_home(pool: PgPool) {
    let files = [("./it's web/config", CONFIG), ("./it's web/data/0/1", "x")];
    let stored = Stored::new(pool, "/~/it's web/", &files).await;

    assert_eq!(stored.destroy().await.unwrap(), StatusCode::NO_CONTENT);

    assert_eq!(stored.host.commands(), ["rm -rf './it'\\''s web'"]);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_repository_that_is_gone_is_not_reported_as_destroyed(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &[]).await;
    stored
        .assert_nothing_destroyed("There is no repository at /backups/web on 127.0.0.1 any more")
        .await;
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_directory_that_is_no_repository_is_not_destroyed(pool: PgPool) {
    let stored = Stored::new(pool, "/home/web", &[("/home/web/notes.txt", "keep")]).await;
    stored
        .assert_nothing_destroyed("/home/web on 127.0.0.1 is not a borg repository")
        .await;
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_link_to_a_repository_is_not_destroyed(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &[]).await;
    stored
        .host
        .fault(|f| f.symlink = Some("/backups/web".to_owned()));
    stored.assert_nothing_destroyed("is a symbolic link").await;
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_path_with_parent_directories_is_not_destroyed(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/../home", &[]).await;
    stored
        .assert_nothing_destroyed("its path contains '..'")
        .await;
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_repository_the_host_does_not_show_is_not_destroyed(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &[]).await;
    stored
        .host
        .fault(|f| f.deny_listing = Some("/backups/web".to_owned()));

    let error = stored.destroy().await.unwrap_err();

    assert!(
        matches!(&error, ApiError::AdminActionFailed(m) if m.starts_with(DESTROY_FAILED)),
        "{error:?}"
    );
    assert!(stored.is_stored().await);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_repository_the_host_fails_to_delete_stays_on_record(pool: PgPool) {
    let files = [
        ("/backups/web/config", CONFIG),
        ("/backups/web/data/0/1", "x"),
    ];
    let stored = Stored::new(pool, "/backups/web", &files).await;
    stored.host.fault(|f| f.exit_status = 1);

    let error = stored.destroy().await.unwrap_err();

    assert!(
        matches!(&error, ApiError::AdminActionFailed(m) if m.starts_with(DESTROY_FAILED)),
        "{error:?}"
    );
    assert_eq!(stored.host.commands(), ["rm -rf '/backups/web'"]);
    assert!(stored.is_stored().await);
}

const FILES: [(&str, &str); 2] = [
    ("/backups/web/config", CONFIG),
    ("/backups/web/data/0/1", "x"),
];

const IDLE_WITHIN: Duration = Duration::from_secs(30);

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_deletion_that_takes_long_goes_on_after_the_answer(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &FILES).await;
    stored
        .host
        .fault(|f| f.stuck_commands = Some(StuckCommands::Hang));

    let answer = stored
        .host
        .scoped(Box::pin(destroy_answering_within(
            // Long enough for the connection to have been checked meanwhile.
            Duration::from_secs(1),
            stored.state.clone(),
            &stored.admin,
            TEST_CLIENT_IP,
            stored.repo_id,
        )))
        .await;

    assert_eq!(answer.unwrap(), StatusCode::ACCEPTED);
    assert!(stored.is_stored().await);
    let again = stored.destroy().await.unwrap_err();
    assert!(
        matches!(&again, ApiError::Conflict(m) if m.contains("busy")),
        "{again:?}"
    );

    stored.host.finish_commands().await;
    let tracker = &stored.state.background_task_tracker;
    assert!(tracker.wait_until_idle(IDLE_WITHIN).await);
    assert_eq!(stored.host.commands(), ["rm -rf '/backups/web'"]);
    assert!(!stored.is_stored().await);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_deletion_whose_end_the_host_does_not_report_keeps_the_record(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &FILES).await;
    stored.host.fault(|f| f.exit_unreported = Some(Unreported));

    let error = stored.destroy().await.unwrap_err().to_string();

    assert!(error.contains("the connection ended before"), "{error}");
    assert!(stored.is_stored().await);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_host_that_stops_answering_ends_the_wait_for_the_deletion(pool: PgPool) {
    let stored = Stored::new(pool, "/backups/web", &FILES).await;
    stored
        .host
        .fault(|f| f.stuck_commands = Some(StuckCommands::FreezeHost));

    let error = stored.destroy().await.unwrap_err().to_string();

    assert!(error.contains("the host stopped answering"), "{error}");
    assert!(stored.is_stored().await);
}

/// Today's name for what a migration puts aside.
fn today(path: &str, what: &str) -> String {
    format!("{path}.{what}-{}", Timestamp::now().strftime("%Y-%m-%d"))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_second_migration_on_a_day_gets_a_directory_of_its_own(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let (_dir, _guard) = install_fake_borg("#!/bin/sh\nexit 0\n").await;
    let stored = Stored::new(pool, "backups/web/", &[]).await;
    let taken = today("/backups/web", "migrated");
    stored.host.put(&taken, Vec::new(), 1);

    let Json(migrated) = stored.migrate().await.unwrap();

    let expected = format!("{taken}-2");
    assert_eq!(migrated.migrated_path.as_deref(), Some(expected.as_str()));
    assert_eq!(
        stored.host.commands(),
        [format!("mv '/backups/web' '{expected}'")]
    );
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_rollback_does_not_move_the_repository_into_what_borg_init_left(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let (_dir, _guard) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let left = [("/backups/web/config", CONFIG)];
    let stored = Stored::new(pool, "/backups/web", &left).await;

    let error = stored.migrate().await.unwrap_err().to_string();

    assert!(error.contains("(rolled back)"), "{error}");
    let migrated = today("/backups/web", "migrated");
    let failed = today("/backups/web", "failed");
    assert_eq!(
        stored.host.commands(),
        [
            format!("mv '/backups/web' '{migrated}'"),
            format!("mv '/backups/web' '{failed}'"),
            format!("mv '{migrated}' '/backups/web'"),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_rollback_puts_the_repository_back_where_nothing_is_left(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let (_dir, _guard) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let stored = Stored::new(pool, "/backups/web", &[]).await;

    let error = stored.migrate().await.unwrap_err().to_string();

    assert!(error.contains("(rolled back)"), "{error}");
    let migrated = today("/backups/web", "migrated");
    assert_eq!(
        stored.host.commands(),
        [
            format!("mv '/backups/web' '{migrated}'"),
            format!("mv '{migrated}' '/backups/web'"),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_rollback_says_where_the_repository_is(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let (_dir, _guard) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let stored = Stored::new(pool, "/backups/web", &[]).await;
    stored
        .host
        .fault(|f| f.deny_stat = Some("/backups/web".to_owned()));

    let error = stored.migrate().await.unwrap_err().to_string();

    let migrated = today("/backups/web", "migrated");
    assert!(
        error.contains(&format!(
            "not rolled back, the repository is still at {migrated}"
        )),
        "{error}"
    );
    assert_eq!(stored.host.commands().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_migration_that_cannot_rename_the_repository_changes_nothing(pool: PgPool) {
    let stored = Stored::new(pool.clone(), "/backups/web", &[]).await;
    let repo = db::get_repo_by_id(&pool, stored.repo_id).await.unwrap();
    // Nothing listens on this port.
    db::repo_hosts::update_repo_host_address(&pool, repo.repo_host_id, "127.0.0.1", 1)
        .await
        .unwrap();

    let error = stored.migrate().await.unwrap_err().to_string();

    assert!(error.contains("failed to rename old repository"), "{error}");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_repository_in_another_users_home_is_not_migrated(pool: PgPool) {
    let stored = Stored::new(pool, "~web/repo", &[]).await;

    let error = stored.migrate().await.unwrap_err();

    assert!(matches!(&error, ApiError::BadRequest(_)), "{error:?}");
    assert_eq!(stored.host.commands(), Vec::<String>::new());
}
