// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Running `virsh` and `qemu-img`, and the owned `virsh` handle that work
//! outliving a run - the clean-up of a job whose run was dropped - goes
//! through.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use shared::{borg::GracefulChild, task_registry::TaskRegistry};
use tokio::process::Command;
use tracing::warn;

use super::VmError;

/// Starts a libvirt or qemu-img command.
#[cfg(unix)]
fn spawn(cmd: &mut Command) -> std::io::Result<tokio::process::Child> {
    cmd.spawn()
}

/// Only Linux hosts run libvirt: elsewhere a virtual machine backup is
/// refused with that reason, rather than failing to find `virsh`.
#[cfg(not(unix))]
fn spawn(cmd: &mut Command) -> std::io::Result<tokio::process::Child> {
    let _ = cmd;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "virtual machine backups need libvirt, which only Linux hosts run",
    ))
}

/// Runs `binary` with `args` and returns its standard output.
pub(super) async fn run(
    binary: &Path,
    args: &[&str],
    extra_env: &[(String, String)],
    task_registry: &TaskRegistry,
) -> Result<String, VmError> {
    let rendered = format!("{} {}", binary.display(), args.join(" "));
    let mut cmd = Command::new(binary);
    // The C locale keeps libvirt's and qemu-img's messages untranslated:
    // `IncrementFailure` recognises a refused checkpoint by libvirt's
    // English wording, and on a host with another locale the refusal
    // would never be recognised and the domain would stay stuck on it.
    cmd.args(args)
        .env("LC_ALL", "C")
        .envs(extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Not `kill_on_drop`: a dropped future would SIGKILL `qemu-img`
    // mid-write. `GracefulChild` sends SIGTERM first and escalates, which
    // is what lets a cancelled backup or an agent shutdown actually stop
    // a copy instead of orphaning it to run to completion against the
    // domain while the operator is told the backup was cancelled.
    cmd.kill_on_drop(false);
    shared::console::isolate(&mut cmd);
    // One error for both ways the tool can fail to run: it would not start,
    // or its output could not be collected.
    let not_run = |source| VmError::Spawn {
        command: rendered.clone(),
        source,
    };
    let child = spawn(&mut cmd).map_err(not_run)?;
    let mut guard = GracefulChild::new(
        child,
        binary.to_path_buf(),
        None,
        extra_env.to_vec(),
        task_registry.clone(),
    );
    let output = guard.wait_with_output().await.map_err(not_run)?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(VmError::Command {
            command: rendered,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// `virsh`, with everything needed to run it and nothing borrowed.
pub(super) struct Virsh {
    pub(super) binary: PathBuf,
    pub(super) extra_env: Vec<(String, String)>,
    pub(super) task_registry: TaskRegistry,
}

impl Virsh {
    /// Runs `virsh` with `args` and returns its standard output.
    pub(super) async fn call(&self, args: &[&str]) -> Result<String, VmError> {
        run(&self.binary, args, &self.extra_env, &self.task_registry).await
    }

    /// Deletes one checkpoint of `domain`.
    ///
    /// A plain `checkpoint-delete` also removes the checkpoint's bitmap from
    /// the qcow2 image, which is what keeps abandoned chains from piling up
    /// on the host. `--metadata` is only the last resort: it frees libvirt of
    /// a checkpoint it can no longer delete properly, but may leave the
    /// bitmap in the image, so that case is logged.
    pub(super) async fn delete_checkpoint(&self, domain: &str, checkpoint: &str) {
        let Err(error) = self.call(&["checkpoint-delete", domain, checkpoint]).await else {
            return;
        };
        if self
            .call(&["checkpoint-delete", domain, checkpoint, "--metadata"])
            .await
            .is_ok()
        {
            warn!(
                domain,
                checkpoint,
                %error,
                "deleted only the checkpoint's metadata, its bitmap may remain in the image"
            );
        } else {
            warn!(domain, checkpoint, %error, "could not delete checkpoint");
        }
    }
}
