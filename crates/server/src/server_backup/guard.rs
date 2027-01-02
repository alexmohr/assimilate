// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps the archive endpoints away from the server's own backups.
//!
//! Browsing and restoring archives is open to everybody with access to a
//! repository, while a server backup holds every user's password hash.

use axum::{
    extract::{Query, RawPathParams, Request, rejection::QueryRejection},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use shared::server_backup::holds_server_backup;

use crate::error::ApiError;

/// The path and query parameters that name an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::EnumString)]
#[strum(serialize_all = "snake_case")]
enum ArchiveParam {
    ArchiveName,
    Against,
    #[strum(serialize = "archive1")]
    First,
    #[strum(serialize = "archive2")]
    Second,
}

/// Refuses `archive` if it names a server backup, or may name one once borg
/// has read it: borg fills in placeholders such as `{now:...}` in the archive
/// names it is given, so that a name with braces can end up as any other.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] if it does.
pub fn refuse_server_backup(archive: &str) -> Result<(), ApiError> {
    let reason = if holds_server_backup(archive) {
        "this archive is a backup of the server itself, which only `server recover` opens"
    } else if archive.contains(['{', '}']) {
        "borg would replace the braces in this archive name, so it cannot be opened here"
    } else {
        return Ok(());
    };
    Err(ApiError::Forbidden(reason.to_owned()))
}

/// Refuses a request whose path or query names a server backup.
pub async fn refuse_server_backups(
    params: RawPathParams,
    query: Result<Query<Vec<(String, String)>>, QueryRejection>,
    request: Request,
    next: Next,
) -> Response {
    let query = query.map(|Query(pairs)| pairs).unwrap_or_default();
    let refused = params
        .iter()
        .chain(
            query
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
        .filter(|(name, _)| name.parse::<ArchiveParam>().is_ok())
        .try_for_each(|(_, archive)| refuse_server_backup(archive));
    match refused {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Body, http::StatusCode, routing::get};
    use tower::ServiceExt as _;

    use super::*;

    async fn status(uri: &str) -> StatusCode {
        Router::new()
            .route("/archives/{archive_name}/file", get(|| async { "content" }))
            .layer(axum::middleware::from_fn(refuse_server_backups))
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_server_backup_cannot_be_named_in_the_path_or_the_query() {
        for (uri, expected) in [
            (
                "/archives/web-1-s3-2026/file?against=web-1&pattern=*.%7Ba,b%7D",
                StatusCode::OK,
            ),
            ("/archives/web-1-s3-2026/file", StatusCode::OK),
            (
                "/archives/%7Buser%3A.0%7Dassimilate-server:2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/diff/file?archive1=a&archive2=%7Bnow%3Aassimilate-server%7D:2026",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/diff/file?archive1=assimilate-server:2026&archive2=a",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/assimilate-server:2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/assimilate%2Dserver%3A2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/web-1/file?against=assimilate-server%3A2026",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/incomplete:copy:assimilate-server:2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/web-1/file?against=incomplete:copy:2:assimilate-server:2026",
                StatusCode::FORBIDDEN,
            ),
            ("/archives/incomplete:copy:web-1/file", StatusCode::OK),
        ] {
            assert_eq!(status(uri).await, expected, "{uri}");
        }
    }
}
