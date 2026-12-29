// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A whole deploy against a stand-in SSH host that records what it is sent
//! instead of running it: every command line the server runs there, what each
//! command reads on standard input, and every file uploaded over SFTP. Every
//! user on a real host can read the command lines, so the agent token and the
//! sudo password must never be in one.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use russh::{
    Channel, ChannelId,
    server::{Auth, ChannelOpenHandle, Handler, Msg, Server, Session},
};
use russh_sftp::protocol::{
    FileAttributes, Handle, OpenFlags, SftpHandle, Status, StatusCode, Version,
};
use shared::responses::DeployStep;
use tokio::net::TcpListener;

use super::{
    DeployAgentParams, ServerUrl, TOKEN_FILE_PATH, UNIT_PATH, deploy_agent, install_cmd, sudo_input,
};

/// What the stand-in host was sent.
#[derive(Default)]
pub(crate) struct Recorded {
    /// Every command line run, in order.
    commands: Vec<String>,
    /// Each command that read standard input, with what it read.
    inputs: Vec<(String, Vec<u8>)>,
    /// Every file uploaded over SFTP, with its contents and the permissions
    /// it was created with.
    pub(crate) files: HashMap<String, (Vec<u8>, Option<u32>)>,
}

pub(crate) type Shared = Arc<Mutex<Recorded>>;

/// One SSH connection to the stand-in host.
struct Connection {
    recorded: Shared,
    sessions: HashMap<ChannelId, Channel<Msg>>,
    /// Commands waiting for the end of their standard input before they
    /// answer, with what they have read so far.
    reading: HashMap<ChannelId, (String, Vec<u8>)>,
    /// Commands containing this fail, as a host refusing them would.
    refuse: Option<&'static str>,
    /// The agent unit the host has.
    unit: HostUnit,
    /// Whether the user may use sudo.
    sudo: Sudo,
}

/// Whether the stand-in host runs anything through sudo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sudo {
    Allowed,
    /// sudo refuses every command, with status 1 and in the host's language.
    Refused,
}

const SUDO_REFUSAL: &str = "deployer ist nicht in der sudoers-Datei.";

/// What the stand-in host has at [`UNIT_PATH`].
#[derive(Clone, Copy)]
pub(crate) enum HostUnit {
    /// Nothing: `test -e` fails.
    Absent,
    /// A unit, which reading it prints.
    Present(&'static str),
    /// A unit `cat` cannot read.
    Unreadable,
}

impl Connection {
    /// Answers `command` as the real host would for a deploy: `uname -m`
    /// names the architecture, a command the host refuses fails, and
    /// everything else succeeds.
    fn answer(
        &self,
        session: &mut Session,
        channel: ChannelId,
        command: &str,
    ) -> Result<(), russh::Error> {
        if self.sudo == Sudo::Refused && command.starts_with("sudo") {
            session.extended_data(channel, 1, SUDO_REFUSAL.as_bytes().to_vec())?;
            session.exit_status_request(channel, 1)?;
            session.eof(channel)?;
            return session.close(channel);
        }
        if command.starts_with("uname") {
            session.data(channel, b"x86_64\n".to_vec())?;
        }
        let on_unit = command.contains(UNIT_PATH);
        let checks_unit = on_unit && command.contains("test -e ");
        let reads_unit = on_unit && command.contains("cat ");
        let missing = checks_unit && matches!(self.unit, HostUnit::Absent);
        let unreadable = reads_unit && matches!(self.unit, HostUnit::Unreadable);
        if let HostUnit::Present(unit) = self.unit
            && reads_unit
        {
            session.data(channel, unit.as_bytes().to_vec())?;
        }
        if unreadable {
            session.extended_data(channel, 1, b"cat: unit: Permission denied".to_vec())?;
        }
        let refused = self.refuse.is_some_and(|refuse| command.contains(refuse));
        if refused {
            session.extended_data(channel, 1, b"install: permission denied".to_vec())?;
        }
        session.exit_status_request(channel, u32::from(refused || missing || unreadable))?;
        session.eof(channel)?;
        session.close(channel)
    }
}

impl Handler for Connection {
    type Error = russh::Error;

    fn auth_password(
        &mut self,
        _user: &str,
        _password: &str,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(Auth::Accept))
    }

    keep_offered_channels!();

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(sftp) = self.sessions.remove(&channel) {
            let files = Files {
                recorded: Arc::clone(&self.recorded),
            };
            russh_sftp::server::run(sftp.into_stream(), files).await;
        }
        session.channel_success(channel)
    }

    fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(self.exec(channel, data, session))
    }

    fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        if let Some((_, input)) = self.reading.get_mut(&channel) {
            input.extend_from_slice(data);
        }
        std::future::ready(Ok(()))
    }

    fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(self.end_of_input(channel, session))
    }
}

impl Connection {
    /// Records `data` as a command and answers it, or, for one that reads
    /// standard input, waits for the end of it.
    fn exec(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        self.recorded
            .lock()
            .expect("recorded")
            .commands
            .push(command.clone());
        session.channel_success(channel)?;
        // Only sudo given a password reads standard input; it answers once
        // the input has ended.
        if command.starts_with("sudo -S") {
            self.reading.insert(channel, (command, Vec::new()));
            return Ok(());
        }
        self.answer(session, channel, &command)
    }

    /// Records what the command on `channel` read, and answers it.
    fn end_of_input(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        if let Some((command, input)) = self.reading.remove(&channel) {
            self.recorded
                .lock()
                .expect("recorded")
                .inputs
                .push((command.clone(), input));
            self.answer(session, channel, &command)?;
        }
        Ok(())
    }
}

/// The stand-in host's SFTP server, keeping uploads in memory.
struct Files {
    recorded: Shared,
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_owned(),
        language_tag: "en-US".to_owned(),
    }
}

impl russh_sftp::server::Handler for Files {
    sftp_handler_basics!();

    fn open(
        &mut self,
        id: u32,
        filename: String,
        _flags: OpenFlags,
        attrs: FileAttributes,
    ) -> impl Future<Output = Result<Handle, Self::Error>> + Send {
        self.recorded
            .lock()
            .expect("recorded")
            .files
            .insert(filename.clone(), (Vec::new(), attrs.permissions));
        std::future::ready(Ok(Handle {
            id,
            handle: SftpHandle::from(filename),
        }))
    }

    fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        _offset: u64,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let handle = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        if let Some((contents, _)) = self
            .recorded
            .lock()
            .expect("recorded")
            .files
            .get_mut(&handle)
        {
            contents.extend_from_slice(&data);
        }
        std::future::ready(Ok(ok(id)))
    }

    fn close(
        &mut self,
        id: u32,
        _handle: SftpHandle,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        std::future::ready(Ok(ok(id)))
    }
}

struct StandIn {
    recorded: Shared,
    refuse: Option<&'static str>,
    unit: HostUnit,
    sudo: Sudo,
}

impl Server for StandIn {
    type Handler = Connection;

    fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Connection {
        Connection {
            recorded: Arc::clone(&self.recorded),
            sessions: HashMap::new(),
            reading: HashMap::new(),
            refuse: self.refuse,
            unit: self.unit,
            sudo: self.sudo,
        }
    }
}

/// Starts the stand-in host on a loopback port, refusing commands that
/// contain `refuse`, and returns the port and what it records.
pub(crate) async fn stand_in_host(refuse: Option<&'static str>) -> (u16, Shared) {
    stand_in_host_with_unit(refuse, HostUnit::Absent).await
}

/// Like [`stand_in_host`], for a host with `unit` at [`UNIT_PATH`].
pub(crate) async fn stand_in_host_with_unit(
    refuse: Option<&'static str>,
    unit: HostUnit,
) -> (u16, Shared) {
    start_host(refuse, unit, Sudo::Allowed).await
}

async fn start_host(refuse: Option<&'static str>, unit: HostUnit, sudo: Sudo) -> (u16, Shared) {
    let recorded = Shared::default();
    let host_key = crate::test_support::generate_test_key();
    let public = host_key.public_key().to_openssh().expect("encode host key");
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key],
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    super::host_keys::remember("127.0.0.1", port, &public);
    let mut server = StandIn {
        recorded: Arc::clone(&recorded),
        refuse,
        unit,
        sudo,
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    (port, recorded)
}

#[tokio::test]
async fn a_deploy_keeps_the_token_and_the_sudo_password_off_every_command_line() {
    let (port, recorded) = stand_in_host(None).await;

    deploy_to(port).await.expect("deploy");

    let recorded = recorded.lock().expect("recorded");
    for command in &recorded.commands {
        assert!(!command.contains("t0ken-s3cret"), "{command}");
        assert!(!command.contains("passw0rd-s3cret"), "{command}");
    }
    // Every command run as root got the password on its standard input.
    let sudo_commands = recorded
        .commands
        .iter()
        .filter(|command| command.starts_with("sudo"))
        .count();
    assert_eq!(recorded.inputs.len(), sudo_commands);
    assert!(
        recorded
            .inputs
            .iter()
            .all(|(_, input)| *input == sudo_input("passw0rd-s3cret"))
    );
    // The binary, the unit and the token file were each uploaded readable by
    // their owner only, and installed from there as root's: systemd runs the
    // agent as root, so the SSH user must not be able to replace any of them,
    // and only root may read the token.
    let installed = |prefix: &str, destination: &str, mode: &str| {
        let (path, (contents, permissions)) = recorded
            .files
            .iter()
            .find(|(path, _)| path.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix} is uploaded"));
        assert_eq!(*permissions, Some(0o600), "{path}");
        let install = install_cmd(path, destination, mode);
        assert!(
            recorded.commands.iter().any(|command| command
                .contains(&super::shell_escape(&format!("exec </dev/null; {install}")))),
            "{:?}",
            recorded.commands
        );
        String::from_utf8_lossy(contents).into_owned()
    };
    let binary = installed(
        "/tmp/assimilate-agent-binary-",
        "/usr/local/bin/assimilate-agent",
        "0755",
    );
    let unit = installed("/tmp/assimilate-agent-unit-", UNIT_PATH, "0600");
    let token_file = installed("/tmp/assimilate-agent-token-", TOKEN_FILE_PATH, "0600");
    assert_eq!(binary, "agent");
    assert_eq!(token_file, "BORG_AGENT_TOKEN=t0ken-s3cret\n");
    // `systemctl show` gives every user on the host the unit's environment,
    // so the unit only names the token file.
    assert!(!unit.contains("t0ken-s3cret"), "{unit}");
    assert!(
        unit.contains("EnvironmentFile=/etc/assimilate-agent.env"),
        "{unit}"
    );
    // The agent logs in under the name it is registered as, not whatever
    // the host calls itself.
    assert!(
        unit.contains("Environment=BORG_HOSTNAME=Registered-Host\n"),
        "{unit}"
    );
}

/// Deploys to the stand-in host on `port`, as a user whose sudo needs a
/// password.
/// Deploys to a stand-in host that refuses any command containing `refused`
/// and checks the deploy fails with `reason`, never running a command that
/// contains `never`.
async fn assert_install_refused(refused: &'static str, reason: &str, never: &str) {
    let (port, recorded) = stand_in_host(Some(refused)).await;

    let error = deploy_to(port)
        .await
        .expect_err("the deploy fails")
        .to_string();

    assert!(error.contains(reason), "{error}");
    assert!(error.contains("install: permission denied"), "{error}");
    let recorded = recorded.lock().expect("recorded");
    assert!(
        !recorded
            .commands
            .iter()
            .any(|command| command.contains(never)),
        "{:?}",
        recorded.commands
    );
}

async fn deploy_to(port: u16) -> Result<(), super::SshError> {
    deploy_reporting(port).await.0
}

/// Like [`deploy_to`], also returning the steps the deploy reported, in order.
async fn deploy_reporting(port: u16) -> (Result<(), super::SshError>, Vec<DeployStep>) {
    deploy_reporting_with(port, true).await
}

/// Like [`deploy_reporting`], for a server that has the agent binary for the
/// host's architecture only if `with_binary`.
async fn deploy_reporting_with(
    port: u16,
    with_binary: bool,
) -> (Result<(), super::SshError>, Vec<DeployStep>) {
    deploy_setting(
        port,
        with_binary,
        &ServerUrl::Set("wss://backup.example".to_owned()),
    )
    .await
}

/// Like [`deploy_reporting_with`], setting the agent's server URL as
/// `server_url` says.
async fn deploy_setting(
    port: u16,
    with_binary: bool,
    server_url: &ServerUrl,
) -> (Result<(), super::SshError>, Vec<DeployStep>) {
    let binaries = tempfile::tempdir().expect("tempdir");
    if with_binary {
        tokio::fs::write(binaries.path().join("agent-x86_64"), b"agent")
            .await
            .expect("write agent binary");
    }
    let steps = Mutex::new(Vec::new());
    let result = deploy_agent(
        &DeployAgentParams {
            host: "127.0.0.1",
            user: "deployer",
            port,
            binary_dir: binaries.path(),
            server_url,
            token: "t0ken-s3cret",
            server_key: "S3rverKey=",
            password: Some("passw0rd-s3cret"),
            agent_hostname: "Registered-Host",
        },
        &|step| steps.lock().expect("steps").push(step),
    )
    .await;
    (result, steps.into_inner().expect("steps"))
}

/// The deploy tells its caller where it is: connecting, uploading, installing,
/// restarting - and the agent's reconnect is for the caller to wait for.
#[tokio::test]
async fn a_deploy_reports_each_step_as_it_begins() {
    let (port, _recorded) = stand_in_host(None).await;

    let (result, steps) = deploy_reporting(port).await;

    result.expect("the deploy succeeds");
    assert_eq!(
        steps,
        [
            DeployStep::Connect,
            DeployStep::Upload,
            DeployStep::Install,
            DeployStep::Restart
        ]
    );
}

/// A server with no binary for the host's architecture has not failed to
/// connect: the connection worked and the host answered. The failure belongs to
/// the step of getting the binary onto the host, and says what is missing.
#[tokio::test]
async fn a_missing_binary_for_the_hosts_architecture_is_not_a_connect_failure() {
    let (port, _recorded) = stand_in_host(None).await;

    let (result, steps) = deploy_reporting_with(port, false).await;

    let error = result.expect_err("the deploy fails").to_string();
    assert!(
        error.contains("no agent binary found for arch x86_64"),
        "{error}"
    );
    assert_eq!(steps, [DeployStep::Connect, DeployStep::Upload]);
}

/// A deploy that fails stops reporting at the step it failed in, so the caller
/// knows which step to blame and that the later ones never ran.
#[tokio::test]
async fn a_refused_install_is_reported_as_failing_in_the_install_step() {
    let (port, _recorded) = stand_in_host(Some("assimilate-agent-binary-")).await;

    let (result, steps) = deploy_reporting(port).await;

    result.expect_err("the deploy fails");
    assert_eq!(
        steps,
        [DeployStep::Connect, DeployStep::Upload, DeployStep::Install]
    );
}

/// A host that refuses to install any of the files fails the deploy, saying
/// which and why, and goes no further.
#[tokio::test]
async fn a_refused_install_fails_the_deploy_with_the_hosts_reason() {
    for (refused, reason) in [
        (
            "assimilate-agent-binary-",
            "failed to install the agent binary",
        ),
        (
            "assimilate-agent-token-",
            "failed to install the agent token file",
        ),
        ("assimilate-agent-unit-", "failed to write systemd unit"),
    ] {
        assert_install_refused(refused, reason, "systemctl").await;
    }
}

/// A command sudo ran is not run again without it: the first run may have
/// changed the host, as an install does by removing the upload, and the second
/// one's error would hide the real one.
#[tokio::test]
async fn a_command_that_failed_under_sudo_is_not_run_again() {
    let (port, recorded) = stand_in_host(Some("assimilate-agent-binary-")).await;

    let error = deploy_to(port).await.expect_err("the deploy fails");

    let error = error.to_string();
    assert!(error.contains("install: permission denied"), "{error}");
    assert!(!error.contains("without sudo"), "{error}");
    let recorded = recorded.lock().expect("recorded");
    let installs = recorded
        .commands
        .iter()
        .filter(|command| command.contains("assimilate-agent-binary-"))
        .count();
    assert_eq!(installs, 1, "{:?}", recorded.commands);
}

/// A user who cannot use sudo, such as root on a host without it, still gets
/// the commands run.
#[tokio::test]
async fn a_host_without_usable_sudo_is_deployed_to_without_it() {
    let (port, recorded) = start_host(None, HostUnit::Absent, Sudo::Refused).await;

    deploy_to(port).await.expect("deploy");

    let recorded = recorded.lock().expect("recorded");
    assert!(
        recorded
            .commands
            .iter()
            .any(|command| command.starts_with("systemctl daemon-reload")),
        "{:?}",
        recorded.commands
    );
}

#[tokio::test]
async fn a_failure_without_usable_sudo_names_sudos_error_too() {
    let (port, _recorded) = start_host(
        Some("assimilate-agent-binary-"),
        HostUnit::Absent,
        Sudo::Refused,
    )
    .await;

    let error = deploy_to(port).await.expect_err("the deploy fails");

    let error = error.to_string();
    assert!(error.contains("install: permission denied"), "{error}");
    assert!(error.contains(SUDO_REFUSAL), "{error}");
    assert!(!error.contains("passw0rd-s3cret"), "{error}");
}

/// A host that already has an agent unit keeps it: the deploy installs the
/// binary where that unit starts it from and writes the unit back with only
/// the server's variables changed.
#[tokio::test]
async fn a_hosts_own_unit_is_kept_and_its_binary_path_used() {
    let (port, recorded) = stand_in_host_with_unit(
        None,
        HostUnit::Present("[Service]\nUser=borg\nExecStart=/opt/agent/assimilate-agent\n"),
    )
    .await;

    deploy_to(port).await.expect("deploy");

    let recorded = recorded.lock().expect("recorded");
    let uploaded = |prefix: &str| {
        let (path, (contents, _)) = recorded
            .files
            .iter()
            .find(|(path, _)| path.starts_with(prefix))
            .expect("the file is uploaded");
        (path.clone(), String::from_utf8_lossy(contents).into_owned())
    };
    let (binary, _) = uploaded("/tmp/assimilate-agent-binary-");
    let (_, unit) = uploaded("/tmp/assimilate-agent-unit-");
    let install = install_cmd(&binary, "/opt/agent/assimilate-agent", "0755");
    assert!(
        recorded.commands.iter().any(|command| command
            .contains(&super::shell_escape(&format!("exec </dev/null; {install}")))),
        "{:?}",
        recorded.commands
    );
    assert!(unit.contains("User=borg"), "{unit}");
    assert!(
        unit.contains("ExecStart=/opt/agent/assimilate-agent"),
        "{unit}"
    );
    assert!(
        unit.contains("Environment=BORG_HOSTNAME=Registered-Host"),
        "{unit}"
    );
}

/// A unit the deploy cannot read, or that is empty, is not a missing one: the
/// deploy stops before uploading anything, instead of replacing the host's
/// unit with the default and losing its settings.
#[tokio::test]
async fn a_unit_that_cannot_be_used_stops_the_deploy_before_anything_is_uploaded() {
    for (unit, reason) in [
        (HostUnit::Unreadable, "cat: unit: Permission denied"),
        (HostUnit::Present(""), "is empty"),
    ] {
        let (port, recorded) = stand_in_host_with_unit(None, unit).await;

        let (result, steps) = deploy_reporting(port).await;

        let error = result.expect_err("the deploy fails").to_string();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("passw0rd-s3cret"), "{error}");
        assert_eq!(steps, [DeployStep::Connect]);
        let recorded = recorded.lock().expect("recorded");
        assert!(recorded.files.is_empty(), "{:?}", recorded.files.keys());
        assert!(
            !recorded
                .commands
                .iter()
                .any(|command| command.contains("install ") || command.contains("systemctl")),
            "{:?}",
            recorded.commands
        );
    }
}

/// A deploy that may not change the agent's server URL keeps the one the
/// host's unit sets.
#[tokio::test]
async fn a_kept_server_url_is_written_back_unchanged() {
    let (port, recorded) = stand_in_host_with_unit(
        None,
        HostUnit::Present(
            "[Service]\nExecStart=/opt/agent\nEnvironment=BORG_SERVER_URL=wss://kept.example\n",
        ),
    )
    .await;

    let (result, _) = deploy_setting(port, true, &ServerUrl::Keep { requested: None }).await;

    result.expect("deploy");
    let recorded = recorded.lock().expect("recorded");
    let (_, (unit, _)) = recorded
        .files
        .iter()
        .find(|(path, _)| path.starts_with("/tmp/assimilate-agent-unit-"))
        .expect("the unit is uploaded");
    let unit = String::from_utf8_lossy(unit);
    assert!(
        unit.contains("Environment=BORG_SERVER_URL=wss://kept.example\n"),
        "{unit}"
    );
}

/// A deploy that may not change the agent's server URL stops before uploading
/// anything when the host's unit sets none, or another one than it was asked
/// for.
#[tokio::test]
async fn a_server_url_that_cannot_be_kept_stops_the_deploy_before_anything_is_uploaded() {
    for (unit, requested, reason) in [
        (HostUnit::Absent, None, "an admin must deploy it"),
        (
            HostUnit::Present(
                "[Service]\nExecStart=/opt/agent\nEnvironment=BORG_SERVER_URL=wss://kept\n",
            ),
            Some("wss://elsewhere"),
            "only an admin can change the server URL",
        ),
    ] {
        let (port, recorded) = stand_in_host_with_unit(None, unit).await;
        let requested = requested.map(str::to_owned);

        let (result, steps) = deploy_setting(port, true, &ServerUrl::Keep { requested }).await;

        let error = result.expect_err("the deploy fails").to_string();
        assert!(error.contains(reason), "{error}");
        assert_eq!(steps, [DeployStep::Connect]);
        assert!(recorded.lock().expect("recorded").files.is_empty());
    }
}

/// Every deploy installs the host's updater beside the agent: both units as
/// root's, the directory the agent stages builds in owned by the user the
/// agent runs as, and the path unit enabled with the agent's restart.
#[tokio::test]
async fn a_deploy_installs_the_updater_for_the_agents_user() {
    let (port, recorded) = stand_in_host_with_unit(
        None,
        HostUnit::Present("[Service]\nUser=borg\nExecStart=/opt/agent/assimilate-agent\n"),
    )
    .await;

    deploy_to(port).await.expect("deploy");

    let recorded = recorded.lock().expect("recorded");
    let installed = |prefix: &str, destination: &str| {
        let (path, (contents, permissions)) = recorded
            .files
            .iter()
            .find(|(path, _)| path.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix} is uploaded"));
        assert_eq!(*permissions, Some(0o600), "{path}");
        let install = install_cmd(path, destination, "0644");
        assert!(
            recorded.commands.iter().any(|command| command
                .contains(&super::shell_escape(&format!("exec </dev/null; {install}")))),
            "{:?}",
            recorded.commands
        );
        String::from_utf8_lossy(contents).into_owned()
    };
    let service = installed(
        "/tmp/assimilate-updater-service-",
        "/etc/systemd/system/assimilate-agent-update.service",
    );
    let path = installed(
        "/tmp/assimilate-updater-path-",
        "/etc/systemd/system/assimilate-agent-update.path",
    );
    assert!(
        service.contains("ExecStart=/opt/agent/assimilate-agent apply-update\n"),
        "{service}"
    );
    assert!(
        path.contains("PathExists=/var/lib/assimilate/update/request\n"),
        "{path}"
    );
    assert!(
        recorded.commands.iter().any(
            |command| command.contains("install -d -m 0700 -o borg /var/lib/assimilate/update")
        ),
        "{:?}",
        recorded.commands
    );
    let restart = recorded
        .commands
        .iter()
        .find(|command| command.contains("systemctl restart assimilate-agent"))
        .expect("the agent is restarted");
    assert!(
        restart.contains("systemctl enable --now assimilate-agent-update.path"),
        "{restart}"
    );
}

/// The host's policy, hook scripts and pinned release key under
/// `/etc/assimilate` belong to its admin: a deploy writes nothing there, so
/// the server can never lift the limits they set.
#[tokio::test]
async fn a_deploy_never_touches_the_hosts_policy_directory() {
    for unit in [
        HostUnit::Absent,
        HostUnit::Present("[Service]\nUser=borg\nExecStart=/opt/agent/assimilate-agent\n"),
    ] {
        let (port, recorded) = stand_in_host_with_unit(None, unit).await;

        deploy_to(port).await.expect("deploy");

        let recorded = recorded.lock().expect("recorded");
        for command in &recorded.commands {
            assert!(!command.contains("/etc/assimilate/"), "{command}");
            assert!(!command.contains("'/etc/assimilate'"), "{command}");
        }
        for (path, (contents, _)) in &recorded.files {
            assert!(!path.starts_with("/etc/assimilate"), "{path}");
            let contents = String::from_utf8_lossy(contents);
            assert!(!contents.contains("/etc/assimilate/"), "{path}: {contents}");
        }
    }
}

/// A deploy keeps the units of a virtual machine helper the host's admin
/// installed in step with the agent, and never installs one.
#[tokio::test]
async fn a_deploy_refreshes_a_virtual_machine_helper_that_is_there() {
    let (port, recorded) = stand_in_host_with_unit(
        None,
        HostUnit::Present("[Service]\nExecStart=/opt/agent/assimilate-agent\n"),
    )
    .await;

    deploy_to(port).await.expect("deploy");

    let recorded = recorded.lock().expect("recorded");
    let helper: Vec<_> = recorded
        .commands
        .iter()
        .filter(|command| command.contains("install-vm-helper"))
        .collect();
    let [helper] = helper.as_slice() else {
        panic!("{:?}", recorded.commands);
    };
    assert!(
        helper.contains("test ! -e /etc/systemd/system/assimilate-agent-vm.service || "),
        "{helper}"
    );
    assert!(helper.contains("install-vm-helper --refresh"), "{helper}");
}

/// A host that refuses to install the updater, or to create the directory
/// the agent stages builds in, fails the deploy saying which, before the
/// agent is restarted.
#[tokio::test]
async fn a_refused_updater_fails_the_deploy_with_the_hosts_reason() {
    for (refused, reason) in [
        (
            "assimilate-updater-service-",
            "failed to install /etc/systemd/system/assimilate-agent-update.service",
        ),
        (
            "assimilate-updater-path-",
            "failed to install /etc/systemd/system/assimilate-agent-update.path",
        ),
        (
            "install -d -m 0700",
            "failed to create /var/lib/assimilate/update",
        ),
        (
            "install-vm-helper",
            "failed to refresh the virtual machine helper",
        ),
    ] {
        assert_install_refused(refused, reason, "systemctl restart").await;
    }
}
