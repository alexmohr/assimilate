// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path as AxumPath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use shared::audit::AuditEvent;
use tokio::io::AsyncWriteExt;

use super::{
    archives::{ensure_borg_success, get_repo_env},
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::RequireAdmin,
    helpers,
    repos::verify_repo_access,
};
use crate::{
    AppState,
    borg::{Borg, written},
    db,
    error::{ApiError, ApiJson},
};

/// Request payload for importing a borg repository key.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct ImportKeyRequest {
    /// The key data to import.
    pub key_data: String,
}

shared::redacted_debug!(
    struct ImportKeyRequest {
        key_data: _,
    }
);

/// What became of the stored passphrase when a key import may have undone it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoredPassphrase {
    /// It does not open the repository with the imported key.
    Rejected,
    /// The repository could not be opened to try it.
    Unchecked,
}

/// Sent when a key was imported but the stored passphrase may not fit it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ImportKeyWarning {
    /// Whether the stored passphrase was refused or could not be tried.
    pub stored_passphrase: StoredPassphrase,
    /// What happened and what to do about it.
    pub warning: String,
}

impl ImportKeyWarning {
    /// The warning for `error`, which trying the stored passphrase ended in.
    fn new(error: &ApiError) -> Self {
        let (stored_passphrase, found) = match error {
            ApiError::BadRequest(reason) => (
                StoredPassphrase::Rejected,
                format!("the stored passphrase no longer opens the repository ({reason})"),
            ),
            _ => (
                StoredPassphrase::Unchecked,
                "it could not be checked that the stored passphrase still opens the repository"
                    .to_owned(),
            ),
        };
        Self {
            stored_passphrase,
            warning: format!(
                "The key was imported, but {found}. An imported key has the passphrase it was \
                 exported with. If the passphrase was changed since, store the earlier one with \
                 Set passphrase, or backups will fail."
            ),
        }
    }
}

/// Request payload for changing a repository passphrase.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct ChangePassphraseRequest {
    /// The new passphrase.
    pub new_passphrase: String,
}

shared::redacted_debug!(
    struct ChangePassphraseRequest {
        new_passphrase: _,
    }
);

/// Request payload for setting the passphrase Assimilate uses for a repository.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct SetPassphraseRequest {
    /// The repository's current borg passphrase.
    pub passphrase: String,
}

shared::redacted_debug!(
    struct SetPassphraseRequest {
        passphrase: _,
    }
);

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/key/export",
    tag = "Keys",
    operation_id = "exportKey",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "Key exported as text/plain", content_type = "text/plain"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Export the borg repository key.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::Database`]: the database query fails
pub async fn export_key(
    State(state): State<AppState>,
    RequireAdmin(auth): RequireAdmin,
    ip: ClientIp,
    AxumPath(repo_id): AxumPath<i64>,
) -> Result<Response, ApiError> {
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    // Without a PATH argument borg prints the key; it has no `--stdout` here.
    let output = Borg::new()
        .with_registry(state.task_registry.clone())
        .run_built(|line| line.key("export", &borg_repo, None), &env)
        .await
        .map_err(ApiError::admin_action_failed("failed to execute borg"))?;
    let stdout = ensure_borg_success(output).map_err(ApiError::shown_to_admin)?;

    audit_trail::try_record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::KeyExport {},
    )
    .await?;

    let key_text = String::from_utf8(stdout).map_err(ApiError::admin_action_failed(
        "borg key output is not valid UTF-8",
    ))?;

    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        key_text,
    )
        .into_response())
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/key/import",
    tag = "Keys",
    operation_id = "importKey",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = ImportKeyRequest,
    responses(
        (status = 200, description = "Key imported, but the stored passphrase may not open it",
            body = ImportKeyWarning),
        (status = 204, description = "Key imported, and the stored passphrase opens it"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Import a borg repository key.
///
/// A key brings back the passphrase it was exported with, so the stored one is
/// tried afterwards. The import has already happened by then: a passphrase that
/// does not fit, or could not be tried, is a warning and not an error.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::Database`]: the database query fails
pub async fn import_key(
    State(state): State<AppState>,
    RequireAdmin(auth): RequireAdmin,
    ip: ClientIp,
    AxumPath(repo_id): AxumPath<i64>,
    Json(req): Json<ImportKeyRequest>,
) -> Result<Response, ApiError> {
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let mut child = Borg::new()
        .with_registry(state.task_registry.clone())
        .spawn_with_stdin(
            &written(&env, |line| line.key("import", &borg_repo, Some("-"))),
            &env,
        )
        .map_err(ApiError::admin_action_failed("failed to spawn borg"))?;

    let mut stdin = child
        .take_stdin()
        .ok_or_else(|| ApiError::AdminActionFailed("failed to capture borg stdin".to_string()))?;

    stdin
        .write_all(req.key_data.as_bytes())
        .await
        .map_err(ApiError::admin_action_failed("failed to write key to borg"))?;

    drop(stdin);

    let output = child
        .wait_with_output()
        .await
        .map_err(ApiError::admin_action_failed("failed to wait for borg"))?;
    ensure_borg_success(output).map_err(ApiError::shown_to_admin)?;

    audit_trail::try_record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::KeyImport {},
    )
    .await?;

    match verify_repo_access(&state.pool, &borg_repo, &env, &state.task_registry).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(error) => {
            tracing::warn!(repo_id, %error, "stored passphrase not confirmed after a key import");
            Ok(Json(ImportKeyWarning::new(&error)).into_response())
        }
    }
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/key/change-passphrase",
    tag = "Keys",
    operation_id = "changePassphrase",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = ChangePassphraseRequest,
    responses(
        (status = 204, description = "Passphrase changed successfully"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Change the borg repository passphrase.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::Database`]: the database query fails
pub async fn change_passphrase(
    State(state): State<AppState>,
    RequireAdmin(auth): RequireAdmin,
    ip: ClientIp,
    AxumPath(repo_id): AxumPath<i64>,
    Json(req): Json<ChangePassphraseRequest>,
) -> Result<StatusCode, ApiError> {
    let (borg_repo, mut env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    env.insert(
        "BORG_NEW_PASSPHRASE".to_string(),
        req.new_passphrase.clone(),
    );

    let output = Borg::new()
        .with_registry(state.task_registry.clone())
        .run_built(|line| line.key("change-passphrase", &borg_repo, None), &env)
        .await
        .map_err(ApiError::admin_action_failed("failed to execute borg"))?;
    ensure_borg_success(output).map_err(ApiError::shown_to_admin)?;

    let encrypted = shared::crypto::encrypt_passphrase(&req.new_passphrase, &state.encryption_key)
        .map_err(|e| ApiError::Internal(format!("failed to encrypt passphrase: {e}")))?;

    db::update_repo_passphrase(&state.pool, repo_id, &encrypted).await?;

    // A real passphrase means the repo is ready for scheduled sync - clear the
    // importing guard that was set (e.g. by config import) to prevent sync with
    // a placeholder passphrase.
    if let Err(e) = db::set_repo_importing(&state.pool, repo_id, false).await {
        tracing::error!(repo_id, error = %e, "failed to clear importing flag after passphrase change");
    }

    audit_trail::try_record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::KeyChangePassphrase {},
    )
    .await?;

    crate::api::helpers::push_config_to_all_agents(&state).await;

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}/passphrase",
    tag = "Keys",
    operation_id = "setRepoPassphrase",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    request_body = SetPassphraseRequest,
    responses(
        (status = 204, description = "Passphrase verified and stored"),
        (status = 400, description = "borg rejected the passphrase"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "A sync is running for the repository"),
        (status = 502, description = "borg could not reach the repository"),
    )
)]
/// Set the passphrase Assimilate uses for a repository (admin only).
///
/// Unlike [`change_passphrase`], this leaves the repository's key alone: it
/// records the passphrase the key already has, e.g. for a repository created
/// by a config import, which arrives without one. borg must accept the
/// passphrase before it is stored, and storing it clears the importing guard
/// that kept the scheduler away from the repository until then.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: borg rejects the passphrase
/// - [`ApiError::Conflict`]: a sync is running for the repository, or another
///   borg process holds its lock
/// - [`ApiError::BadGateway`]: borg cannot reach the repository
/// - [`ApiError::Database`]: the database query fails
pub async fn set_passphrase(
    State(state): State<AppState>,
    RequireAdmin(auth): RequireAdmin,
    ip: ClientIp,
    AxumPath(repo_id): AxumPath<i64>,
    ApiJson(req): ApiJson<SetPassphraseRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_no_sync_running(&state, repo_id).await?;

    let (borg_repo, mut env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
    env.insert("BORG_PASSPHRASE".to_string(), req.passphrase.clone());
    verify_repo_access(&state.pool, &borg_repo, &env, &state.task_registry)
        .await
        .map_err(ApiError::shown_to_admin)?;
    // borg can take as long as the query timeout, and a sync started meanwhile
    // (after a reset of the import state) would now own the importing flag.
    ensure_no_sync_running(&state, repo_id).await?;

    let encrypted = shared::crypto::encrypt_passphrase(&req.passphrase, &state.encryption_key)
        .map_err(|e| ApiError::Internal(format!("failed to encrypt passphrase: {e}")))?;
    // One transaction, so a failure part-way can't store the passphrase while
    // the repository still reads as held with its old import error.
    let mut tx = state.pool.begin().await.map_err(ApiError::Database)?;
    db::update_repo_passphrase(&mut *tx, repo_id, &encrypted).await?;
    // Releases only a config import's hold; an importing flag a sync set is
    // that sync's, and is left alone.
    db::release_passphrase_hold(&mut *tx, repo_id).await?;
    // An import or sync that ran with the old passphrase left its failure
    // behind; borg has just accepted the new one, so that error is stale.
    db::set_repo_import_error(&mut *tx, repo_id, None).await?;
    tx.commit().await.map_err(ApiError::Database)?;

    audit_trail::try_record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::SetRepoPassphrase {},
    )
    .await?;

    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    helpers::push_config_to_all_agents(&state).await;

    Ok(StatusCode::NO_CONTENT)
}

/// Refuses with [`ApiError::Conflict`] while an import or sync of `repo_id` runs:
/// one registered as an import task, or one that only holds the `importing`
/// flag - the scheduler's syncs never register a task, and "Sync now" sets the
/// flag before it does.
async fn ensure_no_sync_running(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    if state.import_tasks.is_running(repo_id).await
        || db::is_repo_syncing(&state.pool, repo_id).await?
    {
        return Err(ApiError::Conflict(
            "a sync is running for this repository; wait for it to finish before setting the \
             passphrase"
                .to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::test_support::{
        audit_events, build_test_state, insert_auth_user, install_fake_borg,
    };

    const KEY_MATERIAL: &[u8] = b"keys-test-secret-key";

    /// A borg that only opens the repository with the passphrase `right`.
    const FAKE_BORG: &str = "#!/bin/sh\nif [ \"$BORG_PASSPHRASE\" = right ]; then\n  printf \
                             '{\"encryption\":{\"mode\":\"repokey\"}}'\n  exit 0\nfi\necho \
                             'passphrase supplied in BORG_PASSPHRASE is incorrect' >&2\nexit 2\n";

    /// A repository as a config import leaves it: placeholder passphrase, held
    /// (importing) until its passphrase is set.
    async fn insert_imported_repo(state: &AppState) -> i64 {
        let placeholder = shared::crypto::encrypt_passphrase("", &state.encryption_key).unwrap();
        let repo = db::insert_repo(
            &state.pool,
            &db::InsertRepoParams {
                name: "imported",
                repo_path: "/backups/imported",
                ssh_user: "backup",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: &placeholder,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::hold_repo_for_passphrase(&state.pool, repo.id)
            .await
            .unwrap();
        repo.id
    }

    async fn set(state: &AppState, repo_id: i64, passphrase: &str) -> Result<StatusCode, ApiError> {
        set_passphrase(
            State(state.clone()),
            RequireAdmin(insert_auth_user(&state.pool, &format!("admin-{passphrase}")).await),
            crate::api::audit_trail::ClientIp::default(),
            AxumPath(repo_id),
            ApiJson(SetPassphraseRequest {
                passphrase: passphrase.to_string(),
            }),
        )
        .await
    }

    /// Sets the passphrase `right` against a borg that accepts it, but holds
    /// borg's check open until `during` has run - the window a concurrent sync
    /// would have to start in.
    async fn set_while_borg_checks(
        state: &AppState,
        repo_id: i64,
        during: impl std::future::Future<Output = ()>,
    ) -> Result<StatusCode, ApiError> {
        let flags = tempfile::tempdir().unwrap();
        let started = flags.path().join("started");
        let release = flags.path().join("release");
        let script = format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nprintf \
             '{{\"encryption\":{{\"mode\":\"repokey\"}}}}'\n",
            started.display(),
            release.display()
        );
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(&script).await;

        let request = tokio::spawn({
            let state = state.clone();
            async move { set(&state, repo_id, "right").await }
        });
        while !tokio::fs::try_exists(&started).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        during.await;
        tokio::fs::write(&release, b"").await.unwrap();
        request.await.unwrap()
    }

    /// A request refused for a running sync stores nothing and leaves the
    /// `importing` flag - the sync's, or the passphrase hold's - in place.
    async fn assert_refused_for_a_running_sync(
        state: &AppState,
        repo_id: i64,
        result: Result<StatusCode, ApiError>,
    ) {
        assert!(
            matches!(result, Err(ApiError::Conflict(_))),
            "expected a conflict, got {result:?}"
        );
        assert_eq!(stored_passphrase(state, repo_id).await, "");
        let repo = db::get_repo_with_stats(&state.pool, repo_id).await.unwrap();
        assert!(repo.importing, "the importing flag must stay set");
    }

    async fn stored_passphrase(state: &AppState, repo_id: i64) -> String {
        let encrypted = db::get_repo_passphrase(&state.pool, repo_id).await.unwrap();
        shared::crypto::decrypt_passphrase(&encrypted, &state.encryption_key).unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_passphrase_borg_accepts_is_stored_and_releases_the_repository(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        db::set_repo_import_error(&state.pool, repo_id, Some("passphrase is incorrect"))
            .await
            .unwrap();
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(FAKE_BORG).await;

        assert_eq!(
            set(&state, repo_id, "right").await.unwrap(),
            StatusCode::NO_CONTENT
        );

        assert_eq!(stored_passphrase(&state, repo_id).await, "right");
        let repo = db::get_repo_with_stats(&state.pool, repo_id).await.unwrap();
        assert!(
            !repo.importing,
            "the scheduler must no longer skip the repository"
        );
        assert_eq!(
            repo.import_error, None,
            "a failure from the old passphrase must not outlive the new one"
        );
        assert_eq!(
            audit_events(&state.pool).await,
            vec![AuditEvent::SetRepoPassphrase {}]
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_passphrase_borg_rejects_is_not_stored(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(FAKE_BORG).await;

        let result = set(&state, repo_id, "wrong").await;

        assert!(
            matches!(result, Err(ApiError::BadRequest(ref msg)) if msg.contains("incorrect")),
            "expected borg's rejection, got {result:?}"
        );
        assert_eq!(stored_passphrase(&state, repo_id).await, "");
        let repo = db::get_repo_with_stats(&state.pool, repo_id).await.unwrap();
        assert!(
            repo.importing,
            "a rejected passphrase must keep the scheduler away"
        );
        assert_eq!(audit_events(&state.pool).await, Vec::<AuditEvent>::new());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_passphrase_is_not_set_while_a_sync_runs(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let _task = state.import_tasks.start(repo_id).await;

        let result = set(&state, repo_id, "right").await;

        assert_refused_for_a_running_sync(&state, repo_id, result).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_started_while_borg_checks_the_passphrase_keeps_it_unset(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let result = set_while_borg_checks(&state, repo_id, async {
            state.import_tasks.start(repo_id).await;
        })
        .await;

        assert_refused_for_a_running_sync(&state, repo_id, result).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_flagged_but_not_registered_while_borg_checks_keeps_it_unset(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        db::release_passphrase_hold(&state.pool, repo_id)
            .await
            .unwrap();
        // A scheduled sync only ever sets the flag, and "Sync now" sets it
        // before it registers its task: neither is in the task registry.
        let result = set_while_borg_checks(&state, repo_id, async {
            db::set_repo_importing(&state.pool, repo_id, true)
                .await
                .unwrap();
        })
        .await;

        assert_refused_for_a_running_sync(&state, repo_id, result).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_running_scheduled_sync_is_refused_before_borg_runs(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        db::release_passphrase_hold(&state.pool, repo_id)
            .await
            .unwrap();
        db::set_repo_importing(&state.pool, repo_id, true)
            .await
            .unwrap();

        let result = set(&state, repo_id, "right").await;

        assert_refused_for_a_running_sync(&state, repo_id, result).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn resetting_the_import_state_ends_a_passphrase_hold(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;

        crate::api::repos::reset_import(
            State(state.clone()),
            RequireAdmin(insert_auth_user(&state.pool, "admin-reset").await),
            crate::api::audit_trail::ClientIp::default(),
            AxumPath(repo_id),
        )
        .await
        .unwrap();

        // A sync can start now that importing is clear; a hold left behind
        // would be released under it once the passphrase is set.
        assert!(
            !db::release_passphrase_hold(&state.pool, repo_id)
                .await
                .unwrap()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_unreachable_repository_times_out_without_storing_anything(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        db::set_setting(&state.pool, "borg_query_timeout_secs", "1")
            .await
            .unwrap();
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg("#!/bin/sh\nsleep 5\n").await;

        let result = set(&state, repo_id, "right").await;

        assert!(
            matches!(result, Err(ApiError::BadGateway(ref msg)) if msg.contains("timed out after 1s")),
            "expected the borg timeout, got {result:?}"
        );
        assert_eq!(stored_passphrase(&state, repo_id).await, "");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_locked_repository_is_reported_as_locked_without_storing_anything(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(
            "#!/bin/sh\necho 'Failed to create/acquire the lock /repo/lock.exclusive (timeout).' \
             >&2\nexit 2\n",
        )
        .await;

        let result = set(&state, repo_id, "right").await;

        assert!(
            matches!(result, Err(ApiError::Conflict(ref msg)) if msg.contains("locked")),
            "expected the repository lock to be reported, got {result:?}"
        );
        assert_eq!(stored_passphrase(&state, repo_id).await, "");
    }

    /// A borg that prints whether the server's `DATABASE_URL` reached it, the
    /// passphrase it was given and the key `import` read from its standard
    /// input, and keeps a copy in `borg.seen` next to itself. Like the real
    /// one, it refuses options `borg key export` and `borg key import` do not
    /// have. Its repository opens with any passphrase.
    const ENV_RECORDING_BORG: &str = r#"#!/bin/sh
if [ "$1" = info ]; then echo '{"encryption":{"mode":"repokey"}}'; exit; fi
for arg in "$@"; do
  case "$arg" in
    --paper | --qr-html) ;;
    --*) echo "borg: error: unrecognized arguments: $arg" >&2; exit 2 ;;
  esac
done
if [ "$2" = import ]; then key="$(cat)"; fi
printf 'db=%s pass=%s key=%s\n' "${DATABASE_URL:-unset}" "${BORG_PASSPHRASE:-unset}" \
  "${key:-none}" | tee "$0.seen"
"#;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn key_export_and_import_do_not_give_borg_the_servers_environment(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = crate::test_support::insert_test_repo(&state, "clean-env-keys").await;
        assert!(
            std::env::var("DATABASE_URL").is_ok(),
            "the server's own DATABASE_URL is set while this test runs"
        );
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (borg_dir, _guard) = install_fake_borg(ENV_RECORDING_BORG).await;
        let exported = export_key(
            State(state.clone()),
            RequireAdmin(insert_auth_user(&state.pool, "key-exporter").await),
            crate::api::audit_trail::ClientIp::default(),
            AxumPath(repo_id),
        )
        .await
        .unwrap();
        let exported = axum::body::to_bytes(exported.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(exported.as_ref(), b"db=unset pass=secret key=none\n");

        let imported = import_key(
            State(state.clone()),
            RequireAdmin(insert_auth_user(&state.pool, "key-importer").await),
            crate::api::audit_trail::ClientIp::default(),
            AxumPath(repo_id),
            Json(ImportKeyRequest {
                key_data: "BORG_KEY abc".to_owned(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(imported.status(), StatusCode::NO_CONTENT);
        let seen = tokio::fs::read_to_string(borg_dir.path().join("borg.seen"))
            .await
            .unwrap();
        assert_eq!(seen, "db=unset pass=secret key=BORG_KEY abc\n");
    }

    /// Imports a key into a repository whose `borg info` runs `info`, and
    /// returns the `stored_passphrase` and `warning` the caller is sent.
    async fn warning_after_import(pool: &PgPool, info: &str) -> [String; 2] {
        let state = build_test_state(pool.clone(), KEY_MATERIAL);
        let repo_id = crate::test_support::insert_test_repo(&state, "old-key").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let script = format!("#!/bin/sh\nif [ \"$1\" = info ]; then {info}; fi\ncat >/dev/null\n");
        let (_borg_dir, _guard) = install_fake_borg(&script).await;

        let response = import_key(
            State(state.clone()),
            RequireAdmin(insert_auth_user(pool, "key-importer").await),
            crate::api::audit_trail::ClientIp::default(),
            AxumPath(repo_id),
            Json(ImportKeyRequest {
                key_data: "BORG_KEY abc".to_owned(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(audit_events(pool).await, vec![AuditEvent::KeyImport {}]);
        assert_eq!(stored_passphrase(&state, repo_id).await, "secret");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let told: serde_json::Value = serde_json::from_slice(&body).unwrap();
        ["stored_passphrase", "warning"]
            .map(|field| told.get(field).unwrap().as_str().unwrap().to_owned())
    }

    /// What borg 1.4 prints when the key's passphrase is another one.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_imported_key_with_another_passphrase_is_warned_about(pool: PgPool) {
        let [stored, warning] = warning_after_import(
            &pool,
            "echo 'passphrase supplied in BORG_PASSPHRASE is incorrect.' >&2; exit 2",
        )
        .await;

        assert_eq!(stored, "rejected");
        assert!(warning.contains("no longer opens"), "{warning}");
        assert!(warning.contains("Set passphrase"), "{warning}");
        assert!(!warning.contains("secret"), "{warning}");
    }

    /// The import has happened, so it is not reported as failed, and borg's
    /// own output stays in the server's log.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_imported_key_that_cannot_be_checked_is_warned_about(pool: PgPool) {
        let [stored, warning] =
            warning_after_import(&pool, "echo 'disk on fire' >&2; exit 2").await;

        assert_eq!(stored, "unchecked");
        assert!(warning.contains("could not be checked"), "{warning}");
        assert!(!warning.contains("disk on fire"), "{warning}");
    }

    /// A passphrase borg changed is stored, and the change is recorded on the
    /// repository with the caller's address, without the passphrase.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_passphrase_change_is_stored_and_audited(pool: PgPool) {
        let state = build_test_state(pool.clone(), KEY_MATERIAL);
        let repo_id = crate::test_support::insert_test_repo(&state, "rekeyed").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(
            "#!/bin/sh
exit 0
",
        )
        .await;

        let changed = change_passphrase(
            State(state.clone()),
            RequireAdmin(insert_auth_user(&state.pool, "rekeyer").await),
            crate::test_support::TEST_CLIENT_IP,
            AxumPath(repo_id),
            Json(ChangePassphraseRequest {
                new_passphrase: "hunter2".to_owned(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(changed, StatusCode::NO_CONTENT);
        assert_eq!(stored_passphrase(&state, repo_id).await, "hunter2");
        let entry = crate::test_support::assert_audited(
            &pool,
            "key_change_passphrase",
            Some(AuditTarget::Repo(repo_id)),
        )
        .await;
        assert_eq!(entry.event, AuditEvent::KeyChangePassphrase {});
        assert!(!format!("{entry:?}").contains("hunter2"), "{entry:?}");
    }

    #[test]
    fn the_request_never_debug_prints_the_passphrase() {
        let req = SetPassphraseRequest {
            passphrase: "hunter2".to_string(),
        };

        let printed = format!("{req:?}");

        assert!(!printed.contains("hunter2"));
        assert!(printed.contains("[REDACTED]"));
    }

    #[test]
    fn a_passphrase_change_never_debug_prints_the_new_passphrase() {
        let req = ChangePassphraseRequest {
            new_passphrase: "hunter2".to_string(),
        };

        let printed = format!("{req:?}");

        assert!(!printed.contains("hunter2"));
        assert!(printed.contains("new_passphrase: \"[REDACTED]\""));
    }

    /// What an admin is told when each borg key command fails, in the order
    /// export, import, change passphrase.
    async fn key_command_failures(state: &AppState, repo_id: i64) -> [ApiError; 3] {
        let user = insert_auth_user(&state.pool, "key-admin").await;
        let admin = || RequireAdmin(user.clone());
        let ip = crate::api::audit_trail::ClientIp::default();
        let import = ImportKeyRequest {
            key_data: "BORG_KEY".to_owned(),
        };
        let change = ChangePassphraseRequest {
            new_passphrase: "new".to_owned(),
        };
        let path = || AxumPath(repo_id);
        [
            export_key(State(state.clone()), admin(), ip, path())
                .await
                .unwrap_err(),
            import_key(State(state.clone()), admin(), ip, path(), Json(import))
                .await
                .unwrap_err(),
            change_passphrase(State(state.clone()), admin(), ip, path(), Json(change))
                .await
                .unwrap_err(),
        ]
    }

    fn assert_admin_sees(errors: &[ApiError], reason: &str) {
        for error in errors {
            assert!(
                matches!(error, ApiError::AdminActionFailed(msg) if msg.contains(reason)),
                "{error:?}"
            );
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_admin_sees_why_borg_failed_on_a_key(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        // The import's key is read to the end, so writing it does not fail.
        let (_borg_dir, _guard) = install_fake_borg(
            "#!/bin/sh\nif [ \"$2\" = import ]; then cat >/dev/null; fi\necho 'no key found' \
             >&2\nexit 2\n",
        )
        .await;

        let errors = key_command_failures(&state, repo_id).await;

        assert_admin_sees(&errors, "no key found");
        assert_eq!(audit_events(&state.pool).await, Vec::<AuditEvent>::new());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_admin_sees_that_borg_cannot_be_started(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _guard = crate::borg::override_binary_for_tests("/nonexistent/borg".into());

        let errors = key_command_failures(&state, repo_id).await;
        let passphrase = set(&state, repo_id, "right").await.unwrap_err();

        assert_admin_sees(&errors, "borg: ");
        assert_admin_sees(&[passphrase], "failed to execute borg");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_admin_sees_that_an_exported_key_is_not_text(pool: PgPool) {
        let state = build_test_state(pool, KEY_MATERIAL);
        let repo_id = insert_imported_repo(&state).await;
        let user = insert_auth_user(&state.pool, "key-admin").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg("#!/bin/sh\nprintf '\\377'\n").await;

        let ip = crate::api::audit_trail::ClientIp::default();
        let result = export_key(State(state), RequireAdmin(user), ip, AxumPath(repo_id)).await;

        assert_admin_sees(&[result.unwrap_err()], "not valid UTF-8");
    }
}
