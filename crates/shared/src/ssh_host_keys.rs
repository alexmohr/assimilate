// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The SSH host keys the server pins per host and port: what a scan of a host
//! finds, and the request that pins it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

/// The key a host presents on its SSH port, next to the one pinned for that
/// host and port. The scan endpoint answers with it, and so does every
/// request refused with 409 because the host is not pinned or presents
/// another key than the pinned one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct SshHostKeyScan {
    /// The host that was scanned.
    pub ssh_host: String,
    /// Its SSH port.
    pub ssh_port: u16,
    /// The key it presents, as an OpenSSH public key line without comment.
    pub host_key: String,
    /// The `SHA256:` fingerprint of `host_key`, as `ssh-keygen -l` shows it.
    pub fingerprint: String,
    /// The fingerprint of the key pinned for the host and port, if one is.
    pub pinned_fingerprint: Option<String>,
}

/// How a scanned key stands against the pinned one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyStanding {
    /// No key is pinned for the host and port yet.
    Unpinned,
    /// The host presents the pinned key.
    Pinned,
    /// The host presents another key than the pinned one: a reinstall, or a
    /// man-in-the-middle.
    Changed,
}

impl SshHostKeyScan {
    /// How the presented key stands against the pinned one.
    #[must_use]
    pub fn standing(&self) -> HostKeyStanding {
        match &self.pinned_fingerprint {
            None => HostKeyStanding::Unpinned,
            Some(pinned) if *pinned == self.fingerprint => HostKeyStanding::Pinned,
            Some(_) => HostKeyStanding::Changed,
        }
    }
}

/// Request to scan the key a host presents, without pinning it.
#[derive(Debug, Clone, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct ScanSshHostKeyRequest {
    /// Hostname or IP address to scan.
    pub ssh_host: String,
    /// SSH port; 22 when left out.
    #[serde(default)]
    #[ts(optional)]
    pub ssh_port: Option<u16>,
}

/// Request to pin a host key for a host and port, replacing any pinned
/// before.
#[derive(Debug, Clone, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct PinSshHostKeyRequest {
    /// Hostname or IP address the key is pinned for.
    pub ssh_host: String,
    /// SSH port; 22 when left out.
    #[serde(default)]
    #[ts(optional)]
    pub ssh_port: Option<u16>,
    /// The key to pin, as an OpenSSH public key line (`ssh-ed25519 AAAA...`).
    pub host_key: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(pinned: Option<&str>) -> SshHostKeyScan {
        SshHostKeyScan {
            ssh_host: "nas.lan".to_owned(),
            ssh_port: 22,
            host_key: "ssh-ed25519 AAAA".to_owned(),
            fingerprint: "SHA256:now".to_owned(),
            pinned_fingerprint: pinned.map(str::to_owned),
        }
    }

    #[test]
    fn a_scan_says_whether_the_key_is_pinned_or_changed() {
        assert_eq!(scan(None).standing(), HostKeyStanding::Unpinned);
        assert_eq!(scan(Some("SHA256:now")).standing(), HostKeyStanding::Pinned);
        assert_eq!(
            scan(Some("SHA256:before")).standing(),
            HostKeyStanding::Changed
        );
    }

    #[test]
    fn a_request_without_a_port_leaves_it_to_the_default() {
        let request: PinSshHostKeyRequest =
            serde_json::from_str(r#"{"ssh_host":"nas.lan","host_key":"ssh-ed25519 AAAA"}"#)
                .unwrap();
        assert_eq!(request.ssh_port, None);
        let request: ScanSshHostKeyRequest =
            serde_json::from_str(r#"{"ssh_host":"nas.lan","ssh_port":2222}"#).unwrap();
        assert_eq!(request.ssh_port, Some(2222));
    }
}
