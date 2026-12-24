// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Each repository action an admin takes from the server is recorded in the
//! audit log on its repository, with the address the request came from.

use sqlx::PgPool;

use super::*;
use crate::{
    api::audit_trail::AuditTarget,
    test_support::{TEST_CLIENT_IP, assert_audited, build_test_state, insert_test_repo},
};

fn admin() -> RequireAdmin {
    RequireAdmin(AuthUser {
        user_id: 1,
        username: "admin".to_owned(),
        session_id: None,
        token: None,
    })
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn revealing_a_passphrase_is_audited_without_the_passphrase(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"audit-reveal-passphrase");
    let repo_id = insert_test_repo(&state, "audit-reveal").await;

    let Json(revealed) = get_passphrase(State(state), admin(), TEST_CLIENT_IP, Path(repo_id))
        .await
        .unwrap();

    assert_eq!(revealed.passphrase, "secret");
    let entry = assert_audited(
        &pool,
        "reveal_repo_passphrase",
        Some(AuditTarget::Repo(repo_id)),
    )
    .await;
    assert_eq!(entry.event, AuditEvent::RevealRepoPassphrase {});
}

/// A passphrase is not shown unless showing it is on record.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_passphrase_is_not_revealed_when_the_reveal_cannot_be_audited(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"audit-reveal-refused");
    let repo_id = insert_test_repo(&state, "audit-reveal-refused").await;
    sqlx::query!("ALTER TABLE audit_log ADD CONSTRAINT reject_every_entry CHECK (false)")
        .execute(&pool)
        .await
        .unwrap();

    let result = get_passphrase(State(state), admin(), TEST_CLIENT_IP, Path(repo_id)).await;

    assert!(matches!(result, Err(ApiError::Database(_))), "{result:?}");
}

/// A repository is not removed unless removing it is on record.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_is_not_removed_when_the_removal_cannot_be_audited(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"audit-delete-refused");
    let repo_id = insert_test_repo(&state, "audit-delete-refused").await;
    sqlx::query!("ALTER TABLE audit_log ADD CONSTRAINT reject_every_entry CHECK (false)")
        .execute(&pool)
        .await
        .unwrap();

    let result = delete_repo(State(state), admin(), TEST_CLIENT_IP, Path(repo_id)).await;

    assert!(matches!(result, Err(ApiError::Database(_))), "{result:?}");
    assert_eq!(
        db::get_repo_name(&pool, repo_id).await.unwrap(),
        "audit-delete-refused"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_borg_console_command_is_audited_with_the_callers_address(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let state = build_test_state(pool.clone(), b"audit-exec-borg");
    let repo_id = insert_test_repo(&state, "audit-exec").await;
    let (_dir, _guard) = test_helpers::install_fake_script("#!/bin/sh\nexit 0\n").await;

    test_helpers::run_console_list(state, repo_id, TEST_CLIENT_IP).await;

    assert_audited(&pool, "exec_borg", Some(AuditTarget::Repo(repo_id))).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn breaking_a_lock_is_audited(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let state = build_test_state(pool.clone(), b"audit-break-lock");
    let repo_id = insert_test_repo(&state, "audit-break-lock").await;
    let (_dir, _guard) = test_helpers::install_fake_script("#!/bin/sh\nexit 0\n").await;

    let Json(_) = break_lock(State(state), admin(), TEST_CLIENT_IP, Path(repo_id))
        .await
        .unwrap();

    let entry = assert_audited(&pool, "break_lock", Some(AuditTarget::Repo(repo_id))).await;
    assert_eq!(entry.event, AuditEvent::BreakLock {});
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn resetting_the_import_state_is_audited(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"audit-reset-import");
    let repo_id = insert_test_repo(&state, "audit-reset-import").await;

    reset_import(State(state), admin(), TEST_CLIENT_IP, Path(repo_id))
        .await
        .unwrap();

    let entry = assert_audited(&pool, "reset_import", Some(AuditTarget::Repo(repo_id))).await;
    assert_eq!(entry.event, AuditEvent::ResetImport {});
}

/// A migration is recorded with both encryption modes and where the original
/// repository was kept, once the host renamed it and borg made the new one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn migrating_the_encryption_is_audited_with_where_the_old_repository_went(pool: PgPool) {
    use crate::ssh::append_only_tests::{Fixture, HostOptions};

    let _gate = crate::borg::acquire_test_binary_gate().await;
    let state = build_test_state(pool.clone(), b"audit-migrate-encryption");
    let host = Fixture::start(HostOptions::default()).await;
    let passphrase = shared::crypto::encrypt_passphrase("secret", &state.encryption_key).unwrap();
    let repo = db::insert_repo(
        &pool,
        &db::InsertRepoParams {
            name: "audit-migrate",
            repo_path: "/backups/audit-migrate",
            ssh_user: "audit-migrate",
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
    let (_dir, _guard) = test_helpers::install_fake_script("#!/bin/sh\nexit 0\n").await;

    let Json(migrated) = host
        .scoped(migrate_encryption(
            State(state),
            admin(),
            TEST_CLIENT_IP,
            Path(repo.id),
            ApiJson(MigrateEncryptionRequest {
                target_encryption: BorgEncryption::RepokeyBlake2,
            }),
        ))
        .await
        .unwrap();

    assert!(migrated.success, "{migrated:?}");
    let entry = assert_audited(
        &pool,
        "migrate_encryption",
        Some(AuditTarget::Repo(repo.id)),
    )
    .await;
    let commands = host.commands();
    assert!(
        matches!(
            &entry.event,
            AuditEvent::MigrateEncryption {
                from: BorgEncryption::Repokey,
                to: BorgEncryption::RepokeyBlake2,
                migrated_path,
            } if commands == [format!(
                "mv {} {}",
                shell_escape("/backups/audit-migrate"),
                shell_escape(migrated_path),
            )]
        ),
        "{entry:?} {commands:?}"
    );
}
