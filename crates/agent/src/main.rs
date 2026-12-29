// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The `assimilate-agent` binary: connects to the server over WebSocket,
//! receives backup configuration, and runs `borg` on the local machine.

mod audit;
mod backup;
mod borg;
mod database;
mod endpoint;
mod enroll;
mod executor;
mod host_policy;
mod link;
mod live_file;
#[cfg(target_os = "linux")]
mod mount;
mod running;
// The macOS counterpart of the Windows service below, under the same name.
#[cfg(target_os = "macos")]
#[path = "launchd.rs"]
mod service;
// Pure, so it is tested on every platform.
#[cfg(any(target_os = "macos", test))]
mod launchd_plist;
mod self_update;
#[cfg(windows)]
mod service;
#[cfg(any(windows, target_os = "macos", test))]
mod service_config;
mod snapshot;
mod ssh_forward;
mod systemd;
#[cfg(test)]
mod tests {
    #[cfg(unix)]
    pub(crate) mod fake_docker;
    pub(crate) mod fake_kube;
    pub(crate) mod fake_server;
    pub(crate) mod files;
    #[cfg(unix)]
    pub(crate) mod host_postgres;
    pub(crate) mod logs;
    pub(crate) mod messages;
}
mod vm;
mod vm_access;
#[cfg(target_os = "linux")]
mod vm_helper;
mod ws;

use std::{future::Future, process::ExitCode, time::Duration};

use clap::Parser;
pub use endpoint::ServerEndpoint;
use executor::{Executor, ExecutorCommand};
use shared::{
    agent_channel::ChannelPublicKey, protocol::AgentToServer, task_registry::TaskRegistry,
};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

/// Extra time beyond borg's own SIGKILL-escalation delay ([`shared::borg::kill_escalation_delay`])
/// that shutdown waits for the task registry (queued operations, plus each borg child's
/// reaper) to drain, before giving up and letting the process exit anyway.
const SHUTDOWN_GRACE_BUFFER: Duration = Duration::from_secs(10);

/// How long shutdown waits for the spawned `Executor::run` task to return once its
/// command channel has been closed. That loop only breaks on channel closure - it
/// doesn't itself wait on any in-flight operations - so this only needs to cover
/// ordinary task-scheduling latency, not a full backup.
const EXECUTOR_JOIN_GRACE: Duration = Duration::from_secs(5);

// Resolves when SIGINT or SIGTERM is received.
// SIGTERM is critical for coverage builds: docker compose stop sends SIGTERM,
// and LLVM's atexit handler only runs when the process exits via exit(), not
// when terminated by an unhandled signal.
#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal as unix_signal};
    let Ok(mut sigterm) = unix_signal(SignalKind::terminate()) else {
        tracing::error!("failed to install SIGTERM handler, relying on Ctrl+C only");
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!("Failed to listen for Ctrl+C: {e}");
        }
        tracing::info!("Received Ctrl+C, shutting down");
        return;
    };
    tokio::select! {
        _ = sigterm.recv() => tracing::info!("Received SIGTERM, shutting down"),
        res = tokio::signal::ctrl_c() => {
            if let Err(e) = res {
                tracing::error!("Failed to listen for Ctrl+C: {e}");
            }
            tracing::info!("Received Ctrl+C, shutting down");
        }
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    if let Err(e) = tokio::signal::ctrl_c().await {
        tracing::error!("Failed to listen for Ctrl+C: {e}");
    }
    tracing::info!("Received Ctrl+C, shutting down");
}

/// Version string reported to the server and by `--version`: the crate's
/// version, plus the build's git SHA suffix when one was embedded.
#[must_use]
pub fn agent_version_string() -> &'static str {
    if env!("GIT_SHA").is_empty() {
        env!("APP_VERSION")
    } else {
        concat!(env!("APP_VERSION"), "+", env!("GIT_SHA"))
    }
}

/// Where the agent reads its token. It is a secret, so it has no command-line
/// flag: other local users can read a process's command line.
const TOKEN_VAR: &str = "BORG_AGENT_TOKEN";

/// Where `--enroll` reads its single-use enrollment token. A secret like the
/// agent token, so it has no command-line flag either.
const ENROLLMENT_TOKEN_VAR: &str = "BORG_ENROLLMENT_TOKEN";

/// The command line. Without a subcommand the agent connects and runs in the
/// foreground; on Windows and macOS, `service` installs, removes or runs it
/// as a Windows service or launchd daemon instead.
#[derive(Parser)]
#[command(
    version = agent_version_string(),
    subcommand_negates_reqs = true,
    after_help = "The agent token is read from the BORG_AGENT_TOKEN environment variable only."
)]
struct Cli {
    #[arg(long, env = "BORG_SERVER_URL", required = true)]
    server_url: Option<String>,

    /// The server's agent channel key, shown on the server's System page and
    /// with every new agent token. The agent only talks to a server holding the
    /// matching private key.
    #[arg(long, env = "BORG_SERVER_KEY", required = true)]
    server_key: Option<ChannelPublicKey>,

    /// Trade the single-use enrollment token in `BORG_ENROLLMENT_TOKEN` for this
    /// host's agent token, print that token on standard output and exit,
    /// instead of connecting as an agent.
    #[arg(long)]
    enroll: bool,

    #[cfg(any(windows, target_os = "macos"))]
    #[command(subcommand)]
    command: Option<service_config::Command>,

    #[cfg(target_os = "linux")]
    #[command(subcommand)]
    update: Option<UpdateCommand>,
}

/// What an admin or the host's updater runs on the host, never the server.
#[cfg(target_os = "linux")]
#[derive(clap::Subcommand)]
enum UpdateCommand {
    /// Install the build the agent staged for its updater, if it carries a
    /// valid signature from the release key and is newer than this one.
    /// Run as root by assimilate-agent-update.service only.
    ApplyUpdate,
    /// Approve a deletion of archives the server asked for, on a host whose
    /// policy says `destructive = "approve"`. Without an id, lists the
    /// deletions waiting for approval.
    Approve {
        /// The approval id the refused deletion names.
        id: Option<String>,
        /// Approve without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Take virtual machine snapshots as root for an agent that is not.
    /// Started by assimilate-agent-vm.socket only.
    VmHelper {
        /// The user the agent runs as, the only one that is answered.
        #[arg(long)]
        user: String,
    },
    /// Install the systemd units of the virtual machine helper, for an agent
    /// that does not run as root.
    InstallVmHelper {
        /// The user the agent runs as.
        #[arg(long, required_unless_present = "refresh")]
        user: Option<String>,
        /// Only rewrite the units of a helper that is already installed.
        #[arg(long, conflicts_with = "user")]
        refresh: bool,
    },
    /// Build a virtual machine from the files a restore put back, on a host
    /// whose agent does not run as root. Shows the machine's disks and
    /// devices, and asks before it changes anything.
    BuildVm(BuildVmArgs),
}

#[cfg(target_os = "linux")]
#[derive(clap::Args)]
struct BuildVmArgs {
    /// The folder with the restored files: chain.txt, domain.xml and images.
    #[arg(long)]
    source: String,
    /// The name of the new virtual machine.
    #[arg(long)]
    name: String,
    /// The folder its disk images go to.
    #[arg(long)]
    image_dir: String,
    /// Put the images in place, but define no virtual machine.
    #[arg(long, conflicts_with = "start")]
    files_only: bool,
    /// Start the virtual machine once it is defined.
    #[arg(long)]
    start: bool,
    /// Build without asking.
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, thiserror::Error)]
enum StartupError {
    #[error("failed to install rustls crypto provider")]
    RustlsProvider,
    #[error("failed to start the async runtime: {0}")]
    Runtime(std::io::Error),
    #[error("--server-url and --server-key are required, and BORG_AGENT_TOKEN must be set")]
    MissingArgs,
    #[error("--server-url and --server-key are required, and BORG_ENROLLMENT_TOKEN must be set")]
    MissingEnrollArgs,
    #[error("enrollment failed: {0}")]
    Enroll(#[from] enroll::EnrollError),
    #[error("could not write the agent token to standard output: {0}")]
    Output(std::io::Error),
    #[cfg(any(windows, target_os = "macos"))]
    #[error(transparent)]
    Service(#[from] service::ServiceError),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Approve(#[from] host_policy::ApproveError),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    VmHelper(#[from] vm_helper::HelperError),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    InstallVmHelper(#[from] vm_helper::install::InstallError),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    BuildVm(#[from] vm::build::BuildError),
}

fn main() -> Result<ExitCode, StartupError> {
    // On Windows this process may be started to stop one of its own borg children.
    shared::console::run_interrupt_helper_if_requested();
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| StartupError::RustlsProvider)?;

    let cli = Cli::parse();
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(command) = cli.command {
        return Ok(service::run(command)?);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    #[cfg(target_os = "linux")]
    if let Some(command) = &cli.update {
        // An admin at a terminal reads this, not the log.
        return run_on_host(command).or_else(|error| {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            Ok(ExitCode::FAILURE)
        });
    }

    if cli.enroll {
        return run_enroll(cli);
    }

    let args = cli
        .connect_args(env_token())
        .ok_or(StartupError::MissingArgs)?;
    let fatal = runtime()?.block_on(async {
        let restart_capability = systemd::detect_restart_capability().await;
        run(
            args,
            host_policy::load().await,
            shutdown_signal(),
            restart_capability,
        )
        .await
    });
    // Exit status 1 after a fatal error (one retrying won't fix).
    Ok(ExitCode::from(u8::from(fatal)))
}

/// Runs one of the commands that work on this host and leave the server alone.
#[cfg(target_os = "linux")]
fn run_on_host(command: &UpdateCommand) -> Result<ExitCode, StartupError> {
    match command {
        UpdateCommand::ApplyUpdate => {
            Ok(self_update::updater::Updater::of_this_host().run(&runtime()?))
        }
        UpdateCommand::Approve { id, yes } => approve(id.as_deref(), *yes),
        UpdateCommand::VmHelper { user } => serve_vm_helper(user),
        UpdateCommand::InstallVmHelper { user, .. } => {
            let installer = vm_helper::install::Installer::of_this_host()?;
            let mut out = std::io::stdout().lock();
            runtime()?.block_on(async {
                match user {
                    Some(user) => installer.install(user, &mut out).await,
                    None => installer.refresh(&mut out).await,
                }
            })?;
            Ok(ExitCode::SUCCESS)
        }
        UpdateCommand::BuildVm(args) => build_vm(args),
    }
}

/// `assimilate-agent vm-helper`, on the socket systemd started it for.
#[cfg(target_os = "linux")]
fn serve_vm_helper(user: &str) -> Result<ExitCode, StartupError> {
    let host = vm_helper::HelperHost::for_agent(user)?;
    runtime()?.block_on(async {
        let listener = vm_helper::listener_from_stdin()?;
        vm_helper::Helper::new(host, agent_version_string().to_owned())
            .serve(listener, shutdown_signal())
            .await;
        Ok(ExitCode::SUCCESS)
    })
}

/// `assimilate-agent build-vm`, on the terminal it was run on.
#[cfg(target_os = "linux")]
fn build_vm(args: &BuildVmArgs) -> Result<ExitCode, StartupError> {
    let request = shared::vm::VmBuildRequest {
        source_dir: args.source.clone(),
        name: args.name.clone(),
        image_dir: args.image_dir.clone(),
        action: vm::build::action_of(args.files_only, args.start),
    };
    let stager = vm::VmStager::new(
        shared::vm::VmSnapshotConfig::default(),
        TaskRegistry::default(),
    );
    let mut out = std::io::stdout().lock();
    Ok(runtime()?.block_on(
        vm::build::LocalBuild {
            request: &request,
            stager: &stager,
            root: nix::unistd::geteuid().is_root(),
            owner: host_policy::TrustedOwner::ROOT,
            anchor: std::path::Path::new("/"),
        }
        .run_command(args.yes, &mut std::io::stdin().lock(), &mut out),
    )?)
}

/// `assimilate-agent approve`, on the terminal it was run on.
#[cfg(target_os = "linux")]
fn approve(id: Option<&str>, yes: bool) -> Result<ExitCode, StartupError> {
    let outcome = runtime()?.block_on(host_policy::approve_command(
        &host_policy::Approvals::default(),
        id,
        yes,
        nix::unistd::geteuid().is_root(),
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
    ))?;
    // Exit status 1 when the admin declined the deletion.
    Ok(ExitCode::from(u8::from(!outcome.succeeded())))
}

/// What `--enroll` connects with: the server, the key it pins and the single-use token.
struct EnrollInputs {
    url: String,
    key: ChannelPublicKey,
    enrollment_token: String,
}

impl Cli {
    /// The inputs of `--enroll`, with the enrollment token from `token`.
    fn enroll_inputs(self, token: Option<String>) -> Option<EnrollInputs> {
        Some(EnrollInputs {
            url: normalize_ws_url(&self.server_url?),
            key: self.server_key?,
            enrollment_token: token?,
        })
    }
}

/// Writes the agent token, and nothing else, so a script can capture it.
fn write_agent_token(out: &mut impl std::io::Write, token: &str) -> std::io::Result<()> {
    writeln!(out, "{token}").and_then(|()| out.flush())
}

/// Trades the inputs' enrollment token for an agent token as `hostname` and writes
/// the agent token to `out`.
fn enroll_to(
    inputs: &EnrollInputs,
    hostname: String,
    out: &mut impl std::io::Write,
) -> Result<(), StartupError> {
    let token = runtime()?.block_on(enroll::enroll(&enroll::EnrollRequest {
        url: &inputs.url,
        key: &inputs.key,
        enrollment_token: &inputs.enrollment_token,
        hostname,
    }))?;
    write_agent_token(out, &token).map_err(StartupError::Output)
}

/// Trades the enrollment token for an agent token and prints the agent token
/// on standard output.
fn run_enroll(cli: Cli) -> Result<ExitCode, StartupError> {
    let token = std::env::var(ENROLLMENT_TOKEN_VAR)
        .ok()
        .filter(|token| !token.is_empty());
    let inputs = cli
        .enroll_inputs(token)
        .ok_or(StartupError::MissingEnrollArgs)?;
    enroll_to(&inputs, ws::local_hostname(), &mut std::io::stdout().lock())?;
    Ok(ExitCode::SUCCESS)
}

/// The agent token from the environment, if it is set and not empty.
fn env_token() -> Option<String> {
    std::env::var(TOKEN_VAR)
        .ok()
        .filter(|token| !token.is_empty())
}

impl Cli {
    /// The server and server key to connect with, and `token`. Clap requires
    /// the server and key unless a subcommand is given, so only a
    /// subcommand's command line lacks them.
    fn connect_args(self, token: Option<String>) -> Option<ServerEndpoint> {
        Some(ServerEndpoint {
            url: self.server_url?,
            token: token?,
            key: self.server_key?,
        })
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, StartupError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(StartupError::Runtime)
}

/// Connects to the server and works until the connection fails for good or
/// `shutdown` resolves, then winds down, held to `limits`, the host's policy
/// as [`host_policy::load`] read it. Returns whether the agent stopped on a
/// fatal error (one retrying won't fix, such as a rejected token, or a
/// policy file it cannot use).
async fn run(
    mut args: ServerEndpoint,
    limits: Result<host_policy::HostLimits, host_policy::PolicyLoadError>,
    shutdown: impl Future<Output = ()>,
    restart_capability: systemd::RestartCapability,
) -> bool {
    args.url = normalize_ws_url(&args.url);
    let limits = match limits {
        Ok(limits) => std::sync::Arc::new(limits),
        Err(e) => {
            tracing::error!("refusing to start: {e}");
            return true;
        }
    };
    if limits.policy.is_restricted() {
        tracing::info!(policy = ?limits.policy, "the host's policy limits what the server can do");
    }
    borg::locate_bundled_borg().await;
    #[cfg(windows)]
    shared::ssh::locate_ssh().await;

    let (exec_cmd_tx, exec_cmd_rx) = mpsc::channel::<ExecutorCommand>(16);
    let (outbound_tx, outbound_rx) = mpsc::channel::<AgentToServer>(64);

    let task_registry = TaskRegistry::default();
    let (link, server_link) = link::channel();
    let executor = Executor::new(args.clone(), task_registry.clone())
        .with_server_link(server_link)
        .with_host_limits(std::sync::Arc::clone(&limits))
        .with_vm_access(vm_access::VmAccess::of_this_host().await);
    let running_backups = executor.running_backups();

    let executor_handle = tokio::spawn(async move {
        executor.run(exec_cmd_rx, outbound_tx).await;
    });

    // Either way this select resolves, the ws_client future (which owns exec_cmd_tx) is
    // gone once it returns below - completed on its own, or dropped as the losing branch -
    // closing the channel executor.run() is reading. That's the standard tokio idiom for
    // signalling a spawned task to wind down.
    let ended = tokio::select! {
        result = ws::run_ws_client(
            &args,
            exec_cmd_tx,
            outbound_rx,
            &restart_capability,
            &link,
            &limits,
            running_backups,
        ) => {
            result.err()
        }
        () = shutdown => None,
    };

    // Give executor.run() a chance to actually return (it will, promptly, once the
    // channel above closes) and let every task it and borg's GracefulChild reapers
    // spawned finish cleanly, instead of the process exiting out from under them and
    // silently abandoning whatever they were mid-way through.
    match tokio::time::timeout(EXECUTOR_JOIN_GRACE, executor_handle).await {
        Ok(Err(e)) => tracing::warn!(error = %e, "executor task panicked during shutdown"),
        Ok(Ok(())) => {}
        Err(_) => tracing::warn!("executor task did not shut down within the grace period"),
    }
    let outstanding = task_registry.shutdown(shutdown_deadline()).await;
    if outstanding > 0 {
        tracing::warn!(
            outstanding,
            "background tasks still running at shutdown deadline"
        );
    }
    // A restart exits only now, with borg stopped like on any shutdown: a
    // Windows service's processes outlive it, unlike a systemd unit's. The
    // service manager starts the agent again after this exit, which neither
    // a stop request nor a fatal error is.
    if matches!(ended, Some(ws::WsError::RestartRequested)) {
        tracing::info!("restarting: exiting for the service manager to start the agent again");
        std::process::exit(0);
    }
    ended.as_ref().is_some_and(ws::is_fatal)
}

/// How long shutdown waits for background work, borg's own escalation included.
fn shutdown_deadline() -> Duration {
    shared::borg::kill_escalation_delay().saturating_add(SHUTDOWN_GRACE_BUFFER)
}

fn normalize_ws_url(url: &str) -> String {
    if url.starts_with("ws://") || url.starts_with("wss://") {
        return url.to_owned();
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return format!("wss://{rest}");
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return format!("ws://{rest}");
    }
    format!("ws://{url}")
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn a_server_url_becomes_a_websocket_url() {
        assert_eq!(
            normalize_ws_url("wss://backup.example"),
            "wss://backup.example"
        );
        assert_eq!(
            normalize_ws_url("ws://backup.example"),
            "ws://backup.example"
        );
        assert_eq!(
            normalize_ws_url("https://backup.example"),
            "wss://backup.example"
        );
        assert_eq!(
            normalize_ws_url("http://backup.example"),
            "ws://backup.example"
        );
        assert_eq!(
            normalize_ws_url("backup.example:8080"),
            "ws://backup.example:8080"
        );
    }

    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    #[test]
    fn enrolling_needs_the_server_the_key_and_the_enrollment_token() {
        let parse = || {
            Cli::try_parse_from([
                "agent",
                "--server-url",
                "https://backup.example",
                "--server-key",
                KEY,
                "--enroll",
            ])
            .unwrap()
        };

        let inputs = parse()
            .enroll_inputs(Some("enr_secret".to_owned()))
            .unwrap();

        assert!(parse().enroll);
        assert!(parse().enroll_inputs(None).is_none());
        assert_eq!(inputs.url, "wss://backup.example");
        assert_eq!(inputs.enrollment_token, "enr_secret");
        assert_eq!(inputs.key.to_string(), KEY);
    }

    /// A server on its own runtime and thread, so `enroll_to` can build its own.
    fn fake_enrollment_server(answer: shared::protocol::ServerToAgent) -> String {
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message;

        let (url_tx, url_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                url_tx
                    .send(format!("ws://{}", listener.local_addr().unwrap()))
                    .unwrap();
                let (mut sink, mut stream) = crate::ws::tests::accept_encrypted(&listener).await;
                let _enroll = stream.next().await.unwrap().unwrap();
                let json = serde_json::to_string(&answer).unwrap();
                sink.send(Message::Text(json.into())).await.unwrap();
                // Keep the connection until the agent has read the answer.
                let _closed = stream.next().await;
            });
        });
        url_rx.recv().unwrap()
    }

    fn inputs_for(url: String) -> EnrollInputs {
        EnrollInputs {
            url,
            key: crate::endpoint::test_support::server_key()
                .public_key()
                .unwrap(),
            enrollment_token: "enr_secret".to_owned(),
        }
    }

    #[test]
    fn enrolling_writes_the_agent_token_the_server_hands_out() {
        let url = fake_enrollment_server(shared::protocol::ServerToAgent::Enrolled {
            token: "agent-token".to_owned(),
        });
        let mut out = Vec::new();

        enroll_to(&inputs_for(url), "new-host".to_owned(), &mut out).unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "agent-token\n");
    }

    #[test]
    fn a_refused_enrollment_writes_nothing_and_fails() {
        let url = fake_enrollment_server(shared::protocol::ServerToAgent::EnrollRefused {
            reason: "used".to_owned(),
        });
        let mut out = Vec::new();

        let result = enroll_to(&inputs_for(url), "new-host".to_owned(), &mut out);

        assert!(matches!(result, Err(StartupError::Enroll(_))));
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn the_agent_token_is_the_only_output_of_enrolling() {
        let mut out = Vec::new();

        write_agent_token(&mut out, "agent-token").unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "agent-token\n");
    }

    #[test]
    fn a_command_line_with_server_token_and_key_connects_with_them() {
        let cli = Cli::try_parse_from([
            "agent",
            "--server-url",
            "https://backup.example",
            "--server-key",
            KEY,
        ])
        .unwrap();

        let args = cli.connect_args(Some("secret".to_owned())).unwrap();

        assert_eq!(args.url, "https://backup.example");
        assert_eq!(args.token, "secret");
        assert_eq!(args.key.to_string(), KEY);
    }

    #[test]
    fn a_malformed_server_key_is_refused() {
        let parsed = Cli::try_parse_from([
            "agent",
            "--server-url",
            "https://backup.example",
            "--server-key",
            "not-a-key",
        ]);
        assert!(parsed.is_err());
    }

    /// The token is a secret, and a command line is readable by every local
    /// user, so there is no flag for it.
    #[test]
    fn the_token_cannot_be_given_on_the_command_line() {
        let parsed = Cli::try_parse_from([
            "agent",
            "--server-url",
            "https://backup.example",
            "--token",
            "secret",
            "--server-key",
            KEY,
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn without_a_server_token_or_key_there_is_nothing_to_connect_to() {
        let key: ChannelPublicKey = KEY.parse().unwrap();
        let cli = |server_url: Option<&str>, server_key| Cli {
            server_url: server_url.map(str::to_owned),
            server_key,
            enroll: false,
            #[cfg(any(windows, target_os = "macos"))]
            command: None,
            #[cfg(target_os = "linux")]
            update: None,
        };
        let secret = || Some("secret".to_owned());

        assert!(cli(None, Some(key)).connect_args(secret()).is_none());
        // Clap itself refuses a command line with none of them.
        assert!(Cli::try_parse_from(["agent"]).is_err());
        assert!(
            cli(Some("https://backup.example"), Some(key))
                .connect_args(None)
                .is_none()
        );
        assert!(
            cli(Some("https://backup.example"), None)
                .connect_args(secret())
                .is_none()
        );
        // An agent from before the encrypted channel, started with only a
        // server, is refused rather than connecting in the clear.
        assert!(Cli::try_parse_from(["agent", "--server-url", "https://backup.example"]).is_err());
    }

    /// `service` is the documented way to set the agent up on Windows and
    /// macOS, so its command lines must parse without the connect flags the
    /// agent otherwise requires.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn service_command_lines_parse_without_server_or_token() {
        use service_config::{Action, Command};

        let run = Cli::try_parse_from(["agent", "service", "run"]).unwrap();
        assert!(matches!(
            run.command,
            Some(Command::Service {
                action: Action::Run
            })
        ));
        let uninstall = Cli::try_parse_from(["agent", "service", "uninstall"]).unwrap();
        assert!(matches!(
            uninstall.command,
            Some(Command::Service {
                action: Action::Uninstall
            })
        ));
        let install = Cli::try_parse_from([
            "agent",
            "service",
            "install",
            "--server-url",
            "https://backup.example",
            "--server-key",
            KEY,
        ])
        .unwrap();
        assert!(matches!(
            install.command,
            Some(Command::Service {
                action: Action::Install { server_url, server_key },
            }) if server_url == "https://backup.example" && server_key.to_string() == KEY
        ));
        // As for the agent itself, the token is never a flag.
        assert!(
            Cli::try_parse_from([
                "agent",
                "service",
                "install",
                "--server-url",
                "https://backup.example",
                "--token",
                "secret",
                "--server-key",
                KEY,
            ])
            .is_err()
        );
    }

    fn no_restart() -> systemd::RestartCapability {
        systemd::RestartCapability {
            supported: false,
            unavailable_reason: None,
        }
    }

    /// A policy file the agent cannot use stops it before it connects: it
    /// never waits for the server or a shutdown.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_policy_the_agent_cannot_use_stops_it_as_fatal() {
        let unusable = host_policy::PolicyLoadError::NotText(std::path::PathBuf::from(
            shared::host_policy::POLICY_FILE,
        ));

        let (fatal, logs) = crate::tests::logs::logs_while(Box::pin(run(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            Err(unusable),
            std::future::pending(),
            no_restart(),
        )))
        .await;

        assert!(fatal);
        assert!(logs.contains("refusing to start"), "{logs}");
    }

    /// A host that narrows what the server may do says so when it starts,
    /// then runs as any other until it is stopped.
    #[tokio::test]
    async fn a_restricted_host_says_so_and_stops_when_asked() {
        let limits = host_policy::HostLimits::new(
            shared::host_policy::HostPolicy {
                vms: false,
                ..shared::host_policy::HostPolicy::default()
            },
            shared::host_policy::PolicySource::File,
        );

        let (fatal, logs) = crate::tests::logs::logs_while(Box::pin(run(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            Ok(limits),
            std::future::ready(()),
            no_restart(),
        )))
        .await;

        assert!(!fatal);
        assert!(
            logs.contains("the host's policy limits what the server can do"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn a_host_without_a_policy_runs_until_stopped() {
        let fatal = Box::pin(run(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            Ok(host_policy::HostLimits::default()),
            std::future::ready(()),
            no_restart(),
        ))
        .await;

        assert!(!fatal);
    }
}
