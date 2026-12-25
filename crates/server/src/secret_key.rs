// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Reading the server's secret from `ASSIMILATE_SECRET_KEY`, and refusing one too weak to
//! protect anything.
//!
//! The encryption key and the agent channel key are both derived from it with a plain HKDF, which
//! spreads the entropy of its input but adds none: a short secret can be guessed offline from a
//! database dump, and an empty one gives a key anyone can compute.

use std::{env::VarError, fmt};

/// The environment variable holding the current secret.
const SECRET_KEY_VAR: &str = "ASSIMILATE_SECRET_KEY";

/// The environment variable holding the secret being rotated out.
const PREVIOUS_SECRET_KEY_VAR: &str = "ASSIMILATE_PREVIOUS_SECRET_KEY";

/// The shortest `ASSIMILATE_SECRET_KEY` the server starts with, in bytes and without surrounding
/// whitespace.
pub const MIN_SECRET_KEY_BYTES: usize = 32;

/// Why the server refuses to start with the configured `ASSIMILATE_SECRET_KEY`. No variant
/// carries the value, or anything about it, since these errors are logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecretKeyError {
    /// The variable is not set.
    #[error(
        "ASSIMILATE_SECRET_KEY is not set; generate a value with `openssl rand -hex 32` and keep \
         it safe"
    )]
    Missing,
    /// The variable is not valid UTF-8.
    #[error(
        "ASSIMILATE_SECRET_KEY is not valid UTF-8; generate a value with `openssl rand -hex 32`"
    )]
    NotUnicode,
    /// The variable is empty, whitespace, or shorter than [`MIN_SECRET_KEY_BYTES`].
    #[error(
        "ASSIMILATE_SECRET_KEY is empty or too short: it must be at least {MIN_SECRET_KEY_BYTES} \
         bytes long. Generate a new value with `openssl rand -hex 32`. If this server already ran \
         with the short value, move it to ASSIMILATE_PREVIOUS_SECRET_KEY: the server then \
         re-encrypts every stored secret under the new one and keeps accepting its agents. See \
         \"Rotating the secret key\" in docs/configuration.md"
    )]
    TooShort,
}

/// The server's secret, at least [`MIN_SECRET_KEY_BYTES`] long.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey(String);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey([REDACTED])")
    }
}

impl SecretKey {
    /// Reads the secret from `ASSIMILATE_SECRET_KEY`, and logs why when it cannot be used: the
    /// process exits with the error's `Debug` form, which says less than its message.
    ///
    /// # Errors
    ///
    /// Returns a [`SecretKeyError`] if the variable is missing, not UTF-8 or too short.
    pub fn from_env() -> Result<Self, SecretKeyError> {
        Self::from_env_value(std::env::var(SECRET_KEY_VAR))
            .inspect_err(|error| tracing::error!("refusing to start: {error}"))
    }

    fn from_env_value(value: Result<String, VarError>) -> Result<Self, SecretKeyError> {
        // Never pass the `VarError` on: its `NotUnicode` prints the value.
        let value = value.map_err(|error| match error {
            VarError::NotPresent => SecretKeyError::Missing,
            VarError::NotUnicode(_) => SecretKeyError::NotUnicode,
        })?;
        Self::new(value)
    }

    /// Accepts `value` as the secret unless it is too short.
    ///
    /// # Errors
    ///
    /// Returns [`SecretKeyError::TooShort`] if it is.
    pub fn new(value: String) -> Result<Self, SecretKeyError> {
        if value.trim().len() < MIN_SECRET_KEY_BYTES {
            return Err(SecretKeyError::TooShort);
        }
        Ok(Self(value))
    }

    /// The secret exactly as configured.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The secret exactly as configured, to derive keys from.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// The secret the server ran with before `ASSIMILATE_SECRET_KEY` was rotated, from
/// `ASSIMILATE_PREVIOUS_SECRET_KEY`; an empty value counts as unset.
///
/// Its strength is not checked: rotating is how a server gets away from a secret that
/// [`SecretKey`] refuses.
#[must_use]
pub fn previous_from_env() -> Option<String> {
    previous_from_env_value(std::env::var(PREVIOUS_SECRET_KEY_VAR))
}

fn previous_from_env_value(value: Result<String, VarError>) -> Option<String> {
    value.ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn parse(value: &str) -> Result<SecretKey, SecretKeyError> {
        SecretKey::from_env_value(Ok(value.to_owned()))
    }

    #[test]
    fn a_blank_secret_is_refused() {
        assert_eq!(parse(""), Err(SecretKeyError::TooShort));
        assert_eq!(parse(&" ".repeat(64)), Err(SecretKeyError::TooShort));
    }

    #[test]
    fn a_secret_needs_32_bytes() {
        assert_eq!(parse(&"k".repeat(31)), Err(SecretKeyError::TooShort));
        assert!(parse(&"k".repeat(32)).is_ok());
    }

    #[test]
    fn surrounding_whitespace_does_not_count_towards_the_length() {
        let padded = format!(" {}\n", "k".repeat(31));
        assert_eq!(parse(&padded), Err(SecretKeyError::TooShort));
    }

    /// Trimming it would derive another key than earlier versions did from the same setting.
    #[test]
    fn an_accepted_secret_is_kept_exactly_as_configured() {
        let configured = format!("{}\n", "k".repeat(32));
        assert_eq!(
            parse(&configured).unwrap().as_bytes(),
            configured.as_bytes()
        );
    }

    #[test]
    fn a_missing_secret_is_named() {
        let error = SecretKey::from_env_value(Err(VarError::NotPresent)).unwrap_err();
        assert_eq!(error, SecretKeyError::Missing);
        assert!(error.to_string().contains(SECRET_KEY_VAR));
    }

    #[test]
    fn a_secret_that_is_not_unicode_is_refused_without_its_value() {
        let value = VarError::NotUnicode(OsString::from("not-to-be-printed"));
        let error = SecretKey::from_env_value(Err(value)).unwrap_err();
        assert_eq!(error, SecretKeyError::NotUnicode);
        assert!(!format!("{error} {error:?}").contains("not-to-be-printed"));
    }

    #[test]
    fn the_refusal_names_the_variables_and_the_way_on() {
        let message = SecretKeyError::TooShort.to_string();
        assert!(message.contains("at least 32 bytes"), "{message}");
        assert!(message.contains("openssl rand -hex 32"), "{message}");
        assert!(message.contains(PREVIOUS_SECRET_KEY_VAR), "{message}");
    }

    #[test]
    fn debug_output_is_redacted() {
        let secret = parse(&"k".repeat(32)).unwrap();
        assert_eq!(format!("{secret:?}"), "SecretKey([REDACTED])");
    }

    #[test]
    fn a_previous_secret_of_any_length_is_accepted() {
        let previous = |value: &str| previous_from_env_value(Ok(value.to_owned()));
        assert_eq!(previous("x").as_deref(), Some("x"));
        assert_eq!(previous(" ").as_deref(), Some(" "));
    }

    #[test]
    fn an_empty_or_missing_previous_secret_is_unset() {
        assert_eq!(previous_from_env_value(Ok(String::new())), None);
        assert_eq!(previous_from_env_value(Err(VarError::NotPresent)), None);
    }
}
