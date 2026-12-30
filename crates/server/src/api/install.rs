// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a new host fetches to install the agent: the install scripts and, for
//! Linux, the agent binary the server carries. These routes are public. The
//! scripts hold no secrets, and the binary is the one anyone could build from
//! the source; a host proves itself later, with its enrollment token.

use std::path::Path;

use axum::{
    body::Body,
    extract::Query,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio_util::io::ReaderStream;

use super::deploy::agent_binary_dir;
use crate::error::ApiError;

const INSTALL_SH: &str = include_str!("install/install.sh");
const INSTALL_PS1: &str = include_str!("install/install.ps1");

/// How much of the binary is read at a time to hash it.
const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// What the scripts carry in place of the version, until the server fills it in.
const VERSION_PLACEHOLDER: &str = "@VERSION@";

/// The operating systems the server itself carries an agent for.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadOs {
    /// Linux hosts. The macOS agent comes from the GitHub release.
    Linux,
    /// Windows hosts, for an agent that updates itself. The install script
    /// takes the package from the GitHub release.
    Windows,
}

/// The Windows package the server carries: the agent with its borg, as one
/// zip. Unlike the Linux binaries it is not named `agent-<arch>`, which is
/// what a deploy over SSH looks for.
pub(crate) const WINDOWS_PACKAGE: &str = "windows-agent-x86_64.zip";
/// The minisign signature CI stages beside it.
pub(crate) const WINDOWS_PACKAGE_SIGNATURE: &str = "windows-agent-x86_64.zip.minisig";

/// The CPU architectures the server carries an agent for.
#[derive(Debug, Clone, Copy, Deserialize)]
pub enum DownloadArch {
    /// 64-bit x86.
    #[serde(rename = "x86_64")]
    X86_64,
    /// 64-bit ARM.
    #[serde(rename = "aarch64")]
    Aarch64,
}

/// Query parameters of the agent download.
#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    /// The operating system of the host.
    pub os: DownloadOs,
    /// The CPU architecture of the host.
    pub arch: DownloadArch,
}

impl DownloadQuery {
    /// The name of the build in the agent binary directory, when there is one
    /// for the host at all.
    const fn file_name(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (DownloadOs::Linux, DownloadArch::X86_64) => Some("agent-x86_64"),
            (DownloadOs::Linux, DownloadArch::Aarch64) => Some("agent-aarch64"),
            (DownloadOs::Windows, DownloadArch::X86_64) => Some(WINDOWS_PACKAGE),
            (DownloadOs::Windows, DownloadArch::Aarch64) => None,
        }
    }

    /// The name of the build's minisign signature, which CI stages beside it.
    const fn signature_name(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (DownloadOs::Linux, DownloadArch::X86_64) => Some("agent-x86_64.minisig"),
            (DownloadOs::Linux, DownloadArch::Aarch64) => Some("agent-aarch64.minisig"),
            (DownloadOs::Windows, DownloadArch::X86_64) => Some(WINDOWS_PACKAGE_SIGNATURE),
            (DownloadOs::Windows, DownloadArch::Aarch64) => None,
        }
    }
}

fn script_response(script: &str, content_type: &'static str) -> Response {
    let body = script.replace(VERSION_PLACEHOLDER, env!("APP_VERSION"));
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            // The script names the release this server was built from.
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        body,
    )
        .into_response()
}

/// The shell install script for Linux and macOS.
#[must_use]
pub fn install_sh() -> Response {
    script_response(INSTALL_SH, "text/x-shellscript; charset=utf-8")
}

/// The PowerShell install script for Windows.
#[must_use]
pub fn install_ps1() -> Response {
    script_response(INSTALL_PS1, "text/plain; charset=utf-8")
}

/// The agent binary for `query` in `dir`, opened for reading.
async fn open_agent(dir: &Path, query: &DownloadQuery) -> Result<(tokio::fs::File, u64), ApiError> {
    let not_found =
        || ApiError::NotFound("this server carries no agent for that architecture".to_owned());
    let file = tokio::fs::File::open(dir.join(query.file_name().ok_or_else(not_found)?))
        .await
        .map_err(|_| not_found())?;
    let length = file.metadata().await.map_err(|_| not_found())?.len();
    Ok((file, length))
}

/// The agent binary in `dir`, streamed, not read into memory: anyone can ask for it.
async fn agent_response(dir: &Path, query: &DownloadQuery) -> Result<Response, ApiError> {
    let (file, length) = open_agent(dir, query).await?;
    Ok((
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_LENGTH, HeaderValue::from(length)),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

/// The SHA-256 of the agent binary in `dir`, in `sha256sum` format, hashed in chunks.
async fn agent_sha256(dir: &Path, query: &DownloadQuery) -> Result<String, ApiError> {
    use std::fmt::Write as _;

    let (mut file, _length) = open_agent(dir, query).await?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let read = file
            .read(&mut chunk)
            .await
            .map_err(|e| ApiError::Internal(format!("could not read the agent binary: {e}")))?;
        let Some(bytes) = chunk.get(..read).filter(|bytes| !bytes.is_empty()) else {
            break;
        };
        hasher.update(bytes);
    }
    let hex = hasher.finalize().iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    });
    Ok(format!("{hex}  assimilate-agent\n"))
}

/// The agent binary this server carries, for the install script to download.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the server has no agent for the architecture.
pub async fn download_agent(Query(query): Query<DownloadQuery>) -> Result<Response, ApiError> {
    agent_response(&agent_binary_dir().await, &query).await
}

/// The SHA-256 of that binary, in `sha256sum` format.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the server has no agent for the architecture, or
/// [`ApiError::Internal`] if reading it fails.
pub async fn download_agent_sha256(Query(query): Query<DownloadQuery>) -> Result<String, ApiError> {
    agent_sha256(&agent_binary_dir().await, &query).await
}

/// The minisign signature of the agent binary for `query` in `dir`. The
/// server cannot make one: CI signs builds with a key the server never holds,
/// and agents check the signature against the release key their host pins.
async fn agent_signature(dir: &Path, query: &DownloadQuery) -> Result<String, ApiError> {
    let not_found =
        || ApiError::NotFound("this server carries no signature for that architecture".to_owned());
    tokio::fs::read_to_string(dir.join(query.signature_name().ok_or_else(not_found)?))
        .await
        .map_err(|_| not_found())
}

/// The minisign signature of the agent binary this server carries.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the server has no signature for the
/// architecture.
pub async fn download_agent_signature(
    Query(query): Query<DownloadQuery>,
) -> Result<String, ApiError> {
    agent_signature(&agent_binary_dir().await, &query).await
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::*;

    async fn body_of(response: Response) -> String {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn the_scripts_name_the_servers_release() {
        let sh = body_of(install_sh()).await;
        let ps1 = body_of(install_ps1()).await;

        for script in [sh, ps1] {
            assert!(
                script.contains(&format!("'{}'", env!("APP_VERSION")))
                    || script.contains(&format!("\"{}\"", env!("APP_VERSION")))
            );
        }
    }

    #[tokio::test]
    async fn the_scripts_are_served_as_text() {
        let response = install_sh();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/x-shellscript; charset=utf-8"
        );
    }

    #[test]
    fn the_scripts_still_hold_the_version_placeholder_to_replace() {
        assert!(INSTALL_SH.contains(VERSION_PLACEHOLDER));
        assert!(INSTALL_PS1.contains(VERSION_PLACEHOLDER));
    }

    #[test]
    fn an_architecture_maps_to_the_binary_the_deploy_stages() {
        let file_name = |arch| {
            DownloadQuery {
                os: DownloadOs::Linux,
                arch,
            }
            .file_name()
        };
        assert_eq!(file_name(DownloadArch::X86_64), Some("agent-x86_64"));
        assert_eq!(file_name(DownloadArch::Aarch64), Some("agent-aarch64"));
    }

    fn x86_64() -> DownloadQuery {
        DownloadQuery {
            os: DownloadOs::Linux,
            arch: DownloadArch::X86_64,
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;

        Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut acc, b| {
                let _ = write!(acc, "{b:02x}");
                acc
            })
    }

    #[tokio::test]
    async fn the_agent_is_streamed_with_its_length() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("agent-x86_64"), b"agent bytes")
            .await
            .unwrap();

        let response = agent_response(dir.path(), &x86_64()).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_LENGTH).unwrap(),
            "11"
        );
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(body_of(response).await, "agent bytes");
    }

    #[tokio::test]
    async fn the_checksum_is_in_sha256sum_format_and_covers_a_file_larger_than_a_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = vec![7u8; HASH_CHUNK_BYTES * 2 + 1];
        tokio::fs::write(dir.path().join("agent-aarch64"), &bytes)
            .await
            .unwrap();
        let query = DownloadQuery {
            os: DownloadOs::Linux,
            arch: DownloadArch::Aarch64,
        };

        let line = agent_sha256(dir.path(), &query).await.unwrap();

        assert_eq!(line, format!("{}  assimilate-agent\n", sha256_hex(&bytes)));
    }

    #[tokio::test]
    async fn an_architecture_the_server_does_not_carry_is_not_found() {
        let dir = tempfile::tempdir().unwrap();

        let download = agent_response(dir.path(), &x86_64()).await;
        let checksum = agent_sha256(dir.path(), &x86_64()).await;

        assert!(matches!(download, Err(ApiError::NotFound(_))));
        assert!(matches!(checksum, Err(ApiError::NotFound(_))));
    }

    #[tokio::test]
    async fn the_signature_is_served_when_the_server_carries_one() {
        let dir = tempfile::tempdir().unwrap();
        let signature = "untrusted comment: signature\nRWQ...\n";
        tokio::fs::write(dir.path().join("agent-x86_64.minisig"), signature)
            .await
            .unwrap();

        assert_eq!(
            agent_signature(dir.path(), &x86_64()).await.unwrap(),
            signature
        );
    }

    #[tokio::test]
    async fn the_windows_package_is_served_with_its_signature() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(WINDOWS_PACKAGE), b"package")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join(WINDOWS_PACKAGE_SIGNATURE), "signature")
            .await
            .unwrap();
        let windows = |arch| DownloadQuery {
            os: DownloadOs::Windows,
            arch,
        };

        let package = agent_response(dir.path(), &windows(DownloadArch::X86_64))
            .await
            .unwrap();
        assert_eq!(body_of(package).await, "package");
        assert_eq!(
            agent_signature(dir.path(), &windows(DownloadArch::X86_64))
                .await
                .unwrap(),
            "signature"
        );
        // There is no agent for Windows on ARM.
        let arm = windows(DownloadArch::Aarch64);
        assert!(matches!(
            agent_response(dir.path(), &arm).await,
            Err(ApiError::NotFound(_))
        ));
        assert!(matches!(
            agent_signature(dir.path(), &arm).await,
            Err(ApiError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_missing_signature_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("agent-x86_64"), b"agent")
            .await
            .unwrap();

        let missing = agent_signature(dir.path(), &x86_64()).await;

        assert!(
            matches!(
                &missing,
                Err(ApiError::NotFound(message)) if message.contains("no signature")
            ),
            "{missing:?}"
        );
    }

    #[tokio::test]
    async fn each_architecture_has_its_own_signature() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("agent-aarch64.minisig"), "arm signature")
            .await
            .unwrap();
        let aarch64 = DownloadQuery {
            os: DownloadOs::Linux,
            arch: DownloadArch::Aarch64,
        };

        assert_eq!(
            agent_signature(dir.path(), &aarch64).await.unwrap(),
            "arm signature"
        );
        assert!(matches!(
            agent_signature(dir.path(), &x86_64()).await,
            Err(ApiError::NotFound(_))
        ));
    }

    /// The handler reads the signature from the server's agent binary
    /// directory, which carries none for ARM beside the test binary.
    #[tokio::test]
    async fn the_signature_download_reads_the_agent_binary_directory() {
        let missing = download_agent_signature(Query(DownloadQuery {
            os: DownloadOs::Linux,
            arch: DownloadArch::Aarch64,
        }))
        .await;

        assert!(
            matches!(&missing, Err(ApiError::NotFound(message)) if message.contains("no signature")),
            "{missing:?}"
        );
    }

    #[test]
    fn the_install_script_sets_the_updater_up_without_touching_the_hosts_policy() {
        assert!(INSTALL_SH.contains("ExecStart=$LINUX_BIN apply-update"));
        assert!(INSTALL_SH.contains("PathExists=$LINUX_UPDATE_DIR/request"));
        assert!(INSTALL_SH.contains("install -d -m 0700 -o root -g root \"$LINUX_UPDATE_DIR\""));
        assert!(INSTALL_SH.contains("systemctl enable --now assimilate-agent-update.path"));
        let writes_policy = INSTALL_SH
            .lines()
            .any(|line| !line.trim_start().starts_with('#') && line.contains("/etc/assimilate/"));
        assert!(!writes_policy);
    }

    /// The virtual machine helper runs as root, so a host gets it only when
    /// whoever runs the script asks for it.
    #[test]
    fn the_install_script_adds_the_virtual_machine_helper_only_on_request() {
        let on_request = "if [ -n \"$VM_HELPER_USER\" ]; then\n        \"$LINUX_BIN\" \
                          install-vm-helper --user \"$VM_HELPER_USER\"\n    else\n        \
                          \"$LINUX_BIN\" install-vm-helper --refresh\n    fi";
        assert!(INSTALL_SH.contains(on_request));
        assert!(INSTALL_SH.contains(
            "[ -z \"$VM_HELPER_USER\" ] || systemctl enable --now assimilate-agent-vm.socket"
        ));
    }
}
