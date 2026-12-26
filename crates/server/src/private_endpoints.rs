// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether the single sign-on provider and the S3 storage of offsite copies may be on the
//! server's own network.
//!
//! Only whoever runs the server can allow it, with an environment variable. It is no setting in
//! the web UI, since it would let anyone with an admin's session point the server at the
//! network behind it.

use std::{ffi::OsString, str::FromStr};

use crate::notifications::net::Reach;

/// The environment variable that allows it.
pub const PRIVATE_ENDPOINTS_VAR: &str = "ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS";

/// `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS` is set to something that is not a choice.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{PRIVATE_ENDPOINTS_VAR} must be `true` or `false`, not {0:?}")]
pub struct InvalidPrivateEndpoints(String);

/// Whether a single sign-on provider or an S3 endpoint may be at a private address.
///
/// Read once at startup with [`PrivateEndpoints::from_env`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PrivateEndpoints {
    /// Public addresses only.
    #[default]
    Refused,
    /// Private networks too.
    Allowed,
}

impl FromStr for PrivateEndpoints {
    type Err = InvalidPrivateEndpoints;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "true" => Ok(Self::Allowed),
            // Compose files and container templates pass a variable left blank as empty.
            "false" | "" => Ok(Self::Refused),
            other => Err(InvalidPrivateEndpoints(other.to_owned())),
        }
    }
}

impl PrivateEndpoints {
    /// Reads [`PRIVATE_ENDPOINTS_VAR`], and logs why when it cannot be used: the process exits
    /// with the error's `Debug` form, which says less than its message.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPrivateEndpoints`] if it is set to anything but `true`, `false` or
    /// nothing, so that a typo is noticed.
    pub fn from_env() -> Result<Self, InvalidPrivateEndpoints> {
        Self::from_env_value(std::env::var_os(PRIVATE_ENDPOINTS_VAR))
            .inspect_err(|error| tracing::error!("refusing to start: {error}"))
    }

    fn from_env_value(value: Option<OsString>) -> Result<Self, InvalidPrivateEndpoints> {
        value.map_or(Ok(Self::default()), |value| value.to_string_lossy().parse())
    }

    /// The addresses such an endpoint may be at.
    pub(crate) const fn reach(self) -> Reach {
        match self {
            Self::Refused => Reach::Public,
            Self::Allowed => Reach::PrivateNetworks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> Result<PrivateEndpoints, InvalidPrivateEndpoints> {
        PrivateEndpoints::from_env_value(Some(value.into()))
    }

    #[test]
    fn only_true_allows_private_endpoints() {
        assert_eq!(parse("true"), Ok(PrivateEndpoints::Allowed));
        for off in [
            parse("false"),
            parse(""),
            PrivateEndpoints::from_env_value(None),
        ] {
            assert_eq!(off, Ok(PrivateEndpoints::Refused));
        }
    }

    #[test]
    fn a_typo_is_an_error_that_names_the_variable() {
        for typo in ["True", "1", "yes", " true", "ture"] {
            let message = parse(typo).unwrap_err().to_string();
            assert_eq!(
                message,
                format!(
                    "ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS must be `true` or `false`, not {typo:?}"
                )
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_text_is_an_error() {
        use std::os::unix::ffi::OsStringExt as _;

        let value = OsString::from_vec(vec![b't', 0xFF]);
        assert!(PrivateEndpoints::from_env_value(Some(value)).is_err());
    }
}
