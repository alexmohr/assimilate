// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The virtual machine helper's commands, run as the real binary: the helper
//! on a socket handed to it as standard input, the way systemd does, and the
//! two commands an admin runs.
#![cfg(target_os = "linux")]

use std::{
    io::{Read as _, Write as _},
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    process::{Child, Command, Output, Stdio},
    time::Duration,
};

fn agent(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent"));
    command.args(args).stdin(Stdio::null());
    command
}

fn run(args: &[&str]) -> Result<Output, String> {
    agent(args)
        .output()
        .map_err(|error| format!("run the agent: {error}"))
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// A helper listening on a socket in `dir`, answering the user `nobody`.
fn helper(dir: &std::path::Path) -> Result<(Child, UnixStream), String> {
    let socket = dir.join("vm.sock");
    let listener = UnixListener::bind(&socket).map_err(text)?;
    let helper = agent(&["vm-helper", "--user", "nobody"])
        .stdin(OwnedFd::from(listener))
        .spawn()
        .map_err(text)?;
    let connection = UnixStream::connect(&socket).map_err(text)?;
    connection
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(text)?;
    Ok((helper, connection))
}

/// The helper answers on the socket it is started with, refuses a user that
/// is not the agent's, and exits when it is told to stop.
#[test]
fn the_helper_answers_on_the_socket_it_is_handed() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(text)?;
    let (mut helper, mut connection) = helper(dir.path())?;

    let mut length = [0; 4];
    connection.read_exact(&mut length).map_err(text)?;
    let length = usize::try_from(u32::from_be_bytes(length)).map_err(text)?;
    let mut answer = vec![0; length];
    connection.read_exact(&mut answer).map_err(text)?;
    let answer = String::from_utf8(answer).map_err(text)?;
    assert!(answer.contains("does not answer uid"), "{answer}");
    let _ = connection.write_all(b"ignored");

    let stopped = Command::new("kill")
        .arg(helper.id().to_string())
        .status()
        .map_err(text)?;
    assert!(stopped.success());
    let status = helper.wait().map_err(text)?;
    assert!(status.success(), "{status}");
    Ok(())
}

#[test]
fn the_helper_does_not_start_without_its_socket_or_for_root() -> Result<(), String> {
    for (user, named) in [
        ("nobody", "standard input is not the helper's socket"),
        ("root", "needs no virtual machine helper"),
        ("no-such-user-here", "no user named"),
    ] {
        let output = run(&["vm-helper", "--user", user])?;
        assert!(!output.status.success(), "{output:?}");
        let shown = format!("{output:?}");
        assert!(shown.contains(named), "{shown}");
    }
    Ok(())
}

/// A refresh leaves a host without the helper alone, whoever runs it.
#[test]
fn a_refresh_installs_no_helper_on_a_host_without_one() -> Result<(), String> {
    let output = run(&["install-vm-helper", "--refresh"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("not installed"), "{stdout}");
    Ok(())
}

#[test]
fn a_helper_for_nobody_is_not_installed() -> Result<(), String> {
    let output = run(&["install-vm-helper", "--user", "no-such-user-here"])?;
    assert!(!output.status.success(), "{output:?}");
    Ok(())
}

/// As an ordinary user this fails for want of root; as root, because there is
/// nothing to build from. Neither builds anything.
#[test]
fn a_machine_that_was_not_restored_is_not_built() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(text)?;
    let missing = dir.path().join("missing").display().to_string();
    let images = dir.path().join("images").display().to_string();
    let output = run(&[
        "build-vm",
        "--source",
        &missing,
        "--name",
        "web02",
        "--image-dir",
        &images,
    ])?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!std::fs::exists(&images).map_err(text)?);
    Ok(())
}
