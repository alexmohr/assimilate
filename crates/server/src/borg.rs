// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

#[cfg(test)]
use std::sync::{Mutex, OnceLock};
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
};

use shared::{
    borg::{
        self, Borg2, BorgArgs, BorgStatus, CommandLine, GracefulChild, InstalledBorg, ParentEnv,
        WrittenArgs, repo_version::NoBorg2, version::PROBE_TIMEOUT,
    },
    task_registry::TaskRegistry,
};

/// What [`probe`] found, which every [`Borg`] goes by.
static INSTALLED: LazyLock<InstalledBorg> = LazyLock::new(InstalledBorg::default);

/// The server's borg 2, shared by every [`Borg`].
static BORG_2: LazyLock<Borg2> = LazyLock::new(Borg2::from_env);

fn borg_2() -> Borg2 {
    #[cfg(test)]
    if let Some(borg_2) = test_borg_2_override() {
        return borg_2;
    }
    BORG_2.clone()
}

/// Asks the server's borg, and its borg 2, for their versions, once at
/// startup, and logs what they say. A borg whose command line Assimilate does
/// not write is refused from then on; one that could not be asked is run as
/// before, and says itself what is wrong. Borg 2 is only run if it was found.
pub async fn probe() {
    let borg = Borg::new();
    let borg_2 = borg_2();
    tokio::join!(borg.probe(), probe_borg_2(&borg_2));
}

async fn probe_borg_2(borg_2: &Borg2) -> BorgStatus {
    let env = isolated_env(&HashMap::new());
    let status = borg_2.probe(&env, ParentEnv::Cleared, PROBE_TIMEOUT).await;
    match &status {
        BorgStatus::Available { version } => tracing::info!(version, "borg 2 found"),
        BorgStatus::Missing { binary } => {
            tracing::info!(
                binary,
                "borg 2 is not installed, which only its repositories need"
            );
        }
        BorgStatus::Broken { binary, reason } => {
            tracing::error!(binary, reason, "borg 2 cannot be used");
        }
    }
    status
}

/// Checks that the server can run borg 2, asking once more if it could not
/// before: it may have been installed since.
///
/// # Errors
///
/// Returns the reason if it cannot.
pub async fn check_borg_2() -> Result<(), NoBorg2> {
    let borg_2 = borg_2();
    if borg_2.supported().is_err() {
        probe_borg_2(&borg_2).await;
    }
    borg_2.supported().map(drop)
}

/// The command line of the repository `env`, borg's variables, leads to. A
/// version `env` names wrongly is refused where borg is started.
pub(crate) fn command_line(env: &HashMap<String, String>) -> CommandLine {
    CommandLine::of(&env_vec(env)).unwrap_or_default()
}

#[cfg(test)]
static TEST_BINARY_OVERRIDE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// Gate that serialises all tests touching `TEST_BINARY_OVERRIDE` or
/// `BORG_BINARY` across the whole crate.  Every test module that calls
/// [`override_binary_for_tests`] or reads `BORG_BINARY` must acquire this
/// lock for its entire body, otherwise tests from different modules race
/// on the process-global state under `cargo test`'s default parallelism.
///
/// A tokio `Mutex` (not `std::sync::Mutex`) because callers hold the guard
/// across `.await` points.
#[cfg(test)]
pub(crate) static TEST_BINARY_GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// Acquire the crate-wide gate that serialises tests touching
/// [`TEST_BINARY_OVERRIDE`] / `BORG_BINARY`.  Every test that calls
/// [`override_binary_for_tests`] or manipulates `BORG_BINARY` must hold
/// this for its whole body.
#[cfg(test)]
pub(crate) async fn acquire_test_binary_gate() -> tokio::sync::MutexGuard<'static, ()> {
    TEST_BINARY_GATE
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// Wrapper around the borg binary that provides structured logging for every invocation.
///
/// Every borg it starts gets a cleared environment: the variables its caller
/// passes plus the few of the server's own listed in [`INHERITED_ENV`], never
/// the server's secrets (`ASSIMILATE_SECRET_KEY`, `DATABASE_URL`, ...). A
/// `borg break-lock` after a forced kill runs with the same environment.
pub struct Borg {
    binary: PathBuf,
    /// The version `binary` was found to have.
    installed: InstalledBorg,
    /// Where a [`GracefulChild`]'s SIGKILL-escalation reaper task registers itself.
    /// Defaults to a private, disposable registry that nothing joins; call sites with
    /// access to [`crate::AppState`] should use [`Self::with_registry`] to register
    /// against `AppState::task_registry` instead, so `main`'s shutdown can join it.
    task_registry: TaskRegistry,
}

impl Default for Borg {
    fn default() -> Self {
        Self::new()
    }
}

impl Borg {
    /// Create a new Borg wrapper, resolving the binary path from `BORG_BINARY` env var.
    pub fn new() -> Self {
        #[cfg(test)]
        if let Some(binary) = test_binary_override() {
            return Self {
                binary,
                installed: INSTALLED.clone(),
                task_registry: TaskRegistry::default(),
            };
        }

        Self {
            binary: std::env::var("BORG_BINARY")
                .map_or_else(|_| PathBuf::from("borg"), PathBuf::from),
            installed: INSTALLED.clone(),
            task_registry: TaskRegistry::default(),
        }
    }

    /// Return the path to the borg binary being used.
    #[must_use]
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Register this instance's `GracefulChild` reaper tasks with `task_registry`
    /// instead of a private, disposable one, so shutdown can join them. See
    /// `AppState::task_registry`.
    #[must_use]
    pub fn with_registry(mut self, task_registry: TaskRegistry) -> Self {
        self.task_registry = task_registry;
        self
    }

    async fn probe(&self) -> BorgStatus {
        let env = isolated_env(&HashMap::new());
        let status = self
            .installed
            .probe(&self.binary, &env, ParentEnv::Cleared, PROBE_TIMEOUT)
            .await;
        match &status {
            BorgStatus::Available { version } => tracing::info!(version, "borg found"),
            BorgStatus::Missing { binary } => tracing::error!(binary, "borg is not installed"),
            BorgStatus::Broken { binary, reason } => {
                tracing::error!(binary, reason, "borg cannot be used");
            }
        }
        status
    }

    /// Like [`Self::run`], with the arguments `build` writes for the borg of
    /// the repository `env` leads to.
    ///
    /// # Errors
    ///
    /// As [`Self::run`].
    pub async fn run_built<A: AsRef<OsStr>>(
        &self,
        build: impl FnOnce(CommandLine) -> Vec<A>,
        env: &HashMap<String, String>,
    ) -> std::io::Result<std::process::Output> {
        self.run(&written(env, build), env).await
    }

    /// Run borg and wait for it to finish, logging subcommand, exit code, and elapsed time.
    ///
    /// Uses [`GracefulChild`] internally so the process is killed gracefully (SIGTERM first,
    /// then SIGKILL + break-lock) if the caller's future is dropped (e.g. a timeout fires).
    /// Borg gets `env` and [`INHERITED_ENV`] only.
    ///
    /// # Errors
    ///
    /// Returns an error if the borg the repository needs is not there or
    /// takes other arguments, or if the underlying process or I/O operation
    /// fails.
    pub async fn run(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &HashMap<String, String>,
    ) -> std::io::Result<std::process::Output> {
        self.run_in(args, env, None).await
    }

    /// Like [`Self::run`], in the directory `dir` if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run_in(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &HashMap<String, String>,
        dir: Option<&Path>,
    ) -> std::io::Result<std::process::Output> {
        let env = isolated_env(env);
        let borg_2 = borg_2();
        let binary = borg::executable(args, &env, (&self.binary, &self.installed), &borg_2)?;
        let args = args.args();
        let cmd = borg::command(binary, args, &env, dir);
        borg::run_prepared(
            cmd,
            binary,
            args,
            &env,
            ParentEnv::Cleared,
            &self.task_registry,
        )
        .await
    }

    /// Build a full argument list by joining `flags` with `positional` args using a `--`
    /// separator. The separator is omitted when `positional` is empty.
    ///
    /// This prevents argument injection via leading-dash paths (see #242) by ensuring
    /// the `--` end-of-options marker is structurally guaranteed rather than left to
    /// individual call sites to insert.
    pub fn args_with_positional(
        flags: &[impl AsRef<OsStr>],
        positional: &[impl AsRef<OsStr>],
    ) -> Vec<String> {
        shared::borg::args_with_positional(flags, positional)
    }

    /// Spawn borg for streaming output, logging the subcommand at launch.
    ///
    /// Returns a [`GracefulChild`] that sends SIGTERM on drop (instead of SIGKILL),
    /// escalating to SIGKILL + break-lock if it doesn't exit in time.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub fn spawn(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &HashMap<String, String>,
    ) -> std::io::Result<GracefulChild> {
        self.spawn_inner(args, env, false)
    }

    /// Like [`Self::spawn`] but also pipes stdin so the caller can write to it.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub fn spawn_with_stdin(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &HashMap<String, String>,
    ) -> std::io::Result<GracefulChild> {
        self.spawn_inner(args, env, true)
    }

    fn spawn_inner(
        &self,
        args: &(impl BorgArgs + ?Sized),
        env: &HashMap<String, String>,
        with_stdin: bool,
    ) -> std::io::Result<GracefulChild> {
        let subcommand = borg::subcommand_of(args.args());
        tracing::info!(subcommand, "borg: spawning");

        let env = isolated_env(env);
        let borg_2 = borg_2();
        let binary = borg::executable(args, &env, (&self.binary, &self.installed), &borg_2)?;
        let args = args.args();
        let mut cmd = borg::command(binary, args, &env, None);
        if with_stdin {
            cmd.stdin(Stdio::piped());
        }
        borg::spawn_guarded(cmd, binary, &env, ParentEnv::Cleared, &self.task_registry)
    }
}

/// The arguments `build` writes for the borg of the repository `env` leads to.
pub(crate) fn written<A: AsRef<OsStr>>(
    env: &HashMap<String, String>,
    build: impl FnOnce(CommandLine) -> Vec<A>,
) -> WrittenArgs<A> {
    let line = command_line(env);
    line.args(build(line))
}

/// The variables of the server's own environment every borg the server starts
/// gets: where programs and the user's home are, where borg keeps its cache,
/// config, keys and security files, the temporary directory and the locale.
/// `ssh` needs `HOME` and `PATH` too, and finds its own configuration and
/// `known_hosts` under `HOME`. None of them carries a secret; the
/// repository's passphrase, SSH command and agent socket come from the
/// caller's own environment instead. Everything else the server was started
/// with, such as proxy settings or other `BORG_*` variables, stays with the
/// server: borg reaches repositories over SSH only, and a repository setting
/// borg needs is passed by the call that needs it.
const INHERITED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TZ",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "BORG_BASE_DIR",
    "BORG_CACHE_DIR",
    "BORG_CONFIG_DIR",
    "BORG_KEYS_DIR",
    "BORG_SECURITY_DIR",
    // Windows, where the desktop app runs the server: programs there do not
    // start without the system directories, and borg and ssh find the
    // user's profile, application data and temporary directory through these.
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
];

/// The whole environment of a borg child, or another program, the server starts:
/// the inherited variables that are set, then `env`, which wins where both
/// name a variable.
pub(crate) fn isolated_env(env: &HashMap<String, String>) -> Vec<(String, String)> {
    INHERITED_ENV
        .iter()
        .filter(|name| !env.contains_key(**name))
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| ((*name).to_owned(), value))
        })
        .chain(env_vec(env))
        .collect()
}

fn env_vec(env: &HashMap<String, String>) -> Vec<(String, String)> {
    env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

#[cfg(test)]
fn test_binary_override() -> Option<PathBuf> {
    TEST_BINARY_OVERRIDE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().cloned())
}

#[cfg(test)]
pub(crate) struct TestBinaryOverrideGuard {
    previous: Option<PathBuf>,
}

#[cfg(test)]
impl Drop for TestBinaryOverrideGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = TEST_BINARY_OVERRIDE.get_or_init(|| Mutex::new(None)).lock() {
            *guard = self.previous.take();
        }
    }
}

#[cfg(test)]
pub(crate) fn override_binary_for_tests(binary: PathBuf) -> TestBinaryOverrideGuard {
    let previous = TEST_BINARY_OVERRIDE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_or(None, |mut guard| guard.replace(binary));

    TestBinaryOverrideGuard { previous }
}

#[cfg(test)]
static TEST_BORG_2: Mutex<Option<Borg2>> = Mutex::new(None);

#[cfg(test)]
fn test_borg_2_override() -> Option<Borg2> {
    TEST_BORG_2.lock().ok().and_then(|found| found.clone())
}

/// Makes `binary` the server's borg 2 for the tests from now on, after a look
/// at whether it is one. Callers hold [`TEST_BINARY_GATE`].
#[cfg(test)]
pub(crate) async fn use_borg_2_for_tests(binary: PathBuf) -> BorgStatus {
    let borg_2 = Borg2::at(binary);
    let status = probe_borg_2(&borg_2).await;
    if let Ok(mut found) = TEST_BORG_2.lock() {
        *found = Some(borg_2);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_picks_up_test_binary_override() {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("/custom/borg"));
        assert_eq!(Borg::new().binary(), Path::new("/custom/borg"));
    }

    #[tokio::test]
    async fn new_falls_back_to_borg_binary_env_var() {
        let _gate = acquire_test_binary_gate().await;
        assert!(test_binary_override().is_none());
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe { std::env::set_var("BORG_BINARY", "/env/borg") };
        assert_eq!(Borg::new().binary(), Path::new("/env/borg"));
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe { std::env::remove_var("BORG_BINARY") };
    }

    #[tokio::test]
    async fn spawn_returns_a_child_whose_stdout_and_stderr_are_streamable() {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("sh"));
        let borg = Borg::new();
        let mut child = borg
            .spawn(&["-c", "echo out; echo err >&2"], &HashMap::new())
            .unwrap();

        assert!(child.take_stdout().is_some());
        assert!(child.take_stderr().is_some());
        assert!(child.take_stdin().is_none());
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn spawn_with_stdin_pipes_stdin_for_writing() {
        use tokio::io::AsyncWriteExt;

        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("sh"));
        let borg = Borg::new();
        let mut child = borg
            .spawn_with_stdin(&["-c", "cat"], &HashMap::new())
            .unwrap();

        let mut stdin = child.take_stdin().unwrap();
        stdin.write_all(b"hello from stdin\n").await.unwrap();
        drop(stdin);

        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "hello from stdin"
        );
    }

    /// A borg of its own, so that no other test sees what it was found to be.
    async fn probed(dir: &Path, version_output: &str) -> (Borg, BorgStatus) {
        let binary = dir.join("borg");
        tokio::fs::write(&binary, format!("#!/bin/sh\necho '{version_output}'\n"))
            .await
            .unwrap();
        tokio::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .await
            .unwrap();
        let borg = Borg {
            binary,
            installed: InstalledBorg::default(),
            task_registry: TaskRegistry::default(),
        };
        let status = borg.probe().await;
        (borg, status)
    }

    #[tokio::test]
    async fn borg_2_is_never_started_with_a_borg_1_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let (borg, status) = probed(dir.path(), "borg 2.0.0b25").await;
        assert!(matches!(status, BorgStatus::Broken { .. }), "{status:?}");

        let env = HashMap::new();
        let errors = [
            borg.run(&["info"], &env).await.unwrap_err(),
            borg.run_built(|line| line.repo_list(&["--json"], None), &env)
                .await
                .unwrap_err(),
            borg.spawn(&["info"], &env).err().unwrap(),
            borg.spawn_with_stdin(&["key", "import"], &env)
                .err()
                .unwrap(),
        ];
        for error in errors {
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            assert!(error.to_string().contains("borg 2.0.0b25"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_borg_1_is_not_taken_for_borg_2() {
        let dir = tempfile::tempdir().unwrap();
        let (borg, _) = probed(dir.path(), "borg 1.4.1").await;
        let borg_2 = Borg2::at(borg.binary);
        let status = probe_borg_2(&borg_2).await;
        assert!(matches!(status, BorgStatus::Broken { .. }), "{status:?}");
        assert!(borg_2.supported().is_err());
    }

    #[tokio::test]
    async fn borg_1_is_started_after_it_was_asked_for_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let (borg, status) = probed(dir.path(), "borg 1.4.1").await;
        assert_eq!(status, BorgStatus::available("1.4.1".to_owned()));
        let output = borg.run(&["info"], &HashMap::new()).await.unwrap();
        assert!(output.status.success());
    }

    /// The probe, like every other borg, does not get the server's secrets.
    #[tokio::test]
    async fn the_probe_hides_the_servers_own_variables_from_borg() {
        let _gate = acquire_test_binary_gate().await;
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe { std::env::set_var("ASSIMILATE_PROBE_TEST_SECRET", "server-secret") };
        let (_, status) = probed(dir.path(), "borg 1.4.1'$ASSIMILATE_PROBE_TEST_SECRET'").await;
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe { std::env::remove_var("ASSIMILATE_PROBE_TEST_SECRET") };
        assert_eq!(status, BorgStatus::available("1.4.1".to_owned()));
    }

    /// The probe at startup reports a missing borg and leaves every other
    /// test's borg usable.
    #[tokio::test]
    async fn a_missing_borg_does_not_stop_the_probe_at_startup() {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("/nonexistent/borg"));
        probe().await;
        let error = Borg::new()
            .run(&["info"], &HashMap::new())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn run_uses_graceful_child_and_returns_its_output() {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("echo"));
        let borg = Borg::new();
        let output = borg.run(&["hello"], &HashMap::new()).await.unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello");
    }

    /// Points borg at `env`, which prints its environment, and starts it with
    /// `start` while the server's own environment holds a secret and a `BORG_*`
    /// variable [`INHERITED_ENV`] does not list. Asserts borg saw only the
    /// variables it was given and the inherited ones.
    async fn assert_borg_sees_only_its_own_variables<F, Fut>(start: F)
    where
        F: FnOnce(Borg, HashMap<String, String>) -> Fut,
        Fut: std::future::Future<Output = std::process::Output>,
    {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("env"));
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe {
            std::env::set_var("ASSIMILATE_ISOLATION_TEST_SECRET", "server-secret");
            std::env::set_var("BORG_ISOLATION_TEST_UNLISTED", "/server/secret");
        }
        let env = HashMap::from([
            ("BORG_REPO".to_owned(), "ssh://u@h/./r".to_owned()),
            ("BORG_PASSPHRASE".to_owned(), "repo-pw".to_owned()),
            ("BORG_CACHE_DIR".to_owned(), "/given/cache".to_owned()),
        ]);

        let output = start(Borg::new(), env.clone()).await;
        // SAFETY: serialized by TEST_BINARY_GATE above.
        unsafe {
            std::env::remove_var("ASSIMILATE_ISOLATION_TEST_SECRET");
            std::env::remove_var("BORG_ISOLATION_TEST_UNLISTED");
        }
        assert!(output.status.success());
        let mut seen: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, _)| name.to_owned())
            .collect();
        seen.sort();
        let mut expected: Vec<String> = INHERITED_ENV
            .iter()
            .filter(|name| std::env::var(name).is_ok())
            .map(|name| (*name).to_owned())
            .chain(env.keys().cloned())
            .collect();
        expected.sort();
        expected.dedup();
        assert_eq!(seen, expected);

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("BORG_PASSPHRASE=repo-pw\n"), "{stdout}");
        assert!(stdout.contains("BORG_CACHE_DIR=/given/cache\n"), "{stdout}");
        assert!(!stdout.contains("server-secret"), "{stdout}");
        assert!(!stdout.contains("/server/secret"), "{stdout}");
    }

    #[tokio::test]
    async fn run_passes_only_the_given_and_inherited_variables() {
        assert_borg_sees_only_its_own_variables(|borg, env| async move {
            borg.run(&[] as &[&str], &env).await.unwrap()
        })
        .await;
    }

    #[tokio::test]
    async fn spawn_passes_only_the_given_and_inherited_variables() {
        assert_borg_sees_only_its_own_variables(|borg, env| async move {
            let mut child = borg.spawn(&[] as &[&str], &env).unwrap();
            child.wait_with_output().await.unwrap()
        })
        .await;
    }

    #[tokio::test]
    async fn spawn_with_stdin_passes_only_the_given_and_inherited_variables() {
        assert_borg_sees_only_its_own_variables(|borg, env| async move {
            let mut child = borg.spawn_with_stdin(&[] as &[&str], &env).unwrap();
            drop(child.take_stdin());
            child.wait_with_output().await.unwrap()
        })
        .await;
    }

    #[test]
    fn isolated_env_inherits_the_listed_variables_and_lets_the_caller_override() {
        let env = HashMap::from([("PATH".to_owned(), "/given/bin".to_owned())]);
        let isolated = isolated_env(&env);
        let by_name: HashMap<&str, &str> = isolated
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(by_name.len(), isolated.len(), "{isolated:?}");
        assert_eq!(by_name.get("PATH"), Some(&"/given/bin"));
        assert!(
            isolated
                .iter()
                .all(|(name, _)| INHERITED_ENV.contains(&name.as_str())),
            "{isolated:?}"
        );
    }

    #[test]
    fn args_with_positional_delegates_to_shared_impl() {
        let result = Borg::args_with_positional(&["list", "--json"], &[] as &[&str]);
        assert_eq!(result, vec!["list".to_owned(), "--json".to_owned()]);
    }

    #[tokio::test]
    async fn with_registry_plumbs_the_given_registry_into_spawned_children() {
        let _gate = acquire_test_binary_gate().await;
        let _guard = override_binary_for_tests(PathBuf::from("sleep"));
        let registry = shared::task_registry::TaskRegistry::default();
        let borg = Borg::new().with_registry(registry.clone());

        let child = borg.spawn(&["5"], &HashMap::new()).unwrap();
        assert_eq!(
            registry.pending_count(),
            0,
            "nothing registered until the child is dropped mid-flight"
        );

        drop(child);

        assert_eq!(
            registry.pending_count(),
            1,
            "dropping a still-running child must register its reaper task on the registry passed \
             to with_registry, not a private default one"
        );
    }
}
