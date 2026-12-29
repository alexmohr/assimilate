// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the agent and the helper say to each other: one JSON document per
//! frame, each after its length.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use shared::vm::{
    DiscoveredVm, VmDomainConfig, VmSelectionMode, VmSnapshotConfig, VmSnapshotOutcome,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// The largest frame either side reads: room for the settings and outcomes
/// of thousands of domains, and little enough to hold in memory.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024;

/// The first frame of a connection, from the agent.
///
/// The two sides are the same binary, but not always the same build of it: a
/// helper that was busy during an update is still the old one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    /// The agent's version.
    pub version: String,
}

/// What the agent asks for, the second frame of a connection. Anything the
/// agent sends after it, or closing the connection, cancels the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// List the host's domains.
    Scan,
    /// Stage every domain the settings include, and keep the staging folder
    /// as it is until the connection closes.
    StageAll {
        /// How to stage them.
        settings: StageSettings,
    },
    /// Stage one domain.
    StageOne {
        /// Its libvirt name.
        domain: String,
        /// How to stage it.
        settings: StageSettings,
    },
    /// Stop what the connection asked for.
    Cancel,
}

/// How to stage domains, as the server has it configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageSettings {
    /// The folder the server expects the images in. Only compared with the
    /// one in the host's policy, which is the one used.
    pub staging_dir: String,
    /// Increments written before a fresh full image.
    pub full_interval: u32,
    /// Seconds one domain's snapshot may take.
    pub timeout_seconds: u32,
    /// Bytes a domain may occupy unless it has its own limit; zero for none.
    pub default_limit_bytes: u64,
    /// Which domains the per-domain flags select.
    pub selection: VmSelectionMode,
    /// Settings of single domains.
    pub domains: Vec<DomainSettings>,
}

/// The settings of one domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainSettings {
    /// Its libvirt name.
    pub name: String,
    /// Whether to stage it, when somebody decided.
    pub included: Option<bool>,
    /// Bytes it may occupy, when it has its own limit.
    pub limit_bytes: Option<u64>,
}

impl From<&VmSnapshotConfig> for StageSettings {
    fn from(config: &VmSnapshotConfig) -> Self {
        Self {
            staging_dir: config.staging_dir.clone(),
            full_interval: config.full_interval,
            timeout_seconds: config.timeout_seconds,
            default_limit_bytes: config.default_limit_bytes,
            selection: config.selection,
            domains: config
                .domains
                .iter()
                .map(|domain| DomainSettings {
                    name: domain.name.clone(),
                    included: domain.included,
                    limit_bytes: domain.limit_bytes,
                })
                .collect(),
        }
    }
}

impl From<StageSettings> for VmSnapshotConfig {
    fn from(settings: StageSettings) -> Self {
        Self {
            enabled: true,
            staging_dir: settings.staging_dir,
            full_interval: settings.full_interval,
            timeout_seconds: settings.timeout_seconds,
            default_limit_bytes: settings.default_limit_bytes,
            selection: settings.selection,
            domains: settings
                .domains
                .into_iter()
                .map(|domain| VmDomainConfig {
                    name: domain.name,
                    included: domain.included,
                    limit_bytes: domain.limit_bytes,
                })
                .collect(),
        }
    }
}

/// What the helper answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    /// To [`Hello`]: the versions match, go on.
    Welcome,
    /// To [`Hello`]: the helper is another version. It exits as soon as it
    /// has nothing left to do, so asking again reaches a new one.
    OutOfDate {
        /// The helper's version.
        version: String,
    },
    /// The host's domains.
    Scanned {
        /// Each of them; one the policy does not list is marked excluded.
        vms: Vec<DiscoveredVm>,
    },
    /// What staging did to each domain of the host. The staging folder stays
    /// as it is until the connection closes.
    StagedAll {
        /// One outcome per domain.
        outcomes: Vec<VmSnapshotOutcome>,
    },
    /// What staging did to the one domain asked for.
    StagedOne {
        /// Its outcome.
        outcome: VmSnapshotOutcome,
    },
    /// The host does not allow the request, or it makes no sense.
    Refused {
        /// Why.
        reason: String,
    },
    /// The request is allowed, but could not be carried out.
    Failed {
        /// Why.
        reason: String,
    },
}

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The connection failed or was closed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The frame is larger than [`MAX_FRAME_BYTES`].
    #[error("a message of {0} bytes is larger than the {MAX_FRAME_BYTES} allowed")]
    TooLarge(usize),
    /// The frame is not the document it should be.
    #[error("a message could not be read: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Reads one frame.
pub async fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<T, FrameError> {
    let length = reader.read_u32().await?;
    let size = usize::try_from(length).unwrap_or(usize::MAX);
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(size));
    }
    let mut body = vec![0; size];
    reader.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

/// Writes one frame.
pub async fn write_frame<T: Serialize + Sync>(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> Result<(), FrameError> {
    let body = serde_json::to_vec(message)?;
    let length = u32::try_from(body.len())
        .ok()
        .filter(|length| *length <= MAX_FRAME_BYTES)
        .ok_or(FrameError::TooLarge(body.len()))?;
    writer.write_u32(length).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use shared::vm::VmSnapshotConfig;

    use super::*;

    async fn round_trip<T: Serialize + DeserializeOwned + Sync>(message: &T) -> T {
        let mut wire = Vec::new();
        write_frame(&mut wire, message).await.unwrap();
        read_frame(&mut wire.as_slice()).await.unwrap()
    }

    fn settings() -> StageSettings {
        StageSettings::from(&VmSnapshotConfig {
            enabled: true,
            domains: vec![VmDomainConfig {
                name: "web01".to_owned(),
                included: Some(true),
                limit_bytes: Some(5),
            }],
            ..VmSnapshotConfig::default()
        })
    }

    #[tokio::test]
    async fn what_is_written_is_read_back() {
        for request in [
            Request::Scan,
            Request::StageAll {
                settings: settings(),
            },
            Request::StageOne {
                domain: "web01".to_owned(),
                settings: settings(),
            },
            Request::Cancel,
        ] {
            assert_eq!(round_trip(&request).await, request);
        }
        let config = VmSnapshotConfig::from(settings());
        assert_eq!(StageSettings::from(&config), settings());
        assert!(config.enabled);
    }

    #[tokio::test]
    async fn a_frame_over_the_limit_is_neither_read_nor_written() {
        let mut long = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        long.extend(b"{}");
        let read = read_frame::<Hello>(&mut long.as_slice()).await;
        assert!(matches!(read, Err(FrameError::TooLarge(_))), "{read:?}");

        let hello = Hello {
            version: "x".repeat(usize::try_from(MAX_FRAME_BYTES).unwrap()),
        };
        let mut wire = Vec::new();
        let written = write_frame(&mut wire, &hello).await;
        assert!(
            matches!(written, Err(FrameError::TooLarge(_))),
            "{written:?}"
        );
        assert_eq!(wire, Vec::<u8>::new());
    }

    #[tokio::test]
    async fn an_unknown_field_or_request_is_refused() {
        for text in [
            r#"{"build":{"source_dir":"/etc"}}"#,
            r#"{"stage_all":{"settings":{},"command":"id"}}"#,
            r#"{"stage_one":{"domain":"web01"}}"#,
            r#"{"scan":{"path":"/etc"}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(text).is_err(), "{text}");
        }
        assert!(serde_json::from_str::<Hello>(r#"{"version":"1","shell":"sh"}"#).is_err());
        let mut value = serde_json::to_value(settings()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("virsh".to_owned(), "/tmp/virsh".into());
        assert!(serde_json::from_value::<StageSettings>(value).is_err());
    }
}
