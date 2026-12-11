// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::Path;

use axum::{Router, middleware::from_fn_with_state};
use tower_http::services::ServeFile;

use crate::{cookies::CookieSecurity, middleware::security_headers};

/// Where the server answers the API reference page.
pub const PATH: &str = "/api/docs";

/// The page the frontend build writes beside `index.html`. It bundles its
/// viewer and reads the spec from `/api/openapi.json`, so nothing it loads
/// comes from another host.
pub const PAGE_FILE: &str = "api-docs.html";

/// Serves the frontend build's API reference page at [`PATH`].
///
/// The static files are added outside the API router's layers, so this
/// route carries [`security_headers`] itself: the page gets the same
/// Content-Security-Policy as every API response.
pub fn router(static_dir: &Path, cookie_security: CookieSecurity) -> Router {
    Router::new()
        .route_service(PATH, ServeFile::new(static_dir.join(PAGE_FILE)))
        .layer(from_fn_with_state(cookie_security, security_headers))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    use super::*;
    use crate::middleware::CSP_VALUE;

    const PAGE: &str = "<!doctype html><rapi-doc spec-url=\"/api/openapi.json\"></rapi-doc>";

    async fn get(static_dir: &Path) -> axum::response::Response {
        router(static_dir, CookieSecurity::Insecure)
            .oneshot(Request::builder().uri(PATH).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn serves_the_built_page_as_html_under_the_csp() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(PAGE_FILE), PAGE)
            .await
            .unwrap();

        let response = get(dir.path()).await;

        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert!(
            headers
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert_eq!(
            headers.get(header::CONTENT_SECURITY_POLICY).unwrap(),
            CSP_VALUE
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, PAGE.as_bytes());
    }

    #[tokio::test]
    async fn a_build_without_the_page_answers_not_found() {
        let dir = tempfile::tempdir().unwrap();

        let response = get(dir.path()).await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap(),
            CSP_VALUE
        );
    }
}
