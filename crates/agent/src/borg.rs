// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
    time::{Duration, Instant},
};

use shared::{
    borg::{
        Borg2, BorgArgs, BorgStatus, CommandLine, GracefulChild, InstalledBorg, Keep, ParentEnv,
        log_run_result, version::PROBE_TIMEOUT,
    },
    task_registry::TaskRegistry,
};
use tokio::{
    process::{ChildStderr, ChildStdout},
    sync::mpsc,
};

/// Where the agent's release archive puts borg, next to the agent's own
/// executable. The Windows archive ships one (see `docs/agents.md`); the
/// Linux binary doesn't, so there this is normally absent.
const BUNDLED_BORG: &str = "borg/borg.exe";

/// The bundled borg, if [`locate_bundled_borg`] found one.
static BUNDLED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Looks for borg in the agent's release archive layout once, at startup.
/// `BORG_BINARY` still wins over it, and `borg` on `PATH` is the fallback.
pub async fn locate_bundled_borg() {
    // An executable path that can't be found is empty: no directory, so no
    // bundled borg.
    let exe = std::env::current_exe().unwrap_or_default();
    let _ = BUNDLED.set(bundled_borg_next_to(&exe).await);
}

/// The borg the release archive puts next to `exe`, if it is there.
async fn bundled_borg_next_to(exe: &Path) -> Option<PathBuf> {
    let path = exe.parent()?.join(BUNDLED_BORG);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return None;
    }
    tracing::info!(path = %path.display(), "using the borg bundled with the agent");
    Some(path)
}

/// `BORG_BINARY` if set, then the bundled borg, then `borg` on `PATH`.
fn default_binary() -> PathBuf {
    std::env::var_os("BORG_BINARY")
        .map(PathBuf::from)
        .or_else(|| BUNDLED.get().cloned().flatten())
        .unwrap_or_else(|| PathBuf::from("borg"))
}

/// The real borg tests run against. CI installs it outside the `PATH` and
/// names it in `ASSIMILATE_TEST_BORG`.
#[cfg(all(test, unix))]
pub fn test_binary() -> PathBuf {
    std::env::var_os("ASSIMILATE_TEST_BORG").map_or_else(default_binary, PathBuf::from)
}

/// What the last [`probe`] found, which every [`Borg`] goes by.
static INSTALLED: LazyLock<InstalledBorg> = LazyLock::new(InstalledBorg::default);

/// Asks the borg the agent would run for its version, to tell whether the host
/// can run backups at all.
pub async fn probe() -> BorgStatus {
    probe_binary(&default_binary(), PROBE_TIMEOUT).await
}

/// The borg 2 next to it, for the repositories borg 2 created.
static BORG_2: LazyLock<Borg2> = LazyLock::new(Borg2::from_env);

/// Asks the borg 2 the agent would run for its version, to tell whether the
/// host can back up to borg 2 repositories.
pub async fn probe_borg_2() -> BorgStatus {
    BORG_2.probe(&[], ParentEnv::Inherited, PROBE_TIMEOUT).await
}

async fn probe_binary(binary: &Path, timeout: Duration) -> BorgStatus {
    INSTALLED
        .probe(binary, &[], ParentEnv::Inherited, timeout)
        .await
}

/// Wrapper around the borg binary that provides structured logging for every invocation.
#[derive(Clone)]
pub struct Borg {
    binary: PathBuf,
    /// The version `binary` was found to have.
    installed: InstalledBorg,
    /// The executable for repositories borg 2 created.
    two: Borg2,
    /// Extra environment variables injected at run time, used by tests to override behaviour.
    extra_env: Vec<(String, String)>,
    /// Where a [`GracefulChild`]'s SIGKILL-escalation reaper task registers itself, so
    /// shutdown can join it. Shared (not per-`Borg`) so every borg invocation across the
    /// process feeds the same registry that `main` drains on exit.
    task_registry: TaskRegistry,
    /// The mount namespace borg runs in, where filesystem snapshots stand in
    /// for the backup sources; `None` for the agent's own.
    #[cfg(target_os = "linux")]
    namespace: Option<std::sync::Arc<crate::snapshot::MountPlan>>,
    /// The folder [`Self::run`] and [`Self::run_watched`] run borg in, where
    /// volume shadow copies stand in for the backup sources; `None` for the
    /// agent's own.
    dir: Option<PathBuf>,
}

impl Borg {
    pub fn new(task_registry: TaskRegistry) -> Self {
        Self {
            binary: default_binary(),
            installed: INSTALLED.clone(),
            two: BORG_2.clone(),
            extra_env: Vec::new(),
            task_registry,
            #[cfg(target_os = "linux")]
            namespace: None,
            dir: None,
        }
    }

    /// This borg, run in the folder `dir` when there is one.
    #[cfg(any(windows, test))]
    #[must_use]
    pub fn in_dir(&self, dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            ..self.clone()
        }
    }

    /// This borg, run in the mount namespace `plan` describes when there is
    /// one.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn in_namespace(&self, plan: Option<std::sync::Arc<crate::snapshot::MountPlan>>) -> Self {
        Self {
            namespace: plan,
            ..self.clone()
        }
    }

    #[cfg(test)]
    pub fn with_extra_env(binary: PathBuf, extra_env: Vec<(String, String)>) -> Self {
        Self {
            binary,
            installed: InstalledBorg::default(),
            two: Borg2::default(),
            extra_env,
            task_registry: TaskRegistry::default(),
            #[cfg(target_os = "linux")]
            namespace: None,
            dir: None,
        }
    }

    /// This borg, which runs `borg_2` for repositories borg 2 created.
    #[cfg(all(test, unix))]
    pub fn with_borg_2(self, borg_2: Borg2) -> Self {
        Self {
            two: borg_2,
            ..self
        }
    }

    /// The executable for `args` and `env`, see [`shared::borg::executable`].
    fn executable(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
    ) -> std::io::Result<&Path> {
        shared::borg::executable(args, env, (&self.binary, &self.installed), &self.two)
    }

    /// The command line of the installed borg 1.x.
    ///
    /// # Errors
    ///
    /// Returns an error if Assimilate does not support the installed borg.
    pub fn command_line(&self) -> std::io::Result<CommandLine> {
        Ok(self.installed.command_line()?)
    }

    /// Like [`Self::run`], with the arguments `build` writes for the installed
    /// borg.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed borg is not supported, or if the
    /// underlying process or I/O operation fails.
    pub async fn run_built<A: AsRef<OsStr>>(
        &self,
        build: impl FnOnce(CommandLine) -> Vec<A>,
        env: &[(String, String)],
    ) -> std::io::Result<std::process::Output> {
        let args = build(self.command_line()?);
        self.run(&args, env).await
    }

    /// Build a full argument list by joining `flags` with `positional` args using a `--`
    /// separator. The separator is omitted when `positional` is empty.
    ///
    /// This prevents argument injection via leading-dash paths by ensuring the `--`
    /// end-of-options marker is structurally guaranteed rather than left to individual
    /// call sites to insert.
    pub fn args_with_positional(
        flags: &[impl AsRef<OsStr>],
        positional: &[impl AsRef<OsStr>],
    ) -> Vec<String> {
        shared::borg::args_with_positional(flags, positional)
    }

    /// Run borg and wait for it to finish, logging subcommand, exit code, and elapsed time.
    /// Stdout is returned whole; of a very long stderr only the start and the end are (see
    /// [`shared::borg::output::drain_lines`]).
    ///
    /// `extra_env` entries (used in tests) are appended after `env`.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
    ) -> std::io::Result<std::process::Output> {
        let env = self.combined_env(env);
        let binary = self.executable(args, &env)?;
        let args = args.args();
        let cmd = shared::borg::command(binary, args, &env, self.dir.as_deref());
        #[cfg(target_os = "linux")]
        let cmd = self.namespaced(cmd);
        shared::borg::run_watching_stderr(
            cmd,
            binary,
            args,
            &env,
            ParentEnv::Inherited,
            &self.task_registry,
            |_| Keep::Yes,
        )
        .await
    }

    /// Like [`Self::run`], but returns all of stderr, however long: for a
    /// command whose result is the listing it writes there. It never enters
    /// the snapshot namespace set with `in_namespace`.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run_listing(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
    ) -> std::io::Result<std::process::Output> {
        let env = self.combined_env(env);
        let binary = self.executable(args, &env)?;
        let args = args.args();
        shared::borg::run_command(binary, args, &env, None, &self.task_registry).await
    }

    /// Like [`Self::run`], but streams stderr lines to `log_tx`, when there
    /// is one, as they are emitted, and stops borg once its `--log-json`
    /// lines show no progress for `limit`, not counting the time a database
    /// dump runs; see [`crate::backup::watchdog`].
    ///
    /// Lines are sent with [`mpsc::Sender::try_send`] so the pipe drain is
    /// never blocked by a slow receiver; excess lines are dropped. The
    /// [`std::process::Output`] returned holds stderr without its progress
    /// records, bounded as for [`Self::run`], but never without a warning that
    /// a backup source is missing or went away.
    ///
    /// # Errors
    ///
    /// Returns an error if borg cannot be run or read, or stalled.
    pub async fn run_watched(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
        log_tx: Option<mpsc::Sender<String>>,
        limit: impl Into<crate::backup::watchdog::StallLimit>,
    ) -> Result<std::process::Output, WatchedError> {
        let subcommand = shared::borg::subcommand_of(args.args());
        tracing::info!(subcommand, "borg: starting");
        let start = Instant::now();
        let mut guard = self.spawn_child(args, env)?;
        let pid = guard.id();
        let (lines_tx, mut lines_rx) = mpsc::channel(WATCHED_LINES);
        let watchdog = crate::backup::watchdog::watch(&mut lines_rx, log_tx.as_ref(), limit, pid);
        let result = tokio::select! {
            output = wait_with_stderr_stream(&mut guard, lines_tx) => {
                log_run_result(&subcommand, start.elapsed().as_millis(), &output);
                output.map_err(WatchedError::Io)
            }
            stalled = watchdog => {
                tracing::error!(subcommand, "borg: {stalled}");
                Err(WatchedError::Stalled(stalled))
            }
        };
        // The lines borg wrote last may not have reached the watchdog yet.
        forward_unread(&mut lines_rx, log_tx.as_ref());
        // Dropping the guard stops a stalled borg: SIGTERM, on which borg
        // releases the repository lock, then SIGKILL and break-lock.
        drop(guard);
        result
    }

    /// Like [`Self::run`] but executes borg with the given working directory.
    /// It never enters the snapshot namespace set with `in_namespace`: it
    /// serves restores and extracts, which read no backup sources.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run_in_dir(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
        dir: &Path,
    ) -> std::io::Result<std::process::Output> {
        self.run_in_dir_watched(args, env, dir, |_| Keep::Yes).await
    }

    /// Like [`Self::run_in_dir`], but hands each stderr line to `on_line` as
    /// it arrives and returns only those it wants kept.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run_in_dir_watched(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
        dir: &Path,
        on_line: impl FnMut(&str) -> Keep,
    ) -> std::io::Result<std::process::Output> {
        let env = self.combined_env(env);
        let binary = self.executable(args, &env)?;
        let args = args.args();
        shared::borg::run_watching_stderr(
            shared::borg::command(binary, args, &env, Some(dir)),
            binary,
            args,
            &env,
            ParentEnv::Inherited,
            &self.task_registry,
            on_line,
        )
        .await
    }

    /// Starts borg with its stdout and stderr piped for the caller to
    /// stream, without waiting for it. Dropping the returned child stops borg
    /// gracefully.
    ///
    /// # Errors
    ///
    /// Returns an error if borg cannot be started.
    pub fn spawn(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
    ) -> std::io::Result<StreamingBorg> {
        let subcommand = args
            .args()
            .first()
            .map_or_else(String::new, |a| a.as_ref().to_string_lossy().into_owned());
        tracing::info!(subcommand, "borg: spawning");
        let mut child = self.spawn_child(args, env)?;
        // Both exist because they were asked for as pipes.
        let missing = |what: &str| std::io::Error::other(format!("borg has no {what} pipe"));
        let stdout = child.take_stdout().ok_or_else(|| missing("stdout"))?;
        let stderr = child.take_stderr().ok_or_else(|| missing("stderr"))?;
        Ok(StreamingBorg {
            child,
            stdout,
            stderr,
        })
    }

    /// Starts borg with stdout and stderr piped, guarded so that dropping it
    /// stops borg gracefully.
    fn spawn_child(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &[(String, String)],
    ) -> std::io::Result<GracefulChild> {
        let env = self.combined_env(env);
        let binary = self.executable(args, &env)?;
        let args = args.args();
        let cmd = shared::borg::command(binary, args, &env, self.dir.as_deref());
        #[cfg(target_os = "linux")]
        let cmd = self.namespaced(cmd);
        shared::borg::spawn_guarded(cmd, binary, &env, ParentEnv::Inherited, &self.task_registry)
    }

    /// `cmd`, set to enter the mount namespace set with `in_namespace` if
    /// there is one.
    #[cfg(target_os = "linux")]
    fn namespaced(&self, mut cmd: tokio::process::Command) -> tokio::process::Command {
        if let Some(plan) = self.namespace.clone() {
            let mut fds = Vec::with_capacity(plan.descriptor_count());
            // SAFETY: the closure runs in the forked child just before exec,
            // where only async-signal-safe calls are allowed; `enter` makes
            // only system calls, on paths prepared in the plan, and `fds`
            // already has room for every descriptor it opens.
            unsafe {
                cmd.pre_exec(move || plan.enter(nix::sched::CloneFlags::CLONE_NEWNS, &mut fds));
            }
        }
        cmd
    }

    fn combined_env(&self, env: &[(String, String)]) -> Vec<(String, String)> {
        env.iter().chain(self.extra_env.iter()).cloned().collect()
    }
}

/// How many stderr lines of a watched borg wait for the watchdog before
/// further ones are dropped; it reads them as fast as they come.
const WATCHED_LINES: usize = 1024;

/// Passes the stderr lines still waiting in `lines` on to `to`, dropping
/// them if it is full, as the watchdog does with the lines it read.
fn forward_unread(lines: &mut mpsc::Receiver<String>, to: Option<&mpsc::Sender<String>>) {
    if let Some(to) = to {
        while let Ok(line) = lines.try_recv() {
            to.try_send(line).ok();
        }
    }
}

/// Why a watched borg run did not finish.
#[derive(Debug, thiserror::Error)]
pub enum WatchedError {
    /// borg could not be started or its output read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// borg made no progress for too long and was stopped.
    #[error("{0}")]
    Stalled(crate::backup::watchdog::Stalled),
}

/// A running borg whose output the caller streams.
pub struct StreamingBorg {
    /// The process; dropping it stops borg gracefully.
    pub child: GracefulChild,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// Drains `guard`'s stdout/stderr concurrently with waiting for it to exit, forwarding each
/// stderr line to `log_tx` as it arrives and returning all but the progress records at the end.
async fn wait_with_stderr_stream(
    guard: &mut GracefulChild,
    log_tx: mpsc::Sender<String>,
) -> std::io::Result<std::process::Output> {
    guard
        .wait_watching_stderr(move |line| {
            // Non-blocking: drop a line if the channel is full rather than
            // blocking the pipe drain and causing borg to stall.
            log_tx.try_send(line.to_owned()).ok();
            crate::backup::keep_diagnostics(line)
        })
        .await
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    #[cfg(unix)]
    use tokio::io::AsyncReadExt as _;

    use super::*;

    #[tokio::test]
    async fn a_missing_executable_is_reported_as_missing() {
        let binary = Path::new("/nonexistent/borg");
        assert_eq!(
            probe_binary(binary, PROBE_TIMEOUT).await,
            BorgStatus::Missing {
                binary: "/nonexistent/borg".to_owned()
            }
        );
    }

    #[cfg(unix)]
    async fn script(dir: &Path, body: &str) -> PathBuf {
        crate::database::script_tests::install(dir, "borg", &format!("#!/bin/sh\n{body}\n"))
            .await
            .into()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_prints_its_version_is_available() {
        let dir = tempfile::tempdir().unwrap();
        let binary = script(dir.path(), "echo 'borg 1.4.1'").await;
        assert_eq!(
            probe_binary(&binary, PROBE_TIMEOUT).await,
            BorgStatus::Available {
                version: "1.4.1".to_owned()
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn borg_2_is_never_started_with_a_borg_1_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let binary = script(dir.path(), "echo 'borg 2.0.0b25'").await;
        let borg = Borg::with_extra_env(binary.clone(), Vec::new());
        assert!(matches!(
            borg.installed
                .probe(&binary, &[], ParentEnv::Inherited, PROBE_TIMEOUT)
                .await,
            BorgStatus::Broken { .. }
        ));

        let args = ["create", "::a"];
        let watched = borg
            .run_watched(&args, &[], None, Duration::from_secs(60))
            .await;
        assert!(matches!(
            watched,
            Err(WatchedError::Io(error)) if error.kind() == std::io::ErrorKind::Unsupported
        ));
        let errors = [
            borg.run(&args, &[]).await.unwrap_err(),
            borg.run_listing(&args, &[]).await.unwrap_err(),
            borg.run_in_dir(&args, &[], dir.path()).await.unwrap_err(),
            borg.run_built(|line| line.repo_list(&[], None), &[])
                .await
                .unwrap_err(),
            borg.spawn(&args, &[]).err().unwrap(),
        ];
        for error in errors {
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            assert!(error.to_string().contains("borg 2.0.0b25"), "{error}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_hangs_is_broken_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let binary = script(dir.path(), "sleep 30").await;

        let status = probe_binary(&binary, Duration::from_millis(200)).await;

        assert!(
            matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains("did not answer")),
            "{status:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_cannot_be_executed_is_broken_with_the_os_reason() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("borg");
        tokio::fs::write(&binary, b"#!/bin/sh\n").await.unwrap();
        tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o644))
            .await
            .unwrap();

        let status = probe_binary(&binary, PROBE_TIMEOUT).await;

        assert!(
            matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains("ermission")),
            "{status:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_fails_or_prints_nonsense_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let failing = script(dir.path(), "echo 'boom' >&2; exit 3").await;
        let status = probe_binary(&failing, PROBE_TIMEOUT).await;
        assert!(
            matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains("boom")),
            "{status:?}"
        );

        let nonsense = script(dir.path(), "echo 'hello'").await;
        assert!(matches!(
            probe_binary(&nonsense, PROBE_TIMEOUT).await,
            BorgStatus::Broken { .. }
        ));
    }

    /// A broken borg that prints a whole traceback is reported with only
    /// the start of it, so the agent's `Hello` stays small.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_prints_a_huge_error_is_reported_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let binary = script(
            dir.path(),
            "head -c 1000000 /dev/zero | tr '\\0' x >&2; exit 1",
        )
        .await;

        let status = probe_binary(&binary, PROBE_TIMEOUT).await;

        assert!(
            matches!(
                &status,
                BorgStatus::Broken { reason, .. }
                    if reason.chars().count()
                        == shared::protocol::MAX_HELLO_DETAIL_CHARS.saturating_add("...".len())
                        && reason.starts_with("`--version` exited with")
                        && reason.ends_with("xxx...")
            ),
            "{status:?}"
        );
    }

    #[tokio::test]
    async fn the_bundled_borg_is_found_next_to_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("assimilate-agent.exe");
        assert_eq!(bundled_borg_next_to(&exe).await, None);

        let borg = dir.path().join(BUNDLED_BORG);
        tokio::fs::create_dir_all(borg.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&borg, b"").await.unwrap();
        assert_eq!(bundled_borg_next_to(&exe).await, Some(borg));
    }

    #[tokio::test]
    async fn an_executable_without_a_directory_has_no_bundled_borg() {
        assert_eq!(bundled_borg_next_to(Path::new("")).await, None);
    }

    #[test]
    fn args_with_positional_delegates_to_shared_impl() {
        let result =
            Borg::args_with_positional(&["create", "--dry-run"], &["/some/path", "/other"]);
        assert_eq!(
            result,
            vec![
                "create".to_owned(),
                "--dry-run".to_owned(),
                "--".to_owned(),
                "/some/path".to_owned(),
                "/other".to_owned(),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_spawned_borg_streams_its_output_to_the_caller() {
        let borg = Borg::with_extra_env(PathBuf::from("sh"), Vec::new());
        let StreamingBorg {
            mut child,
            mut stdout,
            mut stderr,
        } = borg
            .spawn(&["-c", "printf dump; echo warn >&2; exit 1"], &[])
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        stdout.read_to_end(&mut out).await.unwrap();
        stderr.read_to_end(&mut err).await.unwrap();
        assert_eq!(out, b"dump");
        assert_eq!(err, b"warn\n");
        assert_eq!(child.wait().await.unwrap().code(), Some(1));

        let missing = Borg::with_extra_env(PathBuf::from("/nonexistent/borg"), Vec::new());
        assert!(missing.spawn(&["extract"], &[]).is_err());
    }

    /// A backup that reads volume shadow copies names its sources relative to
    /// the folder they are linked into.
    #[cfg(unix)]
    #[tokio::test]
    async fn borg_runs_in_the_folder_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let folder = tokio::fs::canonicalize(dir.path()).await.unwrap();
        let borg = Borg::with_extra_env(PathBuf::from("sh"), Vec::new());
        for (dir, there) in [(Some(folder.clone()), true), (None, false)] {
            let output = borg.in_dir(dir).run(&["-c", "pwd -P"], &[]).await.unwrap();
            let ran_in = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
            assert_eq!(ran_in == folder, there, "{}", ran_in.display());
        }
    }

    /// The lines left over when borg exits reach the log in order, and none
    /// is kept back for a run without a log.
    #[test]
    fn the_lines_left_when_borg_exits_are_forwarded() {
        let (lines_tx, mut lines) = mpsc::channel(4);
        for line in ["one", "two"] {
            lines_tx.try_send(line.to_owned()).unwrap();
        }
        let (log_tx, mut log) = mpsc::channel(4);

        forward_unread(&mut lines, Some(&log_tx));

        assert_eq!(log.try_recv().unwrap(), "one");
        assert_eq!(log.try_recv().unwrap(), "two");
        assert!(log.try_recv().is_err());

        lines_tx.try_send("three".to_owned()).unwrap();
        forward_unread(&mut lines, None);
        assert_eq!(lines.try_recv().unwrap(), "three");
    }

    #[tokio::test]
    async fn run_watched_streams_stderr_lines_and_returns_full_output() {
        let (log_tx, mut log_rx) = mpsc::channel(16);
        let borg = Borg::with_extra_env(PathBuf::from("sh"), Vec::new());

        let output = borg
            .run_watched(
                &["-c", "echo out; echo err-line-1 >&2; echo err-line-2 >&2"],
                &[],
                Some(log_tx),
                Duration::from_mins(1),
            )
            .await
            .unwrap();

        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "out");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "err-line-1\nerr-line-2"
        );

        let mut lines = Vec::new();
        while let Ok(line) = log_rx.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines, vec!["err-line-1", "err-line-2"]);
    }

    /// A child whose stderr was already taken has nothing to stream: the wait
    /// still finishes, with an empty stderr and no lines sent.
    #[tokio::test]
    async fn a_child_without_stderr_streams_no_lines() {
        let (log_tx, mut log_rx) = mpsc::channel(16);
        let borg = Borg::with_extra_env(PathBuf::from("sh"), Vec::new());
        let mut guard = borg
            .spawn_child(&["-c", "echo out; echo err >&2"], &[])
            .unwrap();
        let stderr = guard.take_stderr();

        let output = wait_with_stderr_stream(&mut guard, log_tx).await.unwrap();

        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "out");
        assert_eq!(output.stderr, Vec::<u8>::new());
        assert!(log_rx.try_recv().is_err());
        drop(stderr);
    }
}
