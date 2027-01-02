// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{io::Write, path::Path};

use shared::{
    database::DatabaseBackupConfig,
    snapshot::{DEFAULT_LVM_SNAPSHOT_PERCENT, FsSnapshotMode},
    ssh::known_hosts_host,
    types::RepoConfig,
    vm::VmSnapshotConfig,
};
use tracing::{error, warn};

use crate::{
    ServerEndpoint,
    backup::{BackupTarget, Pruning, Retention},
    ssh_forward::{SshForwardError, SshForwardSocket, run_ssh_forward},
};

pub struct RepoTransport {
    _ssh_forward: Option<SshForwardSocket>,
    _known_hosts: Option<KnownHostsFile>,
}

/// The `known_hosts` file that pins a repository host, deleted on drop.
///
/// Nothing keeps it open: on Windows, `ssh` opens it in a way that fails
/// while another process has it open for writing, and then refuses the host
/// as an unknown one.
pub(super) struct KnownHostsFile(tempfile::TempPath);

impl KnownHostsFile {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

pub(crate) async fn setup_ssh_forward(
    target: &mut BackupTarget,
    hostname: &str,
    server: &ServerEndpoint,
) -> RepoTransport {
    let known_hosts = match write_known_hosts(target) {
        Ok(known_hosts) => known_hosts,
        Err(e) => {
            error!(error = %e, "failed to create pinned SSH known_hosts file");
            None
        }
    };

    let socket = match SshForwardSocket::create() {
        Ok(s) => s,
        Err(e) => {
            warn!(error = %e, "ssh forward: failed to create socket, proceeding without");
            return RepoTransport {
                _ssh_forward: None,
                _known_hosts: known_hosts,
            };
        }
    };

    if let Err(e) = run_ssh_forward(&socket, server, hostname).await {
        warn!(error = %e, "{}", forward_failure(&e));
        return RepoTransport {
            _ssh_forward: None,
            _known_hosts: known_hosts,
        };
    }

    target.ssh_auth_sock = Some(socket.socket_path.clone());
    target.relay_losses = Some(socket.losses());
    RepoTransport {
        _ssh_forward: Some(socket),
        _known_hosts: known_hosts,
    }
}

pub(super) fn write_known_hosts(
    target: &mut BackupTarget,
) -> Result<Option<KnownHostsFile>, std::io::Error> {
    if target.ssh_host_key.is_empty() {
        return Ok(None);
    }

    let mut file = tempfile::NamedTempFile::new()?;
    writeln!(
        file,
        "{} {}",
        known_hosts_host(&target.ssh_host, target.ssh_port),
        target.ssh_host_key
    )?;
    file.flush()?;
    let file = KnownHostsFile(file.into_temp_path());
    target.known_hosts_path = Some(file.path().to_path_buf());
    Ok(Some(file))
}

/// The run's warning when its schedule asks for virtual machines that this
/// host does not stage.
pub(crate) const VMS_OFF_WARNING: &str =
    "This schedule asks for virtual machines, but this host has virtual machine staging turned \
     off, so none were included. Turn it on in the host's virtual machine settings.";

/// The run's warning when its schedule asks for database dumps that this
/// host has turned off.
pub(crate) const DATABASES_OFF_WARNING: &str =
    "This schedule asks for database dumps, but this host has database dumps turned off, so none \
     were included. Turn them on in the host's database settings.";

pub fn backup_target_from_repo(
    repo: &RepoConfig,
    hostname: &str,
    schedule_id: Option<i64>,
    vm_snapshot: &VmSnapshotConfig,
    database_backup: &DatabaseBackupConfig,
) -> BackupTarget {
    let schedule = schedule_id
        .and_then(|id| repo.schedules.iter().find(|s| s.id == id))
        .or_else(|| repo.schedules.first());
    // Staging needs both halves: the schedule opting in, and the host having
    // it switched on at all.
    let mut setup_warnings = Vec::new();
    let schedule_wants_vms = schedule.is_some_and(|s| s.vm_snapshot_enabled);
    let stages_vms = schedule_wants_vms && vm_snapshot.enabled;
    if schedule_wants_vms && !vm_snapshot.enabled {
        // Both halves are required, so this is not a bug - but silently
        // backing up no virtual machines is the one outcome an operator who
        // ticked the box would not expect, and nothing else would ever say so.
        warn!(
            schedule_id = ?schedule.map(|s| s.id),
            "the schedule asks for virtual machines but this host has staging turned off, so \
             none will be included"
        );
        setup_warnings.push(VMS_OFF_WARNING.to_owned());
    }
    let schedule_wants_databases = schedule.is_some_and(|s| s.database_backup_enabled);
    let dumps_databases = schedule_wants_databases && database_backup.enabled;
    if schedule_wants_databases && !database_backup.enabled {
        let schedule_id = schedule.map(|s| s.id);
        // As with virtual machines: not a bug, but the one outcome an
        // operator who ticked the box would not expect.
        warn!(
            ?schedule_id,
            "the schedule asks for databases but this host has database dumps turned off, so none \
             will be included"
        );
        setup_warnings.push(DATABASES_OFF_WARNING.to_owned());
    }
    let mut backup_sources = schedule.map_or_else(Vec::new, |s| s.backup_sources.clone());
    // The staging directory is part of the backup by virtue of staging, so the
    // operator never has to remember to list it as a source.
    if stages_vms
        && !backup_sources
            .iter()
            .any(|source| source == &vm_snapshot.staging_dir)
    {
        backup_sources.push(vm_snapshot.staging_dir.clone());
    }
    BackupTarget {
        target_name: repo.name.clone(),
        schedule_id: schedule.map(|s| s.id),
        repo_path: repo.repo_path.clone(),
        ssh_user: repo.ssh_user.clone(),
        ssh_host: repo.ssh_host.clone(),
        ssh_port: repo.ssh_port,
        ssh_host_key: repo.ssh_host_key.clone(),
        known_hosts_path: None,
        passphrase: repo.passphrase.clone(),
        hostname: hostname.to_owned(),
        compression: repo.compression.clone(),
        backup_sources,
        rate_limit_kbps: schedule.and_then(|s| s.rate_limit_kbps),
        // Without a schedule nobody chose a retention: all zero skips the prune.
        keep_hourly: schedule.map_or(0, |s| s.keep_hourly),
        keep_daily: schedule.map_or(0, |s| s.keep_daily),
        keep_weekly: schedule.map_or(0, |s| s.keep_weekly),
        keep_monthly: schedule.map_or(0, |s| s.keep_monthly),
        keep_yearly: schedule.map_or(0, |s| s.keep_yearly),
        legacy_retention: repo
            .schedules
            .iter()
            .map(|s| Retention {
                hourly: s.keep_hourly,
                daily: s.keep_daily,
                weekly: s.keep_weekly,
                monthly: s.keep_monthly,
                yearly: s.keep_yearly,
            })
            .reduce(Retention::union)
            .unwrap_or_default(),
        pruning: if repo.append_only {
            Pruning::Server
        } else {
            Pruning::Agent {
                compact: schedule.is_none_or(|s| s.compact_enabled),
            }
        },
        incomplete_archives: repo.incomplete_archives,
        vm_snapshot: stages_vms.then(|| vm_snapshot.clone()),
        database_backup: dumps_databases.then(|| database_backup.clone()),
        fs_snapshot: schedule.map_or(FsSnapshotMode::Off, |s| s.fs_snapshot),
        lvm_snapshot_percent: schedule
            .map_or(DEFAULT_LVM_SNAPSHOT_PERCENT, |s| s.lvm_snapshot_percent),
        run_events: None,
        pre_backup_commands: schedule.map_or_else(Vec::new, |s| s.pre_backup_commands.clone()),
        post_backup_commands: schedule.map_or_else(Vec::new, |s| s.post_backup_commands.clone()),
        hook_timeout_seconds: schedule.map_or(60, |s| s.hook_timeout_seconds),
        hook_source: schedule.and_then(|s| s.hook_source),
        hook_command_sources: schedule.and_then(|s| s.hook_command_sources.clone()),
        schedule_name: schedule.map_or_else(String::new, |s| s.name.clone()),
        skip_targets: Vec::new(),
        exclude_patterns: schedule.map_or_else(Vec::new, |s| s.exclude_patterns.clone()),
        include_patterns: schedule.map_or_else(Vec::new, |s| s.include_patterns.clone()),
        kept_out: Vec::new(),
        file_change_patterns: schedule.map_or_else(Vec::new, |s| s.file_change_patterns.clone()),
        ssh_auth_sock: None,
        relay_losses: None,
        transport: None,
        canary_enabled: schedule.is_some_and(|s| s.canary_enabled),
        accept_relocation: repo.accept_relocation,
        remote_borg: repo.remote_borg,
        setup_warnings,
        stall_timeout: shared::borg::stall_timeout(repo.borg_stall_timeout_secs),
        // A server-wide setting: the executor fills it in.
        dump_stall_timeout_secs: None,
    }
}

/// What the log says when the SSH agent forward can't be set up; the
/// operation goes on without it.
fn forward_failure(error: &SshForwardError) -> &'static str {
    match error {
        SshForwardError::Url(_) => "ssh forward: bad relay url",
        SshForwardError::Bind(_) => "ssh forward: failed to bind, proceeding without",
        #[cfg(unix)]
        SshForwardError::TempDir(_) => "ssh forward: setup failed, proceeding without",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::test_support::endpoint;

    #[tokio::test]
    async fn a_forward_that_cannot_start_leaves_the_target_without_one() {
        let mut target = crate::backup::tests::test_target();

        // No server URL to build the relay's from.
        let _transport = setup_ssh_forward(&mut target, "host", &endpoint("")).await;

        assert_eq!(target.ssh_auth_sock, None);
    }

    #[tokio::test]
    async fn a_started_forward_points_the_target_at_its_socket() {
        let mut target = crate::backup::tests::test_target();

        let _transport =
            setup_ssh_forward(&mut target, "host", &endpoint("https://backup.example")).await;

        assert!(target.ssh_auth_sock.is_some());
    }

    #[test]
    fn each_forward_failure_says_what_failed() {
        let io = || std::io::Error::other("denied");
        assert_eq!(
            forward_failure(&SshForwardError::Url("no host".to_owned())),
            "ssh forward: bad relay url"
        );
        assert_eq!(
            forward_failure(&SshForwardError::Bind(io())),
            "ssh forward: failed to bind, proceeding without"
        );
        #[cfg(unix)]
        assert_eq!(
            forward_failure(&SshForwardError::TempDir(io())),
            "ssh forward: setup failed, proceeding without"
        );
    }
}
