// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::Path;

use axum::{Router, middleware::from_fn_with_state, response::Redirect, routing::get};
use tower_http::services::{ServeDir, ServeFile};

use crate::{api_docs, cookies::CookieSecurity, middleware::security_headers};

/// Where the user documentation is served. `/docs` itself redirects here.
pub const DOCS_PATH: &str = "/docs/";

/// The file of the frontend build that every unknown path answers with, so
/// the single-page app's own routes (deep links) load the app.
pub const INDEX_FILE: &str = "index.html";

/// The directories the server serves besides its API. A directory that is
/// `None` is not served at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct SiteDirs<'a> {
    /// The built documentation site, served under [`DOCS_PATH`].
    pub docs: Option<&'a Path>,
    /// The frontend build: the single-page app, its static files and the
    /// API reference page.
    pub frontend: Option<&'a Path>,
}

/// Adds the documentation and the frontend build to `api`, then wraps the
/// whole router in [`security_headers`].
///
/// The layer goes on last, once every route and the fallback exist: axum
/// only wraps what a router already holds, so a service added after it
/// would be answered without the Content-Security-Policy and the other
/// hardening headers.
pub fn router(api: Router, dirs: SiteDirs<'_>, cookie_security: CookieSecurity) -> Router {
    let app = match dirs.docs {
        Some(docs) => api
            .route("/docs", get(|| async { Redirect::permanent(DOCS_PATH) }))
            .nest_service(DOCS_PATH, ServeDir::new(docs)),
        None => api,
    };
    let app = match dirs.frontend {
        Some(frontend) => app
            .merge(api_docs::router(frontend, cookie_security))
            .fallback_service(
                ServeDir::new(frontend).fallback(ServeFile::new(frontend.join(INDEX_FILE))),
            ),
        None => app,
    };
    app.layer(from_fn_with_state(cookie_security, security_headers))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{HeaderMap, Request, StatusCode, header},
        response::Response,
    };
    use http_body_util::BodyExt as _;
    use tempfile::TempDir;
    use tower::ServiceExt as _;

    use super::*;
    use crate::middleware::CSP_VALUE;

    const APP_PAGE: &str = "<!doctype html><div id=\"app\"></div>";
    const DOCS_PAGE: &str = "<!doctype html><h1>Assimilate Documentation</h1>";
    const ASSET: &str = "export const app = 1";

    /// A frontend build and a docs site on disk, as the server finds them.
    struct Site {
        frontend: TempDir,
        docs: TempDir,
    }

    impl Site {
        async fn new() -> Self {
            let frontend = tempfile::tempdir().unwrap();
            let docs = tempfile::tempdir().unwrap();
            tokio::fs::write(frontend.path().join(INDEX_FILE), APP_PAGE)
                .await
                .unwrap();
            tokio::fs::create_dir(frontend.path().join("assets"))
                .await
                .unwrap();
            tokio::fs::write(frontend.path().join("assets/index-abc.js"), ASSET)
                .await
                .unwrap();
            tokio::fs::write(frontend.path().join(api_docs::PAGE_FILE), "<!doctype html>")
                .await
                .unwrap();
            tokio::fs::write(docs.path().join("index.html"), DOCS_PAGE)
                .await
                .unwrap();
            Self { frontend, docs }
        }

        fn dirs(&self) -> SiteDirs<'_> {
            SiteDirs {
                docs: Some(self.docs.path()),
                frontend: Some(self.frontend.path()),
            }
        }
    }

    fn api() -> Router {
        Router::new().route("/api/health", get(|| async { "ok" }))
    }

    async fn get_with(dirs: SiteDirs<'_>, security: CookieSecurity, uri: &str) -> Response {
        router(api(), dirs, security)
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn body(response: Response) -> String {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn assert_hardened(uri: &str, headers: &HeaderMap, security: CookieSecurity) {
        assert_eq!(
            headers.get(header::CONTENT_SECURITY_POLICY).unwrap(),
            CSP_VALUE,
            "{uri}"
        );
        assert_eq!(
            headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff",
            "{uri}"
        );
        assert_eq!(
            headers.get(header::REFERRER_POLICY).unwrap(),
            "no-referrer",
            "{uri}"
        );
        assert_eq!(
            headers.get("Permissions-Policy").unwrap(),
            "geolocation=(), camera=(), microphone=()",
            "{uri}"
        );
        assert_eq!(
            headers.contains_key(header::STRICT_TRANSPORT_SECURITY),
            security.is_secure(),
            "{uri}"
        );
    }

    /// Every path the browser loads: the app, one of its built assets, a
    /// deep link into the app, the docs (and their redirect), the API
    /// reference page and the API itself.
    const PATHS: [&str; 7] = [
        "/",
        "/assets/index-abc.js",
        "/repositories/7/archives",
        "/docs/",
        "/docs",
        "/api/docs",
        "/api/health",
    ];

    #[tokio::test]
    async fn every_page_asset_and_docs_response_carries_the_security_headers() {
        let site = Site::new().await;
        for security in [CookieSecurity::Secure, CookieSecurity::Insecure] {
            for uri in PATHS {
                let response = get_with(site.dirs(), security, uri).await;
                assert!(
                    response.status().is_success() || response.status().is_redirection(),
                    "{uri}: {}",
                    response.status()
                );
                assert_hardened(uri, response.headers(), security);
            }
        }
    }

    #[tokio::test]
    async fn the_app_page_its_assets_and_deep_links_are_served_from_the_build() {
        let site = Site::new().await;

        let root = get_with(site.dirs(), CookieSecurity::Secure, "/").await;
        assert_eq!(body(root).await, APP_PAGE);

        let deep_link = get_with(
            site.dirs(),
            CookieSecurity::Secure,
            "/repositories/7/archives",
        )
        .await;
        assert_eq!(deep_link.status(), StatusCode::OK);
        assert_eq!(body(deep_link).await, APP_PAGE);

        let asset = get_with(site.dirs(), CookieSecurity::Secure, "/assets/index-abc.js").await;
        assert_eq!(asset.status(), StatusCode::OK);
        assert_eq!(body(asset).await, ASSET);
    }

    #[tokio::test]
    async fn the_docs_are_served_under_their_path_and_the_bare_path_redirects() {
        let site = Site::new().await;

        let docs = get_with(site.dirs(), CookieSecurity::Secure, DOCS_PATH).await;
        assert_eq!(docs.status(), StatusCode::OK);
        assert_eq!(body(docs).await, DOCS_PAGE);

        let bare = get_with(site.dirs(), CookieSecurity::Secure, "/docs").await;
        assert_eq!(bare.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(bare.headers().get(header::LOCATION).unwrap(), DOCS_PATH);
    }

    #[tokio::test]
    async fn without_a_build_or_docs_unknown_paths_are_not_found_but_still_hardened() {
        for uri in ["/", "/docs/", "/repositories/7"] {
            let response = get_with(SiteDirs::default(), CookieSecurity::Secure, uri).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
            assert_hardened(uri, response.headers(), CookieSecurity::Secure);
        }
        let api = get_with(SiteDirs::default(), CookieSecurity::Secure, "/api/health").await;
        assert_eq!(body(api).await, "ok");
    }
}
