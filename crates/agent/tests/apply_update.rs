// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `assimilate-agent apply-update`: the real binary runs the host's updater,
//! which refuses to install anything unless it runs as root.
#![cfg(target_os = "linux")]

use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

/// The `nobody` user, which no build can be installed as.
const NOBODY: u32 = 65534;

#[test]
fn apply_update_without_root_installs_nothing() -> Result<(), String> {
    let mut updater = Command::new(env!("CARGO_BIN_EXE_agent"));
    updater.arg("apply-update").stdin(Stdio::null());
    // As root it would install a build staged on the machine the test runs on.
    if nix::unistd::geteuid().is_root() {
        updater.uid(NOBODY).gid(NOBODY);
    }
    let output = updater
        .output()
        .map_err(|error| format!("run the updater: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stdout.contains("the updater must run as root"),
        "{output:?}"
    );
    Ok(())
}
