// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use shared::{
    archive_names,
    borg::env::{EnvParams, rsh_for_target},
    database::EXCLUDED_WHILE_DUMPING,
    hooks::{HookPhase, HookSource},
    task_registry::TaskRegistry,
    types::{BackupStatus, BackupWarningKind, IncompleteArchives, canary_failure_warning},
};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::{
    borg::Borg,
    database::{CommandExec, PreparedDumps},
    host_policy::{HookRules, HostLimits},
};

mod canary;
mod checkpoint;
mod create;
mod hook;
mod hook_run;
pub(crate) mod include_descent;
mod maintenance;
mod parse;
mod relay_retry;
mod special_files;
mod system_files;
mod target;
mod user_excludes;
pub(crate) mod watchdog;

pub use shared::prune::Retention;

pub use self::{
    canary::RunCanary,
    relay_retry::RelayRetry,
    target::{BackupTarget, Pruning},
};
pub(crate) use self::{
    create::SKIP_MARKED_FOLDERS,
    parse::{describe_borg_failure, is_damage, keep_diagnostics, name_some, warning_status_log},
    system_files::never_backed_up,
};
use self::{
    hook_run::HookRun,
    include_descent::{Rules, Selection},
    relay_retry::{BorgStep, Next},
    user_excludes::UserExcludes,
};

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("backup skipped: {0}")]
    Skipped(String),
    #[error("borg command failed: {0}")]
    BorgFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Borg could not be started, or its output could not be read. Carries the
    /// exact command, so the report shows what was attempted.
    #[error("could not run borg: {source}")]
    BorgIo {
        command: String,
        source: std::io::Error,
    },
    #[error("stats parse error: {0}")]
    StatsParse(String),
    #[error("borg command timed out after {seconds} seconds: {command}")]
    Timeout { seconds: u64, command: String },
    #[error("{0}")]
    DumpFailed(String),
    #[error("{0}")]
    SnapshotFailed(String),
    /// borg could not log in to the repository host because the agent's
    /// connection to the server, whose SSH relay lends it the login key,
    /// dropped while it tried. borg itself blames the key (`Permission
    /// denied (publickey)`), which is not what went wrong.
    #[error(
        "borg {step} could not log in to the repository host: the agent's connection to the \
         server dropped, taking the SSH relay that lends it the login key with it (tried {tries} \
         time(s))"
    )]
    RelayLost { step: BorgStep, tries: u32 },
    /// A pre- or post-backup command failed or ran past its timeout.
    #[error("{message}")]
    HookFailed {
        message: String,
        defined_in: Option<HookSource>,
    },
    /// The host's policy refuses what the backup would run.
    #[error("{0}")]
    HostPolicy(String),
    /// `borg create` made no progress for the stall limit and was stopped;
    /// the message names what it was stuck on.
    #[error("{message}")]
    Stalled { message: String, command: String },
}

impl BackupError {
    pub fn borg_command(&self) -> Option<&str> {
        match self {
            Self::Timeout { command, .. }
            | Self::BorgIo { command, .. }
            | Self::Stalled { command, .. } => Some(command.as_str()),
            Self::Skipped(_)
            | Self::BorgFailed(_)
            | Self::Io(_)
            | Self::StatsParse(_)
            | Self::DumpFailed(_)
            | Self::SnapshotFailed(_)
            | Self::RelayLost { .. }
            | Self::HookFailed { .. }
            | Self::HostPolicy(_) => None,
        }
    }

    /// Where the command that failed the run is defined, if one did.
    pub fn failed_command_source(&self) -> Option<HookSource> {
        match self {
            Self::HookFailed { defined_in, .. } => *defined_in,
            Self::Skipped(_)
            | Self::BorgFailed(_)
            | Self::Io(_)
            | Self::BorgIo { .. }
            | Self::StatsParse(_)
            | Self::Timeout { .. }
            | Self::DumpFailed(_)
            | Self::SnapshotFailed(_)
            | Self::RelayLost { .. }
            | Self::HostPolicy(_)
            | Self::Stalled { .. } => None,
        }
    }

    /// This error with `warnings` added to its message, so what a run found
    /// before it failed still shows in its report: a snapshot that could not
    /// be removed after borg ran, or a failed canary check. A timeout's
    /// message names only the command; its warnings reach the agent's log.
    fn with_snapshot_warnings(self, warnings: &[String]) -> Self {
        if warnings.is_empty() {
            return self;
        }
        for warning in warnings {
            warn!(warning = %warning, "Warning of a failed backup");
        }
        let noted = |message: String| format!("{message}; {}", warnings.join("; "));
        match self {
            Self::Skipped(message) => Self::Skipped(noted(message)),
            Self::BorgFailed(message) => Self::BorgFailed(noted(message)),
            Self::StatsParse(message) => Self::StatsParse(noted(message)),
            Self::DumpFailed(message) => Self::DumpFailed(noted(message)),
            Self::SnapshotFailed(message) => Self::SnapshotFailed(noted(message)),
            Self::HostPolicy(message) => Self::HostPolicy(noted(message)),
            Self::HookFailed {
                message,
                defined_in,
            } => Self::HookFailed {
                message: noted(message),
                defined_in,
            },
            Self::Io(error) => {
                Self::Io(std::io::Error::new(error.kind(), noted(error.to_string())))
            }
            Self::BorgIo { command, source } => Self::BorgIo {
                command,
                source: std::io::Error::new(source.kind(), noted(source.to_string())),
            },
            Self::Stalled { message, command } => Self::Stalled {
                message: noted(message),
                command,
            },
            kept @ (Self::Timeout { .. } | Self::RelayLost { .. }) => kept,
        }
    }
}

#[derive(Debug)]
pub struct BackupResult {
    pub status: BackupStatus,
    pub original_size: i64,
    pub compressed_size: i64,
    pub deduplicated_size: i64,
    pub repo_unique_csize: i64,
    pub files_processed: i64,
    pub duration_secs: i64,
    pub error_message: Option<String>,
    pub warnings: Vec<String>,
    pub warning_kind: BackupWarningKind,
    pub archive_name: Option<String>,
    pub borg_command: Option<String>,
    /// Where the command that failed a run with a result is defined.
    pub failed_command_source: Option<HookSource>,
    pub canary_result: Option<CanaryResult>,
}

#[derive(Debug)]
pub struct CanaryResult {
    pub success: bool,
    pub archive_name: String,
    pub error_message: Option<String>,
}

#[derive(Clone)]
pub struct BackupEngine {
    borg: Borg,
    borg_timeout: Option<Duration>,
    /// Kept alongside `borg` so the virtual-machine staging that runs before
    /// a backup registers its children with the same registry shutdown
    /// drains, rather than leaving `virsh` and `qemu-img` unreachable.
    task_registry: TaskRegistry,
    /// How long a hook command that ran past its timeout gets to exit after
    /// SIGTERM before it is killed.
    hook_kill_grace: Duration,
    /// How long a failed database dump keeps its pipe open after borg was told
    /// to stop: past the point where borg is killed outright, so it can never
    /// read the end of the truncated dump and commit it.
    dump_abort_hold: Duration,
    /// What the host's policy lets a backup run: its hooks, dumps and
    /// virtual machines.
    limits: std::sync::Arc<HostLimits>,
    /// The libvirt doubles a test stages virtual machines with, in place of
    /// the `virsh` and `qemu-img` on `PATH`.
    #[cfg(all(test, unix))]
    vm_tools: Option<crate::vm::MockVmTools>,
    /// How the host's virtual machines are reached.
    vm_access: crate::vm_access::VmAccess,
    /// Whether the agent is connected to the server, which a step the SSH
    /// relay failed waits for before it is tried again.
    server_link: Option<crate::link::ServerLink>,
    /// How a step the SSH relay failed is tried again.
    relay_retry: RelayRetry,
}

impl BackupEngine {
    pub fn new(task_registry: TaskRegistry) -> Self {
        Self {
            borg: Borg::new(task_registry.clone()),
            borg_timeout: None,
            task_registry,
            hook_kill_grace: shared::borg::kill_escalation_delay(),
            dump_abort_hold: shared::borg::kill_escalation_delay()
                .saturating_add(Duration::from_secs(1)),
            limits: std::sync::Arc::default(),
            #[cfg(all(test, unix))]
            vm_tools: None,
            vm_access: crate::vm_access::VmAccess::default(),
            server_link: None,
            relay_retry: RelayRetry::default(),
        }
    }

    /// Waits for the agent to be connected to the server, through `link`,
    /// before trying again a step the SSH relay failed.
    #[must_use]
    pub fn with_server_link(mut self, link: crate::link::ServerLink) -> Self {
        self.server_link = Some(link);
        self
    }

    /// Tries a step the SSH relay failed again as `retry` says.
    #[cfg(all(test, unix))]
    #[must_use]
    pub(crate) fn with_relay_retry(mut self, retry: RelayRetry) -> Self {
        self.relay_retry = retry;
        self
    }

    /// This engine, held to the host's policy.
    #[must_use]
    pub fn with_host_limits(mut self, limits: std::sync::Arc<HostLimits>) -> Self {
        self.limits = limits;
        self
    }

    /// What the host's policy lets a backup run.
    #[must_use]
    pub fn host_limits(&self) -> &HostLimits {
        &self.limits
    }

    /// The registry every child this engine starts registers with.
    #[must_use]
    pub fn task_registry(&self) -> &TaskRegistry {
        &self.task_registry
    }

    /// A stager for `config` whose `virsh` and `qemu-img` children register
    /// with this engine's registry, so shutdown drains them with borg's, and
    /// which touches only the domains the host's policy lists, if it does.
    #[must_use]
    pub fn vm_stager(&self, config: shared::vm::VmSnapshotConfig) -> crate::vm::VmStager {
        let allowed = self.limits.policy.vm_domains.clone();
        #[cfg(all(test, unix))]
        if let Some(tools) = &self.vm_tools {
            return tools
                .stager(config, self.task_registry().clone())
                .limited_to(allowed);
        }
        crate::vm::VmStager::new(config, self.task_registry().clone()).limited_to(allowed)
    }

    /// How this engine gets at the host's virtual machines.
    #[must_use]
    pub fn vm_access(&self) -> &crate::vm_access::VmAccess {
        &self.vm_access
    }

    /// This engine, reaching the host's virtual machines through `access`.
    #[must_use]
    pub fn with_vm_access(mut self, access: crate::vm_access::VmAccess) -> Self {
        self.vm_access = access;
        self
    }

    /// Stages virtual machines with the libvirt doubles in `tools` rather than
    /// the tools on `PATH`. The doubles are shell scripts, so Unix only.
    #[cfg(all(test, unix))]
    #[must_use]
    pub(crate) fn with_vm_tools(mut self, tools: crate::vm::MockVmTools) -> Self {
        self.vm_tools = Some(tools);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_config(borg_binary: PathBuf, extra_env: Vec<(String, String)>) -> Self {
        Self {
            borg: Borg::with_extra_env(borg_binary, extra_env),
            borg_timeout: None,
            task_registry: TaskRegistry::default(),
            hook_kill_grace: shared::borg::kill_escalation_delay(),
            dump_abort_hold: Duration::from_millis(100),
            limits: std::sync::Arc::default(),
            #[cfg(unix)]
            vm_tools: None,
            vm_access: crate::vm_access::VmAccess::default(),
            server_link: None,
            relay_retry: RelayRetry::default(),
        }
    }

    /// This engine, which runs `borg_2` for repositories borg 2 created.
    #[cfg(all(test, unix))]
    pub(crate) fn with_borg_2(self, borg_2: shared::borg::Borg2) -> Self {
        Self {
            borg: self.borg.clone().with_borg_2(borg_2),
            ..self
        }
    }

    #[cfg(all(test, unix))]
    fn with_config_and_timeout(
        borg_binary: PathBuf,
        extra_env: Vec<(String, String)>,
        borg_timeout: Option<Duration>,
    ) -> Self {
        Self {
            borg_timeout,
            ..Self::with_config(borg_binary, extra_env)
        }
    }

    #[cfg(test)]
    pub async fn run_backup(
        &self,
        target: &BackupTarget,
        canary: Option<&CanaryToken>,
        log_tx: Option<mpsc::Sender<String>>,
    ) -> Result<BackupResult, BackupError> {
        let mut canary = canary.cloned().map(RunCanary::written);
        self.run_backup_with_dumps::<crate::database::RuntimeClients>(
            target,
            canary.as_mut(),
            log_tx,
            None,
        )
        .await
    }

    /// The files telling borg what to leave out of the archive of `target`,
    /// and the scan of its sources for the special files they leave out. A
    /// run streaming dumps from `dump_dir` reads special files, so every FIFO
    /// and device in its sources is excluded; any other run excludes none.
    async fn write_pattern_files(
        target: &BackupTarget,
        dump_dir: Option<&Path>,
    ) -> Result<PatternFiles, BackupError> {
        let scan = match dump_dir {
            Some(dir) => special_files::find(&target.backup_sources, &[dir.to_path_buf()]).await,
            None => special_files::Scan::default(),
        };
        let includes = matching_snapshots(target, target.include_patterns.clone());
        let kept_out = target.kept_out.iter().cloned();
        let kept_out = kept_out.chain(dumping_guards(dump_dir.is_some())).collect();
        let sources = target.backup_sources.iter().cloned();
        let sources = sources.chain(dump_dir.map(|dir| dir.to_string_lossy().into_owned()));
        let rules = Rules::new(Selection {
            includes: &includes,
            excludes: exclude_patterns(target, dump_dir.is_some()),
            kept_out: &matching_snapshots(target, kept_out),
            sources: &matching_snapshots(target, sources.collect()),
        });
        let include =
            Self::write_patterns_file(&special_files::exclusions(&scan.special), &includes)?;
        rules.append_to(include.as_ref())?;
        Ok(PatternFiles {
            exclude: Self::write_exclude_file(&rules.excludes)?,
            include,
            scan,
        })
    }

    /// Runs the whole backup of `target`, streaming `dumps` into the archive
    /// while `borg create` runs. `canary` is written, checked and removed
    /// again on the way.
    pub async fn run_backup_with_dumps<E: CommandExec>(
        &self,
        target: &BackupTarget,
        mut canary: Option<&mut RunCanary>,
        log_tx: Option<mpsc::Sender<String>>,
        dumps: Option<&PreparedDumps<E>>,
    ) -> Result<BackupResult, BackupError> {
        let start = Instant::now();
        let target_name = &target.target_name;

        if target
            .skip_targets
            .iter()
            .any(|skip| skip == &target.target_name)
        {
            warn!(target_name = %target_name, "Skipping target listed in skip_targets");
            return Err(BackupError::Skipped(format!(
                "target {target_name} is listed in skip_targets"
            )));
        }

        self.run_pre_backup_commands(target, canary.as_deref_mut(), log_tx.as_ref())
            .await?;

        let patterns = Self::write_pattern_files(target, dumps.map(PreparedDumps::dir)).await?;

        // After the pre-backup commands, which may have quiesced an
        // application, and right before borg reads.
        let snapshots = take_snapshots(target, dumps.map(PreparedDumps::dir))
            .await
            .map_err(BackupError::SnapshotFailed)?;
        let created = self
            .create_retrying_relay_losses(
                target,
                patterns.exclude.path(),
                patterns.include.as_ref().map(tempfile::NamedTempFile::path),
                log_tx.clone(),
                create::ReadFrom {
                    dumps,
                    snapshots: snapshots.as_ref(),
                },
            )
            .await;
        // A post-backup command may unmount the source.
        if let Some(canary) = &mut canary {
            canary.remove().await;
        }
        let snapshot_warnings = match snapshots {
            Some(snapshots) => {
                let mut warnings = snapshots.warnings().to_vec();
                warnings.extend(snapshots.remove().await);
                warnings
            }
            None => Vec::new(),
        };
        let mut create_result =
            created.map_err(|e| e.with_snapshot_warnings(&snapshot_warnings))?;
        self.set_aside_if_incomplete(target, &mut create_result)
            .await;
        create_result.note_warnings(snapshot_warnings);
        create_result.note_warnings(patterns.scan.warnings(&UserExcludes::new(
            &target.exclude_patterns,
            &target.include_patterns,
        )));

        // A run whose `borg create` failed fails whatever its canary says.
        let canary = canary.as_deref().and_then(RunCanary::token);
        let canary_result = match canary.filter(|_| !create_result.has_failed()) {
            Some(canary) => {
                self.verify_canary_after_create(target, canary, &mut create_result)
                    .await
            }
            None => None,
        };
        // A run that fails from here on reports no canary result of its own.
        let canary_failure: Vec<String> = canary_result
            .iter()
            .filter(|canary| !canary.success)
            .map(|c| canary_failure_warning(&c.archive_name, c.error_message.as_deref()))
            .collect();
        self.finish_run(target, log_tx.as_ref(), &mut create_result)
            .await
            .map_err(|e| e.with_snapshot_warnings(&canary_failure))?;
        create_result.name_incomplete_archive_of_a_failure();
        // An archive a failed run set aside is told by its name. Under its
        // ordinary name, only this report can tell that it is incomplete.
        let archive_name = Some(create_result.archive_name).filter(|name| {
            create_result.status != BackupStatus::Failed || !archive_names::is_set_aside(name)
        });

        let duration_secs = i64::try_from(start.elapsed().as_secs()).unwrap_or(i64::MAX);

        Ok(BackupResult {
            status: create_result.status,
            original_size: create_result.stats.original_size,
            compressed_size: create_result.stats.compressed_size,
            deduplicated_size: create_result.stats.deduplicated_size,
            repo_unique_csize: create_result.stats.repo_unique_csize,
            files_processed: create_result.stats.files_processed,
            duration_secs,
            error_message: create_result.error_message,
            warnings: create_result.warnings,
            warning_kind: create_result.warning_kind,
            archive_name,
            borg_command: Some(create_result.borg_command),
            failed_command_source: create_result.failed_command_source,
            canary_result,
        })
    }

    /// Runs the pre-backup commands, then writes `canary`: one of them may
    /// have mounted the source, and a snapshot has to hold the file.
    async fn run_pre_backup_commands(
        &self,
        target: &BackupTarget,
        canary: Option<&mut RunCanary>,
        log_tx: Option<&mpsc::Sender<String>>,
    ) -> Result<(), BackupError> {
        for hook in HookRun::all_of(target, HookPhase::PreBackup) {
            self.run_hook_command(&hook, log_tx).await?;
        }
        if let Some(canary) = canary {
            canary.write(&target.backup_sources).await;
        }
        Ok(())
    }

    /// What follows a written archive: its maintenance, then the post-backup
    /// commands.
    async fn finish_run(
        &self,
        target: &BackupTarget,
        log_tx: Option<&mpsc::Sender<String>>,
        create_result: &mut CreateResult,
    ) -> Result<(), BackupError> {
        self.maintain_after_create(target, create_result).await?;
        self.run_post_backup_commands(target, create_result, log_tx)
            .await
    }

    /// Runs `borg create`, running it again, under a new archive name, as
    /// long as the SSH relay fails its login; see [`relay_retry`].
    async fn create_retrying_relay_losses<E: CommandExec>(
        &self,
        target: &BackupTarget,
        exclude_file: &Path,
        include_file: Option<&Path>,
        log_tx: Option<mpsc::Sender<String>>,
        read_from: create::ReadFrom<'_, E>,
    ) -> Result<CreateResult, BackupError> {
        let mut attempts = self.relay_attempts(target, BorgStep::Create);
        let mut failed_name = None;
        loop {
            let mark = attempts.mark();
            let archive_name = create::fresh_archive_name(target, failed_name.as_deref()).await;
            let created = self
                .run_borg_create(
                    target,
                    exclude_file,
                    include_file,
                    log_tx.clone(),
                    &read_from,
                    archive_name.clone(),
                )
                .await;
            match attempts.next(created, mark).await {
                Next::Done(created) => return created,
                // The next try writes an archive of its own, under a name of
                // its own; whatever this one left half-written goes first.
                Next::Retry => {
                    self.delete_checkpoint(target, &archive_name).await;
                    failed_name = Some(archive_name);
                }
            }
        }
    }

    /// Checks the canary in the archive just written. A check the SSH relay
    /// kept failing says nothing about the archive, so it is left unchecked
    /// and the run warns about it, instead of reporting a canary mismatch.
    async fn verify_canary_after_create(
        &self,
        target: &BackupTarget,
        canary: &CanaryToken,
        create_result: &mut CreateResult,
    ) -> Option<CanaryResult> {
        let archive_name = create_result.archive_name.clone();
        let checked = self
            .retrying_relay_losses(target, BorgStep::CanaryCheck, || {
                self.extract_and_verify_canary(target, canary, &archive_name)
            })
            .await;
        match checked {
            Err(lost @ BackupError::RelayLost { .. }) => {
                create_result.note_warnings(vec![format!(
                    "{lost}. The archive was written, but its canary file was not checked."
                )]);
                None
            }
            checked => Some(Self::canary_result(checked, &archive_name)),
        }
    }

    /// Runs the post-backup commands up to the first that fails, which fails
    /// the run. After an incomplete backup the run still has a result: its
    /// report has to say that the archive it leaves behind is incomplete. None
    /// runs once `borg create` has failed the run: one may delete what was
    /// never backed up.
    async fn run_post_backup_commands(
        &self,
        target: &BackupTarget,
        create_result: &mut CreateResult,
        log_tx: Option<&mpsc::Sender<String>>,
    ) -> Result<(), BackupError> {
        if create_result.has_failed() {
            return Ok(());
        }
        for hook in HookRun::all_of(target, HookPhase::PostBackup) {
            if let Err(e) = self.run_hook_command(&hook, log_tx).await {
                if !create_result.is_incomplete() {
                    return Err(e);
                }
                create_result.status = BackupStatus::Failed;
                create_result.error_message = Some(e.to_string());
                create_result.failed_command_source = e.failed_command_source();
                break;
            }
        }
        Ok(())
    }

    /// Does the maintenance `target` leaves to the agent, unless an incomplete
    /// archive makes it unsafe: old archives stay when the one just written
    /// cannot take their place, or when the repository holds an incomplete
    /// one a prune would mistake for a complete one.
    async fn maintain_after_create(
        &self,
        target: &BackupTarget,
        create_result: &mut CreateResult,
    ) -> Result<(), BackupError> {
        let compact = match target.pruning {
            Pruning::Server => {
                info!(
                    target = %target.target_name,
                    "append-only repository: the server prunes and compacts it during maintenance"
                );
                return Ok(());
            }
            Pruning::Agent { compact } => compact,
        };
        if create_result.is_incomplete() {
            create_result.note_warnings(vec![
                "A backup source was missing or went away during the backup, so this archive is \
                 incomplete. Old archives were not pruned and the repository was not compacted."
                    .to_owned(),
            ]);
            return Ok(());
        }
        if target.incomplete_archives == IncompleteArchives::Unmarked {
            create_result.note_warnings(vec![
                "The repository holds an incomplete archive of an earlier run that could not be \
                 set aside yet. Old archives were not pruned and the repository was not compacted."
                    .to_owned(),
            ]);
            return Ok(());
        }
        let maintenance_warnings = self.run_agent_maintenance(target, compact).await?;
        create_result.note_warnings(maintenance_warnings);
        Ok(())
    }

    /// Prunes, then compacts if `compact` is set, once the archive is
    /// written. A step the SSH relay kept failing does not fail the run, whose
    /// archive is safe: it is skipped with a warning, returned, and done by the
    /// next run.
    async fn run_agent_maintenance(
        &self,
        target: &BackupTarget,
        compact: bool,
    ) -> Result<Vec<String>, BackupError> {
        let skipped = |lost: BackupError, what: &str| {
            vec![format!(
                "{lost}. The archive was written; {what} the next run does it."
            )]
        };
        match self
            .retrying_relay_losses(target, BorgStep::Prune, || self.run_borg_prune(target))
            .await
        {
            Ok(()) => {}
            Err(lost @ BackupError::RelayLost { .. }) => {
                let what = if compact {
                    "old archives were not pruned and the repository was not compacted;"
                } else {
                    "old archives were not pruned;"
                };
                return Ok(skipped(lost, what));
            }
            Err(e) => return Err(e),
        }
        if !compact {
            return Ok(Vec::new());
        }
        match self
            .retrying_relay_losses(target, BorgStep::Compact, || self.run_borg_compact(target))
            .await
        {
            Ok(()) => Ok(Vec::new()),
            Err(lost @ BackupError::RelayLost { .. }) => {
                Ok(skipped(lost, "the repository was not compacted;"))
            }
            Err(e) => Err(e),
        }
    }

    async fn run_hook_command(
        &self,
        hook: &HookRun<'_>,
        log_tx: Option<&mpsc::Sender<String>>,
    ) -> Result<(), BackupError> {
        let HookRun { cmd, phase, .. } = *hook;
        let label = phase.to_string();
        let timeout_seconds = hook.timeout_seconds();
        info!("Running {label} hook command (timeout {timeout_seconds}s)");

        let live = log_tx.map(|log_tx| hook::LiveOutput { log_tx, phase });
        let program = match &self.limits.hooks {
            HookRules::Any => hook::shell(&cmd.command),
            // Checked again right before it runs: the script may have
            // changed since the backup was checked against the policy.
            #[cfg(unix)]
            HookRules::Local(local) => {
                let script = local.resolve(&cmd.command).await.map_err(|e| {
                    BackupError::HostPolicy(format!(
                        "this host's policy ({}) refuses the {label} command: {e}",
                        shared::host_policy::POLICY_FILE
                    ))
                })?;
                tokio::process::Command::new(script)
            }
            HookRules::Off => {
                return Err(BackupError::HostPolicy(
                    crate::host_policy::PolicyRefusal::HooksOff.to_string(),
                ));
            }
        };
        let Some(output) = hook::run_program(
            program,
            Duration::from_secs(timeout_seconds.into()),
            self.hook_kill_grace,
            &self.task_registry,
            live.as_ref(),
        )
        .await?
        else {
            return Err(hook.timed_out());
        };

        if !output.status.success() {
            // Not what it printed, which may hold a secret.
            error!("{label} hook command failed ({})", output.status);
            return Err(hook.failed(&output));
        }

        Ok(())
    }

    async fn run_borg_command(
        &self,
        target: &BackupTarget,
        args: &[&str],
        env_vars: &[(String, String)],
    ) -> Result<std::process::Output, BackupError> {
        let written = target.borg().args(args);
        let run = self.borg.run(&written, env_vars);
        self.within_timeout(target, args, run).await
    }

    async fn run_borg_command_in_dir(
        &self,
        target: &BackupTarget,
        args: &[&str],
        env_vars: &[(String, String)],
        dir: &Path,
    ) -> Result<std::process::Output, BackupError> {
        let written = target.borg().args(args);
        let run = self.borg.run_in_dir(&written, env_vars, dir);
        self.within_timeout(target, args, run).await
    }

    /// Waits for `run`, a borg command with `args`, as long as this engine
    /// lets borg take.
    async fn within_timeout(
        &self,
        target: &BackupTarget,
        args: &[&str],
        run: impl Future<Output = std::io::Result<std::process::Output>>,
    ) -> Result<std::process::Output, BackupError> {
        let Some(timeout) = self.borg_timeout else {
            return Ok(run.await?);
        };
        let output =
            tokio::time::timeout(timeout, run)
                .await
                .map_err(|_| BackupError::Timeout {
                    seconds: timeout_secs(timeout),
                    command: Self::format_command_slice(target, args),
                })?;
        Ok(output?)
    }
}

/// Names one run's snapshots, its record and its mount directory: the
/// schedule (or `manual`), the time and a random part, as two runs of one
/// schedule, one per target, can start on a host in the same second.
#[cfg(any(target_os = "linux", windows))]
fn snapshot_tag(schedule_id: Option<i64>) -> String {
    let run = schedule_id.map_or_else(|| "manual".to_owned(), |id| format!("schedule-{id}"));
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{run}-{}-{}",
        shared::time::Timestamp::now().unix_secs(),
        unique.get(..8).unwrap_or(&unique)
    )
}

/// Snapshots the backup's sources when its schedule asks for it, keeping
/// borg's own directories and the database dump pipes live.
async fn take_snapshots(
    target: &BackupTarget,
    dumps_dir: Option<&Path>,
) -> Result<Option<crate::snapshot::Snapshots>, String> {
    if !target.fs_snapshot.is_on() {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    {
        let mut keep_live = crate::snapshot::borg_dirs(|variable| std::env::var_os(variable));
        keep_live.extend(dumps_dir.map(Path::to_path_buf));
        crate::snapshot::take(crate::snapshot::Request {
            sources: target.backup_sources.clone(),
            mode: target.fs_snapshot,
            lvm_percent: target.lvm_snapshot_percent,
            tag: snapshot_tag(target.schedule_id),
            keep_live,
            events: target.run_events.clone(),
            tools: crate::snapshot::Tools::from_env(),
            record_dir: crate::snapshot::record_dir(),
            mount_root: PathBuf::from(crate::snapshot::MOUNT_ROOT),
            device_wait: crate::snapshot::DEVICE_WAIT,
        })
        .await
        .map(Some)
    }
    #[cfg(windows)]
    {
        // Databases are only dumped on Unix, and no LVM snapshot is sized.
        let _ = (dumps_dir, target.lvm_snapshot_percent);
        let repository = shared::types::build_repo_url(
            &target.ssh_user,
            &target.ssh_host,
            target.ssh_port,
            &target.repo_path,
        );
        crate::snapshot::take_vss(
            target.backup_sources.clone(),
            target.fs_snapshot,
            snapshot_tag(target.schedule_id),
            &repository,
            target.run_events.clone(),
        )
        .await
        .map(Some)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        // Nothing to keep live, and no LVM snapshot to size.
        let _ = (dumps_dir, target.lvm_snapshot_percent);
        crate::snapshot::unavailable(target.fs_snapshot, target.run_events.as_ref())
            .await
            .map(Some)
    }
}

/// The exclude patterns of `target`'s run. A run that streams database dumps
/// reads special files, so it also leaves out the directories full of them.
fn exclude_patterns(target: &BackupTarget, dumps_databases: bool) -> Vec<String> {
    let patterns = target
        .exclude_patterns
        .iter()
        .cloned()
        .chain(dumping_guards(dumps_databases))
        .collect();
    matching_snapshots(target, patterns)
}

/// The exclude patterns for the directories full of special files, when the
/// run streams database dumps.
fn dumping_guards(dumps_databases: bool) -> impl Iterator<Item = String> {
    EXCLUDED_WHILE_DUMPING
        .iter()
        .filter(move |_| dumps_databases)
        .map(|dir| format!("pp:{dir}"))
}

/// `patterns` of `target`'s run, so that they match what it reads from a
/// snapshot: on Windows, a file has another path there.
fn matching_snapshots(target: &BackupTarget, patterns: Vec<String>) -> Vec<String> {
    let snapshotted = cfg!(windows) && target.fs_snapshot.is_on();
    crate::snapshot::drive_patterns::for_run(patterns, snapshotted)
}

/// The `--rsh` command for `target`: pinned to its `known_hosts_path` when
/// set, otherwise auto-accepting a new host key unless one was already
/// recorded out of band. Shared by [`BackupEngine`] and the task executor,
/// which both run borg against the same kind of target.
pub(crate) fn borg_rsh_for_target(target: &BackupTarget) -> String {
    rsh_for_target(&target.ssh_host_key, target.known_hosts_path.as_deref())
}

/// The environment borg needs to run a backup/maintenance command against
/// `target`'s repository. Shared by [`BackupEngine`] and the task executor,
/// which both run borg against the same kind of target.
pub(crate) fn borg_env(target: &BackupTarget) -> Vec<(String, String)> {
    shared::borg::env::build_env(&EnvParams {
        ssh_user: &target.ssh_user,
        ssh_host: &target.ssh_host,
        ssh_port: target.ssh_port,
        repo_path: &target.repo_path,
        passphrase: &target.passphrase,
        hostname: &target.hostname,
        ssh_host_key: &target.ssh_host_key,
        known_hosts_path: target.known_hosts_path.as_deref(),
        accept_relocation: target.accept_relocation,
        remote_borg: target.remote_borg,
        ssh_auth_sock: target.ssh_auth_sock.as_deref(),
    })
}

fn timeout_secs(timeout: Duration) -> u64 {
    timeout.as_secs().max(1)
}

#[derive(Debug, Clone)]
pub struct CanaryToken {
    pub nonce: String,
    pub canary_path: PathBuf,
    pub expected_content: String,
}

/// What tells borg which paths to leave out of an archive.
struct PatternFiles {
    /// For `--exclude-from`.
    exclude: tempfile::NamedTempFile,
    /// For `--patterns-from`, if the run needs one.
    include: Option<tempfile::NamedTempFile>,
    /// The special files in the sources, which these leave out.
    scan: special_files::Scan,
}

struct CreateResult {
    status: BackupStatus,
    stats: ParsedStats,
    error_message: Option<String>,
    warnings: Vec<String>,
    warning_kind: BackupWarningKind,
    archive_name: String,
    borg_command: String,
    failed_command_source: Option<HookSource>,
}

impl CreateResult {
    /// Whether a backup source was missing, or went away while borg read it.
    fn is_incomplete(&self) -> bool {
        self.warning_kind == BackupWarningKind::SourceUnreadable
    }

    fn has_failed(&self) -> bool {
        self.status == BackupStatus::Failed
    }

    /// Adds the incomplete archive a failed run left behind to its error: the
    /// report of a failed run lists no archive.
    fn name_incomplete_archive_of_a_failure(&mut self) {
        if !self.has_failed() || !self.is_incomplete() {
            return;
        }
        let name = &self.archive_name;
        let archive = if archive_names::is_set_aside(name) {
            format!("the incomplete archive it wrote was set aside as '{name}'")
        } else {
            format!("the archive it wrote, '{name}', is incomplete and could not be set aside")
        };
        let message: Vec<String> = self
            .error_message
            .take()
            .into_iter()
            .chain([archive])
            .collect();
        self.error_message = Some(message.join("; "));
    }

    /// Notes `warnings` about the run, such as a source its snapshots left
    /// to be read live or a dump borg did not read. A backup that succeeded
    /// otherwise ends with a warning, and the first of them explains it.
    fn note_warnings(&mut self, warnings: Vec<String>) {
        if warnings.is_empty() {
            return;
        }
        if self.status == BackupStatus::Success {
            self.status = BackupStatus::Warning;
        }
        self.error_message
            .get_or_insert_with(|| warnings.join("; "));
        self.warnings.extend(warnings);
    }
}

struct ParsedStats {
    original_size: i64,
    compressed_size: i64,
    deduplicated_size: i64,
    repo_unique_csize: i64,
    files_processed: i64,
}

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    reason = "test-only assertions on known fixtures"
)]
#[allow(
    clippy::disallowed_methods,
    reason = "tests use std::fs for simple synchronous setup/assertions"
)]
pub(crate) mod tests;
