// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

#[cfg(test)]
use std::sync::{Mutex, OnceLock};
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
};

use shared::{
    borg::{self, GracefulChild, ParentEnv},
    task_registry::TaskRegistry,
};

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
                task_registry: TaskRegistry::default(),
            };
        }

        Self {
            binary: std::env::var("BORG_BINARY")
                .map_or_else(|_| PathBuf::from("borg"), PathBuf::from),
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

    /// Run borg and wait for it to finish, logging subcommand, exit code, and elapsed time.
    ///
    /// Uses [`GracefulChild`] internally so the process is killed gracefully (SIGTERM first,
    /// then SIGKILL + break-lock) if the caller's future is dropped (e.g. a timeout fires).
    /// Borg gets `env` and [`INHERITED_ENV`] only.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub async fn run<A: AsRef<OsStr>>(
        &self,
        args: &[A],
        env: &HashMap<String, String>,
    ) -> std::io::Result<std::process::Output> {
        let env = isolated_env(env);
        let cmd = borg::command(&self.binary, args, &env, None);
        borg::run_prepared(
            cmd,
            &self.binary,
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
    pub fn spawn<A: AsRef<OsStr>>(
        &self,
        args: &[A],
        env: &HashMap<String, String>,
    ) -> std::io::Result<GracefulChild> {
        self.spawn_inner(args, env, false)
    }

    /// Like [`Self::spawn`] but also pipes stdin so the caller can write to it.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying process or I/O operation fails.
    pub fn spawn_with_stdin<A: AsRef<OsStr>>(
        &self,
        args: &[A],
        env: &HashMap<String, String>,
    ) -> std::io::Result<GracefulChild> {
        self.spawn_inner(args, env, true)
    }

    fn spawn_inner<A: AsRef<OsStr>>(
        &self,
        args: &[A],
        env: &HashMap<String, String>,
        with_stdin: bool,
    ) -> std::io::Result<GracefulChild> {
        tracing::info!(subcommand = borg::subcommand_of(args), "borg: spawning");

        let env = isolated_env(env);
        let mut cmd = borg::command(&self.binary, args, &env, None);
        if with_stdin {
            cmd.stdin(Stdio::piped());
        }
        borg::spawn_guarded(
            cmd,
            &self.binary,
            &env,
            ParentEnv::Cleared,
            &self.task_registry,
        )
    }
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
