// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps pages of other origins from making changes with a user's session
//! cookie.
//!
//! `SameSite=Lax` holds the cookie back from other *sites* only. A page on a
//! sibling subdomain, or another port of the same host, is on the same site,
//! so its requests carry the cookie, and a `POST` without a body needs no
//! CORS preflight. Browsers name how such a page relates to the server in
//! `Sec-Fetch-Site`, a header no page can set or change. Unlike comparing
//! `Origin` with `Host`, that keeps working behind a reverse proxy that
//! rewrites `Host`.

use std::str::FromStr;

use axum::http::{HeaderMap, HeaderName, Method, request::Parts};

use crate::error::ApiError;

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// A `Sec-Fetch-Site` value: how the page a request comes from relates to
/// this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchSite {
    /// A page of this server.
    SameOrigin,
    /// Another origin of the same site, such as a sibling subdomain.
    SameSite,
    /// Another site.
    CrossSite,
    /// No page at all: the user typed the address or opened a bookmark.
    UserInitiated,
}

/// Not a `Sec-Fetch-Site` value the Fetch Metadata specification defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnknownFetchSite;

impl FromStr for FetchSite {
    type Err = UnknownFetchSite;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "same-origin" => Ok(Self::SameOrigin),
            "same-site" => Ok(Self::SameSite),
            "cross-site" => Ok(Self::CrossSite),
            "none" => Ok(Self::UserInitiated),
            _ => Err(UnknownFetchSite),
        }
    }
}

impl FetchSite {
    /// Reads the header. `None` if it is missing, as it is from anything but
    /// a browser and from browsers on a plain-HTTP address other than
    /// localhost, or if its value is unknown, which the specification says
    /// to ignore.
    fn of_request(headers: &HeaderMap) -> Option<Self> {
        headers.get(SEC_FETCH_SITE)?.to_str().ok()?.parse().ok()
    }

    const fn is_other_origin(self) -> bool {
        match self {
            Self::SameSite | Self::CrossSite => true,
            Self::SameOrigin | Self::UserInitiated => false,
        }
    }
}

/// Whether a request with this method can change something. A WebSocket
/// handshake (`GET`, or `CONNECT` over HTTP/2) is not one; the UI socket
/// checks `Origin` itself.
pub(crate) fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// Refuses a request that would make a change with the session cookie on
/// behalf of a page of another origin. Not for requests with an API token:
/// a browser never attaches one by itself.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for such a request.
pub(super) fn refuse_other_origins(parts: &Parts) -> Result<(), ApiError> {
    if is_mutating(&parts.method)
        && FetchSite::of_request(&parts.headers).is_some_and(FetchSite::is_other_origin)
    {
        return Err(ApiError::Forbidden(
            "changes cannot be made from a page of another origin".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::http::Request;

    use super::*;

    fn is_refused(method: &Method, fetch_site: Option<&str>) -> bool {
        let mut request = Request::builder().method(method).uri("/api/auth/logout");
        if let Some(value) = fetch_site {
            request = request.header(SEC_FETCH_SITE, value);
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        matches!(refuse_other_origins(&parts), Err(ApiError::Forbidden(_)))
    }

    #[test]
    fn changes_from_other_origins_are_refused() {
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            for site in ["same-site", "cross-site"] {
                assert!(is_refused(&method, Some(site)), "{method} {site}");
            }
        }
    }

    #[test]
    fn changes_from_this_origin_or_the_user_pass() {
        for site in ["same-origin", "none"] {
            assert!(!is_refused(&Method::POST, Some(site)), "{site}");
        }
    }

    /// Other clients, and browsers on plain HTTP, send no header.
    #[test]
    fn a_missing_or_unknown_value_passes() {
        assert!(!is_refused(&Method::POST, None));
        assert!(!is_refused(&Method::POST, Some("same-planet")));
        assert!(!is_refused(&Method::POST, Some("")));
    }

    #[test]
    fn reads_and_websocket_handshakes_pass() {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS, Method::CONNECT] {
            assert!(!is_refused(&method, Some("cross-site")), "{method}");
        }
    }
}
