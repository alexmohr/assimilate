// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{
    audit::{RepoPermission, RolePermission},
    hooks::{HookCommand, HookCommandSources, HookSource},
    repo_address::SshHost,
    time::Timestamp,
};

fn default_keep_hourly() -> u32 {
    24
}

const fn default_lvm_snapshot_percent() -> u8 {
    crate::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT
}

fn default_hook_timeout_seconds() -> u32 {
    60
}

/// Name of the environment variable borg reads the repository URL from.
pub const BORG_REPO_ENV_KEY: &str = "BORG_REPO";

/// The environment variable borg reads the remote borg binary from, the
/// environment form of `--remote-path`.
pub const BORG_REMOTE_PATH_ENV_KEY: &str = "BORG_REMOTE_PATH";

/// Builds the `borg://`-style SSH repository URL (`ssh://user@host:port/path`)
/// passed to `borg` via [`BORG_REPO_ENV_KEY`], stripping any leading slash
/// from `repo_path` so it is not duplicated after the port. An IPv6 host is
/// put in brackets (`ssh://user@[2001:db8::1]:22/path`).
#[must_use]
pub fn build_repo_url(ssh_user: &str, ssh_host: &str, ssh_port: u16, repo_path: &str) -> String {
    match ssh_host.parse::<SshHost>() {
        Ok(host) => repo_url(ssh_user, &host.url_host(), ssh_port, repo_path),
        Err(_) => repo_url(ssh_user, ssh_host, ssh_port, repo_path),
    }
}

/// The repository URL for a host already in its URL form.
pub(crate) fn repo_url(ssh_user: &str, url_host: &str, ssh_port: u16, repo_path: &str) -> String {
    format!(
        "ssh://{ssh_user}@{url_host}:{ssh_port}/{}",
        repo_path.trim_start_matches('/')
    )
}

/// Newtype wrapper around the database primary key of an [`Agent`], used to
/// avoid mixing up agent, repo, and report identifiers at the type level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AgentId(
    /// The underlying database row id.
    #[ts(type = "number")]
    pub i64,
);

/// Newtype wrapper around the database primary key of a [`Repo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RepoId(
    /// The underlying database row id.
    #[ts(type = "number")]
    pub i64,
);

/// Newtype wrapper around the database primary key of a [`BackupReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ReportId(
    /// The underlying database row id.
    #[ts(type = "number")]
    pub i64,
);

/// Identifier for a long-running backup/check/verify operation, used to
/// correlate progress updates and cancellation requests with the operation
/// they belong to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OperationId(
    /// The opaque operation identifier string.
    pub String,
);

impl From<String> for OperationId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// A single file or directory entry matched while searching within one or
/// more borg archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SearchEntry {
    /// Path of the entry within the archive.
    pub path: String,
    /// Size of the entry in bytes, as reported by borg.
    #[ts(type = "number")]
    pub size: i64,
    /// Last modification time of the entry recorded in the archive.
    pub mtime: Timestamp,
    /// Kind of filesystem entry (e.g. `"file"`, `"directory"`, `"symlink"`)
    /// as reported by borg.
    pub entry_type: String,
    /// Name of the archive the entry was found in, when searching across
    /// multiple archives; `None` if the search was scoped to a single one.
    pub archive_name: Option<String>,
}

/// A file that would be included in a backup, as reported by a `borg create
/// --dry-run` preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunFile {
    /// Path of the file relative to the backup source root.
    pub path: String,
    /// Size of the file in bytes.
    pub size: i64,
}

impl From<i64> for AgentId {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<i64> for RepoId {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<i64> for ReportId {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

/// Compression algorithm applied by borg when writing new archive chunks to
/// a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, TS, ToSchema)]
pub enum Compression {
    /// Store chunks uncompressed.
    None,
    /// Compress with LZ4, a fast algorithm with modest compression ratio.
    #[default]
    Lz4,
    /// Compress with Zstandard at the given level (higher is slower but
    /// smaller).
    Zstd {
        /// Zstandard compression level.
        level: i32,
    },
    /// Compress with zlib/deflate at the given level (higher is slower but
    /// smaller).
    Zlib {
        /// Zlib compression level.
        level: i32,
    },
}

impl Serialize for Compression {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Compression {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Accept both the new flat-string format ("zstd,3") and the old
        // tagged-object format ({"type":"Zstd","value":{"level":3}}) for
        // backward compatibility during mixed-version server/agent upgrades.
        match Value::deserialize(deserializer)? {
            Value::String(s) => s.parse().map_err(serde::de::Error::custom),
            Value::Object(ref map) => {
                let type_ = map
                    .get("type")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| serde::de::Error::custom("missing 'type' in compression"))?;
                let level = map
                    .get("value")
                    .and_then(|v| v.get("level"))
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                match type_ {
                    "None" => Ok(Compression::None),
                    "Lz4" => Ok(Compression::Lz4),
                    "Zstd" => Ok(Compression::Zstd {
                        level: level.unwrap_or(DEFAULT_ZSTD_LEVEL),
                    }),
                    "Zlib" => Ok(Compression::Zlib {
                        level: level.unwrap_or(DEFAULT_ZLIB_LEVEL),
                    }),
                    other => Err(serde::de::Error::custom(format!(
                        "unknown compression type: {other}"
                    ))),
                }
            }
            _ => Err(serde::de::Error::custom("invalid compression format")),
        }
    }
}

impl fmt::Display for Compression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Compression::None => write!(f, "none"),
            Compression::Lz4 => write!(f, "lz4"),
            Compression::Zstd { level } => write!(f, "zstd,{level}"),
            Compression::Zlib { level } => write!(f, "zlib,{level}"),
        }
    }
}

/// Default zstd level used when a bare "zstd" (no explicit level) is parsed.
const DEFAULT_ZSTD_LEVEL: i32 = 3;
/// Default zlib level used when a bare "zlib" (no explicit level) is parsed.
const DEFAULT_ZLIB_LEVEL: i32 = 6;

impl FromStr for Compression {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "none" => Ok(Compression::None),
            "lz4" => Ok(Compression::Lz4),
            "zstd" => Ok(Compression::Zstd {
                level: DEFAULT_ZSTD_LEVEL,
            }),
            "zlib" => Ok(Compression::Zlib {
                level: DEFAULT_ZLIB_LEVEL,
            }),
            other => {
                if let Some(level_str) = other.strip_prefix("zstd,") {
                    let level = level_str
                        .parse::<i32>()
                        .map_err(|_| format!("invalid zstd level: {level_str}"))?;
                    Ok(Compression::Zstd { level })
                } else if let Some(level_str) = other.strip_prefix("zlib,") {
                    let level = level_str
                        .parse::<i32>()
                        .map_err(|_| format!("invalid zlib level: {level_str}"))?;
                    Ok(Compression::Zlib { level })
                } else {
                    Err(format!("unknown compression: {other}"))
                }
            }
        }
    }
}

/// Encryption mode used when creating a new borg repository, passed to
/// `borg init --encryption`.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
    strum_macros::IntoStaticStr,
)]
pub enum BorgEncryption {
    /// AES encryption with the key stored inside the repository, protected
    /// by the repository passphrase.
    #[default]
    #[serde(rename = "repokey")]
    #[strum(serialize = "repokey")]
    Repokey,
    /// Like [`Repokey`](Self::Repokey), but using BLAKE2 for MAC/HMAC
    /// instead of HMAC-SHA256.
    #[serde(rename = "repokey-blake2")]
    #[strum(serialize = "repokey-blake2")]
    RepokeyBlake2,
    /// AES encryption with the key stored in a local keyfile rather than in
    /// the repository itself.
    #[serde(rename = "keyfile")]
    #[strum(serialize = "keyfile")]
    Keyfile,
    /// Like [`Keyfile`](Self::Keyfile), but using BLAKE2 for MAC/HMAC
    /// instead of HMAC-SHA256.
    #[serde(rename = "keyfile-blake2")]
    #[strum(serialize = "keyfile-blake2")]
    KeyfileBlake2,
    /// No encryption, but archives are authenticated to detect tampering.
    #[serde(rename = "authenticated")]
    #[strum(serialize = "authenticated")]
    Authenticated,
    /// Like [`Authenticated`](Self::Authenticated), but using BLAKE2 instead
    /// of HMAC-SHA256.
    #[serde(rename = "authenticated-blake2")]
    #[strum(serialize = "authenticated-blake2")]
    AuthenticatedBlake2,
    /// No encryption and no authentication.
    #[serde(rename = "none")]
    #[strum(serialize = "none")]
    None,
    /// Borg 2: AES-256 in OCB mode, with the key stored in the repository.
    #[serde(rename = "aes256-ocb")]
    #[strum(serialize = "aes256-ocb")]
    Aes256Ocb,
    /// Like [`Aes256Ocb`](Self::Aes256Ocb), but with ChaCha20-Poly1305, which
    /// is faster on processors without AES instructions.
    #[serde(rename = "chacha20-poly1305")]
    #[strum(serialize = "chacha20-poly1305")]
    ChaCha20Poly1305,
    /// Borg 2: no encryption, but archives are authenticated with SHA-256 to
    /// detect tampering.
    #[serde(rename = "authenticated-sha256")]
    #[strum(serialize = "authenticated-sha256")]
    AuthenticatedSha256,
    /// Like [`AuthenticatedSha256`](Self::AuthenticatedSha256), but using
    /// BLAKE3.
    #[serde(rename = "authenticated-blake3")]
    #[strum(serialize = "authenticated-blake3")]
    AuthenticatedBlake3,
}

impl BorgEncryption {
    /// The borg version whose repositories have this mode.
    #[must_use]
    pub const fn borg_version(self) -> crate::borg::CommandLine {
        match self {
            Self::Repokey
            | Self::RepokeyBlake2
            | Self::Keyfile
            | Self::KeyfileBlake2
            | Self::Authenticated
            | Self::AuthenticatedBlake2
            | Self::None => crate::borg::CommandLine::V1,
            Self::Aes256Ocb
            | Self::ChaCha20Poly1305
            | Self::AuthenticatedSha256
            | Self::AuthenticatedBlake3 => crate::borg::CommandLine::V2,
        }
    }

    /// The mode a new repository of `version` gets unless another is chosen.
    #[must_use]
    pub const fn default_for(version: crate::borg::CommandLine) -> Self {
        match version {
            crate::borg::CommandLine::V1 => Self::RepokeyBlake2,
            crate::borg::CommandLine::V2 => Self::Aes256Ocb,
        }
    }

    /// Returns the exact string borg expects as the `--encryption` argument
    /// value for this mode.
    #[must_use]
    pub fn as_borg_arg(self) -> &'static str {
        (&self).into()
    }
}

/// Kind of borg operation a [`Schedule`] runs on its cron trigger.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ScheduleType {
    /// Runs `borg create` to take a new backup of the configured sources.
    #[default]
    Backup,
    /// Runs `borg check` to verify repository and archive integrity.
    Check,
    /// Runs `borg extract --dry-run` (or similar) to verify archives can be
    /// restored without actually writing files.
    Verify,
}

/// How multiple schedules on the same repository are executed relative to
/// each other. Currently only sequential execution is supported.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ExecutionMode {
    /// Schedules run one at a time, never overlapping.
    #[default]
    #[serde(alias = "parallel")]
    Sequential,
}

impl FromStr for ExecutionMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sequential" | "parallel" => Ok(Self::Sequential),
            other => Err(format!("unknown execution mode: {other}")),
        }
    }
}

/// How this server instance is deployed, set once at startup from
/// `ASSIMILATE_DEPLOYMENT_MODE`.
///
/// This only tells the UI which pages to offer. It is not a security
/// boundary: authentication and authorization behave the same in every mode.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum DeploymentMode {
    /// A multi-host server that agents connect to over the network.
    #[default]
    Server,
    /// The single-machine desktop app, which runs the server and one local
    /// agent itself.
    Desktop,
}

impl DeploymentMode {
    /// Parses the raw `ASSIMILATE_DEPLOYMENT_MODE` value. An unset variable
    /// means [`Self::Server`]; a set but unknown value is an error rather than
    /// a silent fallback, so a typo can't start the wrong flavour.
    ///
    /// # Errors
    ///
    /// Returns [`strum::ParseError`] if `raw` is set but names no mode.
    pub fn from_env_value(raw: Option<&str>) -> Result<Self, strum::ParseError> {
        raw.map_or(Ok(Self::default()), str::parse)
    }
}

/// What a sequential schedule's remaining targets should do when one target's backup fails.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum OnFailure {
    /// Abort the remaining targets in the sequence once one fails.
    #[default]
    Stop,
    /// Keep running the remaining targets even though one failed.
    Continue,
}

/// Whether one schedule wakes the hosts it needs, overriding what those
/// hosts are configured to do by default.
///
/// Only waking is decided here. Starting the agent process over SSH keeps
/// following the agent's own `start_agent_enabled` flag in every variant, and
/// a host is still only shut down where this run is what woke it -- so
/// [`Self::Disabled`] removes the shutdown by removing the wake rather than
/// by suppressing it separately.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ScheduleWakeOverride {
    /// Leave it to each host's own `wake_enabled` flag.
    #[default]
    HostDefault,
    /// Wake every host this schedule needs, even one whose own flag is off.
    /// A host with no MAC address on file still cannot be woken.
    Enabled,
    /// Never wake anything for this schedule, whatever its hosts say.
    Disabled,
}

/// Whether a schedule's saved cron expression can still be evaluated.
///
/// The parser has grown stricter over time, so a schedule saved under an
/// older version can hold an expression the scheduler now refuses. Such a
/// schedule never comes due again until its expression is corrected, which is
/// why the API reports it instead of leaving only a server log line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CronStatus {
    /// The expression parses and the scheduler can work out its next run.
    Valid,
    /// The expression no longer parses, so the schedule never runs.
    Invalid {
        /// The parser's explanation, to show next to the expression.
        reason: String,
    },
}

/// A schedule as the schedule endpoints serve it: the schedule itself, plus
/// whether its saved cron expression still parses.
#[derive(Debug, Clone, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct ScheduleViewResponse {
    /// The schedule as stored.
    #[serde(flatten)]
    pub schedule: crate::responses::ScheduleResponse,
    /// Whether `cron_expression` still parses, and the parser's reason when it
    /// does not.
    pub cron_status: CronStatus,
}

/// Where a backup schedule's files come from.
///
/// A host defines its own file set under Sources > Files: paths, excludes,
/// include patterns, file change patterns and pre/post-backup commands. A
/// schedule takes that set as it is, defines its own set of the same fields
/// that replaces each host's as a whole, or reads no files at all.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ScheduleFilesMode {
    /// Back up each host's own file set.
    #[default]
    Host,
    /// Back up the schedule's own file set instead of each host's.
    Own,
    /// Read no files: the schedule only dumps databases or snapshots VMs.
    Off,
}

impl ScheduleFilesMode {
    /// Whose hook commands belong to the files a schedule in this mode reads;
    /// none without files.
    #[must_use]
    pub const fn hook_source(self) -> Option<HookSource> {
        match self {
            Self::Host => Some(HookSource::Host),
            Self::Own => Some(HookSource::Schedule),
            Self::Off => None,
        }
    }
}

impl ScheduleWakeOverride {
    /// Resolves this override against a host's own `wake_enabled` flag into
    /// the single answer a run acts on.
    #[must_use]
    pub const fn resolve(self, host_wake_enabled: bool) -> bool {
        match self {
            Self::HostDefault => host_wake_enabled,
            Self::Enabled => true,
            Self::Disabled => false,
        }
    }

    /// This schedule-wide setting as it applies to one machine the schedule
    /// made its own choice for: [`MachineWakeMode::Wake`] wakes it whatever
    /// the schedule-wide setting says, [`MachineWakeMode::NoWake`] and
    /// [`MachineWakeMode::Wait`] never do, and no choice leaves the
    /// schedule-wide setting in charge.
    #[must_use]
    pub const fn for_machine(self, mode: Option<MachineWakeMode>) -> Self {
        match mode {
            Some(MachineWakeMode::Wake) => Self::Enabled,
            Some(MachineWakeMode::NoWake | MachineWakeMode::Wait) => Self::Disabled,
            None => self,
        }
    }
}

/// What one schedule does about one machine it needs, where it differs from
/// the schedule-wide [`ScheduleWakeOverride`]. Stored per (schedule, machine);
/// a machine without one follows the schedule-wide setting.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum MachineWakeMode {
    /// Wake it if it does not answer, whatever the machine's own setting.
    Wake,
    /// Never wake it: it has to be up already.
    NoWake,
    /// Never wake it, and when it does not answer, skip the target and catch
    /// it up once it does - as if the machine were marked as not always
    /// online, for this schedule only. Not offered for an agent: an agent
    /// that is not connected has nothing to run the backup.
    Wait,
}

/// Why a run waits for a machine instead of failing when it does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// The machine is marked as not always online, for every schedule.
    Machine,
    /// This schedule is set to wait for it, though the machine is expected to
    /// be online.
    Schedule,
}

/// What a run does about one machine: whether it wakes it, and whether it
/// waits for it (skip and catch up) rather than failing when it does not
/// answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachinePolicy {
    /// Whether a Wake-on-LAN packet is sent when it does not answer.
    pub wake: bool,
    /// Why the run waits for it, or `None` when a machine that does not
    /// answer fails the run.
    pub wait: Option<WaitReason>,
}

impl MachinePolicy {
    /// Resolves a schedule's settings against one machine's own.
    ///
    /// `mode` is the schedule's choice for this machine, if it made one;
    /// otherwise `schedule_override` decides waking. A machine marked as not
    /// always online is waited for whatever the schedule says: that is a fact
    /// about the machine, not a choice a schedule can undo.
    #[must_use]
    pub const fn resolve(
        schedule_override: ScheduleWakeOverride,
        mode: Option<MachineWakeMode>,
        machine_wake_enabled: bool,
        machine_intermittent: bool,
    ) -> Self {
        let wake = schedule_override
            .for_machine(mode)
            .resolve(machine_wake_enabled);
        let wait = if machine_intermittent {
            Some(WaitReason::Machine)
        } else if matches!(mode, Some(MachineWakeMode::Wait)) {
            Some(WaitReason::Schedule)
        } else {
            None
        };
        Self { wake, wait }
    }

    /// Whether the run waits for this machine instead of failing.
    #[must_use]
    pub const fn waits(self) -> bool {
        self.wait.is_some()
    }
}

/// Which host a [`RunEventType`] happened to, for a run that may involve both
/// the backup source (the agent's host) and the repository host.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum RunEventTarget {
    /// The host running the agent that reads the backup source.
    #[default]
    Source,
    /// The host the repository lives on.
    Repository,
    /// A dependency host: a machine the backup needs besides its source and
    /// its repository, such as the server whose share a pre-backup command
    /// mounts.
    Dependency,
}

/// One step of a run's power-management sequence (reachability check, wake,
/// agent start, shutdown), recorded to `backup_run_events` and shown as the
/// run detail timeline.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum RunEventType {
    /// The host/agent was checked for reachability before doing anything else.
    #[default]
    ReachabilityCheck,
    /// A Wake-on-LAN packet was sent because the host didn't respond.
    WakeSent,
    /// A wake was called for but could not be attempted, because the host has
    /// no MAC address on file. Only reachable through a schedule's own
    /// `wake_override`: a host's `wake_enabled` flag already requires one.
    WakeUnavailable,
    /// The host came back online after being woken.
    HostOnline,
    /// The host still did not answer once every attempt to reach it - the
    /// check, and the wake and wait if one was called for - was spent. Only a
    /// dependency host records this: it is what decides whether its run goes
    /// ahead at all.
    HostUnreachable,
    /// The agent process was started over SSH because it still wasn't
    /// connected once the host came up.
    AgentStartSent,
    /// The agent connected after being started.
    AgentConnected,
    /// The agent process was stopped over SSH because this run started it,
    /// leaving the host itself running.
    AgentStopSent,
    /// The agent process finished stopping. Distinct from `HostOffline`
    /// (which follows `ShutdownSent`) since the host itself stays up here --
    /// only the agent process was stopped, not the machine.
    AgentStopped,
    /// A shutdown command was sent because this run woke the host.
    ShutdownSent,
    /// The host went offline after being shut down.
    HostOffline,
    /// The agent snapshotted a backup source's filesystem, which the backup
    /// reads instead of the live files.
    SnapshotCreated,
    /// The agent removed a snapshot once the backup was done with it.
    SnapshotRemoved,
    /// A source could not be snapshotted, or a snapshot could not be
    /// removed.
    SnapshotFailed,
}

/// What an API token may be used for.
///
/// A full token acts as the user who created it on every API endpoint. A
/// monitoring token can only read the Prometheus `/metrics` endpoint and is
/// refused by every other one, so a scraper's credential can never be used to
/// change anything. A restricted token acts as the user who created it, but
/// only with the permissions it was given.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ApiTokenScope {
    /// Acts as the owning user on every API endpoint.
    #[default]
    Full,
    /// Read-only: can scrape `/metrics` and nothing else.
    Monitoring,
    /// Acts as the owning user, but only with the permissions in its
    /// [`ApiTokenPermissions`] and only on the repositories they name.
    Restricted,
}

/// What a restricted API token may do. The token never does more than the
/// user who owns it: on every request it holds only what both the user and
/// this grant allow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct ApiTokenPermissions {
    /// The role permissions the token keeps.
    pub role_permissions: Vec<RolePermission>,
    /// The repository permissions the token keeps.
    pub repo_permissions: Vec<RepoPermission>,
    /// The only repositories the token reaches, or `None` for every
    /// repository its owner can reach.
    #[ts(type = "Array<number> | null")]
    #[serde(default)]
    pub repo_ids: Option<Vec<i64>>,
}

impl ApiTokenPermissions {
    /// Whether the token holds `permission`.
    #[must_use]
    pub fn has_role(&self, permission: RolePermission) -> bool {
        self.role_permissions.contains(&permission)
    }

    /// Whether the token holds `permission` on repositories.
    #[must_use]
    pub fn has_repo(&self, permission: RepoPermission) -> bool {
        self.repo_permissions.contains(&permission)
    }

    /// Whether the token may reach repository `repo_id` at all.
    #[must_use]
    pub fn reaches_repo(&self, repo_id: i64) -> bool {
        self.repo_ids
            .as_ref()
            .is_none_or(|ids| ids.contains(&repo_id))
    }

    /// The role permissions that open every repository, every agent or the
    /// admin endpoints, which no repository list could bound. A token limited
    /// to some repositories may not hold them.
    pub const SPANNING_ROLE_PERMISSIONS: [RolePermission; 4] = [
        RolePermission::DeleteRepo,
        RolePermission::ViewAllRepos,
        RolePermission::ViewAllAgents,
        RolePermission::UpgradeAgent,
    ];
}

/// Action taken when a repo or server quota threshold (warn/critical) is breached.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum QuotaAction {
    /// Send a notification but otherwise let backups proceed as normal.
    #[default]
    NotifyOnly,
    /// Refuse to start new backups until the repo/server is back under quota.
    BlockBackups,
    /// Disable the affected schedule(s) outright until re-enabled manually.
    DisableSchedule,
}

/// Overall outcome of a single backup run.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum BackupStatus {
    /// The backup completed with no errors or warnings.
    #[default]
    #[serde(alias = "Success")]
    Success,
    /// The backup completed but borg reported at least one warning.
    #[serde(alias = "Warning")]
    Warning,
    /// The backup did not complete successfully.
    #[serde(alias = "Failed")]
    Failed,
}

/// What a [`BackupStatus::Warning`] run warned about, so the server can tell
/// the everyday "a file changed while it was read" apart from a warning that
/// needs looking at, and notify on each separately.
///
/// Carried alongside a report on the wire rather than on [`BackupReport`]
/// itself: it only decides which notification goes out and is never stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupWarningKind {
    /// Anything else, or a mix that includes something else. Also what an
    /// older agent that does not send the field is read as, so it keeps
    /// getting the notification it always did.
    #[default]
    General,
    /// Every warning left after the file change patterns ran was borg's
    /// `FileChangedWarning`: a file changed while borg was reading it.
    FileChanged,
    /// A backup source was missing, or went away while borg was reading it,
    /// whatever else the run warned about: the archive lacks files the source holds.
    ///
    /// Never sent under this name, which an older server would refuse along
    /// with the whole report: see [`BackupWarningKind::to_wire`].
    SourceUnreadable,
}

impl BackupWarningKind {
    /// The kind to send and whether the archive is incomplete. A server that
    /// predates incomplete archives reads the first as a general warning and
    /// ignores the second.
    #[must_use]
    pub const fn to_wire(self) -> (Self, bool) {
        match self {
            Self::General | Self::FileChanged => (self, false),
            Self::SourceUnreadable => (Self::General, true),
        }
    }

    /// The kind [`Self::to_wire`] sent.
    #[must_use]
    pub const fn from_wire(kind: Self, incomplete: bool) -> Self {
        if incomplete {
            Self::SourceUnreadable
        } else {
            kind
        }
    }
}

/// Which incomplete archives a repository holds: archives of runs that lost
/// a backup source. Decides what a prune of the repository may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompleteArchives {
    /// None.
    #[default]
    None,
    /// All of them were set aside under names no other archive's prune
    /// matches (see [`crate::archive_names::set_aside_name`]). They are
    /// pruned on their own.
    SetAside,
    /// At least one still carries an ordinary name, so a prune could keep it
    /// in place of a complete archive: nothing may be pruned.
    Unmarked,
}

/// The warning a run carries when the canary check of its archive failed.
///
/// The agent writes it into the run's report and the server adds it to the
/// report of an agent too old to do so, so both have to word it the same way
/// for the server to recognize it.
#[must_use]
pub fn canary_failure_warning(archive_name: &str, error: Option<&str>) -> String {
    let error = error.unwrap_or("no reason given");
    format!("canary check of archive '{archive_name}' failed, it may not restore: {error}")
}

impl BackupStatus {
    /// Whether a run in this state can be acknowledged. Only a run that
    /// reports a problem can be - a success has nothing to review, so muting
    /// it would just hide history.
    ///
    /// The counterpart to [`SystemEventType::is_acknowledgeable`], and the one
    /// definition of the rule: the per-report endpoint, the bulk acknowledge
    /// and the outstanding counts all derive from it.
    #[must_use]
    pub const fn is_acknowledgeable(self) -> bool {
        matches!(self, Self::Warning | Self::Failed)
    }
}

impl FromStr for BackupStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "success" | "Success" => Ok(Self::Success),
            "warning" | "Warning" => Ok(Self::Warning),
            "failed" | "Failed" => Ok(Self::Failed),
            other => Err(format!("unknown backup status: {other}")),
        }
    }
}

/// A `backup_reports` row's status across its whole lifecycle, not just its
/// outcome once finished.
///
/// [`BackupStatus`] intentionally has no variants for these three states -
/// it exists to describe a *finished* run's outcome (used where a run is
/// already known to be over, e.g. the activity feed and health summaries,
/// which only ever surface completed runs). A single report row, by
/// contrast, can be read while still in flight, so its status needs a wider
/// type: this one.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ReportStatus {
    /// Dispatched but not yet acknowledged as started by the agent.
    #[default]
    Pending,
    /// The agent has acknowledged the run and it is currently in progress.
    Started,
    /// A cancel request was honored before the run finished.
    Cancelled,
    /// The run never started, without that being a failure of its own. Like
    /// [`Self::Cancelled`], nothing ran, so there is no outcome. Either
    /// something it needs was not there - its agent, a dependency or its
    /// repository host, marked as not always online or waited for - and the
    /// run is caught up once that answers again; or the schedule stopped on
    /// an earlier required target's failure before reaching it, and it is not
    /// caught up but waits for the schedule's next occurrence.
    Skipped,
    /// The backup completed with no errors or warnings.
    Success,
    /// The backup completed but borg reported at least one warning.
    Warning,
    /// The backup did not complete successfully.
    Failed,
}

impl ReportStatus {
    /// Whether the run is queued or running, so it has not settled yet.
    #[must_use]
    pub const fn is_in_flight(self) -> bool {
        match self {
            Self::Pending | Self::Started => true,
            Self::Cancelled | Self::Skipped | Self::Success | Self::Warning | Self::Failed => false,
        }
    }

    /// The outcome of a finished run, or `None` while the run is still pending
    /// or in progress, or when it was cancelled before it produced one.
    #[must_use]
    pub const fn outcome(self) -> Option<BackupStatus> {
        match self {
            Self::Success => Some(BackupStatus::Success),
            Self::Warning => Some(BackupStatus::Warning),
            Self::Failed => Some(BackupStatus::Failed),
            Self::Pending | Self::Started | Self::Cancelled | Self::Skipped => None,
        }
    }
}

impl FromStr for ReportStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "started" => Ok(Self::Started),
            "cancelled" => Ok(Self::Cancelled),
            "skipped" => Ok(Self::Skipped),
            "success" => Ok(Self::Success),
            "warning" => Ok(Self::Warning),
            "failed" => Ok(Self::Failed),
            other => Err(format!("unknown report status: {other}")),
        }
    }
}

/// Where a restore of archive files onto an agent stands.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema, strum_macros::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum RestoreRunStatus {
    /// Recorded, but not handed to the agent yet: it is offline, and the
    /// restore goes out when it reconnects.
    Pending,
    /// Handed to the agent, which has not reported the outcome yet.
    Running,
    /// The agent extracted the files.
    Success,
    /// The restore did not complete.
    Failed,
    /// Cancelled before it was handed to the agent.
    Cancelled,
}

impl RestoreRunStatus {
    /// Whether the restore is over, so no further change to it will come.
    #[must_use]
    pub const fn is_finished(self) -> bool {
        match self {
            Self::Pending | Self::Running => false,
            Self::Success | Self::Failed | Self::Cancelled => true,
        }
    }
}

impl FromStr for RestoreRunStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "success" => Ok(Self::Success),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("unknown restore run status: {other}")),
        }
    }
}

/// A restore of archive files onto an agent's filesystem, or of a database
/// dump into the database server it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct RestoreRun {
    /// Identifies the restore; also the request id sent to the agent.
    pub id: String,
    /// The agent the files are restored onto.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// The repository holding the archive.
    #[ts(type = "number")]
    pub repo_id: i64,
    /// That repository's name.
    pub repo_name: String,
    /// The archive the files come from.
    pub archive_name: String,
    /// Paths within the archive; empty restores the whole archive. A
    /// database restore names its dump's path.
    pub paths: Vec<String>,
    /// Directory on the agent the files are extracted into; `None` for a
    /// database restore, which writes into a database server instead.
    pub target_path: Option<String>,
    /// The database restored, for a restore of a database dump. Left out
    /// of a file restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub database: Option<crate::database::DatabaseRestore>,
    /// Where the restore stands.
    pub status: RestoreRunStatus,
    /// Number of files restored, those in a restored directory included,
    /// once it succeeded. An agent older than the server counts the requested
    /// paths instead.
    #[ts(type = "number | null")]
    pub files_restored: Option<i64>,
    /// Why the restore failed, if it did.
    pub error_message: Option<String>,
    /// Username of whoever started the restore.
    pub requested_by: String,
    /// When the restore was requested.
    pub created_at: Timestamp,
    /// When it was handed to the agent, if it has been.
    pub started_at: Option<Timestamp>,
    /// When it finished, if it has.
    pub finished_at: Option<Timestamp>,
}

/// Visibility scope of a repository, agent, or schedule - controls whether
/// the resource is visible only to its owner or shared with all users that
/// share a group with the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, TS, ToSchema)]
pub enum Visibility {
    /// Visible only to the owner and users sharing a group with the owner.
    #[default]
    Private,
    /// Visible to all users.
    Shared,
}

impl std::fmt::Display for Visibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Private => write!(f, "private"),
            Self::Shared => write!(f, "shared"),
        }
    }
}

impl FromStr for Visibility {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "private" => Ok(Self::Private),
            "shared" => Ok(Self::Shared),
            other => Err(format!("unknown visibility: {other}")),
        }
    }
}

impl From<Visibility> for String {
    fn from(v: Visibility) -> Self {
        v.to_string()
    }
}

impl Serialize for Visibility {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Visibility {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Well-known system event types recorded in the `system_events` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TS, ToSchema)]
pub enum SystemEventType {
    /// An agent authentication attempt failed.
    AuthFailed,
    /// A periodic repository sync completed.
    RepoSync,
    /// A periodic repository sync was cancelled.
    RepoSyncCancelled,
    /// A periodic repository sync took longer than the warning threshold.
    RepoSyncSlow,
    /// A periodic repository sync failed.
    RepoSyncFailed,
    /// An archive deletion operation failed.
    ArchiveDeleteFailed,
    /// The repository compact that automatically follows an archive
    /// deletion failed.
    ArchiveCompactFailed,
    /// A security-related violation was detected.
    SecurityViolation,
    /// A user account was locked after repeated failed login attempts.
    AccountLocked,
    /// The scheduler auto-disabled a schedule after repeated failures to reach its
    /// target agent.
    ScheduleAutoDisabled,
    /// A schedule the scheduler had auto-disabled was automatically re-enabled once
    /// the causing agent reconnected.
    ScheduleReenabled,
    /// A run missed while a target host was unreachable was caught up once that
    /// host reconnected.
    ScheduleCatchUp,
    /// A scheduled backup could not be started because its target agent was
    /// offline (not connected to the server) when the run came due.
    BackupSkippedAgentOffline,
    /// A scheduled backup could not be started because the host holding its
    /// target repository did not answer SSH when the run came due. Distinct
    /// from [`Self::BackupSkippedAgentOffline`]: the agent itself was
    /// connected and willing, so a reconnect is not what resolves this one.
    BackupSkippedRepoOffline,
    /// A pending catch-up run outlived its schedule's give-up window and was
    /// dropped. The backup it stood in for never happened, so a plain
    /// `backup_failed` notification goes out alongside this event.
    ScheduleCatchUpAbandoned,
    /// A scheduled backup could not be started because its target agent was
    /// not connected, and that agent is *not* marked as intermittently online -
    /// so its absence is a failure rather than an expected skip. No backup
    /// report exists for a run that never started, so this is the Activity
    /// Log's only record of it.
    BackupFailedAgentOffline,
    /// The schema migration that introduced repository hosts had to decide
    /// something about a repository that changes where or how it connects -
    /// a new hostname, port, pinned key or wake address, or a storage quota
    /// that was dropped. Written once, by the migration, for an admin to check.
    RepoHostMigrated,
    /// A scheduled backup was skipped because a dependency host it needs - one
    /// marked as not always online - still did not answer after any wake. The
    /// run is caught up once the dependency answers again.
    BackupSkippedDependencyOffline,
    /// A scheduled backup could not run because a dependency host it needs did
    /// not answer, and that dependency is *not* marked as not always online -
    /// so its absence is a failure rather than an expected skip.
    BackupFailedDependencyOffline,
    /// A scheduled backup target was skipped because a machine the schedule
    /// is set to wait for - and never wake - did not answer. Unlike the
    /// `backup_skipped_*_offline` events, the machine itself is expected to be
    /// online; waiting is this schedule's own choice. Caught up once the
    /// machine answers.
    BackupWaitingForHost,
    /// The schema migration that introduced machines merged a dependency into
    /// the repository host it was marked as the same machine as, and had to
    /// reconcile settings the two disagreed on. Written once, by the
    /// migration, for an admin to check.
    MachineMigrated,
    /// A run's hold on a machine survived a server restart, but the run never
    /// reported back within a day of it, so the hold was dropped without
    /// shutting the machine down or stopping its agent. The machine may still
    /// be on.
    PowerReleaseAbandoned,
    /// A run's power management could not start an agent, stop it or shut a
    /// machine down over SSH, because the host's SSH host key is not pinned
    /// or has changed. Nobody is at hand to confirm a key in the background,
    /// so this entry is where an admin learns to pin it.
    SshHostKeyRefused,
    /// At startup, a machine set to have its agent started or to be shut down
    /// over SSH had no SSH host key pinned for its address, so those steps
    /// will be refused until an admin pins one.
    SshHostKeyUnpinned,
    /// A restore test brought back every file of its sample.
    RestoreTestPassed,
    /// A restore test found files that do not come back as the archive
    /// describes them.
    RestoreTestFailed,
    /// A restore test could not be carried out, so nothing is known about
    /// the archive.
    RestoreTestNotRun,
}

impl std::fmt::Display for SystemEventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AuthFailed => write!(f, "auth_failed"),
            Self::RepoSync => write!(f, "repo_sync"),
            Self::RepoSyncCancelled => write!(f, "repo_sync_cancelled"),
            Self::RepoSyncSlow => write!(f, "repo_sync_slow"),
            Self::RepoSyncFailed => write!(f, "repo_sync_failed"),
            Self::ArchiveDeleteFailed => write!(f, "archive_delete_failed"),
            Self::ArchiveCompactFailed => write!(f, "archive_compact_failed"),
            Self::SecurityViolation => write!(f, "security_violation"),
            Self::AccountLocked => write!(f, "account_locked"),
            Self::ScheduleAutoDisabled => write!(f, "schedule_auto_disabled"),
            Self::ScheduleReenabled => write!(f, "schedule_reenabled"),
            Self::ScheduleCatchUp => write!(f, "schedule_catch_up"),
            Self::BackupSkippedAgentOffline => write!(f, "backup_skipped_agent_offline"),
            Self::BackupSkippedRepoOffline => write!(f, "backup_skipped_repo_offline"),
            Self::ScheduleCatchUpAbandoned => write!(f, "schedule_catch_up_abandoned"),
            Self::BackupFailedAgentOffline => write!(f, "backup_failed_agent_offline"),
            Self::RepoHostMigrated => write!(f, "repo_host_migrated"),
            Self::BackupSkippedDependencyOffline => {
                write!(f, "backup_skipped_dependency_offline")
            }
            Self::BackupFailedDependencyOffline => write!(f, "backup_failed_dependency_offline"),
            Self::BackupWaitingForHost => write!(f, "backup_waiting_for_host"),
            Self::MachineMigrated => write!(f, "machine_migrated"),
            Self::PowerReleaseAbandoned => write!(f, "power_release_abandoned"),
            Self::SshHostKeyRefused => write!(f, "ssh_host_key_refused"),
            Self::SshHostKeyUnpinned => write!(f, "ssh_host_key_unpinned"),
            Self::RestoreTestPassed => write!(f, "restore_test_passed"),
            Self::RestoreTestFailed => write!(f, "restore_test_failed"),
            Self::RestoreTestNotRun => write!(f, "restore_test_not_run"),
        }
    }
}

impl FromStr for SystemEventType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auth_failed" => Ok(Self::AuthFailed),
            "repo_sync" => Ok(Self::RepoSync),
            "repo_sync_cancelled" => Ok(Self::RepoSyncCancelled),
            "repo_sync_slow" => Ok(Self::RepoSyncSlow),
            "repo_sync_failed" => Ok(Self::RepoSyncFailed),
            "archive_delete_failed" => Ok(Self::ArchiveDeleteFailed),
            "archive_compact_failed" => Ok(Self::ArchiveCompactFailed),
            "security_violation" => Ok(Self::SecurityViolation),
            "account_locked" => Ok(Self::AccountLocked),
            "schedule_auto_disabled" => Ok(Self::ScheduleAutoDisabled),
            "schedule_reenabled" => Ok(Self::ScheduleReenabled),
            "schedule_catch_up" => Ok(Self::ScheduleCatchUp),
            "backup_skipped_agent_offline" => Ok(Self::BackupSkippedAgentOffline),
            "backup_skipped_repo_offline" => Ok(Self::BackupSkippedRepoOffline),
            "schedule_catch_up_abandoned" => Ok(Self::ScheduleCatchUpAbandoned),
            "backup_failed_agent_offline" => Ok(Self::BackupFailedAgentOffline),
            "repo_host_migrated" => Ok(Self::RepoHostMigrated),
            "backup_skipped_dependency_offline" => Ok(Self::BackupSkippedDependencyOffline),
            "backup_failed_dependency_offline" => Ok(Self::BackupFailedDependencyOffline),
            "backup_waiting_for_host" => Ok(Self::BackupWaitingForHost),
            "machine_migrated" => Ok(Self::MachineMigrated),
            "power_release_abandoned" => Ok(Self::PowerReleaseAbandoned),
            "ssh_host_key_refused" => Ok(Self::SshHostKeyRefused),
            "ssh_host_key_unpinned" => Ok(Self::SshHostKeyUnpinned),
            "restore_test_passed" => Ok(Self::RestoreTestPassed),
            "restore_test_failed" => Ok(Self::RestoreTestFailed),
            "restore_test_not_run" => Ok(Self::RestoreTestNotRun),
            other => Err(format!("unknown system event type: {other}")),
        }
    }
}

/// Which acknowledgment state an activity or system-event query returns.
///
/// The default is [`Self::All`] so a caller that only wants raw history - the
/// dashboard success ring, duration sampling - keeps seeing every run; the
/// Activity Log asks for [`Self::Unacknowledged`] explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum AcknowledgedFilter {
    /// Acknowledged and unacknowledged entries alike.
    #[default]
    All,
    /// Only entries nobody has acknowledged yet.
    Unacknowledged,
    /// Only entries somebody has already acknowledged.
    Acknowledged,
}

impl AcknowledgedFilter {
    /// The value an `acknowledged = $1` clause should compare against, or
    /// `None` when the query should not filter on acknowledgment at all.
    #[must_use]
    pub const fn as_sql_predicate(self) -> Option<bool> {
        match self {
            Self::All => None,
            Self::Unacknowledged => Some(false),
            Self::Acknowledged => Some(true),
        }
    }
}

/// How a [`SystemEventType`] reads in the activity feed: whether it records
/// normal operation or a problem a human still has to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum SystemEventSeverity {
    /// Routine bookkeeping, neither good nor bad news.
    Info,
    /// An operation that completed as intended.
    Success,
    /// Something degraded that is worth a look.
    Warning,
    /// An operation that failed.
    Failed,
}

impl SystemEventType {
    /// Every variant, so callers can enumerate the closed set the
    /// `system_events_event_type_check` constraint locks the column to.
    pub const ALL: [Self; 27] = [
        Self::AuthFailed,
        Self::RepoSync,
        Self::RepoSyncCancelled,
        Self::RepoSyncSlow,
        Self::RepoSyncFailed,
        Self::ArchiveDeleteFailed,
        Self::ArchiveCompactFailed,
        Self::SecurityViolation,
        Self::AccountLocked,
        Self::ScheduleAutoDisabled,
        Self::ScheduleReenabled,
        Self::ScheduleCatchUp,
        Self::BackupSkippedAgentOffline,
        Self::BackupSkippedRepoOffline,
        Self::ScheduleCatchUpAbandoned,
        Self::BackupFailedAgentOffline,
        Self::RepoHostMigrated,
        Self::BackupSkippedDependencyOffline,
        Self::BackupFailedDependencyOffline,
        Self::BackupWaitingForHost,
        Self::MachineMigrated,
        Self::PowerReleaseAbandoned,
        Self::SshHostKeyRefused,
        Self::SshHostKeyUnpinned,
        Self::RestoreTestPassed,
        Self::RestoreTestFailed,
        Self::RestoreTestNotRun,
    ];

    /// How this event reads in the activity feed. Drives both the badge the
    /// frontend paints and whether the event can be acknowledged, so the two
    /// can never drift apart.
    #[must_use]
    pub const fn severity(self) -> SystemEventSeverity {
        match self {
            Self::RepoSync
            | Self::ScheduleReenabled
            | Self::ScheduleCatchUp
            | Self::RestoreTestPassed => SystemEventSeverity::Success,
            Self::RepoSyncCancelled | Self::BackupWaitingForHost => SystemEventSeverity::Info,
            Self::RepoSyncSlow
            | Self::ScheduleAutoDisabled
            | Self::AccountLocked
            | Self::BackupSkippedAgentOffline
            | Self::BackupSkippedRepoOffline
            | Self::BackupSkippedDependencyOffline
            | Self::RepoHostMigrated
            | Self::MachineMigrated
            | Self::PowerReleaseAbandoned
            | Self::SshHostKeyRefused
            | Self::SshHostKeyUnpinned
            | Self::RestoreTestNotRun => SystemEventSeverity::Warning,
            Self::RepoSyncFailed
            | Self::ArchiveDeleteFailed
            | Self::ArchiveCompactFailed
            | Self::AuthFailed
            | Self::ScheduleCatchUpAbandoned
            | Self::BackupFailedAgentOffline
            | Self::BackupFailedDependencyOffline
            | Self::RestoreTestFailed
            | Self::SecurityViolation => SystemEventSeverity::Failed,
        }
    }

    /// Whether a human can acknowledge this event. Only events that report a
    /// problem can be - a successful sync has nothing to review, so muting it
    /// would just hide history.
    #[must_use]
    pub const fn is_acknowledgeable(self) -> bool {
        matches!(
            self.severity(),
            SystemEventSeverity::Warning | SystemEventSeverity::Failed
        )
    }
}

impl Serialize for SystemEventType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SystemEventType {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Severity level of a dashboard finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    /// A critical issue requiring immediate attention.
    #[default]
    Critical,
    /// A warning that should be reviewed.
    Warning,
    /// Informational finding.
    Info,
}

impl std::fmt::Display for FindingSeverity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Critical => write!(f, "critical"),
            Self::Warning => write!(f, "warning"),
            Self::Info => write!(f, "info"),
        }
    }
}

impl FromStr for FindingSeverity {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "critical" => Ok(Self::Critical),
            "warning" => Ok(Self::Warning),
            "info" => Ok(Self::Info),
            other => Err(format!("unknown finding severity: {other}")),
        }
    }
}

/// Status value of a dashboard finding or operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    /// The operation is currently running.
    Running,
    /// The finding is a warning (non-fatal but noteworthy).
    Warning,
    /// The finding indicates a failure.
    Failed,
    /// A scheduled task is overdue.
    Overdue,
    /// A schedule target has never succeeded.
    NeverSucceeded,
    /// A host is offline and a schedule is due soon.
    OfflineDueSoon,
}

impl std::fmt::Display for FindingStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => write!(f, "running"),
            Self::Warning => write!(f, "warning"),
            Self::Failed => write!(f, "failed"),
            Self::Overdue => write!(f, "overdue"),
            Self::NeverSucceeded => write!(f, "never_succeeded"),
            Self::OfflineDueSoon => write!(f, "offline_due_soon"),
        }
    }
}

impl FromStr for FindingStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "warning" => Ok(Self::Warning),
            "failed" => Ok(Self::Failed),
            "overdue" => Ok(Self::Overdue),
            "never_succeeded" => Ok(Self::NeverSucceeded),
            "offline_due_soon" => Ok(Self::OfflineDueSoon),
            other => Err(format!("unknown finding status: {other}")),
        }
    }
}

/// Kind/category of a dashboard finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// Agent host has no backup schedule assigned.
    HostUnassigned,
    /// Repository has no enabled backup schedule.
    RepositoryUnscheduled,
    /// Repository storage is at or above its critical quota.
    RepositoryQuotaCritical,
    /// Repository storage is at or above its warning quota.
    RepositoryQuotaWarning,
    /// Import of a repository failed.
    RepositoryImportFailed,
    /// The latest backup failed.
    BackupFailed,
    /// Backup completed with warnings.
    BackupWarning,
    /// A schedule target's backup is overdue.
    ScheduleTargetOverdue,
    /// A schedule target has never succeeded.
    ScheduleTargetNeverSucceeded,
    /// A host is offline and a schedule is due soon.
    HostOfflineDueSoon,
    /// The latest restore test of a schedule target failed.
    RestoreTestFailed,
    /// No restore test of a schedule target passed for too long.
    RestoreTestStale,
    /// A host has a low protection score.
    LowProtectionScore,
    /// The server has no backup of itself, or only one older than its
    /// schedule promises.
    ServerBackupMissing,
    /// The server backs itself up, but nobody holds a recovery kit that opens
    /// the backups.
    RecoveryKitMissing,
}

impl std::fmt::Display for FindingKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HostUnassigned => write!(f, "host_unassigned"),
            Self::RepositoryUnscheduled => write!(f, "repository_unscheduled"),
            Self::RepositoryQuotaCritical => write!(f, "repository_quota_critical"),
            Self::RepositoryQuotaWarning => write!(f, "repository_quota_warning"),
            Self::RepositoryImportFailed => write!(f, "repository_import_failed"),
            Self::BackupFailed => write!(f, "backup_failed"),
            Self::BackupWarning => write!(f, "backup_warning"),
            Self::ScheduleTargetOverdue => write!(f, "schedule_target_overdue"),
            Self::ScheduleTargetNeverSucceeded => write!(f, "schedule_target_never_succeeded"),
            Self::HostOfflineDueSoon => write!(f, "host_offline_due_soon"),
            Self::RestoreTestFailed => write!(f, "restore_test_failed"),
            Self::RestoreTestStale => write!(f, "restore_test_stale"),
            Self::LowProtectionScore => write!(f, "low_protection_score"),
            Self::ServerBackupMissing => write!(f, "server_backup_missing"),
            Self::RecoveryKitMissing => write!(f, "recovery_kit_missing"),
        }
    }
}

impl FromStr for FindingKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "host_unassigned" => Ok(Self::HostUnassigned),
            "repository_unscheduled" => Ok(Self::RepositoryUnscheduled),
            "repository_quota_critical" => Ok(Self::RepositoryQuotaCritical),
            "repository_quota_warning" => Ok(Self::RepositoryQuotaWarning),
            "repository_import_failed" => Ok(Self::RepositoryImportFailed),
            "backup_failed" => Ok(Self::BackupFailed),
            "backup_warning" => Ok(Self::BackupWarning),
            "schedule_target_overdue" => Ok(Self::ScheduleTargetOverdue),
            "schedule_target_never_succeeded" => Ok(Self::ScheduleTargetNeverSucceeded),
            "host_offline_due_soon" => Ok(Self::HostOfflineDueSoon),
            "restore_test_failed" => Ok(Self::RestoreTestFailed),
            "restore_test_stale" => Ok(Self::RestoreTestStale),
            "low_protection_score" => Ok(Self::LowProtectionScore),
            "server_backup_missing" => Ok(Self::ServerBackupMissing),
            "recovery_kit_missing" => Ok(Self::RecoveryKitMissing),
            other => Err(format!("unknown finding kind: {other}")),
        }
    }
}

/// Status of an archive indexing job in the content-search index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum IndexStatus {
    /// Index job not yet started.
    #[default]
    Pending,
    /// Indexing is in progress.
    Indexing,
    /// Indexing completed successfully.
    Done,
    /// Indexing failed.
    Failed,
}

impl std::fmt::Display for IndexStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Indexing => write!(f, "indexing"),
            Self::Done => write!(f, "done"),
            Self::Failed => write!(f, "failed"),
        }
    }
}

impl FromStr for IndexStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "indexing" => Ok(Self::Indexing),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            other => Err(format!("unknown index status: {other}")),
        }
    }
}

/// Whether a registered agent currently has a live connection to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    /// The agent has an active WebSocket connection to the server.
    Online,
    /// The agent is not currently connected.
    Offline,
}

/// A registered backup agent (a machine running the `assimilate-agent` binary).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    /// Unique database identifier for this agent.
    pub id: AgentId,
    /// The agent's machine hostname, used to match it to schedules and archives.
    pub hostname: String,
    /// Optional human-friendly name shown in the UI in place of the hostname.
    pub display_name: Option<String>,
    /// Bcrypt hash of the agent's authentication token; the plaintext token is never stored.
    pub agent_token_hash: String,
    /// When this agent was first registered with the server.
    pub created_at: Timestamp,
    /// When the agent last connected or sent a heartbeat, if ever.
    pub last_seen_at: Option<Timestamp>,
}

/// A configured borg repository that agents back up into.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    /// Unique database identifier for this repository.
    pub id: RepoId,
    /// Human-friendly name used to refer to the repository in the UI and config.
    pub name: String,
    /// Filesystem path to the repository on the remote borg host.
    pub repo_path: String,
    /// SSH user used to reach the borg host.
    pub ssh_user: String,
    /// Hostname or IP address of the borg host.
    pub ssh_host: String,
    /// SSH port used to reach the borg host.
    pub ssh_port: u16,
    /// The repository passphrase, encrypted at rest with the server's encryption key.
    pub passphrase_encrypted: Vec<u8>,
    /// Compression algorithm/level borg uses when writing to this repository.
    pub compression: Compression,
    /// Whether backups and schedules for this repository are currently active.
    pub enabled: bool,
}

/// A single filesystem path an agent backs up into a given repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSource {
    /// Repository this source path is backed up into.
    pub repo_id: RepoId,
    /// Absolute filesystem path on the agent to include in the backup.
    pub path: String,
}

/// A recurring backup schedule for a repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    /// Repository this schedule backs up into.
    pub repo_id: RepoId,
    /// How often the schedule runs (hourly/daily/weekly/custom).
    pub schedule_type: ScheduleType,
    /// Cron expression controlling exactly when the schedule fires.
    pub cron_expression: String,
    /// Whether the schedule is currently active.
    pub enabled: bool,
    /// When this schedule last ran, if ever.
    pub last_run_at: Option<Timestamp>,
    /// When this schedule is next due to run, if known.
    pub next_run_at: Option<Timestamp>,
    /// Number of yearly archives to retain when pruning.
    pub keep_yearly: u32,
}

/// A record of a single completed (or failed) backup run, persisted for
/// history, stats, and quota tracking.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct BackupReport {
    /// Unique database identifier for this report.
    pub id: ReportId,
    /// Agent that performed the backup this report describes.
    pub agent_id: AgentId,
    /// Repository the backup was written into.
    pub repo_id: RepoId,
    /// Schedule that triggered this backup, if it wasn't run manually.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub schedule_id: Option<i64>,
    /// When the backup began.
    pub started_at: Timestamp,
    /// When the backup finished (successfully or not).
    pub finished_at: Timestamp,
    /// Overall outcome of the backup.
    pub status: BackupStatus,
    /// Total uncompressed size of the files borg processed, in bytes.
    #[ts(type = "number")]
    pub original_size: i64,
    /// Total compressed size borg wrote for this backup, in bytes.
    #[ts(type = "number")]
    pub compressed_size: i64,
    /// Size after deduplication against existing chunks in the repository, in bytes.
    #[ts(type = "number")]
    pub deduplicated_size: i64,
    /// Total unique compressed size of the repository at backup time (`cache.stats.unique_csize`).
    /// This is the actual on-disk usage of the repository.
    #[serde(default)]
    #[ts(type = "number")]
    pub repo_unique_csize: i64,
    /// Number of files borg processed during this backup.
    #[ts(type = "number")]
    pub files_processed: i64,
    /// How long the backup took to run, in seconds.
    #[ts(type = "number")]
    pub duration_secs: i64,
    /// Human-readable error message, present when the backup failed.
    pub error_message: Option<String>,
    /// Warning messages borg emitted during the backup, if any.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Version string reported by the agent's `borg --version`, if known.
    pub borg_version: Option<String>,
    /// Name of the archive borg created for this backup, if it got that far.
    #[serde(default)]
    pub archive_name: Option<String>,
    /// The exact borg command line that was executed, for troubleshooting.
    #[serde(default)]
    pub borg_command: Option<String>,
    /// Correlation ID linking this report to related log lines and events.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Where the pre- or post-backup command that failed the run is defined;
    /// absent when none did, or the agent is too old to say.
    #[serde(default)]
    pub failed_command_source: Option<HookSource>,
}

/// The full backup configuration an agent receives from the server, describing
/// every repository and schedule it is responsible for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Hostname this configuration was assembled for.
    pub agent_hostname: String,
    /// Target names to skip when running schedules, e.g. after a manual override.
    #[serde(default)]
    pub skip_targets: Vec<String>,
    /// Repositories (and their schedules) this agent should back up into.
    pub repos: Vec<RepoConfig>,
    /// How this host stages its libvirt/QEMU domains before a backup. The
    /// settings belong to the host rather than to a schedule, because the
    /// staging directory is shared by every schedule that targets it.
    #[serde(default)]
    pub vm_snapshot: crate::vm::VmSnapshotConfig,
    /// Which databases this host dumps into a backup. Like the
    /// virtual-machine settings, they belong to the host: a schedule only
    /// opts in.
    #[serde(default)]
    pub database_backup: crate::database::DatabaseBackupConfig,
}

/// What the server sends an agent as its configuration: the configuration
/// itself, and settings of the whole server that apply to every backup. An
/// agent ignores the ones it does not know.
#[derive(Clone, Serialize, Deserialize)]
pub struct ConfigUpdate {
    /// The agent's own configuration.
    #[serde(flatten)]
    pub config: AgentConfig,
    /// How long a database dump may go without sending data before the agent
    /// stops the backup, in seconds. `None` from a server that predates the
    /// setting, which does not know
    /// [`crate::protocol::AgentToServer::DatabaseDump`] either.
    #[serde(default)]
    pub dump_stall_timeout_secs: Option<u64>,
}

/// Prints the configuration first, as it is on the wire: not nested.
impl std::fmt::Debug for ConfigUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            config,
            dump_stall_timeout_secs,
        } = self;
        std::fmt::Debug::fmt(config, f)?;
        write!(f, ", dump_stall_timeout_secs: {dump_stall_timeout_secs:?}")
    }
}

impl std::ops::Deref for ConfigUpdate {
    type Target = AgentConfig;

    fn deref(&self) -> &AgentConfig {
        &self.config
    }
}

/// A single repository's configuration as delivered to the agent, including
/// connection details and its schedules.
#[derive(Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    /// Unique database identifier for this repository.
    pub repo_id: RepoId,
    /// Human-friendly name used to refer to the repository in the UI and config.
    pub name: String,
    /// Filesystem path to the repository on the remote borg host.
    pub repo_path: String,
    /// SSH user used to reach the borg host.
    pub ssh_user: String,
    /// Hostname or IP address of the borg host.
    pub ssh_host: String,
    /// SSH port used to reach the borg host.
    pub ssh_port: u16,
    /// Expected SSH host key for the borg host, used to pin/verify the connection.
    #[serde(default)]
    pub ssh_host_key: String,
    /// The repository passphrase in plaintext, decrypted for agent use.
    pub passphrase: String,
    /// Compression algorithm/level borg uses when writing to this repository.
    pub compression: Compression,
    /// Whether backups and schedules for this repository are currently active.
    pub enabled: bool,
    /// Whether the agent may accept a relocated repository (moved path/URL) without failing.
    #[serde(default)]
    pub accept_relocation: bool,
    /// Whether the repository's login is append-only. The agent then neither
    /// prunes nor compacts: its key cannot delete, and the server does both
    /// during maintenance.
    #[serde(default)]
    pub append_only: bool,
    /// The borg binary the repository host runs (`--remote-path`), when its
    /// provider needs one other than plain `borg`.
    #[serde(default)]
    pub remote_borg: Option<crate::provider::RemoteBorg>,
    /// How long `borg create` may go without progress before the agent
    /// stops it, in seconds; `None` from a server that predates the setting.
    #[serde(default)]
    pub borg_stall_timeout_secs: Option<u64>,
    /// Which incomplete archives the repository holds.
    #[serde(default)]
    pub incomplete_archives: IncompleteArchives,
    /// The last time the server rolled the repository back, which borg takes
    /// for an attack unless what it remembers of the repository goes back too.
    #[serde(default)]
    pub rollback: Option<crate::borg::rollback::RepoRollback>,
    /// Backup schedules configured for this repository.
    pub schedules: Vec<ScheduleConfig>,
}

crate::redacted_debug!(struct RepoConfig {
    repo_id,
    name,
    repo_path,
    ssh_user,
    ssh_host,
    ssh_port,
    ssh_host_key,
    passphrase: _,
    compression,
    enabled,
    accept_relocation,
    append_only,
    remote_borg,
    borg_stall_timeout_secs,
    incomplete_archives,
    rollback,
    schedules,
});

/// What to do when a backup source's set of file changes looks unusually
/// large or small compared to prior runs (a possible ransomware/corruption signal).
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[strum(serialize_all = "lowercase")]
pub enum FileChangeAction {
    /// Take no action; let the backup proceed regardless of the change volume.
    Ignore,
    /// Log a warning but let the backup proceed.
    #[default]
    Warn,
    /// Abort the backup rather than let it complete.
    Fatal,
}

/// A glob pattern paired with the action to take when a changed file matches it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
pub struct FileChangePattern {
    /// Glob pattern matched against changed file paths within the backup source.
    pub path: String,
    /// What to do when a change matching this pattern is detected.
    pub action: FileChangeAction,
}

/// A single schedule's configuration as delivered to the agent, including
/// retention policy, rate limiting, and pre/post-backup hooks.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-schedule toggles mirroring the API/DB contract, not \
              mutually-exclusive states"
)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleConfig {
    /// Unique database identifier for this schedule.
    #[serde(default)]
    pub id: i64,
    /// How often the schedule runs (hourly/daily/weekly/custom).
    pub schedule_type: ScheduleType,
    /// Cron expression controlling exactly when the schedule fires.
    pub cron_expression: String,
    /// Whether the schedule is currently active.
    pub enabled: bool,
    /// Backup source paths this schedule covers; falls back to the repo's defaults when empty.
    #[serde(default)]
    pub backup_sources: Vec<String>,
    /// Maximum upload rate for this schedule's backups, in KiB/s; unlimited when unset.
    #[serde(default)]
    pub rate_limit_kbps: Option<u32>,
    /// Whether canary (test-restore) verification runs after this schedule's backups.
    #[serde(default)]
    pub canary_enabled: bool,
    /// Whether this schedule stages the host's virtual machines before backing
    /// up: the ones each host includes.
    #[serde(default)]
    pub vm_snapshot_enabled: bool,
    /// Whether this schedule dumps the host's databases into its archive.
    #[serde(default)]
    pub database_backup_enabled: bool,
    /// Whether this schedule's backups read from filesystem snapshots of
    /// their sources, and what a source that cannot be snapshotted does.
    #[serde(default)]
    pub fs_snapshot: crate::snapshot::FsSnapshotMode,
    /// Size of an LVM snapshot, in percent of the volume it snapshots.
    #[serde(default = "default_lvm_snapshot_percent")]
    pub lvm_snapshot_percent: u8,
    /// Glob patterns excluded from this schedule's backups, in addition to global excludes.
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    /// Whether to skip the server's global exclude patterns for this schedule.
    #[serde(default)]
    pub ignore_global_excludes: bool,
    /// Glob patterns rescued from this schedule's excludes - checked before
    /// them, so a path they match is backed up even if a broader exclude
    /// (global, agent-default, or this schedule's own) would otherwise skip it.
    #[serde(default)]
    pub include_patterns: Vec<String>,
    /// Number of hourly archives to retain when pruning.
    #[serde(default = "default_keep_hourly")]
    pub keep_hourly: u32,
    /// Number of daily archives to retain when pruning.
    pub keep_daily: u32,
    /// Number of weekly archives to retain when pruning.
    pub keep_weekly: u32,
    /// Number of monthly archives to retain when pruning.
    pub keep_monthly: u32,
    /// Number of yearly archives to retain when pruning.
    pub keep_yearly: u32,
    /// Whether to run `borg compact` after pruning to reclaim freed space.
    pub compact_enabled: bool,
    /// Shell commands to run on the agent before the backup starts.
    #[serde(default)]
    pub pre_backup_commands: Vec<HookCommand>,
    /// Shell commands to run on the agent after the backup finishes.
    #[serde(default)]
    pub post_backup_commands: Vec<HookCommand>,
    /// Default timeout in seconds for hook commands that do not carry one of
    /// their own.
    #[serde(default = "default_hook_timeout_seconds")]
    pub hook_timeout_seconds: u32,
    /// Where the hook commands are defined, for the error of one that fails.
    /// Absent from a server too old to say, and when `hook_command_sources`
    /// says it for each command.
    #[serde(default)]
    pub hook_source: Option<HookSource>,
    /// Where each hook command is defined, when the host's and the schedule's
    /// both run. An agent too old to read it names no place at all.
    #[serde(default)]
    pub hook_command_sources: Option<HookCommandSources>,
    /// The schedule's display name, for that same error.
    #[serde(default)]
    pub name: String,
    /// Patterns used to flag unusually large file-change volumes as a possible incident.
    #[serde(default)]
    pub file_change_patterns: Vec<FileChangePattern>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_commands_come_from_whoever_the_files_come_from() {
        assert_eq!(
            [
                ScheduleFilesMode::Host,
                ScheduleFilesMode::Own,
                ScheduleFilesMode::Off,
            ]
            .map(ScheduleFilesMode::hook_source),
            [Some(HookSource::Host), Some(HookSource::Schedule), None]
        );
    }

    /// A schedule from a server older than filesystem snapshots reads its
    /// sources live, and would size an LVM snapshot by the default.
    #[test]
    fn a_schedule_without_snapshot_settings_reads_live() {
        let schedule: ScheduleConfig = serde_json::from_value(serde_json::json!({
            "schedule_type": "backup",
            "cron_expression": "0 3 * * *",
            "enabled": true,
            "keep_daily": 7,
            "keep_weekly": 4,
            "keep_monthly": 6,
            "keep_yearly": 1,
            "compact_enabled": true,
        }))
        .unwrap();
        assert_eq!(schedule.fs_snapshot, crate::snapshot::FsSnapshotMode::Off);
        assert_eq!(
            schedule.lvm_snapshot_percent,
            crate::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT
        );
    }

    #[test]
    fn deployment_mode_round_trips_through_its_wire_name() {
        assert_eq!(DeploymentMode::Desktop.to_string(), "desktop");
        assert_eq!(
            "server".parse::<DeploymentMode>().unwrap(),
            DeploymentMode::Server
        );
        assert_eq!(
            serde_json::to_string(&DeploymentMode::Desktop).unwrap(),
            "\"desktop\""
        );
    }

    #[test]
    fn deployment_mode_from_env_value_defaults_to_server_when_unset() {
        assert_eq!(
            DeploymentMode::from_env_value(None).unwrap(),
            DeploymentMode::Server
        );
        assert_eq!(
            DeploymentMode::from_env_value(Some("desktop")).unwrap(),
            DeploymentMode::Desktop
        );
    }

    #[test]
    fn deployment_mode_from_env_value_rejects_unknown_values() {
        assert!(DeploymentMode::from_env_value(Some("Desktop")).is_err());
        assert!(DeploymentMode::from_env_value(Some("")).is_err());
        assert!(DeploymentMode::from_env_value(Some("local")).is_err());
    }

    #[test]
    fn execution_mode_display_roundtrip() {
        assert_eq!(ExecutionMode::Sequential.to_string(), "sequential");
        assert_eq!(
            "sequential".parse::<ExecutionMode>().unwrap(),
            ExecutionMode::Sequential
        );
        // "parallel" maps to Sequential for backward compatibility
        assert_eq!(
            "parallel".parse::<ExecutionMode>().unwrap(),
            ExecutionMode::Sequential
        );
        assert!("invalid".parse::<ExecutionMode>().is_err());
    }

    #[test]
    fn execution_mode_default_is_sequential() {
        assert_eq!(ExecutionMode::default(), ExecutionMode::Sequential);
    }

    #[test]
    fn on_failure_display_roundtrip() {
        assert_eq!(OnFailure::Stop.to_string(), "stop");
        assert_eq!(OnFailure::Continue.to_string(), "continue");
        assert_eq!("stop".parse::<OnFailure>().unwrap(), OnFailure::Stop);
        assert_eq!(
            "continue".parse::<OnFailure>().unwrap(),
            OnFailure::Continue
        );
        assert!("invalid".parse::<OnFailure>().is_err());
    }

    #[test]
    fn on_failure_default_is_stop() {
        assert_eq!(OnFailure::default(), OnFailure::Stop);
    }

    fn borg_encryption_variants() -> [(BorgEncryption, &'static str); 7] {
        [
            (BorgEncryption::Repokey, "repokey"),
            (BorgEncryption::RepokeyBlake2, "repokey-blake2"),
            (BorgEncryption::Keyfile, "keyfile"),
            (BorgEncryption::KeyfileBlake2, "keyfile-blake2"),
            (BorgEncryption::Authenticated, "authenticated"),
            (BorgEncryption::AuthenticatedBlake2, "authenticated-blake2"),
            (BorgEncryption::None, "none"),
        ]
    }

    #[test]
    fn borg_encryption_display_roundtrip() {
        let variants = borg_encryption_variants();
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<BorgEncryption>().unwrap(), variant);
        }
        assert!("unknown".parse::<BorgEncryption>().is_err());
    }

    #[test]
    fn every_encryption_belongs_to_one_borg_version() {
        use crate::borg::CommandLine;

        for (variant, _) in borg_encryption_variants() {
            assert_eq!(variant.borg_version(), CommandLine::V1);
        }
        for mode in [
            "aes256-ocb",
            "chacha20-poly1305",
            "authenticated-sha256",
            "authenticated-blake3",
        ] {
            let variant: BorgEncryption = mode.parse().unwrap();
            assert_eq!(variant.as_borg_arg(), mode);
            assert_eq!(variant.borg_version(), CommandLine::V2);
            assert_eq!(
                serde_json::to_string(&variant).unwrap(),
                format!("\"{mode}\"")
            );
        }
        for version in [CommandLine::V1, CommandLine::V2] {
            assert_eq!(BorgEncryption::default_for(version).borg_version(), version);
        }
    }

    #[test]
    fn borg_encryption_as_borg_arg() {
        let variants = borg_encryption_variants();
        for (variant, expected) in variants {
            assert_eq!(variant.as_borg_arg(), expected);
        }
    }

    #[test]
    fn compression_display_roundtrip() {
        assert_eq!(Compression::None.to_string(), "none");
        assert_eq!(Compression::Lz4.to_string(), "lz4");
        assert_eq!("none".parse::<Compression>().unwrap(), Compression::None);
        assert_eq!("lz4".parse::<Compression>().unwrap(), Compression::Lz4);
        assert_eq!(
            "zstd,3".parse::<Compression>().unwrap(),
            Compression::Zstd { level: 3 }
        );
        assert_eq!(
            "zlib,6".parse::<Compression>().unwrap(),
            Compression::Zlib { level: 6 }
        );
        assert!("bad".parse::<Compression>().is_err());
    }

    #[test]
    fn schedule_type_serde_roundtrip() {
        let json = serde_json::to_string(&ScheduleType::Backup).unwrap();
        assert_eq!(json, "\"backup\"");
        let parsed: ScheduleType = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ScheduleType::Backup);

        let json = serde_json::to_string(&ScheduleType::Check).unwrap();
        assert_eq!(json, "\"check\"");

        let json = serde_json::to_string(&ScheduleType::Verify).unwrap();
        assert_eq!(json, "\"verify\"");
    }

    #[test]
    fn schedule_type_display_roundtrip() {
        let variants = [
            (ScheduleType::Backup, "backup"),
            (ScheduleType::Check, "check"),
            (ScheduleType::Verify, "verify"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<ScheduleType>().unwrap(), variant);
        }
        assert!("invalid".parse::<ScheduleType>().is_err());
    }

    #[test]
    fn execution_mode_serde_roundtrip() {
        let json = serde_json::to_string(&ExecutionMode::Sequential).unwrap();
        assert_eq!(json, "\"sequential\"");
        let parsed: ExecutionMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ExecutionMode::Sequential);
    }

    #[test]
    fn on_failure_serde_roundtrip() {
        let json = serde_json::to_string(&OnFailure::Stop).unwrap();
        assert_eq!(json, "\"stop\"");
        let parsed: OnFailure = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, OnFailure::Stop);

        let json = serde_json::to_string(&OnFailure::Continue).unwrap();
        assert_eq!(json, "\"continue\"");
    }

    #[test]
    fn quota_action_display_roundtrip() {
        let variants = [
            (QuotaAction::NotifyOnly, "notify_only"),
            (QuotaAction::BlockBackups, "block_backups"),
            (QuotaAction::DisableSchedule, "disable_schedule"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<QuotaAction>().unwrap(), variant);
        }
        assert!("invalid".parse::<QuotaAction>().is_err());
    }

    #[test]
    fn file_change_action_display_roundtrip() {
        let variants = [
            (FileChangeAction::Ignore, "ignore"),
            (FileChangeAction::Warn, "warn"),
            (FileChangeAction::Fatal, "fatal"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<FileChangeAction>().unwrap(), variant);
        }
        assert!("invalid".parse::<FileChangeAction>().is_err());
    }

    #[test]
    fn backup_status_display_roundtrip() {
        let variants = [
            (BackupStatus::Success, "success"),
            (BackupStatus::Warning, "warning"),
            (BackupStatus::Failed, "failed"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
        }
    }

    #[test]
    fn report_status_display_and_parse_roundtrip() {
        let variants = [
            (ReportStatus::Pending, "pending"),
            (ReportStatus::Started, "started"),
            (ReportStatus::Cancelled, "cancelled"),
            (ReportStatus::Skipped, "skipped"),
            (ReportStatus::Success, "success"),
            (ReportStatus::Warning, "warning"),
            (ReportStatus::Failed, "failed"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<ReportStatus>().unwrap(), variant);
        }
        assert!("unknown".parse::<ReportStatus>().is_err());
    }

    #[test]
    fn report_status_outcome_is_set_only_for_a_finished_run() {
        assert_eq!(ReportStatus::Success.outcome(), Some(BackupStatus::Success));
        assert_eq!(ReportStatus::Warning.outcome(), Some(BackupStatus::Warning));
        assert_eq!(ReportStatus::Failed.outcome(), Some(BackupStatus::Failed));
        assert_eq!(ReportStatus::Pending.outcome(), None);
        assert!(ReportStatus::Pending.is_in_flight());
        assert!(ReportStatus::Started.is_in_flight());
        assert!(!ReportStatus::Cancelled.is_in_flight());
        assert!(!ReportStatus::Skipped.is_in_flight());
        assert!(!ReportStatus::Success.is_in_flight());
        assert!(!ReportStatus::Warning.is_in_flight());
        assert!(!ReportStatus::Failed.is_in_flight());
        assert_eq!(ReportStatus::Started.outcome(), None);
        assert_eq!(ReportStatus::Cancelled.outcome(), None);
        assert_eq!(ReportStatus::Skipped.outcome(), None);
    }

    #[test]
    fn restore_run_status_display_and_parse_roundtrip() {
        let variants = [
            (RestoreRunStatus::Pending, "pending", false),
            (RestoreRunStatus::Running, "running", false),
            (RestoreRunStatus::Success, "success", true),
            (RestoreRunStatus::Failed, "failed", true),
            (RestoreRunStatus::Cancelled, "cancelled", true),
        ];
        for (variant, expected, finished) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<RestoreRunStatus>().unwrap(), variant);
            assert_eq!(
                serde_json::to_value(variant).unwrap(),
                serde_json::json!(expected)
            );
            assert_eq!(variant.is_finished(), finished);
        }
        assert!("unknown".parse::<RestoreRunStatus>().is_err());
    }

    /// The API's answer to a restore request, and the UI's push for each
    /// change to it.
    #[test]
    fn a_failed_restore_run_serializes_its_outcome() {
        let at = "2026-10-08T12:00:00Z".parse::<Timestamp>().unwrap();
        let run = RestoreRun {
            id: "8d7f6a52-3c53-4bd4-9f4d-2f5e0d6b6a01".to_owned(),
            agent_id: 3,
            hostname: "web-01".to_owned(),
            repo_id: 7,
            repo_name: "daily".to_owned(),
            archive_name: "web-01-2026-10-08".to_owned(),
            paths: vec!["etc/nginx".to_owned()],
            target_path: Some("/restore".to_owned()),
            database: None,
            status: RestoreRunStatus::Failed,
            files_restored: Some(0),
            error_message: Some("restore failed".to_owned()),
            requested_by: "admin".to_owned(),
            created_at: at,
            started_at: Some(at),
            finished_at: Some(at),
        };

        assert_eq!(
            serde_json::to_value(&run).unwrap(),
            serde_json::json!({
                "id": "8d7f6a52-3c53-4bd4-9f4d-2f5e0d6b6a01",
                "agent_id": 3,
                "hostname": "web-01",
                "repo_id": 7,
                "repo_name": "daily",
                "archive_name": "web-01-2026-10-08",
                "paths": ["etc/nginx"],
                "target_path": "/restore",
                "status": "failed",
                "files_restored": 0,
                "error_message": "restore failed",
                "requested_by": "admin",
                "created_at": "2026-10-08T12:00:00Z",
                "started_at": "2026-10-08T12:00:00Z",
                "finished_at": "2026-10-08T12:00:00Z",
            })
        );
    }

    #[test]
    fn backup_report_archive_name_field_is_optional() {
        #[derive(Debug, Deserialize)]
        struct Partial {
            #[serde(default)]
            archive_name: Option<String>,
        }
        let json = r"{}";
        let p: Partial = serde_json::from_str(json).unwrap();
        assert_eq!(p.archive_name, None);

        let json = r#"{"archive_name": "test-2026"}"#;
        let p: Partial = serde_json::from_str(json).unwrap();
        assert_eq!(p.archive_name.as_deref(), Some("test-2026"));
    }

    #[test]
    fn repo_config_accept_relocation_defaults_to_false() {
        #[derive(Debug, Deserialize)]
        struct Partial {
            #[serde(default)]
            accept_relocation: bool,
        }
        let json = r"{}";
        let p: Partial = serde_json::from_str(json).unwrap();
        assert!(!p.accept_relocation);
    }

    #[test]
    fn build_repo_url_strips_leading_slash() {
        assert_eq!(
            build_repo_url("root", "host.example.com", 22, "/mnt/backup/borg"),
            "ssh://root@host.example.com:22/mnt/backup/borg"
        );
    }

    #[test]
    fn build_repo_url_no_leading_slash() {
        assert_eq!(
            build_repo_url("borg", "host.example.com", 2222, "mnt/backup/borg"),
            "ssh://borg@host.example.com:2222/mnt/backup/borg"
        );
    }

    #[test]
    fn build_repo_url_brackets_only_an_ipv6_host() {
        assert_eq!(
            build_repo_url("borg", "fd00::5", 22, "/srv/borg"),
            "ssh://borg@[fd00::5]:22/srv/borg"
        );
        assert_eq!(
            build_repo_url("borg", "fd00::5", 2222, "/srv/borg"),
            "ssh://borg@[fd00::5]:2222/srv/borg"
        );
        assert_eq!(
            build_repo_url("borg", "192.168.1.5", 2222, "/srv/borg"),
            "ssh://borg@192.168.1.5:2222/srv/borg"
        );
        // A host that is not checked (an older stored value) is left as it is.
        assert_eq!(
            build_repo_url("borg", "not a host", 22, "/srv/borg"),
            "ssh://borg@not a host:22/srv/borg"
        );
    }

    #[test]
    fn visibility_display_roundtrip() {
        assert_eq!(Visibility::Private.to_string(), "private");
        assert_eq!(Visibility::Shared.to_string(), "shared");
        assert_eq!(
            "private".parse::<Visibility>().unwrap(),
            Visibility::Private
        );
        assert_eq!("shared".parse::<Visibility>().unwrap(), Visibility::Shared);
        assert!("invalid".parse::<Visibility>().is_err());
    }

    #[test]
    fn visibility_default_is_private() {
        assert_eq!(Visibility::default(), Visibility::Private);
    }

    #[test]
    fn system_event_type_display_roundtrip() {
        let variants = [
            (SystemEventType::AuthFailed, "auth_failed"),
            (SystemEventType::RepoSync, "repo_sync"),
            (SystemEventType::RepoSyncCancelled, "repo_sync_cancelled"),
            (SystemEventType::RepoSyncSlow, "repo_sync_slow"),
            (SystemEventType::RepoSyncFailed, "repo_sync_failed"),
            (
                SystemEventType::ArchiveDeleteFailed,
                "archive_delete_failed",
            ),
            (
                SystemEventType::ArchiveCompactFailed,
                "archive_compact_failed",
            ),
            (SystemEventType::SecurityViolation, "security_violation"),
            (SystemEventType::AccountLocked, "account_locked"),
            (SystemEventType::ScheduleCatchUp, "schedule_catch_up"),
            (
                SystemEventType::BackupSkippedAgentOffline,
                "backup_skipped_agent_offline",
            ),
            (
                SystemEventType::BackupSkippedRepoOffline,
                "backup_skipped_repo_offline",
            ),
            (
                SystemEventType::ScheduleCatchUpAbandoned,
                "schedule_catch_up_abandoned",
            ),
            (
                SystemEventType::BackupFailedAgentOffline,
                "backup_failed_agent_offline",
            ),
            (SystemEventType::RepoHostMigrated, "repo_host_migrated"),
            (
                SystemEventType::BackupSkippedDependencyOffline,
                "backup_skipped_dependency_offline",
            ),
            (
                SystemEventType::BackupFailedDependencyOffline,
                "backup_failed_dependency_offline",
            ),
            (
                SystemEventType::BackupWaitingForHost,
                "backup_waiting_for_host",
            ),
            (SystemEventType::MachineMigrated, "machine_migrated"),
            (
                SystemEventType::PowerReleaseAbandoned,
                "power_release_abandoned",
            ),
            (SystemEventType::SshHostKeyRefused, "ssh_host_key_refused"),
            (SystemEventType::SshHostKeyUnpinned, "ssh_host_key_unpinned"),
            (SystemEventType::RestoreTestPassed, "restore_test_passed"),
            (SystemEventType::RestoreTestFailed, "restore_test_failed"),
            (SystemEventType::RestoreTestNotRun, "restore_test_not_run"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.to_string(), expected);
            assert_eq!(expected.parse::<SystemEventType>().unwrap(), variant);
        }
        assert!("unknown".parse::<SystemEventType>().is_err());
    }

    #[test]
    fn system_event_type_all_covers_every_persisted_variant() {
        // The strings are the closed set the system_events_event_type_check
        // constraint allows, so a new variant that never made it into ALL
        // would drop out of every bulk operation keyed off it.
        let persisted = [
            "auth_failed",
            "repo_sync",
            "repo_sync_cancelled",
            "repo_sync_slow",
            "repo_sync_failed",
            "archive_delete_failed",
            "archive_compact_failed",
            "security_violation",
            "account_locked",
            "schedule_auto_disabled",
            "schedule_catch_up",
            "schedule_reenabled",
            "backup_skipped_agent_offline",
            "backup_skipped_repo_offline",
            "schedule_catch_up_abandoned",
            "backup_failed_agent_offline",
            "repo_host_migrated",
            "backup_skipped_dependency_offline",
            "backup_failed_dependency_offline",
            "backup_waiting_for_host",
            "machine_migrated",
            "power_release_abandoned",
            "ssh_host_key_refused",
            "ssh_host_key_unpinned",
            "restore_test_passed",
            "restore_test_failed",
            "restore_test_not_run",
        ];
        assert_eq!(SystemEventType::ALL.len(), persisted.len());
        for raw in persisted {
            let parsed = raw.parse::<SystemEventType>().unwrap();
            assert!(
                SystemEventType::ALL.contains(&parsed),
                "{raw} missing from ALL"
            );
        }
    }

    #[test]
    fn acknowledged_filter_maps_to_sql_predicate() {
        assert_eq!(AcknowledgedFilter::default(), AcknowledgedFilter::All);
        assert_eq!(AcknowledgedFilter::All.as_sql_predicate(), None);
        assert_eq!(
            AcknowledgedFilter::Unacknowledged.as_sql_predicate(),
            Some(false)
        );
        assert_eq!(
            AcknowledgedFilter::Acknowledged.as_sql_predicate(),
            Some(true)
        );
    }

    #[test]
    fn system_event_severity_marks_only_problems_acknowledgeable() {
        let expected = [
            (SystemEventType::RepoSync, SystemEventSeverity::Success),
            (
                SystemEventType::ScheduleReenabled,
                SystemEventSeverity::Success,
            ),
            (
                SystemEventType::ScheduleCatchUp,
                SystemEventSeverity::Success,
            ),
            (
                SystemEventType::RepoSyncCancelled,
                SystemEventSeverity::Info,
            ),
            (SystemEventType::RepoSyncSlow, SystemEventSeverity::Warning),
            (
                SystemEventType::ScheduleAutoDisabled,
                SystemEventSeverity::Warning,
            ),
            (SystemEventType::AccountLocked, SystemEventSeverity::Warning),
            (
                SystemEventType::BackupSkippedAgentOffline,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::BackupSkippedRepoOffline,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::RepoHostMigrated,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::BackupSkippedDependencyOffline,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::MachineMigrated,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::PowerReleaseAbandoned,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::SshHostKeyRefused,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::SshHostKeyUnpinned,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::BackupWaitingForHost,
                SystemEventSeverity::Info,
            ),
            (SystemEventType::RepoSyncFailed, SystemEventSeverity::Failed),
            (
                SystemEventType::ArchiveDeleteFailed,
                SystemEventSeverity::Failed,
            ),
            (
                SystemEventType::ArchiveCompactFailed,
                SystemEventSeverity::Failed,
            ),
            (SystemEventType::AuthFailed, SystemEventSeverity::Failed),
            (
                SystemEventType::ScheduleCatchUpAbandoned,
                SystemEventSeverity::Failed,
            ),
            (
                SystemEventType::BackupFailedAgentOffline,
                SystemEventSeverity::Failed,
            ),
            (
                SystemEventType::BackupFailedDependencyOffline,
                SystemEventSeverity::Failed,
            ),
            (
                SystemEventType::SecurityViolation,
                SystemEventSeverity::Failed,
            ),
        ];
        for (event_type, severity) in expected {
            assert_eq!(event_type.severity(), severity);
            assert_eq!(
                event_type.is_acknowledgeable(),
                matches!(
                    severity,
                    SystemEventSeverity::Warning | SystemEventSeverity::Failed
                )
            );
        }
    }

    #[test]
    fn a_restore_test_that_did_not_run_is_no_failure() {
        for (event_type, severity) in [
            (
                SystemEventType::RestoreTestPassed,
                SystemEventSeverity::Success,
            ),
            (
                SystemEventType::RestoreTestNotRun,
                SystemEventSeverity::Warning,
            ),
            (
                SystemEventType::RestoreTestFailed,
                SystemEventSeverity::Failed,
            ),
        ] {
            assert_eq!(event_type.severity(), severity);
        }
    }

    #[test]
    fn finding_severity_display_roundtrip() {
        assert_eq!(FindingSeverity::Critical.to_string(), "critical");
        assert_eq!(FindingSeverity::Warning.to_string(), "warning");
        assert_eq!(FindingSeverity::Info.to_string(), "info");
        assert_eq!(
            "critical".parse::<FindingSeverity>().unwrap(),
            FindingSeverity::Critical
        );
        assert_eq!(
            "warning".parse::<FindingSeverity>().unwrap(),
            FindingSeverity::Warning
        );
        assert_eq!(
            "info".parse::<FindingSeverity>().unwrap(),
            FindingSeverity::Info
        );
        assert!("bogus".parse::<FindingSeverity>().is_err());
    }

    #[test]
    fn finding_status_display_roundtrip() {
        assert_eq!(FindingStatus::Running.to_string(), "running");
        assert_eq!(FindingStatus::Warning.to_string(), "warning");
        assert_eq!(FindingStatus::Failed.to_string(), "failed");
        assert_eq!(FindingStatus::Overdue.to_string(), "overdue");
        assert_eq!(
            "running".parse::<FindingStatus>().unwrap(),
            FindingStatus::Running
        );
        assert_eq!(
            "warning".parse::<FindingStatus>().unwrap(),
            FindingStatus::Warning
        );
        assert!("bogus".parse::<FindingStatus>().is_err());
    }

    #[test]
    fn finding_kind_display_roundtrip() {
        assert_eq!(FindingKind::HostUnassigned.to_string(), "host_unassigned");
        assert_eq!(
            FindingKind::RepositoryUnscheduled.to_string(),
            "repository_unscheduled"
        );
        assert_eq!(
            "backup_failed".parse::<FindingKind>().unwrap(),
            FindingKind::BackupFailed
        );
        for (kind, name) in [
            (FindingKind::RestoreTestFailed, "restore_test_failed"),
            (FindingKind::RestoreTestStale, "restore_test_stale"),
            (FindingKind::LowProtectionScore, "low_protection_score"),
            (FindingKind::ServerBackupMissing, "server_backup_missing"),
            (FindingKind::RecoveryKitMissing, "recovery_kit_missing"),
        ] {
            assert_eq!(kind.to_string(), name);
            assert_eq!(name.parse::<FindingKind>().unwrap(), kind);
        }
        assert!("bogus".parse::<FindingKind>().is_err());
    }

    #[test]
    fn index_status_display_roundtrip() {
        assert_eq!(IndexStatus::Pending.to_string(), "pending");
        assert_eq!(IndexStatus::Indexing.to_string(), "indexing");
        assert_eq!(IndexStatus::Done.to_string(), "done");
        assert_eq!(IndexStatus::Failed.to_string(), "failed");
        assert_eq!("done".parse::<IndexStatus>().unwrap(), IndexStatus::Done);
        assert!("bogus".parse::<IndexStatus>().is_err());
    }

    #[test]
    fn index_status_default_is_pending() {
        assert_eq!(IndexStatus::default(), IndexStatus::Pending);
    }

    #[test]
    fn schedule_wake_override_display_roundtrip() {
        assert_eq!(
            ScheduleWakeOverride::HostDefault.to_string(),
            "host_default"
        );
        assert_eq!(ScheduleWakeOverride::Enabled.to_string(), "enabled");
        assert_eq!(ScheduleWakeOverride::Disabled.to_string(), "disabled");
        assert_eq!(
            "host_default".parse::<ScheduleWakeOverride>().unwrap(),
            ScheduleWakeOverride::HostDefault
        );
        assert_eq!(
            "enabled".parse::<ScheduleWakeOverride>().unwrap(),
            ScheduleWakeOverride::Enabled
        );
        assert_eq!(
            "disabled".parse::<ScheduleWakeOverride>().unwrap(),
            ScheduleWakeOverride::Disabled
        );
        assert!("bogus".parse::<ScheduleWakeOverride>().is_err());
    }

    #[test]
    fn schedule_wake_override_default_defers_to_the_host() {
        assert_eq!(
            ScheduleWakeOverride::default(),
            ScheduleWakeOverride::HostDefault
        );
    }

    /// Every cell of the host-setting x job-setting matrix the feature is
    /// specified by: `HostDefault` echoes the host, and the other two ignore
    /// it in their own direction.
    #[test]
    fn schedule_wake_override_resolves_against_the_host_default() {
        assert!(ScheduleWakeOverride::HostDefault.resolve(true));
        assert!(!ScheduleWakeOverride::HostDefault.resolve(false));
        assert!(ScheduleWakeOverride::Enabled.resolve(true));
        assert!(ScheduleWakeOverride::Enabled.resolve(false));
        assert!(!ScheduleWakeOverride::Disabled.resolve(true));
        assert!(!ScheduleWakeOverride::Disabled.resolve(false));
    }

    #[test]
    fn machine_wake_mode_display_roundtrip() {
        for (mode, text) in [
            (MachineWakeMode::Wake, "wake"),
            (MachineWakeMode::NoWake, "no_wake"),
            (MachineWakeMode::Wait, "wait"),
        ] {
            assert_eq!(mode.to_string(), text);
            assert_eq!(text.parse::<MachineWakeMode>().unwrap(), mode);
        }
        assert!("sometimes".parse::<MachineWakeMode>().is_err());
    }

    /// A schedule's choice for one machine wins over its schedule-wide
    /// setting; no choice leaves the schedule-wide setting in charge.
    #[test]
    fn a_machine_choice_overrides_the_schedule_wide_setting() {
        for schedule_override in [
            ScheduleWakeOverride::HostDefault,
            ScheduleWakeOverride::Enabled,
            ScheduleWakeOverride::Disabled,
        ] {
            assert_eq!(
                schedule_override.for_machine(Some(MachineWakeMode::Wake)),
                ScheduleWakeOverride::Enabled
            );
            assert_eq!(
                schedule_override.for_machine(Some(MachineWakeMode::NoWake)),
                ScheduleWakeOverride::Disabled
            );
            assert_eq!(
                schedule_override.for_machine(Some(MachineWakeMode::Wait)),
                ScheduleWakeOverride::Disabled
            );
            assert_eq!(schedule_override.for_machine(None), schedule_override);
        }
    }

    /// The resolution table the Power pane documents: what a machine's own
    /// switches and the schedule's choice add up to.
    #[test]
    fn a_machine_policy_resolves_waking_and_waiting_separately() {
        let resolve = |mode, wake_enabled, intermittent| {
            MachinePolicy::resolve(
                ScheduleWakeOverride::HostDefault,
                mode,
                wake_enabled,
                intermittent,
            )
        };
        // Wake off, not always online: every schedule waits and never wakes.
        assert_eq!(
            resolve(None, false, true),
            MachinePolicy {
                wake: false,
                wait: Some(WaitReason::Machine)
            }
        );
        // Wake on, not always online: woken first, waited for if still down.
        assert_eq!(
            resolve(None, true, true),
            MachinePolicy {
                wake: true,
                wait: Some(WaitReason::Machine)
            }
        );
        // Always online: a machine that does not answer fails the run.
        assert_eq!(
            resolve(None, false, false),
            MachinePolicy {
                wake: false,
                wait: None
            }
        );
        // One schedule waits for a machine the others expect online.
        assert_eq!(
            resolve(Some(MachineWakeMode::Wait), true, false),
            MachinePolicy {
                wake: false,
                wait: Some(WaitReason::Schedule)
            }
        );
        // The machine's own mark outranks the schedule's: it keeps the
        // events rules already follow.
        assert_eq!(
            resolve(Some(MachineWakeMode::Wait), false, true).wait,
            Some(WaitReason::Machine)
        );
        // One schedule wakes a machine every other schedule waits for.
        assert_eq!(
            resolve(Some(MachineWakeMode::Wake), false, true),
            MachinePolicy {
                wake: true,
                wait: Some(WaitReason::Machine)
            }
        );
        assert!(!resolve(Some(MachineWakeMode::NoWake), true, false).waits());
        assert!(resolve(Some(MachineWakeMode::Wait), true, false).waits());
        assert!(
            MachinePolicy::resolve(ScheduleWakeOverride::Enabled, None, false, false).wake,
            "the schedule-wide setting still applies to a machine without a choice"
        );
    }
}
