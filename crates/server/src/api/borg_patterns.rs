// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The `--pattern` arguments that make `borg list` list only what a request
//! asked for.
//!
//! borg reads each `--pattern` as one line of a patterns file: it must start
//! with a command (`+` include, `-` exclude, ...), and a path no pattern
//! matches is listed anyway. Listing only the matches therefore takes an
//! include per glob and a final exclude of everything else.

use crate::error::ApiError;

/// The longest glob a search accepts, in bytes.
const MAX_GLOB_LEN: usize = 1024;

/// The pattern that leaves out every path the includes before it did not take.
const EXCLUDE_THE_REST: &str = "-sh:**";

/// A glob a user searches an archive for, checked to stay one borg `sh:`
/// pattern: it is never empty, and holds no line break or other control
/// character that could start another pattern line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchGlob(String);

/// Why a glob cannot be searched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidGlob {
    /// Nothing, or only whitespace, was given.
    #[error("pattern must not be empty")]
    Empty,
    /// The glob is longer than [`MAX_GLOB_LEN`].
    #[error("pattern must be at most {MAX_GLOB_LEN} bytes long")]
    TooLong,
    /// The glob holds a line break or another control character.
    #[error("pattern must not contain line breaks or other control characters")]
    ControlCharacter,
}

impl From<InvalidGlob> for ApiError {
    fn from(e: InvalidGlob) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl SearchGlob {
    /// Checks `text` as a glob to search for.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidGlob`] if `text` is blank, too long, or holds a
    /// control character.
    pub fn parse(text: &str) -> Result<Self, InvalidGlob> {
        if text.trim().is_empty() {
            return Err(InvalidGlob::Empty);
        }
        if text.len() > MAX_GLOB_LEN {
            return Err(InvalidGlob::TooLong);
        }
        if text.chars().any(char::is_control) {
            return Err(InvalidGlob::ControlCharacter);
        }
        Ok(Self(text.to_owned()))
    }

    /// The glob as it was given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The `--pattern` values that make `borg list` list exactly the paths that
/// match one of `globs`: an `+sh:` include for each, then an exclude of the
/// rest.
pub(crate) fn only_matching<S: AsRef<str>>(globs: &[S]) -> Vec<String> {
    globs
        .iter()
        .map(|glob| format!("+sh:{}", glob.as_ref()))
        .chain(std::iter::once(EXCLUDE_THE_REST.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glob_is_included_and_everything_else_excluded() {
        let glob = SearchGlob::parse("**/*.conf").unwrap();
        assert_eq!(only_matching(&[glob.as_str()]), ["+sh:**/*.conf", "-sh:**"]);
    }

    #[test]
    fn several_globs_are_each_included_before_the_exclude() {
        assert_eq!(
            only_matching(&["a", "b/**"]),
            ["+sh:a", "+sh:b/**", "-sh:**"]
        );
    }

    #[test]
    fn a_glob_that_looks_like_a_pattern_command_stays_a_literal_include() {
        // `-`, `!`, `R` and `P` start a borg command only at the very start
        // of the line, which the `+sh:` prefix always takes.
        let glob = SearchGlob::parse("!sh:**").unwrap();
        assert_eq!(only_matching(&[glob.as_str()]), ["+sh:!sh:**", "-sh:**"]);
    }

    #[test]
    fn a_blank_glob_is_refused() {
        assert_eq!(SearchGlob::parse(""), Err(InvalidGlob::Empty));
        assert_eq!(SearchGlob::parse("  "), Err(InvalidGlob::Empty));
    }

    #[test]
    fn a_glob_with_a_line_break_or_control_character_is_refused() {
        for text in ["*.conf\n-sh:**", "a\rb", "a\0b", "a\tb"] {
            assert_eq!(
                SearchGlob::parse(text),
                Err(InvalidGlob::ControlCharacter),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_glob_longer_than_the_limit_is_refused() {
        assert!(SearchGlob::parse(&"a".repeat(MAX_GLOB_LEN)).is_ok());
        assert_eq!(
            SearchGlob::parse(&"a".repeat(MAX_GLOB_LEN + 1)),
            Err(InvalidGlob::TooLong)
        );
    }

    #[test]
    fn a_refused_glob_is_a_bad_request() {
        assert!(matches!(
            ApiError::from(InvalidGlob::Empty),
            ApiError::BadRequest(ref message) if message == "pattern must not be empty"
        ));
    }
}
