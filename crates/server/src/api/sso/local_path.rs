// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The page shown after a sign-in: always one of this server.

/// A path of this server, with its query and fragment. Parsing is the only way to make one
/// from outside input, so a sign-in cannot be used to send a user to another site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalPath(String);

impl LocalPath {
    /// `requested` if it is a path of this server, else the home page.
    pub fn or_home(requested: Option<&str>) -> Self {
        requested
            .and_then(Self::parse)
            .unwrap_or_else(|| Self("/".to_owned()))
    }

    /// The profile page, which has the link to the provider.
    pub fn profile() -> Self {
        Self("/profile".to_owned())
    }

    /// Resolves `requested` like a browser would, which turns `//host`, `/\host` and tabs in
    /// between into another host, and keeps it only if it stayed on this one. API paths are
    /// not pages.
    fn parse(requested: &str) -> Option<Self> {
        if !requested.starts_with('/') {
            return None;
        }
        let here = reqwest::Url::parse("https://this.server.invalid").ok()?;
        let resolved = here.join(requested).ok()?;
        if resolved.origin() != here.origin() || resolved.path().starts_with("/api/") {
            return None;
        }
        let path = resolved
            .as_str()
            .get(resolved.origin().ascii_serialization().len()..)?;
        // `/.//host` stays here when resolved, but leaves `//host` behind.
        (!path.starts_with("//")).then(|| Self(path.to_owned()))
    }
}

impl From<LocalPath> for String {
    fn from(path: LocalPath) -> Self {
        path.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(requested: &str) -> String {
        LocalPath::or_home(Some(requested)).into()
    }

    #[test]
    fn a_page_of_this_server_is_kept() {
        for page in ["/", "/repos/3?tab=archives#latest", "/a//b"] {
            assert_eq!(resolve(page), page);
        }
        assert_eq!(LocalPath::or_home(None), LocalPath("/".to_owned()));
    }

    #[test]
    fn anything_that_leads_elsewhere_becomes_the_home_page() {
        for elsewhere in [
            "",
            "repos",
            "https://evil.example/",
            "//evil.example",
            "///evil.example",
            "/\\evil.example",
            "/\t/evil.example",
            "/.//evil.example",
            "/x/..//evil.example",
            "javascript:alert(1)",
            "https:evil.example",
            "/api/auth/sso/callback?state=x",
        ] {
            assert_eq!(resolve(elsewhere), "/", "{elsewhere:?}");
        }
    }

    #[test]
    fn a_path_cannot_carry_a_line_break() {
        assert!(!resolve("/a\r\nSet-Cookie: x=y").contains(['\r', '\n']));
    }
}
