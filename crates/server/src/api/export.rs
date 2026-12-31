// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use shared::audit::AuditEvent;

use super::{
    archives::{get_repo_env, stream_export_tar_lz4, validate_path},
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::AuthUser,
    helpers::attachment_disposition,
    permissions::check_repo_permission,
};
use crate::{
    AppState,
    borg::{Borg, command_line},
    error::ApiError,
};

/// Query parameters for archive export.
#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    /// Optional subdirectory path to limit the export to.
    pub path: Option<String>,
}

/// An export path is checked like any other archive path, except that an
/// empty one selects the whole archive.
fn validate_export_path(path: &str) -> Result<(), ApiError> {
    if path.is_empty() {
        return Ok(());
    }
    validate_path(path)
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}/export",
    tag = "Archives",
    operation_id = "exportArchive",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
        ("path" = Option<String>, Query,
            description = "Optional subdirectory to limit the export to"),
    ),
    responses(
        (status = 200, description = "Archive tar.lz4 stream",
            content_type = "application/octet-stream"),
        (status = 400, description = "Invalid path"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not found"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Export an archive as a streaming tar.lz4 download.
///
/// # Errors
///
/// Returns [`ApiError::TooManyRequests`] while too many archive reads are
/// running, or [`ApiError::Internal`] if an internal error occurs.
pub async fn export_archive(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_extract).await?;

    let export_path = query.path.filter(|path| !path.is_empty());
    if let Some(ref p) = export_path {
        validate_export_path(p)?;
    }
    let read = state.archive_reads.admit(auth.user_id, repo_id)?;

    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
    let repo_archive = command_line(&env).archive(&borg_repo, &archive_name);

    let positional: &[String] = match export_path {
        Some(ref p) => std::slice::from_ref(p),
        None => &[],
    };

    // Built before borg starts, from a name the caller supplies.
    let disposition = attachment_disposition(&format!("{archive_name}.tar.lz4"));

    // borg keeps the read counted until it has written the whole export.
    let export = read
        .scope(async {
            stream_export_tar_lz4(
                &Borg::new().with_registry(state.task_registry.clone()),
                &repo_archive,
                positional,
                &env,
                &state.task_registry,
            )
        })
        .await?;
    // Recorded before waiting on borg, as a download is.
    audit_trail::record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::ExportArchive {
            archive: archive_name.clone(),
            path: export_path.clone(),
        },
    )
    .await;
    let body = export.into_body().await?;

    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_selects_the_whole_archive() {
        assert!(validate_export_path("").is_ok());
    }

    #[test]
    fn validate_export_path_rejects_leading_dash() {
        assert!(validate_export_path("-").is_err());
        assert!(validate_export_path("-something").is_err());
        assert!(validate_export_path("--flag").is_err());
    }

    #[test]
    fn path_validation_rejects_unsafe_paths() {
        assert!(validate_export_path("/etc/passwd").is_err());
        assert!(validate_export_path("../etc/passwd").is_err());
        assert!(validate_export_path("etc/../passwd").is_err());
        assert!(validate_export_path("etc\0passwd").is_err());
    }

    /// An export is recorded on its repository, before borg is waited on.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn exporting_an_archive_is_audited(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"audit-export-archive");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "exporter").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(
            "#!/bin/sh\necho 'Archive repo::nightly does not exist' >&2\nexit 2\n",
        )
        .await;

        let result = export_archive(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ExportQuery {
                path: Some("etc".to_owned()),
            }),
        )
        .await;

        assert!(result.is_err());
        let entry = crate::test_support::assert_audited(
            &pool,
            "export_archive",
            Some(AuditTarget::Repo(repo_id)),
        )
        .await;
        assert_eq!(
            entry.event,
            AuditEvent::ExportArchive {
                archive: "nightly".to_owned(),
                path: Some("etc".to_owned()),
            }
        );
    }

    /// The archive name the download is saved under cannot change the
    /// header's parameters.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_export_is_saved_under_its_escaped_archive_name(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"export-odd-name");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "exporter").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) =
            crate::test_support::install_fake_borg("#!/bin/sh\nprintf 'tar contents'\n").await;

        let response = export_archive(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "night\"ly".to_owned())),
            Query(ExportQuery { path: None }),
        )
        .await
        .unwrap();

        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename=\"night_ly.tar.lz4\"; filename*=UTF-8''night%22ly.tar.lz4"
        );
    }

    /// A borg that cannot be started exports nothing, so nothing is recorded.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_export_borg_cannot_start_is_not_audited(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"audit-export-no-borg");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "exporter").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _guard = crate::borg::override_binary_for_tests("/nonexistent/borg".into());

        let result = export_archive(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ExportQuery { path: None }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::Internal(_))));
        assert_eq!(crate::test_support::audit_events(&pool).await, Vec::new());
    }
}
