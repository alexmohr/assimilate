// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which paths the user's own exclude patterns certainly leave out, so that
//! a run does not warn about leaving out what it was told to leave out.

use std::path::{Path, PathBuf};

/// The characters that make a pattern more than a plain path.
const WILDCARDS: [char; 4] = ['*', '?', '[', '{'];

/// An exclude pattern that names a path without wildcards. Paths are kept
/// without the leading `/`, as borg compares them.
#[derive(Debug, PartialEq, Eq)]
enum PlainExclude {
    /// The path and everything below it.
    Tree(PathBuf),
    /// Only the path itself (`pf:`).
    Exact(PathBuf),
}

impl PlainExclude {
    /// `None` for a pattern that only borg can match reliably: a regular
    /// expression, or one with wildcards.
    fn parse(pattern: &str) -> Option<Self> {
        let pattern = pattern.trim();
        if pattern.starts_with("re:") {
            return None;
        }
        if let Some(path) = pattern.strip_prefix("pf:") {
            return below_root(path).map(Self::Exact);
        }
        if let Some(path) = pattern.strip_prefix("pp:") {
            return below_root(path).map(Self::Tree);
        }
        let path = pattern
            .strip_prefix("fm:")
            .or_else(|| pattern.strip_prefix("sh:"))
            .unwrap_or(pattern);
        if path.contains(WILDCARDS) {
            return None;
        }
        below_root(path).map(Self::Tree)
    }

    fn covers(&self, path: &Path) -> bool {
        match self {
            Self::Tree(root) => path.starts_with(root),
            Self::Exact(exact) => path == exact,
        }
    }
}

/// `path` without its leading `/`, or `None` if nothing is left: a blank
/// line is no pattern to borg, but every path would start with it here.
fn below_root(path: &str) -> Option<PathBuf> {
    let path = path.trim_start_matches('/');
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The part of a schedule's exclude patterns the agent can match itself.
#[derive(Debug, Default)]
pub struct UserExcludes(Vec<PlainExclude>);

impl UserExcludes {
    /// Include patterns can rescue any path from the excludes, so with one
    /// present no path is certain to be left out.
    #[must_use]
    pub fn new(exclude_patterns: &[String], include_patterns: &[String]) -> Self {
        if !include_patterns.is_empty() {
            return Self::default();
        }
        Self(
            exclude_patterns
                .iter()
                .filter_map(|pattern| PlainExclude::parse(pattern))
                .collect(),
        )
    }

    /// Whether the user's excludes certainly leave out `path`.
    #[must_use]
    pub fn cover(&self, path: &Path) -> bool {
        let path = path.strip_prefix("/").unwrap_or(path);
        self.0.iter().any(|exclude| exclude.covers(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covers(pattern: &str, path: &str) -> bool {
        UserExcludes::new(&[pattern.to_owned()], &[]).cover(Path::new(path))
    }

    #[test]
    fn a_plain_path_covers_itself_and_everything_below_it() {
        for pattern in [
            "/srv/public",
            "srv/public",
            "/srv/public/",
            "fm:/srv/public",
            "sh:/srv/public",
            "pp:/srv/public",
        ] {
            assert!(covers(pattern, "/srv/public"), "{pattern}");
            assert!(covers(pattern, "/srv/public/pickup"), "{pattern}");
            assert!(!covers(pattern, "/srv/public2/pickup"), "{pattern}");
            assert!(!covers(pattern, "/srv"), "{pattern}");
        }
    }

    #[test]
    fn a_full_path_pattern_covers_only_that_path() {
        assert!(covers("pf:/srv/pipe", "/srv/pipe"));
        assert!(!covers("pf:/srv/public", "/srv/public/pickup"));
    }

    #[test]
    fn wildcards_are_ordinary_characters_in_a_path_prefix() {
        assert!(covers("pp:/srv/a*b", "/srv/a*b/pipe"));
        assert!(!covers("pp:/srv/a*b", "/srv/axb/pipe"));
    }

    #[test]
    fn patterns_only_borg_can_match_and_empty_ones_cover_nothing() {
        for pattern in [
            "*/public",
            "/srv/publi?",
            "/srv/[p]ublic",
            "sh:**/public",
            "re:public",
            "/",
            "pp:",
            "pf:/",
            "",
        ] {
            assert!(!covers(pattern, "/srv/public/pickup"), "{pattern}");
        }
    }

    #[test]
    fn an_include_pattern_leaves_nothing_certain() {
        let excludes = UserExcludes::new(
            &["/srv/public".to_owned()],
            &["/srv/public/keep".to_owned()],
        );

        assert!(!excludes.cover(Path::new("/srv/public/pickup")));
    }
}
