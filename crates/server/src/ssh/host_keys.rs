// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The SSH host key pinned for each host and port the server logs in to.
//!
//! Every connection the server opens itself (testing a host, deploying a key
//! or the agent, browsing folders, shutting a host down, editing an
//! append-only login) checks the host's key before it sends anything. A
//! repository host's own pinned key is checked where the caller has one;
//! everything else is checked against the key an admin pinned here for the
//! host and port. A host with no pinned key is not logged in to at all: the
//! caller gets [`SshError::HostKey`] with the key the host presents, for an
//! admin to confirm and pin. Reverse tunnels keep their own pinned key and
//! do not come through here.
//!
//! The pins live in the `ssh_host_keys` table; this module keeps them in
//! memory so that the many places that connect need no database handle. They
//! are loaded at startup and updated whenever one is pinned.

use std::{
    collections::HashMap,
    fmt,
    str::FromStr,
    sync::{LazyLock, PoisonError, RwLock},
    time::Duration,
};

use shared::ssh_host_keys::{HostKeyStanding, SshHostKeyScan};
use ssh_key::{Algorithm, PublicKey};

use super::{SshError, keys::fingerprint, scan_host_key};

type Pins = HashMap<(String, u16), String>;

static PINNED: LazyLock<RwLock<Pins>> = LazyLock::new(Default::default);

/// Host names are not case sensitive; ports are part of the address.
fn address(host: &str, port: u16) -> (String, u16) {
    (host.to_lowercase(), port)
}

/// Records `host_key` as the key pinned for `host` and `port`.
pub fn remember(host: &str, port: u16, host_key: &str) {
    PINNED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(address(host, port), host_key.trim().to_owned());
}

/// Records every pin in `pins`, as loaded from the database at startup.
pub fn remember_all(pins: impl IntoIterator<Item = (String, u16, String)>) {
    let mut current = PINNED.write().unwrap_or_else(PoisonError::into_inner);
    current.extend(
        pins.into_iter()
            .map(|(host, port, key)| (address(&host, port), key.trim().to_owned())),
    );
}

/// Forgets the key pinned for `host` and `port`, for a test that needs a host
/// nothing pinned.
#[cfg(test)]
pub(crate) fn forget(host: &str, port: u16) {
    PINNED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&address(host, port));
}

/// The key pinned for `host` and `port`, if one is.
#[must_use]
pub fn pinned(host: &str, port: u16) -> Option<String> {
    PINNED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&address(host, port))
        .cloned()
}

/// Why a host key cannot be pinned.
#[derive(Debug, thiserror::Error)]
pub enum InvalidHostKey {
    /// The text spans more than one line or holds another control character,
    /// so it could add a second entry to a `known_hosts` file.
    #[error("must be a single line without control characters")]
    NotOneLine,
    /// The text is not an OpenSSH public key.
    #[error("must be an OpenSSH public key such as 'ssh-ed25519 AAAA...': {0}")]
    NotAKey(String),
    /// The key's algorithm is not one SSH host keys are known to use.
    #[error("uses an SSH key algorithm that is not supported")]
    UnknownAlgorithm,
    /// The line holds a second key after the first.
    #[error("must hold exactly one key")]
    MoreThanOneKey,
}

/// An SSH host key in the form it is stored, pinned and compared in: the
/// OpenSSH `algorithm base64` text, without a comment and with a single
/// space between the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    line: String,
    fingerprint: String,
}

impl HostKey {
    /// The normalised `algorithm base64` text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.line
    }

    /// The key's `SHA256:` fingerprint.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The key two space separated fields hold, if they are one.
    fn key_of(algorithm: &str, data: &str) -> Result<PublicKey, InvalidHostKey> {
        PublicKey::from_openssh(&format!("{algorithm} {data}"))
            .map_err(|e| InvalidHostKey::NotAKey(e.to_string()))
    }
}

impl FromStr for HostKey {
    type Err = InvalidHostKey;

    /// Parses an OpenSSH public key line, as `ssh-keyscan` or a `.pub` file
    /// gives it: surrounding whitespace, runs of spaces between the fields and
    /// a trailing comment are dropped, the comment unless it is itself a key.
    fn from_str(line: &str) -> Result<Self, Self::Err> {
        let line = line.trim();
        if line.chars().any(char::is_control) {
            return Err(InvalidHostKey::NotOneLine);
        }
        let fields: Vec<&str> = line.split(' ').filter(|field| !field.is_empty()).collect();
        let [algorithm, data, comment @ ..] = fields.as_slice() else {
            return Err(InvalidHostKey::NotAKey(
                "expected an algorithm and a base64 key".to_owned(),
            ));
        };
        let mut key = Self::key_of(algorithm, data)?;
        if matches!(key.algorithm(), Algorithm::Other(_)) {
            return Err(InvalidHostKey::UnknownAlgorithm);
        }
        if comment
            .windows(2)
            .any(|pair| matches!(pair, [a, d] if Self::key_of(a, d).is_ok()))
        {
            return Err(InvalidHostKey::MoreThanOneKey);
        }
        key.set_comment("");
        let line = key
            .to_openssh()
            .map_err(|e| InvalidHostKey::NotAKey(e.to_string()))?;
        Ok(Self {
            line,
            fingerprint: fingerprint(&key),
        })
    }
}

impl fmt::Display for HostKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line)
    }
}

/// The key `line` holds, as it is pinned: an OpenSSH public key line without
/// its comment, and its `SHA256:` fingerprint.
///
/// # Errors
///
/// Returns [`InvalidHostKey`] when `line` is not a single OpenSSH public key.
pub fn normalize(line: &str) -> Result<(String, String), InvalidHostKey> {
    let key: HostKey = line.parse()?;
    Ok((key.line, key.fingerprint))
}

/// The fingerprint of a stored key line, if it is one.
pub(crate) fn fingerprint_of(line: &str) -> Option<String> {
    normalize(line).ok().map(|(_, fingerprint)| fingerprint)
}

/// Connects to `host` without logging in and reports the key it presents,
/// next to the one pinned for it.
///
/// # Errors
///
/// Returns [`SshError::Connection`] when the host does not answer SSH or
/// presents no plain public key.
pub async fn scan(host: &str, port: u16) -> Result<SshHostKeyScan, SshError> {
    scan_against(host, port, pinned(host, port).as_deref()).await
}

/// [`scan`], next to `pinned` instead of the key pinned for the host and
/// port: for a reverse tunnel, which keeps a pinned key of its own.
///
/// # Errors
///
/// As [`scan`].
pub async fn scan_against(
    host: &str,
    port: u16,
    pinned: Option<&str>,
) -> Result<SshHostKeyScan, SshError> {
    let presented = scan_host_key(host, port).await?;
    let (host_key, fingerprint) =
        normalize(&presented).map_err(|e| SshError::Connection(format!("{host}:{port}: {e}")))?;
    Ok(SshHostKeyScan {
        ssh_host: host.to_owned(),
        ssh_port: port,
        host_key,
        fingerprint,
        pinned_fingerprint: pinned.and_then(fingerprint_of),
    })
}

/// The key `host` presents, provided it is the one pinned for it: the key a
/// new repository on the host is pinned to, so that borg trusts only what an
/// admin confirmed.
///
/// # Errors
///
/// Returns [`SshError::HostKey`] when the host is not pinned or presents
/// another key, and [`SshError::Connection`] when it does not answer SSH.
pub async fn confirmed(host: &str, port: u16) -> Result<String, SshError> {
    let scan = scan(host, port).await?;
    match scan.standing() {
        HostKeyStanding::Pinned => Ok(scan.host_key),
        HostKeyStanding::Unpinned | HostKeyStanding::Changed => {
            Err(SshError::HostKey(Box::new(scan)))
        }
    }
}

/// How long [`check_pinned`] waits for a host to present its key.
const PIN_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Checks before a long-running job that `host` is pinned, so that an admin
/// can confirm its key while still at the request, rather than find the job
/// failed later. A host that does not answer is let through: the job's own
/// connection reports that, and so does one that does not present its key
/// within [`PIN_CHECK_TIMEOUT`], so that the request still answers promptly.
///
/// # Errors
///
/// Returns the host's scan when it is reachable and not pinned.
pub async fn check_pinned(host: &str, port: u16) -> Result<(), Box<SshHostKeyScan>> {
    if pinned(host, port).is_some() {
        return Ok(());
    }
    check_presents_pinned(host, port).await
}

/// Checks before settings that have the server log in to `host` in the
/// background, where nobody can confirm a key, are saved, that `host` is
/// pinned and still presents the pinned key: unlike [`check_pinned`], a
/// pinned host is asked for its key too, so that a changed one is confirmed
/// while an admin is at the request. A host that does not answer, or not
/// within [`PIN_CHECK_TIMEOUT`], is let through: a machine that is shut down
/// until a backup wakes it is often asleep when its settings are saved, and
/// the background step refuses it later if its key is not pinned by then.
///
/// # Errors
///
/// Returns the host's scan when it is reachable and not pinned, or presents
/// another key than the pinned one.
pub async fn check_presents_pinned(host: &str, port: u16) -> Result<(), Box<SshHostKeyScan>> {
    let Ok(refused) = tokio::time::timeout(PIN_CHECK_TIMEOUT, refusal(host, port)).await else {
        return Ok(());
    };
    match refused {
        SshError::HostKey(scan) => Err(scan),
        SshError::Connection(_)
        | SshError::Auth(_)
        | SshError::Sftp(_)
        | SshError::Exec(_)
        | SshError::PublicKeyNotFound(_)
        | SshError::Io(_)
        | SshError::ServerUrl(_) => Ok(()),
    }
}

/// Why the server will not log in to `host`: it is not pinned, or presents
/// another key than the pinned one. The host is scanned for the key it
/// presents, so that an admin can confirm it.
pub(crate) async fn refusal(host: &str, port: u16) -> SshError {
    match scan(host, port).await {
        Ok(scan) => refusal_of(scan),
        Err(e) => e,
    }
}

fn refusal_of(scan: SshHostKeyScan) -> SshError {
    match scan.standing() {
        HostKeyStanding::Unpinned | HostKeyStanding::Changed => SshError::HostKey(Box::new(scan)),
        // The key changed back between the refused connection and the scan.
        HostKeyStanding::Pinned => SshError::Connection(format!(
            "{}:{}: the host key changed while connecting; try again",
            scan.ssh_host, scan.ssh_port
        )),
    }
}

/// The message a refused connection reports.
#[must_use]
pub fn refusal_message(scan: &SshHostKeyScan) -> String {
    let SshHostKeyScan {
        ssh_host,
        ssh_port,
        fingerprint,
        pinned_fingerprint,
        ..
    } = scan;
    match (scan.standing(), pinned_fingerprint) {
        (HostKeyStanding::Changed, Some(pinned)) => format!(
            "the SSH host key of {ssh_host}:{ssh_port} changed: it presents {fingerprint}, but \
             {pinned} is pinned. Pin the new key only if you know why it changed"
        ),
        (HostKeyStanding::Unpinned | HostKeyStanding::Changed | HostKeyStanding::Pinned, _) => {
            format!(
                "the SSH host key of {ssh_host}:{ssh_port} is not pinned yet; it presents \
                 {fingerprint}. Confirm the fingerprint and pin it to connect"
            )
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh ed25519 public key line.
    pub(crate) fn key_line() -> String {
        crate::test_support::generate_ed25519_key()
            .public_key()
            .to_openssh()
            .unwrap()
    }

    #[test]
    fn a_pin_is_found_by_host_in_any_case_and_by_port() {
        let key = key_line();
        remember("Pin-Case.lan", 2201, &format!("{key}\n"));
        assert_eq!(pinned("pin-case.LAN", 2201), Some(key.clone()));
        assert_eq!(pinned("pin-case.lan", 22), None);

        let other = key_line();
        remember_all([("pin-case.lan".to_owned(), 2201, other.clone())]);
        assert_eq!(pinned("pin-case.lan", 2201), Some(other));
    }

    #[test]
    fn a_key_is_pinned_without_its_comment() {
        let key = key_line();
        let (pinned_line, fingerprint) = normalize(&format!("  {key} root@nas \n")).unwrap();
        assert_eq!(pinned_line, key);
        assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
        assert!(normalize("ssh-ed25519 not-base64").is_err());
        assert!(normalize("").is_err());
    }

    #[test]
    fn a_host_key_is_stored_without_its_comment_and_extra_whitespace() {
        let key = key_line();
        let (algorithm, data) = key.split_once(' ').unwrap();
        for line in [
            key.clone(),
            format!("{key} root@nas"),
            format!("  {algorithm}   {data}   root@nas  more words \n"),
            format!("{key} @cert-authority * {algorithm}"),
        ] {
            let parsed: HostKey = line.parse().unwrap();
            assert_eq!(parsed.as_str(), key, "{line:?}");
            assert_eq!(parsed.to_string(), key, "{line:?}");
            assert!(parsed.fingerprint().starts_with("SHA256:"), "{line:?}");
        }
    }

    #[test]
    fn garbage_an_empty_value_and_an_unknown_algorithm_are_refused() {
        // A well-formed key under a vendor algorithm name no SSH host key uses.
        let unknown =
            "foo@example.com \
             AAAAD2Zvb0BleGFtcGxlLmNvbQAAACB4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eA==";
        let (_, ed25519_data) = key_line()
            .split_once(' ')
            .map(|(a, d)| (a.to_owned(), d.to_owned()))
            .unwrap();
        for line in [
            "",
            "   ",
            "not a key",
            "ssh-ed25519",
            "ssh-ed25519 not-base64",
            &format!("ssh-rsa {ed25519_data}"),
        ] {
            assert!(
                matches!(line.parse::<HostKey>(), Err(InvalidHostKey::NotAKey(_))),
                "{line:?}"
            );
        }
        assert!(matches!(
            unknown.parse::<HostKey>(),
            Err(InvalidHostKey::UnknownAlgorithm)
        ));
    }

    #[test]
    fn a_line_break_or_a_second_key_is_refused() {
        let key = key_line();
        let other = key_line();
        for line in [
            format!("{key}\n{other}"),
            format!("{key}\n@cert-authority * {other}"),
            format!("{key}\r{other}"),
            format!("{key}\t{other}"),
            format!("{key}\0"),
        ] {
            assert!(
                matches!(line.parse::<HostKey>(), Err(InvalidHostKey::NotOneLine)),
                "{line:?}"
            );
        }
        for line in [
            format!("{key} {other}"),
            format!("{key} root@nas {other} x"),
        ] {
            assert!(
                matches!(line.parse::<HostKey>(), Err(InvalidHostKey::MoreThanOneKey)),
                "{line:?}"
            );
        }
    }

    #[test]
    fn each_refusal_says_what_the_key_must_be() {
        for error in [
            InvalidHostKey::NotOneLine,
            InvalidHostKey::NotAKey("bad".to_owned()),
            InvalidHostKey::UnknownAlgorithm,
            InvalidHostKey::MoreThanOneKey,
        ] {
            let message = error.to_string();
            assert!(
                message.starts_with("must ") || message.starts_with("uses "),
                "{message}"
            );
        }
    }

    fn scan_with(pinned_fingerprint: Option<&str>) -> SshHostKeyScan {
        SshHostKeyScan {
            ssh_host: "nas.lan".to_owned(),
            ssh_port: 22,
            host_key: key_line(),
            fingerprint: "SHA256:now".to_owned(),
            pinned_fingerprint: pinned_fingerprint.map(str::to_owned),
        }
    }

    #[test]
    fn a_host_that_is_not_pinned_or_changed_is_refused_with_its_key() {
        let unpinned = refusal_of(scan_with(None))
            .unless_refused(drop)
            .expect_err("an unpinned host is refused with its key");
        let message = refusal_message(&unpinned);
        assert!(message.contains("nas.lan:22 is not pinned"), "{message}");
        assert!(message.contains("SHA256:now"), "{message}");

        let changed = refusal_of(scan_with(Some("SHA256:before")))
            .unless_refused(drop)
            .expect_err("a changed key is refused with the new key");
        let message = refusal_message(&changed);
        assert!(message.contains("changed"), "{message}");
        assert!(message.contains("SHA256:before"), "{message}");

        assert!(matches!(
            refusal_of(scan_with(Some("SHA256:now"))),
            SshError::Connection(_)
        ));
    }

    /// A port nothing listens on: bound, then let go.
    async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    /// The key `open_session` refuses the test host on `port` for, if it does.
    async fn refused_at(port: u16) -> Option<Box<SshHostKeyScan>> {
        super::super::open_session("127.0.0.1", port, None)
            .await
            .err()?
            .unless_refused(drop)
            .err()
    }

    #[tokio::test]
    async fn a_scan_reports_the_presented_key_and_the_pinned_one() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        let presented = scan("127.0.0.1", server.port).await.unwrap();
        assert_eq!(presented.ssh_host, "127.0.0.1");
        assert_eq!(presented.ssh_port, server.port);
        assert!(presented.fingerprint.starts_with("SHA256:"));
        // The test server pins its own key, as an admin would have.
        assert_eq!(
            presented.pinned_fingerprint.as_deref(),
            Some(presented.fingerprint.as_str())
        );
        assert_eq!(
            pinned("127.0.0.1", server.port),
            Some(presented.host_key.clone())
        );

        forget("127.0.0.1", server.port);
        let unpinned = scan("127.0.0.1", server.port).await.unwrap();
        assert_eq!(unpinned.standing(), HostKeyStanding::Unpinned);
        server.shutdown().await;
    }

    #[tokio::test]
    async fn an_unpinned_host_is_not_logged_in_to() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        forget("127.0.0.1", server.port);

        let refused = refused_at(server.port)
            .await
            .expect("an unpinned host is refused");
        assert_eq!(refused.standing(), HostKeyStanding::Unpinned);
        assert_eq!(refused.ssh_port, server.port);
        server.shutdown().await;
    }

    #[tokio::test]
    async fn a_host_that_presents_another_key_than_the_pinned_one_is_refused() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        let other = key_line();
        remember("127.0.0.1", server.port, &other);

        let refused = refused_at(server.port)
            .await
            .expect("a changed key is refused");
        assert_eq!(refused.standing(), HostKeyStanding::Changed);
        assert_eq!(refused.pinned_fingerprint, fingerprint_of(&other));
        server.shutdown().await;
    }

    #[tokio::test]
    async fn a_pinned_host_is_connected_to() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        assert!(
            super::super::open_session("127.0.0.1", server.port, None)
                .await
                .is_ok()
        );
        server.shutdown().await;
    }

    #[tokio::test]
    async fn a_pinned_host_that_does_not_answer_is_a_connection_error_not_a_refusal() {
        let port = closed_port().await;
        remember("127.0.0.1", port, &key_line());

        let result = super::super::open_session("127.0.0.1", port, None).await;
        forget("127.0.0.1", port);
        let expected = format!("127.0.0.1:{port}: ");
        assert!(matches!(result, Err(SshError::Connection(m)) if m.starts_with(&expected)));
    }

    #[tokio::test]
    async fn a_repository_hosts_own_key_is_checked_instead_of_the_pin() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        let result = super::super::open_session("127.0.0.1", server.port, Some(key_line())).await;
        assert!(matches!(result, Err(SshError::Connection(_))));
        server.shutdown().await;
    }

    #[tokio::test]
    async fn a_job_is_held_back_only_for_a_reachable_unpinned_host() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        check_pinned("127.0.0.1", server.port).await.unwrap();

        forget("127.0.0.1", server.port);
        let refused = check_pinned("127.0.0.1", server.port).await.unwrap_err();
        assert_eq!(refused.standing(), HostKeyStanding::Unpinned);

        // A host that does not answer is left to the job to report.
        check_pinned("127.0.0.1", closed_port().await)
            .await
            .unwrap();
        server.shutdown().await;
    }

    #[tokio::test]
    async fn a_host_that_never_presents_a_key_does_not_hold_the_request() {
        // Bound but never accepting: the connection is made, as the system
        // queues it, but nothing ever answers on it.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        check_pinned("127.0.0.1", port).await.unwrap();
        drop(silent);
    }

    #[tokio::test]
    async fn a_new_repository_takes_the_key_only_once_it_is_pinned() {
        let server = crate::test_support::spawn_test_ssh_server().await;
        let key = confirmed("127.0.0.1", server.port).await.unwrap();
        assert_eq!(Some(key), pinned("127.0.0.1", server.port));

        forget("127.0.0.1", server.port);
        assert!(matches!(
            confirmed("127.0.0.1", server.port).await,
            Err(SshError::HostKey(_))
        ));
        assert!(matches!(
            confirmed("127.0.0.1", closed_port().await).await,
            Err(SshError::Connection(_))
        ));
        server.shutdown().await;
    }

    #[test]
    fn only_a_host_key_refusal_is_kept_from_the_fallback() {
        let answer = SshError::Auth("no".to_owned()).unless_refused(|e| e);
        assert_eq!(answer.unwrap(), "SSH authentication failed: no");

        let refused = SshError::HostKey(Box::new(scan_with(None))).unless_refused(|e| e);
        assert_eq!(refused.unwrap_err().ssh_host, "nas.lan");
    }
}
