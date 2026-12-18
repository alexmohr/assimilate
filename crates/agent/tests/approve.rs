// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `assimilate-agent approve`: the real binary lists the deletions waiting
//! for approval, and approves none it cannot.
#![cfg(target_os = "linux")]

use std::process::{Command, Output, Stdio};

/// Runs the agent binary with `args` and nothing on standard input.
fn agent(args: &[&str]) -> Result<Output, String> {
    Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("run the agent: {error}"))
}

#[test]
fn approve_without_an_id_lists_what_waits() -> Result<(), String> {
    let output = agent(&["approve"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    // A host may have deletions waiting; either way the command says what.
    assert!(!stdout.is_empty(), "{output:?}");
    Ok(())
}

#[test]
fn approve_of_a_deletion_nobody_asked_for_fails() -> Result<(), String> {
    // As an ordinary user this fails for want of root; as root, because
    // nothing waits under this id. Neither approves anything.
    let output = agent(&["approve", "0123456789ab", "--yes"])?;
    assert!(!output.status.success(), "{output:?}");
    Ok(())
}
