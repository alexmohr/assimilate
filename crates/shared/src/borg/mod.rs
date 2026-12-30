// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Borg process handling shared between the agent's and server's `Borg`
//! wrappers: graceful SIGTERM/SIGKILL child termination, the common
//! spawn/wait/log pattern, environment/pattern-file building ([`env`]), and
//! typed `--log-json` parsing ([`log_json`]). The two wrappers keep only
//! their divergent termination strategy crate-local.

/// Builds the environment and exclude/include pattern files borg needs to
/// run a command against a repository.
pub mod env;
/// A repository's operation-queue permit, kept until borg has exited.
mod hold;
/// Recognizing an archive whose corrupt item metadata stops a prune or delete.
pub mod item_metadata;
/// Whether a killed borg provably holds its repository's lock.
mod lock;
/// Typed parsing for borg's `--log-json` stderr format.
pub mod log_json;
/// Draining a child's output without keeping all of it.
pub mod output;
/// The borg version of a repository, and the borg 2 executable.
pub mod repo_version;
/// Letting borg accept a repository the server rolled back.
pub mod rollback;
/// Whether a host can run borg, as its agent reports it.
pub mod status;
/// Which borg is installed, and the command line it takes.
pub mod version;

/// How long `borg create` may go without progress before the agent stops
/// it, unless the server's settings say otherwise.
pub const DEFAULT_STALL_TIMEOUT_SECS: u64 = 60 * 60;
/// The shortest stall limit: above borg's `--lock-wait 600`, during which a
/// run waiting for the repository lock shows no progress, with room for the
/// cache sync that follows.
pub const MIN_STALL_TIMEOUT_SECS: u64 = 15 * 60;
/// The longest stall limit, a week.
pub const MAX_STALL_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;

/// How long a database dump may go without sending data before the agent stops
/// the backup, unless the server's settings say otherwise. Longer than
/// [`DEFAULT_STALL_TIMEOUT_SECS`], since some engines write the whole dump to
/// disk before they send its first byte, and past the four hours after which
/// a kubelet cuts an idle stream with an error of its own.
pub const DEFAULT_DUMP_STALL_TIMEOUT_SECS: u64 = 6 * 60 * 60;

/// The stall limit for `secs`, as the server sent it: the default when it
/// sent none, held between [`MIN_STALL_TIMEOUT_SECS`] and
/// [`MAX_STALL_TIMEOUT_SECS`] otherwise.
#[must_use]
pub fn stall_timeout(secs: Option<u64>) -> std::time::Duration {
    std::time::Duration::from_secs(
        secs.unwrap_or(DEFAULT_STALL_TIMEOUT_SECS)
            .clamp(MIN_STALL_TIMEOUT_SECS, MAX_STALL_TIMEOUT_SECS),
    )
}

/// The dump stall limit for `secs`, as the server sent it: the default when it
/// sent none, held to the same range as [`stall_timeout`].
#[must_use]
pub fn dump_stall_timeout(secs: Option<u64>) -> std::time::Duration {
    stall_timeout(Some(secs.unwrap_or(DEFAULT_DUMP_STALL_TIMEOUT_SECS)))
}

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

pub use hold::{HoldReleased, RepoHold};
pub use output::Keep;
pub use repo_version::{Borg1Feature, Borg2, BorgArgs, WrittenArgs, executable};
pub use status::{BorgStatus, UntestedBorg};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
};
pub use version::{CommandLine, InstalledBorg};

use crate::{task_registry::TaskRegistry, types::BORG_REPO_ENV_KEY};

/// Logs how a borg invocation ended and its elapsed time: at `info` if it finished, with its
/// warning status or without, at `warn` if it failed or was killed, or the spawn error itself
/// if the process never started.
pub fn log_run_result(
    subcommand: &str,
    elapsed_ms: u128,
    result: &std::io::Result<std::process::Output>,
) {
    match result {
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            match out.status.code() {
                Some(exit_code @ (0 | 1)) => {
                    tracing::info!(subcommand, exit_code, elapsed_ms, "borg: done");
                }
                Some(exit_code) => {
                    tracing::warn!(subcommand, exit_code, elapsed_ms, %stderr, "borg: non-zero exit");
                }
                None => {
                    let status = out.status;
                    tracing::warn!(subcommand, %status, elapsed_ms, %stderr, "borg: killed");
                }
            }
        }
        Err(e) => tracing::error!(subcommand, error = %e, "borg: failed to spawn"),
    }
}

const DEFAULT_KILL_ESCALATION_SECS: u64 = 30;

/// Delay before escalating a SIGTERM'd borg child to SIGKILL. Overridable via
/// `BORG_KILL_ESCALATION_SECS` so CI/test runs that need the escalation path to complete
/// quickly don't have to wait out the full 30s default; shutdown can join the reaper task
/// via `TaskRegistry` (see `GracefulChild::drop`) instead of racing it against teardown.
#[must_use]
pub fn kill_escalation_delay() -> Duration {
    let secs = std::env::var("BORG_KILL_ESCALATION_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_KILL_ESCALATION_SECS);
    Duration::from_secs(secs)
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
    let mut args: Vec<String> = flags
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect();
    if !positional.is_empty() {
        args.push("--".to_owned());
        args.extend(
            positional
                .iter()
                .map(|a| a.as_ref().to_string_lossy().into_owned()),
        );
    }
    args
}

/// What a borg child gets of the environment of the process that starts it,
/// besides the variables it is given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParentEnv {
    /// All of it. The agent runs borg as the machine's own user, with the
    /// settings that user's environment holds.
    #[default]
    Inherited,
    /// None of it: the given variables are borg's whole environment. The
    /// server starts borg this way, so its secrets never reach borg.
    Cleared,
}

impl ParentEnv {
    /// Gives `cmd` the variables in `env`, after clearing everything else it
    /// would pass on when the environment is [`Self::Cleared`].
    fn apply(self, cmd: &mut std::process::Command, env: &[(String, String)]) {
        match self {
            Self::Inherited => {}
            Self::Cleared => {
                cmd.env_clear();
            }
        }
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
}

/// Wraps a borg child process and sends SIGTERM (not SIGKILL) on drop, giving borg time
/// to release its repository lock. Escalates to SIGKILL after [`kill_escalation_delay`]
/// if borg does not exit, then runs `borg break-lock` if the lock left behind is provably
/// the killed borg's own (see [`lock`]); any other lock is left in place and reported.
/// A [`RepoHold`] current when the child was wrapped is kept until the child has exited.
/// The escalation/break-lock step normally runs as a `tokio::spawn`
/// task registered with `TaskRegistry` (rather than a detached `std::thread`) so shutdown
/// can join it instead of racing it: a detached thread sleeping through the escalation
/// delay gets killed along with the rest of the process on exit, meaning the cleanup it
/// promised would never run at all. If drop runs with no live tokio runtime on the current
/// thread - e.g. this `GracefulChild` is itself being force-dropped as part of
/// `Runtime::drop`'s own shutdown of a still-running task - `tokio::spawn` is skipped in
/// favor of a detached `std::thread` with blocking equivalents instead, since nothing at
/// that point could join a `TaskRegistry` handle anyway.
///
/// On Windows, which has no SIGTERM, the graceful step is Ctrl+C on borg's own console
/// instead (see [`crate::console`]), twice when the first doesn't stop it within a few
/// seconds, so borg has to be spawned with [`crate::console::isolate`].
///
/// `child` is `Option` so a caller that takes ownership of the underlying pipes (via
/// [`Self::take_stdout`] etc.) or has already awaited [`Self::wait`] can still safely
/// hold the guard for its SIGTERM-on-drop behaviour without a second `wait()` panicking.
pub struct GracefulChild {
    child: Option<Child>,
    binary: PathBuf,
    /// `BORG_REPO` value, used to run break-lock after a forced SIGKILL.
    repo: Option<String>,
    /// The environment break-lock runs with: the child's own.
    env: BreakLockEnv,
    task_registry: TaskRegistry,
    /// The queue permit of the operation that started the child, kept until it exits.
    hold: Option<RepoHold>,
}

impl GracefulChild {
    /// Wraps an already-spawned `child`, ready to send it SIGTERM (then SIGKILL +
    /// break-lock, if needed) on drop.
    #[must_use]
    pub fn new(
        child: Child,
        binary: PathBuf,
        repo: Option<String>,
        env: Vec<(String, String)>,
        task_registry: TaskRegistry,
    ) -> Self {
        Self {
            child: Some(child),
            binary,
            repo,
            env: BreakLockEnv {
                vars: env,
                parent: ParentEnv::Inherited,
            },
            task_registry,
            hold: RepoHold::current(),
        }
    }

    /// Runs break-lock with `parent_env`, the environment the guarded child
    /// was started with, instead of [`ParentEnv::Inherited`].
    #[must_use]
    pub fn with_parent_env(mut self, parent_env: ParentEnv) -> Self {
        self.env.parent = parent_env;
        self
    }

    /// The child's process id, while it has not been waited for.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.as_ref()?.id()
    }

    /// Take the child's stdout for streaming reads.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.as_mut()?.stdout.take()
    }

    /// Take the child's stderr for streaming reads.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.as_mut()?.stderr.take()
    }

    /// Take the child's stdin for writing.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.as_mut()?.stdin.take()
    }

    /// Wait for the child to exit.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait().await,
            None => Err(std::io::Error::other("child already waited")),
        }
    }

    /// Kill the child (SIGKILL on Unix).
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn kill(&mut self) -> std::io::Result<()> {
        match self.child.as_mut() {
            Some(child) => child.kill().await,
            None => Err(std::io::Error::other("child already exited")),
        }
    }

    /// Wait for the child to exit, collecting stdout and stderr.
    ///
    /// Drains stdout/stderr concurrently with waiting so the pipe buffer never fills up
    /// and deadlocks the child.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn wait_with_output(&mut self) -> std::io::Result<std::process::Output> {
        let stdout = self.child.as_mut().and_then(|c| c.stdout.take());
        let stderr = self.child.as_mut().and_then(|c| c.stderr.take());

        let (status, out, err) = tokio::join!(self.wait(), read_whole(stdout), read_whole(stderr));

        Ok(std::process::Output {
            status: status?,
            stdout: out?,
            stderr: err?,
        })
    }

    /// Like [`Self::wait_with_output`], but hands each stderr line to
    /// `on_line` as it arrives and keeps a bounded part of those it wants
    /// kept (see [`output::drain_lines`]). Stdout is returned whole: callers
    /// parse it, and it holds only what the command was asked for.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn wait_watching_stderr(
        &mut self,
        on_line: impl FnMut(&str) -> Keep,
    ) -> std::io::Result<std::process::Output> {
        let stdout = self.take_stdout();
        let stderr = self.take_stderr();
        // `on_line` goes when stderr closes, not when the child exits.
        let read_err = async move {
            match stderr {
                Some(stderr) => output::drain_lines(stderr, on_line).await,
                None => Ok(Vec::new()),
            }
        };

        let (status, out, err) = tokio::join!(self.wait(), read_whole(stdout), read_err);

        Ok(std::process::Output {
            status: status?,
            stdout: out?,
            stderr: err?,
        })
    }
}

/// Everything `pipe` holds; nothing for a pipe that was already taken.
async fn read_whole(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut buf).await?;
    }
    Ok(buf)
}

impl Drop for GracefulChild {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // id() returns None once the process has been successfully waited on, meaning it has
        // already exited and released any locks.
        if child.id().is_none() {
            return;
        }

        // Non-blocking check: if the child has already exited there is nothing to kill and
        // no lock to break.
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "borg: try_wait failed; proceeding with termination");
            }
        }

        // SIGTERM now, while the caller still waits on this drop. The child is not reaped
        // until the reaper below sees it exit, so its process id cannot name another
        // process in the meantime.
        #[cfg(unix)]
        if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGTERM,
            );
        }

        // Windows has no SIGTERM: borg there stops cleanly on a second Ctrl+C (SIGINT,
        // see `SECOND_INTERRUPT_DELAY`), which reaches it on its own console (see
        // `crate::console`). Spawn sites start borg with `console::isolate` for that.
        // Either way the reaper owns the child from here on and escalates to a forced kill
        // after `kill_escalation_delay()`; the hold goes with it, so the repository's queue
        // stays closed until borg is gone.
        let stop = stop_or_kill(
            child,
            kill_escalation_delay(),
            self.binary.clone(),
            self.repo.clone(),
            self.env.clone(),
            self.hold.take(),
        );

        // GracefulChild::drop can itself run with no live tokio runtime on the current
        // thread - e.g. dropped as part of Runtime::drop's own forced cancellation of a
        // still-running task during process shutdown. Guard the spawn with try_current()
        // and run the same stop on a runtime of its own, on a thread of its own, in that
        // case rather than risking a panic from tokio::spawn.
        match tokio::runtime::Handle::try_current() {
            Ok(rt_handle) => {
                let handle = rt_handle.spawn(stop);
                self.task_registry.register(handle);
            }
            Err(_) => {
                std::thread::spawn(move || {
                    match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime.block_on(stop),
                        Err(e) => {
                            tracing::warn!(error = %e, "borg: no runtime to stop borg on");
                        }
                    }
                });
            }
        }
    }
}

/// How often a reaper looks whether the borg it stops has exited.
#[cfg(unix)]
const EXIT_POLL: Duration = Duration::from_millis(100);

/// Waits up to `limit` (forever if `None`) for `child` to exit, reaping it, and returns
/// whether it did. It polls `try_wait` instead of awaiting `Child::wait`: the reaper can
/// run on a runtime other than the one that spawned `child` (see `GracefulChild::drop`),
/// where nothing would wake `wait` once the spawning runtime's SIGCHLD listener is gone.
#[cfg(unix)]
async fn exits_within(child: &mut Child, limit: Option<Duration>) -> bool {
    let deadline = limit.and_then(|limit| tokio::time::Instant::now().checked_add(limit));
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(e) => {
                // Not this process's child any more: nothing is left to signal.
                tracing::warn!(error = %e, "borg: could not wait for the stopped borg");
                return true;
            }
        }
        let pause = deadline.map_or(EXIT_POLL, |deadline| {
            deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(EXIT_POLL)
        });
        if pause.is_zero() {
            return false;
        }
        tokio::time::sleep(pause).await;
    }
}

/// Waits `escalation_delay` for `child`, already sent SIGTERM, to exit. If it hasn't,
/// SIGKILLs it, breaks the repository lock if it provably held it, and waits for it to
/// exit. `hold` is released only then.
#[cfg(unix)]
async fn stop_or_kill(
    mut child: Child,
    escalation_delay: Duration,
    binary: PathBuf,
    repo: Option<String>,
    env: BreakLockEnv,
    hold: Option<RepoHold>,
) {
    if !exits_within(&mut child, Some(escalation_delay)).await
        // Not reaped yet, so the process id still names this child.
        && let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok())
    {
        let pid = nix::unistd::Pid::from_raw(pid);
        escalate_to_sigkill(Duration::ZERO, pid, binary, repo, env).await;
    }
    // Returns at once for a child that already stopped.
    exits_within(&mut child, None).await;
    drop(hold);
}

/// Interrupts borg (see [`SECOND_INTERRUPT_DELAY`]) and returns whether it
/// stopped within `escalation_delay`.
#[cfg(windows)]
async fn stop_after_interrupts(
    child: &mut Child,
    pid: Option<u32>,
    escalation_delay: Duration,
) -> bool {
    let Some(pid) = pid else {
        return false;
    };
    let (first, rest) = interrupt_waits(escalation_delay);
    let send = || tokio::task::spawn_blocking(move || interrupt(pid));
    if !send().await.unwrap_or(false) {
        return false;
    }
    if tokio::time::timeout(first, child.wait()).await.is_ok() {
        return true;
    }
    // Borg may have stopped since: then there is nothing left to reach, and
    // only whether it exits counts.
    let _ = send().await;
    tokio::time::timeout(rest, child.wait()).await.is_ok()
}

/// Stops `child` with Ctrl+C, or, if it hasn't stopped within
/// `escalation_delay`, kills it and breaks `repo`'s lock if it provably held
/// it. `hold` is released once `child` has exited.
#[cfg(windows)]
async fn stop_or_kill(
    mut child: Child,
    escalation_delay: Duration,
    binary: PathBuf,
    repo: Option<String>,
    env: BreakLockEnv,
    hold: Option<RepoHold>,
) {
    let pid = child.id();
    if !stop_after_interrupts(&mut child, pid, escalation_delay).await {
        let _ = child.kill().await;
        // `child` still holds the process handle, so `pid` names no other process.
        if let Some(pid) = pid {
            break_lock_if_the_killed_borgs(&binary, repo, &env, pid, "termination").await;
        }
    }
    drop(hold);
}

/// How long borg gets after its first Ctrl+C before the second.
///
/// Borg takes a first SIGINT, which Ctrl+C is, as "stop after the file in
/// progress" (writing a checkpoint), and a second as "stop now": the
/// `KeyboardInterrupt` that SIGTERM's handler raises on Unix, so it still
/// releases its lock on the way out. Without the second, a cancel waits for
/// borg to finish a large file, a disk image say, or for the forced kill.
/// The pause lets borg handle the first, which it only does between two
/// chunks, before the second arrives.
#[cfg(windows)]
const SECOND_INTERRUPT_DELAY: Duration = Duration::from_secs(5);

/// Splits `escalation_delay` into the wait after the first Ctrl+C and the
/// wait after the second.
#[cfg(windows)]
fn interrupt_waits(escalation_delay: Duration) -> (Duration, Duration) {
    let first = SECOND_INTERRUPT_DELAY.min(escalation_delay);
    (first, escalation_delay.saturating_sub(first))
}

/// Sends Ctrl+C to the borg child `pid`, logging why if it can't.
#[cfg(windows)]
fn interrupt(pid: u32) -> bool {
    crate::console::request_interrupt(pid)
        .inspect_err(|e| tracing::warn!(error = %e, pid, "borg: could not send Ctrl+C"))
        .is_ok()
}

/// The environment `borg break-lock` runs with after a forced termination:
/// the one the terminated child had.
#[derive(Clone, Default)]
struct BreakLockEnv {
    vars: Vec<(String, String)>,
    parent: ParentEnv,
}

impl BreakLockEnv {
    /// `borg break-lock` for `repo`.
    fn command(&self, binary: &Path, repo: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(binary);
        cmd.arg("break-lock").arg(repo).stdin(Stdio::null());
        self.parent.apply(&mut cmd, &self.vars);
        cmd
    }
}

/// Runs `borg break-lock` for `repo` (a no-op if `repo` is `None` - not every caller knows
/// the repository URL) after a forced termination, logging on failure. `reason` names what
/// triggered the termination (`"SIGKILL"` on Unix, `"termination"` on Windows, after
/// Ctrl+C went unanswered) for the log
/// line.
async fn run_break_lock(binary: &Path, repo: Option<String>, env: &BreakLockEnv, reason: &str) {
    if let Some(repo) = repo
        && let Err(e) = tokio::process::Command::from(env.command(binary, &repo))
            .output()
            .await
    {
        tracing::warn!(error = %e, reason, "borg: break-lock failed");
    }
}

/// Runs `borg break-lock` on `repo` after borg process `pid` was forcibly
/// terminated, but only if the lock is provably that process's own (see
/// [`lock::LockOwner`]): a borg that was still waiting for the lock, held by
/// another host or another process, leaves that lock alone. A lock left in
/// place is logged with why.
async fn break_lock_if_the_killed_borgs(
    binary: &Path,
    repo: Option<String>,
    env: &BreakLockEnv,
    pid: u32,
    reason: &str,
) {
    let Some(repo) = repo else {
        return;
    };
    match lock::LockOwner::of(&repo, pid, env).await {
        lock::LockOwner::Free => {}
        lock::LockOwner::Killed => run_break_lock(binary, Some(repo), env, reason).await,
        lock::LockOwner::Unproven(why) => tracing::warn!(
            repo,
            reason,
            %why,
            "borg: left the repository lock in place after stopping borg by force; if it \
             turns out stale, break it once nothing uses the repository"
        ),
    }
}

/// Waits `delay` after a SIGTERM, then SIGKILLs `pid` if it is still there and breaks the
/// lock the kill leaves on `repo` if it is provably the killed process's own. `pid` must be
/// a child of this process that has not been reaped, so it cannot name another process.
#[cfg(unix)]
async fn escalate_to_sigkill(
    delay: Duration,
    pid: nix::unistd::Pid,
    binary: PathBuf,
    repo: Option<String>,
    env: BreakLockEnv,
) {
    tokio::time::sleep(delay).await;

    // Signal 0 only checks that the process exists.
    if nix::sys::signal::kill(pid, None).is_err() {
        return;
    }

    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);

    if let Ok(raw) = u32::try_from(pid.as_raw()) {
        break_lock_if_the_killed_borgs(&binary, repo, &env, raw, "SIGKILL").await;
    }
}

/// True if `dir` looks like borg's own local, on-disk *cache* lock directory rather than a
/// repository's lock directory. Borg's cache lock lives at
/// `<cache-base>/borg/<repository-id-hex>` (`<cache-base>` is `$BORG_CACHE_DIR` if set, else the
/// platform cache dir, e.g. `~/.cache` on Linux) - a directory named after the repository's
/// internal ID, itself directly inside a directory named `borg`. A repository's own lock, by
/// contrast, lives inside the repository itself and won't match this shape.
fn looks_like_borg_cache_lock_dir(dir: &Path) -> bool {
    // Borg's repository IDs (and thus its cache-lock directory names) are always a 256-bit
    // hash rendered as 64 hex characters - require the exact length rather than a loose lower
    // bound, so a repository whose own storage path happens to look hex-ish isn't misidentified
    // as borg's cache dir.
    const BORG_REPO_ID_HEX_LEN: usize = 64;
    let is_hex_repo_id = dir.file_name().and_then(OsStr::to_str).is_some_and(|s| {
        s.len() == BORG_REPO_ID_HEX_LEN && s.chars().all(|c| c.is_ascii_hexdigit())
    });
    let parent_is_borg_cache_dir = dir
        .parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("borg"));
    is_hex_repo_id && parent_is_borg_cache_dir
}

/// If `stderr` is a borg `"Failed to create/acquire the lock <path> (timeout)."` error naming
/// borg's local cache lock (see [`looks_like_borg_cache_lock_dir`]) rather than the repository's
/// own lock, returns that lock's directory.
///
/// This exists because `borg break-lock` only ever clears the *repository's* lock - never
/// borg's own local on-disk cache lock. A borg process killed (crash, OOM, forced container
/// restart) while holding the cache lock leaves it stuck until someone removes
/// `lock.exclusive`/`lock.roster` from this directory by hand; borg's own error message is the
/// most reliable source for that directory's exact path, since the cache base dir is
/// configurable (`BORG_CACHE_DIR`) and its default varies by platform.
///
/// The exact wording parsed here - `Failed to create/acquire the lock <path> (timeout).`, no
/// quoting around the path - is cross-checked against real-world `borg` output reported across
/// several independent, multi-year-apart user reports (e.g. borgbackup/borg#3191, #4913), not
/// just this crate's own hand-authored test fixtures.
#[must_use]
pub fn cache_lock_dir_from_timeout_error(stderr: &str) -> Option<PathBuf> {
    const MARKER: &str = "Failed to create/acquire the lock ";
    let (_, after_marker) = stderr.split_once(MARKER)?;
    let (lock_file, _) = after_marker.split_once(" (timeout)")?;
    let lock_file = lock_file.trim();
    if lock_file.is_empty() {
        return None;
    }
    let dir = Path::new(lock_file).parent()?;
    looks_like_borg_cache_lock_dir(dir).then(|| dir.to_path_buf())
}

/// Removes borg's local cache-lock files (`lock.exclusive`, `lock.roster`) from `dir`.
/// Idempotent: a file that is already missing is not an error.
///
/// `lock.exclusive` is a *directory* - borg's `ExclusiveLock.acquire()` creates it via
/// `os.mkdir()`, with a per-holder marker file inside it - not a plain file, so it needs
/// `remove_dir_all` rather than `remove_file`. `lock.roster` is the separate JSON file
/// (a sibling, not nested inside `lock.exclusive`) tracking all shared/exclusive lock holders.
///
/// This is deliberately as unsafe as `borg break-lock` itself, which does not verify staleness
/// either - it is documented as a manual-recovery tool for a repository the caller is already
/// sure is not in concurrent use. Callers must only pass a `dir` that
/// [`cache_lock_dir_from_timeout_error`] already confirmed is borg's own local cache lock
/// directory, never an arbitrary path.
///
/// # Errors
///
/// Returns the first I/O error hit removing an existing lock file/directory.
pub async fn clear_stale_cache_lock(dir: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_dir_all(dir.join("lock.exclusive")).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match tokio::fs::remove_file(dir.join("lock.roster")).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

/// The borg subcommand `args` start with, for the log.
pub fn subcommand_of<A: AsRef<OsStr>>(args: &[A]) -> String {
    args.first().map_or_else(
        || "<none>".to_owned(),
        |a| a.as_ref().to_string_lossy().into_owned(),
    )
}

/// The command that runs `binary` with `args`/`env` (optionally in `dir`), its output
/// piped, ready to be guarded by a [`GracefulChild`] once spawned.
///
/// It reads nothing: borg asks on stdin whether to go on, for a repository that moved, say,
/// and nobody would answer on a terminal or socket the parent happens to have there.
pub fn command<A: AsRef<OsStr>>(
    binary: &Path,
    args: &[A],
    env: &[(String, String)],
    dir: Option<&Path>,
) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    // kill_on_drop would send SIGKILL, which does not give borg a chance to release
    // its repository lock. GracefulChild handles termination with SIGTERM instead.
    cmd.kill_on_drop(false);
    // On Windows GracefulChild's Ctrl+C reaches everything on borg's console:
    // without a console of its own, that is this process's too.
    crate::console::isolate(&mut cmd);
    cmd
}

/// Spawns `cmd`, made by [`command`] from `binary` and `env`, guarded so that dropping
/// it stops borg gracefully. With [`ParentEnv::Cleared`], `env` is all borg and a
/// break-lock after a forced kill get: variables set on `cmd` some other way are dropped.
///
/// # Errors
///
/// Returns an error if borg cannot be started.
pub fn spawn_guarded(
    mut cmd: Command,
    binary: &Path,
    env: &[(String, String)],
    parent_env: ParentEnv,
    task_registry: &TaskRegistry,
) -> std::io::Result<GracefulChild> {
    parent_env.apply(cmd.as_std_mut(), env);
    let child = cmd.spawn().map_err(|error| spawn_error(binary, error))?;
    let repo = env
        .iter()
        .find(|(k, _)| k == BORG_REPO_ENV_KEY)
        .map(|(_, v)| v.clone());
    Ok(GracefulChild::new(
        child,
        binary.to_path_buf(),
        repo,
        env.to_vec(),
        task_registry.clone(),
    )
    .with_parent_env(parent_env))
}

/// `error` from starting `binary`, with a missing executable said in words: the
/// bare "No such file or directory" does not tell an operator that borg is not
/// installed on the machine.
fn spawn_error(binary: &Path, error: std::io::Error) -> std::io::Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        std::io::Error::new(
            error.kind(),
            format!(
                "the borg executable `{}` was not found; install borg on this machine, or set \
                 BORG_BINARY to its path",
                binary.display()
            ),
        )
    } else {
        error
    }
}

/// Runs `cmd`, made by [`command`] from `binary`, `args` and `env`, waits for it to
/// finish via a [`GracefulChild`] (SIGTERM then SIGKILL+break-lock if it doesn't exit
/// within [`kill_escalation_delay`]), and logs the outcome. A caller that needs more
/// than [`command`] sets up, such as a `pre_exec` hook, adds it to `cmd` first.
/// `parent_env` is as for [`spawn_guarded`].
///
/// # Errors
///
/// Returns an error if the underlying process or I/O operation fails.
pub async fn run_prepared<A: AsRef<OsStr>>(
    cmd: Command,
    binary: &Path,
    args: &[A],
    env: &[(String, String)],
    parent_env: ParentEnv,
    task_registry: &TaskRegistry,
) -> std::io::Result<std::process::Output> {
    logged(
        args,
        Box::pin(async {
            spawn_guarded(cmd, binary, env, parent_env, task_registry)?
                .wait_with_output()
                .await
        }),
    )
    .await
}

/// Like [`run_prepared`], but watches stderr and keeps a bounded part of it,
/// as [`GracefulChild::wait_watching_stderr`] does with `on_line`.
///
/// # Errors
///
/// Returns an error if the underlying process or I/O operation fails.
pub async fn run_watching_stderr<A: AsRef<OsStr>>(
    cmd: Command,
    binary: &Path,
    args: &[A],
    env: &[(String, String)],
    parent_env: ParentEnv,
    task_registry: &TaskRegistry,
    on_line: impl FnMut(&str) -> Keep,
) -> std::io::Result<std::process::Output> {
    logged(
        args,
        Box::pin(async {
            spawn_guarded(cmd, binary, env, parent_env, task_registry)?
                .wait_watching_stderr(on_line)
                .await
        }),
    )
    .await
}

/// Awaits `run`, the borg run with `args`, logging its start and its outcome.
/// Callers box `run`: held inline it would count twice in the size of every
/// future that awaits a borg run.
async fn logged<A: AsRef<OsStr>>(
    args: &[A],
    run: impl Future<Output = std::io::Result<std::process::Output>>,
) -> std::io::Result<std::process::Output> {
    let subcommand = subcommand_of(args);
    tracing::info!(subcommand, "borg: starting");
    let start = Instant::now();
    let result = run.await;
    log_run_result(&subcommand, start.elapsed().as_millis(), &result);
    result
}

/// Spawns `binary` with `args`/`env` (optionally in `dir`), waits for it to finish via a
/// [`GracefulChild`] (SIGTERM then SIGKILL+break-lock if it doesn't exit within
/// [`kill_escalation_delay`]), and logs the outcome. This is the spawn/wait/log pattern
/// common to every simple (non-streaming) `Borg::run`-style method. Borg gets this
/// process's whole environment besides `env` ([`ParentEnv::Inherited`]).
///
/// # Errors
///
/// Returns an error if the underlying process or I/O operation fails.
pub async fn run_command<A: AsRef<OsStr>>(
    binary: &Path,
    args: &[A],
    env: &[(String, String)],
    dir: Option<&Path>,
    task_registry: &TaskRegistry,
) -> std::io::Result<std::process::Output> {
    let cmd = command(binary, args, env, dir);
    run_prepared(cmd, binary, args, env, ParentEnv::Inherited, task_registry).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_may_stall_longer_than_borg_unless_the_server_says_otherwise() {
        assert_eq!(dump_stall_timeout(None), Duration::from_hours(6));
        assert_eq!(dump_stall_timeout(Some(1800)), Duration::from_mins(30));
        assert_eq!(dump_stall_timeout(Some(0)), Duration::from_mins(15));
        assert_eq!(
            dump_stall_timeout(Some(u64::MAX)),
            Duration::from_hours(168)
        );
    }

    #[test]
    fn the_log_names_the_subcommand_or_none() {
        assert_eq!(subcommand_of(&["create", "::a"]), "create");
        assert_eq!(subcommand_of::<&str>(&[]), "<none>");
    }

    #[cfg(windows)]
    #[test]
    fn the_second_interrupt_comes_within_the_escalation_delay() {
        assert_eq!(
            interrupt_waits(Duration::from_secs(30)),
            (SECOND_INTERRUPT_DELAY, Duration::from_secs(25))
        );
        // A delay shorter than the pause leaves nothing for after the second.
        assert_eq!(
            interrupt_waits(Duration::from_secs(2)),
            (Duration::from_secs(2), Duration::ZERO)
        );
    }

    #[test]
    fn args_with_positional_includes_separator_when_positional_nonempty() {
        let result = args_with_positional(&["create", "--dry-run"], &["/some/path", "/other"]);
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

    #[test]
    fn args_with_positional_omits_separator_when_positional_empty() {
        let result = args_with_positional(&["list", "--json"], &[] as &[&str]);
        assert_eq!(result, vec!["list".to_owned(), "--json".to_owned(),]);
    }

    #[test]
    fn args_with_positional_works_with_empty_flags() {
        let result = args_with_positional(&[] as &[&str], &["/path"]);
        assert_eq!(result, vec!["--".to_owned(), "/path".to_owned(),]);
    }

    #[test]
    fn args_with_positional_works_with_osstr_impls() {
        let flag = OsStr::new("create");
        let path = OsStr::new("/data");
        let result = args_with_positional(&[flag], &[path]);
        assert_eq!(
            result,
            vec!["create".to_owned(), "--".to_owned(), "/data".to_owned(),]
        );
    }

    // Combined into one test: both cases mutate BORG_KILL_ESCALATION_SECS, causing races
    // when parallel.
    #[test]
    fn kill_escalation_delay_reads_env_override_and_falls_back_to_default() {
        unsafe { std::env::set_var("BORG_KILL_ESCALATION_SECS", "2") };
        assert_eq!(kill_escalation_delay(), Duration::from_secs(2));

        unsafe { std::env::remove_var("BORG_KILL_ESCALATION_SECS") };
        assert_eq!(
            kill_escalation_delay(),
            Duration::from_secs(DEFAULT_KILL_ESCALATION_SECS)
        );

        unsafe { std::env::set_var("BORG_KILL_ESCALATION_SECS", "not-a-number") };
        assert_eq!(
            kill_escalation_delay(),
            Duration::from_secs(DEFAULT_KILL_ESCALATION_SECS)
        );
        unsafe { std::env::remove_var("BORG_KILL_ESCALATION_SECS") };
    }

    /// Spawns a real, still-running `sleep 5` wrapped in a fresh `GracefulChild` registered
    /// with `registry`, for tests exercising `Drop`'s SIGTERM/reaper-registration behaviour
    /// against a child that hasn't exited yet.
    fn spawn_long_running_guard(registry: TaskRegistry) -> GracefulChild {
        let child = Command::new("sleep")
            .arg("5")
            .kill_on_drop(false)
            .spawn()
            .expect("failed to spawn sleep for test");

        GracefulChild::new(child, PathBuf::from("borg"), None, Vec::new(), registry)
    }

    #[tokio::test]
    async fn graceful_child_drop_registers_its_reaper_task_synchronously() {
        let registry = TaskRegistry::default();
        let guard = spawn_long_running_guard(registry.clone());
        assert_eq!(registry.pending_count(), 0);

        drop(guard);

        assert_eq!(
            registry.pending_count(),
            1,
            "reaper task must be registered before drop() returns"
        );
        // drop(guard) already sent the child SIGTERM; nothing left to clean up here.
    }

    #[tokio::test]
    async fn graceful_child_drop_falls_back_to_a_thread_without_a_tokio_runtime() {
        let registry = TaskRegistry::default();
        let guard = spawn_long_running_guard(registry.clone());

        // Drop the guard from a plain OS thread with no tokio runtime context, forcing
        // GracefulChild::drop's Handle::try_current() fallback path (a detached
        // std::thread::spawn) instead of tokio::spawn, which would panic or - per manual
        // testing against a runtime mid-teardown - silently discard the reaper task.
        std::thread::spawn(move || drop(guard))
            .join()
            .expect("dropping GracefulChild outside a tokio runtime must not panic");

        assert_eq!(
            registry.pending_count(),
            0,
            "the detached-thread fallback isn't tracked by task_registry - nothing can join it"
        );
    }

    /// Spawns a trivial `sh -c "exit 0"` child wrapped in a fresh `GracefulChild`, for tests
    /// that only care about post-exit behaviour and don't need a real long-running process.
    fn spawn_exited_child() -> GracefulChild {
        GracefulChild::new(
            Command::new("sh")
                .arg("-c")
                .arg("exit 0")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
            PathBuf::from("sh"),
            None,
            Vec::new(),
            TaskRegistry::default(),
        )
    }

    #[tokio::test]
    async fn graceful_child_drop_does_not_panic_with_already_exited_child() {
        let mut child = spawn_exited_child();
        child.wait().await.unwrap();
        drop(child); // must not panic
    }

    /// A child that has exited but not been reaped (a zombie) needs no signal
    /// and holds no lock: `Drop` must see that through `try_wait` and leave it
    /// without registering a reaper. `waitid(WNOWAIT)` blocks until the exit
    /// without reaping it, so the test does not depend on how fast it exits.
    #[cfg(unix)]
    #[tokio::test]
    async fn graceful_child_drop_leaves_an_exited_unreaped_child_alone() {
        use nix::sys::wait::{Id, WaitPidFlag, waitid};

        let registry = TaskRegistry::default();
        let child = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .kill_on_drop(false)
            .spawn()
            .expect("failed to spawn sh for test");
        let pid = child.id().expect("a just-spawned child has a pid");
        let guard = GracefulChild::new(
            child,
            PathBuf::from("sh"),
            None,
            Vec::new(),
            registry.clone(),
        );

        let raw = i32::try_from(pid).expect("pid fits an i32");
        waitid(
            Id::Pid(nix::unistd::Pid::from_raw(raw)),
            WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT,
        )
        .expect("waitid on our own child");

        drop(guard);

        assert_eq!(
            registry.pending_count(),
            0,
            "an exited child needs no reaper"
        );
    }

    /// A process that is gone by the time the escalation delay ends is not signalled. No
    /// process can have a PID above the kernel's maximum, so this one is gone for certain.
    #[cfg(unix)]
    #[tokio::test]
    async fn escalation_leaves_a_process_that_is_already_gone() {
        let gone = nix::unistd::Pid::from_raw(i32::MAX);
        assert!(nix::sys::signal::kill(gone, None).is_err());

        escalate_to_sigkill(
            Duration::ZERO,
            gone,
            PathBuf::from("borg"),
            Some("/nonexistent/repo".to_owned()),
            BreakLockEnv::default(),
        )
        .await;
    }

    /// `PATH`, and a variable only the child was given.
    #[cfg(unix)]
    fn given_env() -> Vec<(String, String)> {
        vec![
            ("PATH".to_owned(), std::env::var("PATH").unwrap()),
            ("GIVEN".to_owned(), "given".to_owned()),
        ]
    }

    /// What `HOME`, which this process has and the child is not given, and
    /// `GIVEN` are to a `sh -c` child spawned with `parent_env`.
    #[cfg(unix)]
    async fn seen_by_a_guarded_child(parent_env: ParentEnv) -> String {
        let env = given_env();
        let args = ["-c", "echo \"${HOME:-unset} ${GIVEN:-unset}\""];
        let cmd = command(Path::new("sh"), &args, &env, None);
        let mut child = spawn_guarded(
            cmd,
            Path::new("sh"),
            &env,
            parent_env,
            &TaskRegistry::default(),
        )
        .unwrap();
        assert_eq!(child.env.parent, parent_env);
        let output = child.wait_with_output().await.unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_with_a_cleared_environment_gets_only_its_own_variables() {
        assert!(std::env::var("HOME").is_ok(), "the test runs with HOME set");
        assert_eq!(
            seen_by_a_guarded_child(ParentEnv::Cleared).await,
            "unset given"
        );
        assert_eq!(
            seen_by_a_guarded_child(ParentEnv::Inherited).await,
            format!("{} given", std::env::var("HOME").unwrap())
        );
    }

    /// Break-lock after a forced kill runs with the environment of the child
    /// it follows up on, cleared or not.
    #[cfg(unix)]
    #[tokio::test]
    async fn break_lock_runs_with_the_childs_environment() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("break-lock-env-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let borg = dir.join("borg");
        tokio::fs::write(
            &borg,
            "#!/bin/sh\necho \"$1 $2 ${HOME:-unset} ${GIVEN:-unset}\"\n",
        )
        .await
        .unwrap();
        tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let seen = |parent| {
            let env = BreakLockEnv {
                vars: given_env(),
                parent,
            };
            let mut cmd = tokio::process::Command::from(env.command(&borg, "ssh://h/./r"));
            async move { String::from_utf8(cmd.output().await.unwrap().stdout).unwrap() }
        };

        let cleared = seen(ParentEnv::Cleared).await;
        let inherited = seen(ParentEnv::Inherited).await;
        tokio::fs::remove_dir_all(&dir).await.unwrap();
        assert_eq!(cleared.trim(), "break-lock ssh://h/./r unset given");
        assert_eq!(
            inherited.trim(),
            format!(
                "break-lock ssh://h/./r {} given",
                std::env::var("HOME").unwrap()
            )
        );
    }

    /// Like every other borg, break-lock gets no answer from what this process
    /// has on its stdin.
    #[cfg(unix)]
    #[tokio::test]
    async fn break_lock_has_nothing_to_read() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let borg = dir.path().join("borg");
        tokio::fs::write(&borg, "#!/bin/sh\nexec cat\n")
            .await
            .unwrap();
        tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let command = BreakLockEnv::default().command(&borg, "ssh://h/./r");

        let output = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::from(command)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("cat waits for input")
        .unwrap();

        assert!(output.status.success());
        assert_eq!(output.stdout, b"");
    }

    /// A break-lock that cannot even start is logged, not propagated: the
    /// forced termination it follows has already happened.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_break_lock_that_cannot_start_is_only_logged() {
        let missing = std::env::temp_dir().join(format!("no-borg-{}", std::process::id()));
        let repo = || Some("ssh://h/./r".to_owned());
        let env = BreakLockEnv::default();

        run_break_lock(&missing, repo(), &env, "termination").await;

        assert!(!tokio::fs::try_exists(&missing).await.unwrap());
    }

    /// A process still running once the escalation delay ends is killed with SIGKILL.
    #[cfg(unix)]
    #[tokio::test]
    async fn escalation_sigkills_a_process_still_running() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .expect("failed to spawn sleep for test");
        let pid = i32::try_from(child.id().expect("a running child has a pid")).unwrap();

        escalate_to_sigkill(
            Duration::ZERO,
            nix::unistd::Pid::from_raw(pid),
            PathBuf::from("true"),
            None,
            BreakLockEnv::default(),
        )
        .await;

        let status = child.wait().await.unwrap();
        let signal = nix::sys::signal::Signal::try_from(status.signal().unwrap()).unwrap();
        assert_eq!(signal, nix::sys::signal::Signal::SIGKILL);
    }

    /// A fake borg in a fresh directory, with a repository directory beside
    /// it. Asked to `break-lock`, it records the repository it was given in
    /// `broken`; otherwise it ignores SIGTERM, as a borg stuck on a stalled
    /// connection does, runs `lock` and says `ready`.
    #[cfg(unix)]
    async fn stubborn_borg(lock: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let borg = dir.path().join("borg");
        let repo = dir.path().join("repo");
        tokio::fs::create_dir(&repo).await.unwrap();
        let broken = dir.path().join("broken");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = break-lock ]; then echo \"$2\" > '{}'; exit 0; fi\ntrap '' \
             TERM\n{lock}\necho ready\nexec sleep 600\n",
            broken.display()
        );
        tokio::fs::write(&borg, script).await.unwrap();
        tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        (dir, borg, repo)
    }

    /// Starts `borg` on `repo` as `me` (`BORG_HOST_ID`), waits until it says
    /// it is ready, and stops it with [`stop_or_kill`], with `hold` the only
    /// hold of a one-permit queue. Returns whether borg was already gone when
    /// the queue opened again.
    #[cfg(unix)]
    async fn stop_stubborn_borg(borg: &Path, repo: &Path) -> bool {
        use tokio::io::AsyncBufReadExt as _;

        let env = vec![
            ("PATH".to_owned(), std::env::var("PATH").unwrap()),
            (BORG_REPO_ENV_KEY.to_owned(), repo.display().to_string()),
            ("BORG_HOST_ID".to_owned(), "me".to_owned()),
        ];
        let mut child = command(borg, &["create"], &env, None)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .spawn()
            .unwrap();
        let mut line = String::new();
        tokio::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        let pid = child.id().unwrap();

        let queue = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let hold = RepoHold::new(std::sync::Arc::clone(&queue).acquire_owned().await.unwrap());
        let stop = tokio::spawn(stop_or_kill(
            child,
            Duration::from_secs(30),
            borg.to_path_buf(),
            Some(repo.display().to_string()),
            BreakLockEnv {
                vars: env,
                parent: ParentEnv::Cleared,
            },
            Some(hold),
        ));
        let _permit = queue.acquire().await.unwrap();
        let gone = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
            None,
        )
        .is_err();
        stop.await.unwrap();
        gone
    }

    /// A borg that does not stop on SIGTERM is killed once the escalation
    /// delay is over, and the lock it held, its own, is broken. The queue
    /// stays closed until it has exited.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_killed_borgs_own_lock_is_broken() {
        let (dir, borg, repo) = stubborn_borg(
            "mkdir \"$BORG_REPO/lock.exclusive\" && : > \
             \"$BORG_REPO/lock.exclusive/$BORG_HOST_ID.$$-0\"",
        )
        .await;

        let gone = stop_stubborn_borg(&borg, &repo).await;

        assert!(gone, "the queue opened before borg was gone");
        let broken = tokio::fs::read_to_string(dir.path().join("broken"))
            .await
            .expect("break-lock ran");
        assert_eq!(broken.trim(), repo.display().to_string());
    }

    /// A borg killed while it waited for a lock another host holds leaves that
    /// lock alone: breaking it would let two writers into the repository.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_lock_another_host_holds_is_not_broken_after_a_kill() {
        let (dir, borg, repo) = stubborn_borg(":").await;
        let lock = repo.join("lock.exclusive");
        tokio::fs::create_dir(&lock).await.unwrap();
        tokio::fs::write(lock.join("other@1.7-0"), b"")
            .await
            .unwrap();

        let gone = stop_stubborn_borg(&borg, &repo).await;

        assert!(gone, "the queue opened before borg was gone");
        assert!(
            !tokio::fs::try_exists(dir.path().join("broken"))
                .await
                .unwrap(),
            "break-lock ran on another host's lock"
        );
        assert!(
            tokio::fs::try_exists(lock.join("other@1.7-0"))
                .await
                .unwrap()
        );
    }

    /// A borg that stops on SIGTERM is neither killed nor followed by
    /// break-lock, and its hold goes once it has exited.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_stops_in_time_releases_its_hold() {
        let child = Command::new("sleep")
            .arg("600")
            .kill_on_drop(false)
            .spawn()
            .unwrap();
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        let queue = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let hold = RepoHold::new(std::sync::Arc::clone(&queue).acquire_owned().await.unwrap());

        stop_or_kill(
            child,
            Duration::from_mins(10),
            PathBuf::from("/nonexistent/borg"),
            Some("/nonexistent/repo".to_owned()),
            BreakLockEnv::default(),
            Some(hold),
        )
        .await;

        assert_eq!(queue.available_permits(), 1);
        assert!(nix::sys::signal::kill(pid, None).is_err());
    }

    /// A child something else already reaped counts as exited: there is
    /// nothing left to signal.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_reaped_elsewhere_counts_as_exited() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .kill_on_drop(false)
            .spawn()
            .unwrap();
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap());
        nix::sys::wait::waitpid(pid, None).unwrap();

        assert!(exits_within(&mut child, Some(Duration::ZERO)).await);
    }

    /// Break-lock is not run for a repository without a lock, nor for one on
    /// another host, nor when the repository is not known.
    #[cfg(unix)]
    #[tokio::test]
    async fn break_lock_runs_only_for_a_lock_the_killed_borg_held() {
        let (dir, borg, repo) = stubborn_borg(":").await;
        let env = BreakLockEnv::default();
        let local = Some(repo.display().to_string());

        break_lock_if_the_killed_borgs(&borg, local, &env, 42, "SIGKILL").await;
        break_lock_if_the_killed_borgs(
            &borg,
            Some("ssh://u@h:22/./r".to_owned()),
            &env,
            42,
            "SIGKILL",
        )
        .await;
        break_lock_if_the_killed_borgs(&borg, None, &env, 42, "SIGKILL").await;

        assert!(
            !tokio::fs::try_exists(dir.path().join("broken"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn graceful_child_wait_returns_error_when_child_already_taken() {
        let mut child = spawn_exited_child();
        let _taken = child.child.take();
        let result = child.wait().await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("child already waited")
        );
    }

    #[tokio::test]
    async fn graceful_child_wait_with_output_collects_stdout_and_stderr() {
        let mut child = GracefulChild::new(
            Command::new("sh")
                .arg("-c")
                .arg("echo hello; echo err >&2")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
            PathBuf::from("sh"),
            None,
            Vec::new(),
            TaskRegistry::default(),
        );
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "err");
    }

    /// A pipe the caller already took is the caller's to read.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pipe_taken_before_the_wait_reads_as_empty() {
        let args = ["-c", "echo out; echo err >&2"];
        let sh = Path::new("sh");
        let mut child = spawn_guarded(
            command(sh, &args, &[], None),
            sh,
            &[],
            ParentEnv::Inherited,
            &TaskRegistry::default(),
        )
        .unwrap();
        let _stdout = child.take_stdout().unwrap();

        let output = child.wait_with_output().await.unwrap();

        assert_eq!(output.stdout, b"");
        assert_eq!(output.stderr, b"err\n");
    }

    /// Stderr is bounded and filtered as it comes, stdout is not.
    #[cfg(unix)]
    #[tokio::test]
    async fn watching_stderr_keeps_stdout_whole_and_stderr_bounded() {
        let args = [
            "-c",
            "head -c 10000000 /dev/zero | tr '\\0' o; echo skip >&2; yes 'a line of stderr' | \
             head -n 1000000 >&2; echo end >&2",
        ];
        let sh = Path::new("sh");
        let mut seen: usize = 0;
        let output = run_watching_stderr(
            command(sh, &args, &[], None),
            sh,
            &args,
            &[],
            ParentEnv::Inherited,
            &TaskRegistry::default(),
            |line| {
                seen = seen.saturating_add(1);
                if line.len() == 4 { Keep::No } else { Keep::Yes }
            },
        )
        .await
        .unwrap();

        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 10_000_000);
        assert_eq!(seen, 1_000_002);
        assert!(output.stderr.len() < 9_000_000, "{}", output.stderr.len());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output::is_incomplete(&stderr));
        assert!(!stderr.contains("skip"));
        assert!(stderr.ends_with("end\n"));
    }

    #[tokio::test]
    async fn graceful_child_kill_terminates_running_process() {
        let mut child = GracefulChild::new(
            Command::new("sh")
                .arg("-c")
                .arg("sleep 60")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
            PathBuf::from("sh"),
            None,
            Vec::new(),
            TaskRegistry::default(),
        );
        child.kill().await.unwrap();
        let status = child.wait().await.unwrap();
        assert!(!status.success());
    }

    #[tokio::test]
    async fn graceful_child_take_stdout_stderr_stdin_return_once() {
        let mut child = GracefulChild::new(
            Command::new("sh")
                .arg("-c")
                .arg("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
            PathBuf::from("sh"),
            None,
            Vec::new(),
            TaskRegistry::default(),
        );
        assert!(child.take_stdout().is_some());
        assert!(child.take_stdout().is_none());
        assert!(child.take_stderr().is_some());
        assert!(child.take_stderr().is_none());
        assert!(child.take_stdin().is_some());
        assert!(child.take_stdin().is_none());
    }

    #[tokio::test]
    async fn run_command_returns_output_of_successful_command() {
        let output = run_command(
            Path::new("sh"),
            &["-c", "echo hi"],
            &[],
            None,
            &TaskRegistry::default(),
        )
        .await
        .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hi");
    }

    /// Whatever this process has on its stdin, a borg that asks something gets
    /// no answer at once, rather than waiting for one.
    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_gives_borg_nothing_to_read() {
        let registry = TaskRegistry::default();
        let args: &[&str] = &[];
        let reading = run_command(Path::new("cat"), args, &[], None, &registry);
        let output = tokio::time::timeout(Duration::from_secs(30), reading)
            .await
            .expect("cat waits for input")
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"");
    }

    #[tokio::test]
    async fn run_command_runs_in_the_given_directory() {
        let dir = std::env::temp_dir();
        // Prints the working directory natively: Git Bash's `pwd` on Windows
        // would print its own `/tmp` form.
        #[cfg(unix)]
        let (program, args): (&str, &[&str]) = ("pwd", &[]);
        #[cfg(windows)]
        let (program, args): (&str, &[&str]) = ("cmd", &["/C", "cd"]);
        let output = run_command(
            Path::new(program),
            args,
            &[],
            Some(dir.as_path()),
            &TaskRegistry::default(),
        )
        .await
        .unwrap();
        assert!(output.status.success());
        let printed = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            printed.trim(),
            dir.to_string_lossy()
                .trim_end_matches(std::path::MAIN_SEPARATOR)
        );
    }

    #[test]
    fn cache_lock_dir_from_timeout_error_matches_the_reported_cache_lock_path() {
        let stderr = "Failed to create/acquire the lock \
                      /app/.cache/borg/\
                      85f318afefc47f30136bd60f6b33c78ea215f18b468afafd09feee11d687c1f1/lock.\
                      exclusive (timeout).\n";
        assert_eq!(
            cache_lock_dir_from_timeout_error(stderr),
            Some(PathBuf::from(
                "/app/.cache/borg/85f318afefc47f30136bd60f6b33c78ea215f18b468afafd09feee11d687c1f1"
            ))
        );
    }

    #[test]
    fn cache_lock_dir_from_timeout_error_ignores_a_repository_lock_path() {
        let stderr =
            "Failed to create/acquire the lock /home/backups/gremlin/lock.exclusive (timeout).\n";
        assert_eq!(cache_lock_dir_from_timeout_error(stderr), None);
    }

    #[test]
    fn cache_lock_dir_from_timeout_error_ignores_unrelated_stderr() {
        assert_eq!(
            cache_lock_dir_from_timeout_error(
                "passphrase supplied in BORG_PASSPHRASE is incorrect"
            ),
            None
        );
    }

    #[test]
    fn cache_lock_dir_from_timeout_error_ignores_a_message_missing_the_timeout_suffix() {
        // Same wording borg uses for lock contention that isn't a hard timeout - no path to act on.
        assert_eq!(
            cache_lock_dir_from_timeout_error("Failed to create/acquire the lock, waiting"),
            None
        );
    }

    #[test]
    fn cache_lock_dir_from_timeout_error_ignores_a_non_64_char_hex_id() {
        // Borg's own cache-lock IDs are always exactly 64 hex chars; a shorter (or longer)
        // hex-looking name under a `borg` directory is a repository's own path that merely
        // happens to look similar, not borg's cache dir - must not be treated as one.
        let stderr = "Failed to create/acquire the lock \
                      /srv/repos/borg/85f318afefc47f30136bd60f6b33c78e/lock.exclusive (timeout).\n";
        assert_eq!(cache_lock_dir_from_timeout_error(stderr), None);
    }

    #[tokio::test]
    async fn clear_stale_cache_lock_removes_existing_lock_files() {
        let dir = tempfile::tempdir().unwrap();
        // lock.exclusive is a directory - borg's ExclusiveLock.acquire() creates it via
        // os.mkdir(), with a per-holder marker file inside it.
        let lock_exclusive = dir.path().join("lock.exclusive");
        tokio::fs::create_dir(&lock_exclusive).await.unwrap();
        tokio::fs::write(lock_exclusive.join("host-1234-1"), b"")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("lock.roster"), b"{}")
            .await
            .unwrap();

        clear_stale_cache_lock(dir.path()).await.unwrap();

        assert!(
            !tokio::fs::try_exists(dir.path().join("lock.exclusive"))
                .await
                .unwrap()
        );
        assert!(
            !tokio::fs::try_exists(dir.path().join("lock.roster"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn clear_stale_cache_lock_is_a_noop_when_files_are_already_gone() {
        let dir = tempfile::tempdir().unwrap();
        clear_stale_cache_lock(dir.path()).await.unwrap();
    }
}
