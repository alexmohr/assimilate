// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::http::{HeaderMap, HeaderValue, header};
use shared::cookies::{SESSION_COOKIE, cookie_value};

/// The environment variable that turns the `Secure` cookie flag (and HSTS) off.
pub const SECURE_COOKIES_ENV: &str = "ASSIMILATE_SECURE_COOKIES";

/// Whether the session cookie should carry the `Secure` attribute.
///
/// Defaults to `Secure` fail-safe: only an explicit `ASSIMILATE_SECURE_COOKIES=false`
/// disables it (e.g. for local HTTP development). Read once at startup with
/// [`CookieSecurity::from_env`] and carried in `AppState`, so every cookie and
/// header agrees on one value for the life of the process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CookieSecurity {
    /// Cookies carry `Secure` and responses send `Strict-Transport-Security`.
    #[default]
    Secure,
    /// Plain-HTTP development mode: neither is sent.
    Insecure,
}

impl From<Option<String>> for CookieSecurity {
    fn from(env_value: Option<String>) -> Self {
        match env_value.as_deref() {
            Some("false") => Self::Insecure,
            _ => Self::Secure,
        }
    }
}

impl CookieSecurity {
    /// Reads [`SECURE_COOKIES_ENV`] from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from(std::env::var(SECURE_COOKIES_ENV).ok())
    }

    /// Whether the `Secure` flag and HSTS are in effect.
    #[must_use]
    pub const fn is_secure(self) -> bool {
        matches!(self, Self::Secure)
    }

    fn cookie_flag(self) -> &'static str {
        match self {
            Self::Secure => "; Secure",
            Self::Insecure => "",
        }
    }
}

/// Extract the session ID from the `Cookie` header.
///
/// Returns `None` when no session cookie is present or the value is empty.
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    cookie_value(cookie_header, SESSION_COOKIE).map(str::to_owned)
}

/// Build a `Set-Cookie` header value for the session cookie.
///
/// * `session_id` - `Some(id)` sets the cookie value to the session ID; `None` clears it.
/// * `max_age` - cookie's `Max-Age` in seconds.
///
/// * `security` - whether to add the `Secure` flag (see [`CookieSecurity`]).
///
/// Always includes `HttpOnly; SameSite=Lax; Path=/`.
///
/// # Errors
///
/// Returns `header::InvalidHeaderValue` if the cookie string contains
/// characters that cannot be represented in an HTTP header value.
pub fn session_set_cookie(
    session_id: Option<&str>,
    max_age: i64,
    security: CookieSecurity,
) -> Result<HeaderValue, header::InvalidHeaderValue> {
    let value = session_id.unwrap_or("");
    let flag = security.cookie_flag();
    let cookie = format!(
        "{SESSION_COOKIE}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{flag}"
    );
    cookie.parse()
}

/// The cookie that ties a sign-in at the single sign-on provider to the
/// browser that started it.
const SSO_LOGIN_COOKIE: &str = "sso_login";

/// The secret of the sign-in this browser started last, if it has one.
pub fn sso_login_cookie(headers: &HeaderMap) -> Option<String> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    cookie_value(cookie_header, SSO_LOGIN_COOKIE).map(str::to_owned)
}

/// Builds the `Set-Cookie` header of the sign-in cookie: `secret` for
/// `max_age` seconds, or `None` to clear it.
///
/// It is sent to the single sign-on endpoints only. `SameSite=Lax` lets it
/// come along when the provider sends the browser back.
///
/// # Errors
///
/// Returns `header::InvalidHeaderValue` if the cookie string contains
/// characters that cannot be represented in an HTTP header value.
pub fn sso_login_set_cookie(
    secret: Option<&str>,
    max_age: i64,
    security: CookieSecurity,
) -> Result<HeaderValue, header::InvalidHeaderValue> {
    let value = secret.unwrap_or("");
    let flag = security.cookie_flag();
    let cookie = format!(
        "{SSO_LOGIN_COOKIE}={value}; HttpOnly; SameSite=Lax; Path=/api/auth/sso; \
         Max-Age={max_age}{flag}"
    );
    cookie.parse()
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderMap;

    use super::*;
    use crate::error::ApiError;

    #[test]
    fn session_cookie_with_valid_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "session=abc123; other=val".parse().unwrap());
        assert_eq!(session_cookie(&headers), Some("abc123".to_string()));
    }

    #[test]
    fn session_cookie_no_session() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "other=val".parse().unwrap());
        assert_eq!(session_cookie(&headers), None);
    }

    #[test]
    fn session_cookie_empty_value() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "session=".parse().unwrap());
        assert_eq!(session_cookie(&headers), None);
    }

    #[test]
    fn session_cookie_no_cookie_header() {
        let headers = HeaderMap::new();
        assert_eq!(session_cookie(&headers), None);
    }

    #[test]
    fn session_set_cookie_creates_valid_header() {
        let result = session_set_cookie(Some("test-id"), 86400, CookieSecurity::Secure);
        let header = result.unwrap();
        let value = header.to_str().unwrap();
        assert!(value.contains("session=test-id"));
        assert!(value.contains("HttpOnly"));
        assert!(value.contains("SameSite=Lax"));
        assert!(value.contains("Path=/"));
        assert!(value.contains("Max-Age=86400"));
    }

    #[test]
    fn session_set_cookie_clear_cookie() {
        let result = session_set_cookie(None, 0, CookieSecurity::Secure);
        let header = result.unwrap();
        let value = header.to_str().unwrap();
        assert!(value.starts_with("session=;"));
        assert!(value.contains("Max-Age=0"));
    }

    #[test]
    fn session_set_cookie_max_age_is_reflected() {
        let result = session_set_cookie(Some("id"), 7_776_000, CookieSecurity::Secure);
        let header = result.unwrap();
        let value = header.to_str().unwrap();
        assert!(value.contains("Max-Age=7776000"));
    }

    #[test]
    fn cookie_security_defaults_to_secure_when_unset() {
        assert_eq!(CookieSecurity::from(None).cookie_flag(), "; Secure");
    }

    #[test]
    fn cookie_security_is_insecure_when_explicitly_false() {
        assert_eq!(
            CookieSecurity::from(Some("false".to_string())).cookie_flag(),
            ""
        );
    }

    #[test]
    fn cookie_security_is_secure_for_any_other_value() {
        assert_eq!(
            CookieSecurity::from(Some("0".to_string())).cookie_flag(),
            "; Secure"
        );
    }

    #[test]
    fn session_set_cookie_follows_the_security_it_is_given() {
        let secure = session_set_cookie(Some("id"), 60, CookieSecurity::Secure).unwrap();
        assert!(secure.to_str().unwrap().ends_with("; Secure"));

        let insecure = session_set_cookie(Some("id"), 60, CookieSecurity::Insecure).unwrap();
        assert!(!insecure.to_str().unwrap().contains("Secure"));
    }

    #[test]
    fn cookie_security_defaults_to_secure_and_reports_it() {
        assert_eq!(CookieSecurity::default(), CookieSecurity::Secure);
        assert!(CookieSecurity::Secure.is_secure());
        assert!(!CookieSecurity::Insecure.is_secure());
    }

    #[test]
    fn the_sign_in_cookie_goes_to_the_single_sign_on_endpoints_only() {
        let cookie = sso_login_set_cookie(Some("abc"), 600, CookieSecurity::Secure).unwrap();
        assert_eq!(
            cookie,
            "sso_login=abc; HttpOnly; SameSite=Lax; Path=/api/auth/sso; Max-Age=600; Secure"
        );
        let mut headers = HeaderMap::new();
        assert_eq!(sso_login_cookie(&headers), None);
        headers.insert(header::COOKIE, "session=x; sso_login=abc".parse().unwrap());
        assert_eq!(sso_login_cookie(&headers).as_deref(), Some("abc"));
    }

    #[test]
    fn a_cookie_that_is_no_header_is_an_internal_error() {
        let error = sso_login_set_cookie(Some("a\nb"), 600, CookieSecurity::Secure).unwrap_err();
        assert!(matches!(ApiError::from(error), ApiError::Internal(_)));
    }
}
