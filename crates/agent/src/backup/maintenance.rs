// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

#[cfg(not(windows))]
use std::path::Component;
use std::{path::Path, process::Output};

use shared::{archive_names, borg::item_metadata, prune::keep_args};
use tracing::{error, info, warn};

use super::{
    BackupEngine, BackupError, BackupTarget, CanaryResult, CanaryToken, CreateResult, Retention,
    borg_env,
    parse::{check_problems, describe_borg_failure, describe_damage, name_some},
    relay_retry::BorgStep,
    warning_status_log,
};

/// The code the borg that ran `step` exited with. A borg that a signal ended,
/// such as one the kernel killed for lack of memory, has none and did not
/// finish, so it is an error.
fn finished_with(step: &str, output: &Output) -> Result<i32, BackupError> {
    output.status.code().ok_or_else(|| {
        BackupError::BorgFailed(format!(
            "borg {step} was killed before it finished ({})",
            output.status
        ))
    })
}

/// The path borg archives the live file `path` under. It is relative, so
/// joined to the folder an archive is extracted into it stays in there.
#[cfg(windows)]
fn archived_path(path: &Path) -> String {
    crate::snapshot::archived_path(&path.to_string_lossy())
}

/// The path borg archives the live file `path` under. It is relative, so
/// joined to the folder an archive is extracted into it stays in there. Of a
/// path with `/./` in it, borg archives only what follows the first one.
#[cfg(not(windows))]
fn archived_path(path: &Path) -> String {
    let names = names_in(path);
    let path = path.to_string_lossy();
    let archived = path
        .split_once("/./")
        .and_then(|(stripped, _)| names.strip_prefix(names_in(Path::new(stripped))).ok())
        .unwrap_or(&names);
    archived.to_string_lossy().into_owned()
}

/// The names `path` consists of, without its `.` and `..`.
#[cfg(not(windows))]
fn names_in(path: &Path) -> std::path::PathBuf {
    path.components()
        .fold(<_>::default(), |mut names: std::path::PathBuf, part| {
            match part {
                Component::Normal(name) => names.push(name),
                Component::ParentDir => drop(names.pop()),
                Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            }
            names
        })
}

impl BackupEngine {
    pub(super) async fn run_borg_prune(&self, target: &BackupTarget) -> Result<(), BackupError> {
        for (glob, retention) in target.prunes() {
            self.prune_matching(target, &glob, retention).await?;
        }
        Ok(())
    }

    /// Renames the incomplete archive `name` to `set_aside`, a name no prune
    /// counts among the complete archives.
    async fn run_borg_set_aside(
        &self,
        target: &BackupTarget,
        name: &str,
        set_aside: &str,
    ) -> Result<(), BackupError> {
        let archive = target.borg().archive("", name);
        let args = [
            "rename",
            "--lock-wait",
            "600",
            "--log-json",
            &archive,
            set_aside,
        ];
        let output = self
            .run_borg_command(target, &args, &borg_env(target))
            .await?;
        let exit_code = output.status.code().unwrap_or(-1);
        if matches!(exit_code, 0 | 1) {
            return Ok(());
        }
        Err(BackupError::BorgFailed(format!(
            "borg rename exited with code {exit_code}: {}",
            describe_borg_failure(&String::from_utf8_lossy(&output.stderr))
        )))
    }

    /// Sets the archive of `created` aside if it lacks a whole backup source.
    /// Done before anything else touches the repository: until then only the
    /// run's report could tell a later prune that the archive is incomplete.
    /// One that cannot be renamed keeps its name, with a warning; the server
    /// lets nothing be pruned until it has renamed it.
    pub(super) async fn set_aside_if_incomplete(
        &self,
        target: &BackupTarget,
        created: &mut CreateResult,
    ) {
        if !created.is_incomplete() || archive_names::is_set_aside(&created.archive_name) {
            return;
        }
        let set_aside = archive_names::set_aside_name(&created.archive_name);
        let renamed = self
            .retrying_relay_losses(target, BorgStep::SetAside, || {
                self.run_borg_set_aside(target, &created.archive_name, &set_aside)
            })
            .await;
        match renamed {
            Ok(()) => {
                warn!(archive = %set_aside, "the archive lacks a backup source; set it aside");
                created.archive_name = set_aside;
            }
            Err(e) => {
                error!(archive = %created.archive_name, error = %e, "could not set aside");
                created.note_warnings(vec![format!(
                    "the incomplete archive could not be renamed to '{set_aside}': {e}"
                )]);
            }
        }
    }

    async fn prune_matching(
        &self,
        target: &BackupTarget,
        glob_pattern: &str,
        retention: Retention,
    ) -> Result<(), BackupError> {
        if retention.is_unset() {
            warn!("no retention configured; skipping prune to avoid deleting all archives");
            return Ok(());
        }

        let keeps = keep_args(
            retention.hourly,
            retention.daily,
            retention.weekly,
            retention.monthly,
            retention.yearly,
        );

        let mut args = vec![
            "prune",
            "--lock-wait",
            "600",
            "--list",
            "--show-rc",
            "--log-json",
        ];
        let scope = target.borg().prune_scope(glob_pattern);
        args.extend(scope.iter().map(String::as_str));
        args.extend(keeps.iter().map(String::as_str));

        let env_vars = borg_env(target);

        info!(glob = glob_pattern, "Running borg prune");

        let output = self.run_borg_command(target, &args, &env_vars).await?;

        let exit_code = finished_with("prune", &output)?;
        if !matches!(exit_code, 0 | 1) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let failure = format!("borg prune exited with code {exit_code}: {stderr}");
            if !item_metadata::crashed_on(&stderr) {
                return Err(BackupError::BorgFailed(failure));
            }
            let archive = self.archive_not_pruned(target, &args, &stderr).await;
            return Err(BackupError::BorgFailed(format!(
                "{}\n{failure}",
                item_metadata::advice(archive.as_deref())
            )));
        }

        if exit_code == 1 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("{}", warning_status_log("prune", exit_code, &stderr));
        }

        Ok(())
    }

    /// The archive the `borg prune` with `args` crashed on, which its own
    /// output `stderr` does not name. `None` when borg does not tell.
    async fn archive_not_pruned(
        &self,
        target: &BackupTarget,
        args: &[&str],
        stderr: &str,
    ) -> Option<String> {
        let args = item_metadata::dry_run_args(args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self
            .run_borg_command(target, &args, &borg_env(target))
            .await
            .inspect_err(|e| warn!(error = %e, "could not find the archive the prune failed on"))
            .ok()?;
        item_metadata::unpruned(stderr, &String::from_utf8_lossy(&output.stderr))
    }

    pub(super) async fn run_borg_compact(&self, target: &BackupTarget) -> Result<(), BackupError> {
        let env_vars = borg_env(target);

        info!("Running borg compact");

        let compact_args = ["compact", "--lock-wait", "600", "--log-json"];
        let output = self
            .run_borg_command(target, &compact_args, &env_vars)
            .await?;

        let exit_code = finished_with("compact", &output)?;
        if !matches!(exit_code, 0 | 1) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BackupError::BorgFailed(format!(
                "borg compact exited with code {exit_code}: {stderr}"
            )));
        }

        if exit_code == 1 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("{}", warning_status_log("compact", exit_code, &stderr));
        }

        Ok(())
    }

    pub async fn run_check(&self, target: &BackupTarget) -> Result<(), BackupError> {
        let env_vars = borg_env(target);

        info!(target = %target.target_name, "Running borg check");

        let check_args = ["check", "--lock-wait", "600", "--show-rc", "--log-json"];
        let output = self
            .run_borg_command(target, &check_args, &env_vars)
            .await?;

        let exit_code = finished_with("check", &output)?;
        if !matches!(exit_code, 0 | 1) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BackupError::BorgFailed(format!(
                "borg check exited with code {exit_code}: {stderr}"
            )));
        }

        if exit_code == 1 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let problems = check_problems(&stderr);
            if !problems.is_empty() {
                return Err(BackupError::BorgFailed(format!(
                    "borg check found problems in the repository: {}",
                    name_some(&problems)
                )));
            }
            warn!("{}", warning_status_log("check", exit_code, &stderr));
        }

        info!(target = %target.target_name, "borg check completed");
        Ok(())
    }

    pub async fn run_verify(&self, target: &BackupTarget) -> Result<i64, BackupError> {
        let env_vars = borg_env(target);
        let hostname = &target.hostname;

        info!(target = %target.target_name, "Running borg extract --dry-run (verify)");

        // One pattern also takes `db-2`'s archives for `db`, so the listing is
        // narrowed to this host's own names before the newest is picked.
        let glob_pattern = archive_names::host_glob(hostname);
        let line = target.borg();
        let pattern = line.archive_pattern(&glob_pattern);
        let list_options = [
            ["--lock-wait", "600"].as_slice(),
            line.names_only(),
            &["--sort-by", "timestamp", "-a", &pattern],
        ]
        .concat();
        let list_args = line.repo_list(&list_options, None);
        let output = self.run_borg_command(target, &list_args, &env_vars).await?;

        let exit_code = output.status.code().unwrap_or(-1);
        if exit_code != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BackupError::BorgFailed(format!(
                "borg list exited with code {exit_code}: {stderr}"
            )));
        }

        let listing = String::from_utf8_lossy(&output.stdout);
        let Some(archive_name) = listing
            .lines()
            .map(str::trim)
            .rfind(|name| archive_names::is_written_by(hostname, name))
        else {
            return Err(BackupError::BorgFailed(
                "no archives found for verification".to_owned(),
            ));
        };

        let archive_ref = line.archive("", archive_name);
        let extract_args = [
            "extract",
            "--dry-run",
            "--lock-wait",
            "600",
            "--",
            archive_ref.as_str(),
        ];
        let output = self
            .run_borg_command(target, &extract_args, &env_vars)
            .await?;

        let exit_code = finished_with("extract --dry-run", &output)?;
        if !matches!(exit_code, 0 | 1) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BackupError::BorgFailed(format!(
                "borg extract --dry-run exited with code {exit_code}: {stderr}"
            )));
        }

        // Extracting a whole archive, borg only ends with its warning status
        // over files it could not read. A note about its cache, its locale or
        // the repository's location leaves the status at 0.
        if exit_code == 1 {
            return Err(BackupError::BorgFailed(describe_damage(
                archive_name,
                &String::from_utf8_lossy(&output.stderr),
            )));
        }

        info!(target = %target.target_name, archive = %archive_name, "verify completed");
        Ok(1)
    }

    #[cfg(test)]
    pub async fn verify_canary(
        &self,
        target: &BackupTarget,
        canary: &CanaryToken,
        archive_name: &str,
    ) -> CanaryResult {
        let checked = self
            .extract_and_verify_canary(target, canary, archive_name)
            .await;
        Self::canary_result(checked, archive_name)
    }

    /// What the canary check of `archive_name` that ended with `checked`
    /// reports.
    pub(super) fn canary_result(
        checked: Result<(), BackupError>,
        archive_name: &str,
    ) -> CanaryResult {
        match checked {
            Ok(()) => {
                info!(archive = %archive_name, "canary verification passed");
                CanaryResult {
                    success: true,
                    archive_name: archive_name.to_owned(),
                    error_message: None,
                }
            }
            Err(e) => {
                error!(archive = %archive_name, error = %e, "canary verification failed");
                CanaryResult {
                    success: false,
                    archive_name: archive_name.to_owned(),
                    error_message: Some(e.to_string()),
                }
            }
        }
    }

    pub(super) async fn extract_and_verify_canary(
        &self,
        target: &BackupTarget,
        canary: &CanaryToken,
        archive_name: &str,
    ) -> Result<(), BackupError> {
        let env_vars = borg_env(target);
        let extract_dir = tempfile::tempdir()?;
        let archive_ref = target.borg().archive("", archive_name);

        let canary_relative = archived_path(&canary.canary_path);

        let extract_args = [
            "extract",
            "--lock-wait",
            "600",
            "--",
            archive_ref.as_str(),
            canary_relative.as_str(),
        ];
        let output = self
            .run_borg_command_in_dir(target, &extract_args, &env_vars, extract_dir.path())
            .await?;

        let exit_code = output.status.code().unwrap_or(-1);
        if exit_code != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BackupError::BorgFailed(format!(
                "borg extract canary exited with code {exit_code}: {stderr}"
            )));
        }

        let extracted_path = extract_dir.path().join(&canary_relative);
        let extracted_content = tokio::fs::read_to_string(&extracted_path)
            .await
            .map_err(|e| {
                BackupError::BorgFailed(format!("failed to read extracted canary: {e}"))
            })?;

        if extracted_content.trim() != canary.expected_content.trim() {
            return Err(BackupError::BorgFailed(format!(
                "canary mismatch: expected nonce '{}', got content '{extracted_content}'",
                canary.nonce
            )));
        }

        Ok(())
    }
}
