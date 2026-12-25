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
use shared::server_backup::is_server_backup;

use crate::error::ApiError;

/// Refuses a request whose path or query names a server backup.
pub async fn refuse_server_backups(
    params: RawPathParams,
    query: Result<Query<Vec<(String, String)>>, QueryRejection>,
    request: Request,
    next: Next,
) -> Response {
    let in_path = params.iter().any(|(_, value)| is_server_backup(value));
    let in_query =
        query.is_ok_and(|Query(pairs)| pairs.iter().any(|(_, value)| is_server_backup(value)));
    if in_path || in_query {
        return ApiError::Forbidden(
            "this archive is a backup of the server itself, which only `server recover` opens"
                .to_owned(),
        )
        .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Body, http::StatusCode, routing::get};
    use tower::ServiceExt as _;

    use super::*;

    async fn status(uri: &str) -> StatusCode {
        Router::new()
            .route("/archives/{name}/file", get(|| async { "content" }))
            .layer(axum::middleware::from_fn(refuse_server_backups))
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_server_backup_cannot_be_named_in_the_path_or_the_query() {
        for (uri, expected) in [
            ("/archives/web-1-s3-2026/file?base=web-1", StatusCode::OK),
            ("/archives/web-1-s3-2026/file", StatusCode::OK),
            (
                "/archives/assimilate-server:2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/assimilate%2Dserver%3A2026/file",
                StatusCode::FORBIDDEN,
            ),
            (
                "/archives/web-1/file?base=assimilate-server%3A2026",
                StatusCode::FORBIDDEN,
            ),
        ] {
            assert_eq!(status(uri).await, expected, "{uri}");
        }
    }
}
