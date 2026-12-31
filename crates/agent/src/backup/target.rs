// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::PathBuf;

use shared::{
    archive_names::ArchiveGlob,
    borg::CommandLine,
    hooks::{HookCommand, HookCommandSources, HookSource},
    provider::RemoteBorg,
    prune::Retention,
    types::{Compression, FileChangePattern, IncompleteArchives},
};

/// Who prunes and compacts a repository after a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pruning {
    /// The agent prunes after the backup, and compacts when `compact` is set.
    Agent {
        /// Whether to compact after pruning.
        compact: bool,
    },
    /// The server does both, during maintenance: the repository is
    /// append-only, so the agent's key cannot delete from it.
    Server,
}

#[derive(Clone)]
pub struct BackupTarget {
    pub target_name: String,
    pub schedule_id: Option<i64>,
    pub repo_path: String,
    pub ssh_user: String,
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_host_key: String,
    pub known_hosts_path: Option<PathBuf>,
    pub passphrase: String,
    pub hostname: String,
    pub compression: Compression,
    pub backup_sources: Vec<String>,
    pub keep_hourly: u32,
    pub keep_daily: u32,
    pub keep_weekly: u32,
    pub keep_monthly: u32,
    pub keep_yearly: u32,
    /// Retention for archives named before they carried a schedule id
    /// (`<host>-<timestamp>`). Their schedule is unknown, so this is the
    /// union over the repo's schedules - never less than any of them keeps.
    pub legacy_retention: Retention,
    /// Who prunes and compacts the repository after a backup.
    pub pruning: Pruning,
    /// Which incomplete archives the repository held when the run was sent.
    pub incomplete_archives: IncompleteArchives,
    /// How to stage this host's virtual machines before the backup, when the
    /// schedule opts in and the host has staging enabled.
    pub vm_snapshot: Option<shared::vm::VmSnapshotConfig>,
    /// Which databases to dump into the archive, when the schedule opts in
    /// and the host has dumps enabled.
    pub database_backup: Option<shared::database::DatabaseBackupConfig>,
    /// Whether the backup reads from filesystem snapshots of its sources.
    pub fs_snapshot: shared::snapshot::FsSnapshotMode,
    /// Size of an LVM snapshot, in percent of its volume.
    pub lvm_snapshot_percent: u8,
    /// Where the snapshot steps go on the run's timeline, for a run the
    /// server started.
    pub run_events: Option<crate::snapshot::RunEvents>,
    pub pre_backup_commands: Vec<HookCommand>,
    pub post_backup_commands: Vec<HookCommand>,
    pub hook_timeout_seconds: u32,
    /// Where the commands above are defined, unless the server did not say.
    pub hook_source: Option<HookSource>,
    /// Where each of them is, when the host's and the schedule's both run.
    pub hook_command_sources: Option<HookCommandSources>,
    /// Display name of the schedule; empty when it has none.
    pub schedule_name: String,
    pub skip_targets: Vec<String>,
    pub exclude_patterns: Vec<String>,
    /// Patterns rescued from `exclude_patterns` - checked first, so a path
    /// matching one is backed up even if a broader exclude would otherwise
    /// skip it.
    pub include_patterns: Vec<String>,
    /// Those of `exclude_patterns` for what the agent put there itself, such
    /// as mounted archives, which no include pattern brings back.
    pub kept_out: Vec<String>,
    pub rate_limit_kbps: Option<u32>,
    pub ssh_auth_sock: Option<PathBuf>,
    /// The SSH relay connections `ssh_auth_sock`'s clients lost, which tell
    /// a login that failed because the relay went away from one the
    /// repository host refused.
    pub relay_losses: Option<crate::ssh_forward::RelayLosses>,
    /// What `ssh_auth_sock` and `known_hosts_path` name, kept as long as any
    /// clone of the target: a cancelled backup is gone before the borg that
    /// cleans up after it logs in.
    pub transport: Option<std::sync::Arc<crate::executor::RepoTransport>>,
    pub canary_enabled: bool,
    pub accept_relocation: bool,
    /// The borg binary the repository host runs, exported as `BORG_REMOTE_PATH`.
    pub remote_borg: Option<RemoteBorg>,
    pub file_change_patterns: Vec<FileChangePattern>,
    /// What the schedule asked for that this host will not do (virtual
    /// machines or databases it has switched off), added to the run's report
    /// as warnings so the Activity log says so, not only the agent's own log.
    pub setup_warnings: Vec<String>,
    /// How long `borg create` may go without progress before it is stopped.
    pub stall_timeout: std::time::Duration,
    /// How long a database dump may go without sending data, in seconds, as
    /// the server's settings say. `None` from a server too old to know the
    /// setting, or reports on running dumps.
    pub dump_stall_timeout_secs: Option<u64>,
}

impl Default for BackupTarget {
    fn default() -> Self {
        Self {
            target_name: String::new(),
            schedule_id: None,
            repo_path: String::new(),
            ssh_user: String::new(),
            ssh_host: String::new(),
            ssh_port: 22,
            ssh_host_key: String::new(),
            known_hosts_path: None,
            passphrase: String::new(),
            hostname: String::new(),
            compression: Compression::Lz4,
            backup_sources: Vec::new(),
            keep_hourly: 0,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_yearly: 0,
            legacy_retention: Retention::default(),
            pruning: Pruning::Agent { compact: false },
            incomplete_archives: IncompleteArchives::None,
            vm_snapshot: None,
            database_backup: None,
            fs_snapshot: shared::snapshot::FsSnapshotMode::Off,
            lvm_snapshot_percent: shared::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT,
            run_events: None,
            pre_backup_commands: Vec::new(),
            post_backup_commands: Vec::new(),
            hook_timeout_seconds: 60,
            hook_source: None,
            hook_command_sources: None,
            schedule_name: String::new(),
            skip_targets: Vec::new(),
            exclude_patterns: Vec::new(),
            include_patterns: Vec::new(),
            kept_out: Vec::new(),
            rate_limit_kbps: None,
            ssh_auth_sock: None,
            relay_losses: None,
            transport: None,
            canary_enabled: false,
            accept_relocation: false,
            remote_borg: None,
            file_change_patterns: Vec::new(),
            setup_warnings: Vec::new(),
            stall_timeout: shared::borg::stall_timeout(None),
            dump_stall_timeout_secs: None,
        }
    }
}

impl BackupTarget {
    /// The version of borg that created the repository, and runs it.
    pub const fn borg(&self) -> CommandLine {
        RemoteBorg::repo_version(self.remote_borg)
    }

    /// Where borg finds the repository.
    pub fn repo_url(&self) -> String {
        self.borg().repo_url(
            &self.ssh_user,
            &self.ssh_host,
            self.ssh_port,
            &self.repo_path,
        )
    }

    /// Excludes `patterns` even where an include pattern matches.
    pub fn keep_out(&mut self, patterns: Vec<String>) {
        self.exclude_patterns.extend(patterns.iter().cloned());
        self.kept_out.extend(patterns);
    }

    pub fn retention(&self) -> Retention {
        Retention {
            hourly: self.keep_hourly,
            daily: self.keep_daily,
            weekly: self.keep_weekly,
            monthly: self.keep_monthly,
            yearly: self.keep_yearly,
        }
    }

    /// Archives are named `<host>-s<schedule id>-<timestamp>` so a schedule's
    /// prune can match its own archives only. Without a schedule they keep the
    /// legacy `<host>-<timestamp>` shape.
    pub fn archive_name(&self, timestamp: impl std::fmt::Display) -> String {
        shared::archive_names::archive_name(&self.hostname, self.schedule_id, timestamp)
    }

    /// Matches this schedule's archives; `None` without a schedule.
    pub fn schedule_archive_glob(&self) -> Option<ArchiveGlob> {
        self.schedule_id
            .map(|id| shared::archive_names::schedule_glob(&self.hostname, id))
    }

    /// Matches archives named before schedule ids were added to the name.
    /// Spelling out the date keeps it from matching the newer names.
    pub fn legacy_archive_glob(&self) -> ArchiveGlob {
        shared::archive_names::legacy_glob(&self.hostname)
    }

    /// The patterns a prune after this target's backup covers, each with what
    /// it keeps. A schedule only prunes its own archives, so another
    /// schedule's retention in the same repo cannot delete them. Archives set
    /// aside as incomplete are pruned apart from the others, so one is never
    /// kept in place of a complete archive.
    pub fn prunes(&self) -> Vec<(ArchiveGlob, Retention)> {
        let legacy = self.legacy_archive_glob();
        let prunes = match self.schedule_archive_glob() {
            Some(own) => vec![(own, self.retention()), (legacy, self.legacy_retention)],
            None => vec![(legacy, self.retention())],
        };
        let set_aside: Vec<_> = match self.incomplete_archives {
            IncompleteArchives::SetAside => prunes
                .iter()
                .map(|(glob, retention)| (glob.set_aside(), *retention))
                .collect(),
            IncompleteArchives::None | IncompleteArchives::Unmarked => Vec::new(),
        };
        prunes.into_iter().chain(set_aside).collect()
    }

    /// Construct a maintenance target (check/verify) from an existing backup target,
    /// overriding the hostname and clearing backup-specific fields irrelevant to
    /// maintenance operations.
    pub fn for_maintenance(base: &Self, hostname: String) -> Self {
        Self {
            target_name: base.target_name.clone(),
            schedule_id: base.schedule_id,
            repo_path: base.repo_path.clone(),
            ssh_user: base.ssh_user.clone(),
            ssh_host: base.ssh_host.clone(),
            ssh_port: base.ssh_port,
            ssh_host_key: base.ssh_host_key.clone(),
            passphrase: base.passphrase.clone(),
            compression: base.compression.clone(),
            rate_limit_kbps: base.rate_limit_kbps,
            accept_relocation: base.accept_relocation,
            remote_borg: base.remote_borg,
            hostname,
            ..Self::default()
        }
    }
}
