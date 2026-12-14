// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::Response,
};

use crate::cookies::CookieSecurity;

/// The Content-Security-Policy [`security_headers`] sets on every response:
/// the API, the app with its static files, `/api/docs` and the `/docs` site.
/// Scripts, fonts and connections come from this origin only, with no inline
/// script. Styles also allow inline `style` attributes, which the app, the API
/// reference viewer and the docs' diagrams set. Images may also be `data:`
/// URLs and `blob:` URLs; a `blob:` URL can only be made by this origin's own
/// scripts, which the image diff uses to show a file it downloaded.
pub(crate) const CSP_VALUE: &str = "default-src 'self'; script-src 'self'; style-src 'self' \
                                    'unsafe-inline'; img-src 'self' data: blob:; connect-src \
                                    'self'; font-src 'self'; frame-ancestors 'none'; base-uri \
                                    'self'; form-action 'self'";

const X_CONTENT_TYPE_OPTIONS_VALUE: HeaderValue = HeaderValue::from_static("nosniff");
const REFERRER_POLICY_VALUE: HeaderValue = HeaderValue::from_static("no-referrer");
const PERMISSIONS_POLICY_VALUE: HeaderValue =
    HeaderValue::from_static("geolocation=(), camera=(), microphone=()");
const HSTS_VALUE: HeaderValue = HeaderValue::from_static("max-age=63072000; includeSubDomains");

/// Axum middleware that injects standard security-hardening headers into every response:
/// `Content-Security-Policy`, `X-Content-Type-Options`, `Referrer-Policy`, `Permissions-Policy`,
/// and (when `ASSIMILATE_SECURE_COOKIES` is enabled, indicating a TLS deployment)
/// `Strict-Transport-Security`.
///
/// Mount with `axum::middleware::from_fn_with_state`, passing the
/// [`CookieSecurity`] read once at startup.
pub async fn security_headers(
    State(cookie_security): State<CookieSecurity>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP_VALUE),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, X_CONTENT_TYPE_OPTIONS_VALUE);
    headers.insert(header::REFERRER_POLICY, REFERRER_POLICY_VALUE);
    headers.insert("Permissions-Policy", PERMISSIONS_POLICY_VALUE);
    if cookie_security.is_secure() {
        headers.insert(header::STRICT_TRANSPORT_SECURITY, HSTS_VALUE);
    }
    response
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use axum::{Router, body::Body, http::Request, routing::get};
    use tokio::sync::Mutex;
    use tower::ServiceExt as _;

    use super::*;

    /// Serializes tests that mutate the process-global `ASSIMILATE_SECURE_COOKIES`
    /// env var, since `cargo test` runs tests within a binary concurrently.
    fn secure_cookies_env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn app() -> Router {
        Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/api/docs", get(|| async { "ok" }))
            .route("/api/openapi.json", get(|| async { "{}" }))
            .layer(axum::middleware::from_fn_with_state(
                CookieSecurity::from_env(),
                security_headers,
            ))
    }

    async fn get_headers(uri: &str) -> axum::http::HeaderMap {
        let response = app()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        response.headers().clone()
    }

    #[tokio::test]
    async fn sets_content_type_options_header() {
        let headers = get_headers("/").await;
        assert_eq!(
            headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
    }

    #[tokio::test]
    async fn sets_referrer_policy_header() {
        let headers = get_headers("/").await;
        assert_eq!(headers.get(header::REFERRER_POLICY).unwrap(), "no-referrer");
    }

    #[tokio::test]
    async fn sets_permissions_policy_header() {
        let headers = get_headers("/").await;
        assert_eq!(
            headers.get("Permissions-Policy").unwrap(),
            "geolocation=(), camera=(), microphone=()"
        );
    }

    #[tokio::test]
    async fn csp_connect_src_does_not_allow_arbitrary_websocket_hosts() {
        let headers = get_headers("/").await;
        let csp = headers
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("connect-src 'self'"));
        assert!(!csp.contains("connect-src 'self' ws:"));
    }

    #[tokio::test]
    async fn apidocs_csp_also_tightens_connect_src() {
        let headers = get_headers("/api/docs").await;
        let csp = headers
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("connect-src 'self'"));
        assert!(!csp.contains("ws:"));
        assert!(!csp.contains("wss:"));
    }

    /// A source that names another host or scheme: anything but a keyword
    /// (`'self'`, `'none'`, ...) or a `data:`/`blob:` scheme.
    fn is_external_source(source: &str) -> bool {
        !source.starts_with('\'') && !matches!(source, "data:" | "blob:")
    }

    #[tokio::test]
    async fn api_docs_spec_and_app_get_the_strict_policy_without_inline_script_or_hosts() {
        for uri in ["/api/docs", "/api/openapi.json", "/"] {
            let headers = get_headers(uri).await;
            let csp = headers
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap();
            assert_eq!(csp, CSP_VALUE, "{uri}");

            let directives: Vec<(&str, Vec<&str>)> = csp
                .split(';')
                .map(|directive| {
                    let mut parts = directive.split_whitespace();
                    (parts.next().unwrap(), parts.collect())
                })
                .collect();
            let script_src = directives
                .iter()
                .find(|(name, _)| *name == "script-src")
                .map(|(_, sources)| sources.clone())
                .unwrap();
            assert_eq!(script_src, ["'self'"], "{uri}: {csp}");
            assert!(!csp.contains("'unsafe-eval'"), "{uri}: {csp}");
            assert!(
                !csp.contains("http:") && !csp.contains("https:"),
                "{uri}: {csp}"
            );
            let external: Vec<_> = directives
                .iter()
                .flat_map(|(name, sources)| {
                    sources
                        .iter()
                        .filter(|source| is_external_source(source))
                        .map(move |source| format!("{name} {source}"))
                })
                .collect();
            assert!(external.is_empty(), "{uri}: {external:?}");
        }
    }

    #[tokio::test]
    async fn hsts_present_by_default_secure_fail_safe() {
        let _guard = secure_cookies_env_lock().lock().await;
        // SAFETY: serialized by secure_cookies_env_lock; std::env::set_var is
        // unsafe in edition 2024 because it is process-global.
        unsafe { std::env::remove_var("ASSIMILATE_SECURE_COOKIES") };
        let headers = get_headers("/").await;
        assert!(headers.get(header::STRICT_TRANSPORT_SECURITY).is_some());
    }

    #[tokio::test]
    async fn hsts_absent_when_secure_cookies_explicitly_disabled() {
        let _guard = secure_cookies_env_lock().lock().await;
        // SAFETY: see hsts_present_by_default_secure_fail_safe.
        unsafe { std::env::set_var("ASSIMILATE_SECURE_COOKIES", "false") };
        let headers = get_headers("/").await;
        unsafe { std::env::remove_var("ASSIMILATE_SECURE_COOKIES") };
        assert!(headers.get(header::STRICT_TRANSPORT_SECURITY).is_none());
    }
}
