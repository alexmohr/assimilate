// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The SSH user, host and path that locate a borg repository, each checked
//! to hold only what may safely go into `ssh://user@host:port/path`.
//!
//! Borg hands `user@host` to `ssh` as an argument of its own, so a user that
//! starts with `-` would be read as an `ssh` option (`-oProxyCommand=...`).
//! The user is therefore limited to the characters a login name uses, the
//! host to a host name or an IP address, and the path to text without
//! control characters.

use std::{borrow::Cow, fmt, net::IpAddr, str::FromStr};

use crate::types::repo_url;

/// The longest host name DNS allows, in bytes.
const MAX_HOSTNAME_LEN: usize = 253;

/// The longest label (the text between two dots) DNS allows, in bytes.
const MAX_LABEL_LEN: usize = 63;

/// The part of a repository address that failed to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RepoAddressError {
    /// The SSH user holds a character other than a letter, digit, `.`, `_`
    /// or `-`, starts with `-`, or is empty.
    #[error("ssh_user {}", Self::USER_RULE)]
    InvalidUser,
    /// The SSH host is neither a host name nor an IP address.
    #[error("ssh_host {}", Self::HOST_RULE)]
    InvalidHost,
    /// The repository path is empty or holds a control character.
    #[error("repo_path {}", Self::PATH_RULE)]
    InvalidPath,
}

impl RepoAddressError {
    const USER_RULE: &str =
        "may only contain letters, digits, '.', '_' and '-', and must not start with '-'";
    const HOST_RULE: &str = "must be a host name or an IP address";
    const PATH_RULE: &str = "must not be empty or contain control characters";

    /// The request field the error is about.
    #[must_use]
    pub const fn field(self) -> &'static str {
        match self {
            Self::InvalidUser => "ssh_user",
            Self::InvalidHost => "ssh_host",
            Self::InvalidPath => "repo_path",
        }
    }

    /// What the field must look like, without the field's name.
    #[must_use]
    pub const fn rule(self) -> &'static str {
        match self {
            Self::InvalidUser => Self::USER_RULE,
            Self::InvalidHost => Self::HOST_RULE,
            Self::InvalidPath => Self::PATH_RULE,
        }
    }
}

/// The login name borg connects to a repository host as: letters, digits,
/// `.`, `_` and `-`, not starting with `-`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshUser(String);

impl FromStr for SshUser {
    type Err = RepoAddressError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
        let valid = !value.is_empty() && !value.starts_with('-') && value.chars().all(allowed);
        valid
            .then(|| Self(value.to_owned()))
            .ok_or(RepoAddressError::InvalidUser)
    }
}

/// The repository host: an IPv4 or IPv6 address, or a host name of dot
/// separated labels.
///
/// A label may hold letters, digits, `-` and `_`, and does not start or end
/// with `-`. `_` is not part of the DNS host name rules, but container and
/// Compose service names use it and it cannot change how `ssh` reads its
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshHost {
    text: String,
    ip: Option<IpAddr>,
}

impl SshHost {
    /// The checked text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The host as it goes into a URL's authority: an IPv6 address in
    /// brackets, so that its colons are not read as the port separator, and
    /// anything else as it is.
    #[must_use]
    pub fn url_host(&self) -> Cow<'_, str> {
        match self.ip {
            Some(IpAddr::V6(_)) => Cow::Owned(format!("[{}]", self.text)),
            Some(IpAddr::V4(_)) | None => Cow::Borrowed(&self.text),
        }
    }

    fn is_label(label: &str) -> bool {
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        (1..=MAX_LABEL_LEN).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(allowed)
    }

    fn is_hostname(value: &str) -> bool {
        value.len() <= MAX_HOSTNAME_LEN && value.split('.').all(Self::is_label)
    }
}

impl FromStr for SshHost {
    type Err = RepoAddressError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let ip = value.parse::<IpAddr>().ok();
        (ip.is_some() || Self::is_hostname(value))
            .then(|| Self {
                text: value.to_owned(),
                ip,
            })
            .ok_or(RepoAddressError::InvalidHost)
    }
}

impl fmt::Display for SshHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// The repository's path on its host: any non-empty text without control
/// characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoPath(String);

impl FromStr for RepoPath {
    type Err = RepoAddressError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        (!value.is_empty() && !value.chars().any(char::is_control))
            .then(|| Self(value.to_owned()))
            .ok_or(RepoAddressError::InvalidPath)
    }
}

macro_rules! text_access {
    ($($name:ident),+) => {$(
        impl $name {
            /// The checked text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )+};
}

text_access!(SshUser, RepoPath);

/// Where a repository lives, every part checked: who to log in as, which
/// host, and the path on it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoLocation {
    /// The login name.
    pub ssh_user: SshUser,
    /// The host.
    pub ssh_host: SshHost,
    /// The path on the host.
    pub repo_path: RepoPath,
}

impl RepoLocation {
    /// Parses the three parts, reporting the first that is invalid in the
    /// order user, host, path.
    ///
    /// # Errors
    ///
    /// Returns the [`RepoAddressError`] of the first invalid part.
    pub fn parse(
        ssh_user: &str,
        ssh_host: &str,
        repo_path: &str,
    ) -> Result<Self, RepoAddressError> {
        Ok(Self {
            ssh_user: ssh_user.parse()?,
            ssh_host: ssh_host.parse()?,
            repo_path: repo_path.parse()?,
        })
    }

    /// The `ssh://` URL borg reaches the repository at on `ssh_port`, with an
    /// IPv6 host in brackets.
    #[must_use]
    pub fn url(&self, ssh_port: u16) -> String {
        repo_url(
            self.ssh_user.as_str(),
            &self.ssh_host.url_host(),
            ssh_port,
            self.repo_path.as_str(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::build_repo_url;

    #[test]
    fn a_login_name_is_a_user() {
        for user in [
            "borg",
            "root",
            "u1234",
            "backup.user",
            "back_up",
            "a-b",
            "x",
        ] {
            assert_eq!(user.parse::<SshUser>().unwrap().as_str(), user);
        }
    }

    #[test]
    fn a_user_that_ssh_would_read_as_an_option_or_that_breaks_the_url_is_refused() {
        for user in [
            "",
            "-oProxyCommand=touch /tmp/pwned;#",
            "-x",
            "borg@evil",
            "bo rg",
            "borg\n",
            "borg:22",
            "borg/x",
            "b\u{f3}rg",
        ] {
            assert_eq!(
                user.parse::<SshUser>(),
                Err(RepoAddressError::InvalidUser),
                "{user:?}"
            );
        }
    }

    #[test]
    fn host_names_and_ip_addresses_are_hosts() {
        for host in [
            "localhost",
            "demo",
            "backup.example.com",
            "u1234.your-storagebox.de",
            "borg_server",
            "10.0.0.9",
            "::1",
            "2001:db8::1",
            &"a".repeat(MAX_LABEL_LEN),
        ] {
            assert_eq!(host.parse::<SshHost>().unwrap().to_string(), host);
        }
    }

    #[test]
    fn anything_but_a_host_name_or_ip_address_is_refused() {
        let too_long = vec!["a".repeat(MAX_LABEL_LEN); 4].join(".");
        for host in [
            "",
            "-oProxyCommand=x",
            "host-",
            "-host",
            "a..b",
            ".example.com",
            "example.com.",
            "user@host",
            "host:22",
            "host name",
            "host\nname",
            "[::1]",
            &"a".repeat(MAX_LABEL_LEN.saturating_add(1)),
            &too_long,
        ] {
            assert_eq!(
                host.parse::<SshHost>(),
                Err(RepoAddressError::InvalidHost),
                "{host:?}"
            );
        }
    }

    #[test]
    fn a_path_is_any_text_without_control_characters() {
        for path in [
            "/backup/repos/a",
            "./repo",
            "relative/dir",
            "/srv/borg with space",
            "/\u{fc}",
        ] {
            assert_eq!(path.parse::<RepoPath>().unwrap().to_string(), path);
        }
        for path in [
            "",
            "/repo\n@cert-authority *",
            "/repo\r",
            "/repo\0",
            "/repo\t",
            "/\u{7f}",
        ] {
            assert_eq!(
                path.parse::<RepoPath>(),
                Err(RepoAddressError::InvalidPath),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_location_reports_its_first_invalid_part() {
        assert_eq!(
            RepoLocation::parse("-x", "-y", "\n"),
            Err(RepoAddressError::InvalidUser)
        );
        assert_eq!(
            RepoLocation::parse("borg", "-y", "\n"),
            Err(RepoAddressError::InvalidHost)
        );
        assert_eq!(
            RepoLocation::parse("borg", "host", "\n"),
            Err(RepoAddressError::InvalidPath)
        );
    }

    #[test]
    fn a_location_builds_the_repository_url() {
        let location = RepoLocation::parse("borg", "backup.example.com", "/srv/borg").unwrap();
        assert_eq!(
            location.url(2222),
            "ssh://borg@backup.example.com:2222/srv/borg"
        );
    }

    #[test]
    fn an_ipv6_host_is_bracketed_in_the_repository_url() {
        for (host, port, url) in [
            ("2001:db8::1", 22, "ssh://borg@[2001:db8::1]:22/srv/borg"),
            (
                "2001:db8::1",
                2222,
                "ssh://borg@[2001:db8::1]:2222/srv/borg",
            ),
            ("::1", 22, "ssh://borg@[::1]:22/srv/borg"),
            ("10.0.0.9", 22, "ssh://borg@10.0.0.9:22/srv/borg"),
            ("10.0.0.9", 2222, "ssh://borg@10.0.0.9:2222/srv/borg"),
            ("nas.lan", 2222, "ssh://borg@nas.lan:2222/srv/borg"),
        ] {
            let location = RepoLocation::parse("borg", host, "/srv/borg").unwrap();
            assert_eq!(location.url(port), url, "{host}");
            assert_eq!(
                build_repo_url("borg", host, port, "/srv/borg"),
                url,
                "{host}"
            );
            assert_eq!(location.ssh_host.as_str(), host);
        }
    }

    #[test]
    fn each_error_names_its_field_and_rule() {
        for error in [
            RepoAddressError::InvalidUser,
            RepoAddressError::InvalidHost,
            RepoAddressError::InvalidPath,
        ] {
            assert_eq!(
                error.to_string(),
                format!("{} {}", error.field(), error.rule())
            );
        }
    }
}
