// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Running each repository with the borg it was created with.
//!
//! A repository carries its borg version as a [`CommandLine`]. The variables
//! borg gets for it name that version (see [`env_for`]), and arguments written
//! for borg 2 are [`WrittenArgs`]. [`executable`] only hands out a borg when
//! both agree, so neither version ever touches a repository of the other, nor
//! gets a command line the other takes.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

pub use self::feature::{Borg1Feature, NotWithBorg2};
use super::{BorgStatus, CommandLine, InstalledBorg, ParentEnv, version::ask_version};
use crate::{
    borg::version::{BorgMajor, BorgVersion},
    provider::RemoteBorg,
    types::{BORG_REMOTE_PATH_ENV_KEY, BORG_REPO_ENV_KEY, build_repo_url},
};

mod feature;

/// Names the borg executable for borg 2 repositories, next to `BORG_BINARY`
/// for the others.
pub const BORG2_BINARY_ENV_KEY: &str = "BORG2_BINARY";

/// What borg 2 is called: on this machine unless [`BORG2_BINARY_ENV_KEY`]
/// says otherwise, and on every repository host.
pub const BORG2_EXECUTABLE: &str = "borg2";

/// The variable that tells [`executable`] the version of the repository the
/// other variables lead to. Without it the repository is a borg 1.x one.
const REPO_VERSION_ENV_KEY: &str = "ASSIMILATE_REPO_BORG";

/// Adds to `env`, borg's variables for a repository whose host runs
/// `remote_borg`, what that borg and its version need.
pub fn env_for(remote_borg: Option<RemoteBorg>, env: &mut impl Extend<(String, String)>) {
    let mut add = |name: &str, value: &str| env.extend([(name.to_owned(), value.to_owned())]);
    if let Some(remote_borg) = remote_borg {
        add(BORG_REMOTE_PATH_ENV_KEY, remote_borg.executable());
    }
    let version = RemoteBorg::repo_version(remote_borg);
    match version {
        CommandLine::V1 => {}
        CommandLine::V2 => {
            add(REPO_VERSION_ENV_KEY, version.as_ref());
            // Borg 2 has an exit code of its own for most warnings and
            // errors; this brings back 1 and 2.
            add("BORG_EXIT_CODES", "legacy");
        }
    }
}

/// The arguments of a borg command, and the version they were written for.
pub trait BorgArgs {
    /// One argument.
    type Arg: AsRef<OsStr>;

    /// The version whose command line this is.
    fn version(&self) -> CommandLine;

    /// The arguments, the command first.
    fn args(&self) -> &[Self::Arg];
}

/// Plain arguments are borg 1.x's.
impl<A: AsRef<OsStr>> BorgArgs for [A] {
    type Arg = A;

    fn version(&self) -> CommandLine {
        CommandLine::V1
    }

    fn args(&self) -> &[A] {
        self
    }
}

impl<A: AsRef<OsStr>, const N: usize> BorgArgs for [A; N] {
    type Arg = A;

    fn version(&self) -> CommandLine {
        CommandLine::V1
    }

    fn args(&self) -> &[A] {
        self
    }
}

impl<T: AsRef<OsStr>> BorgArgs for Vec<T> {
    type Arg = T;

    fn version(&self) -> CommandLine {
        CommandLine::V1
    }

    fn args(&self) -> &[T] {
        self
    }
}

/// Arguments that hold what the methods of a [`CommandLine`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenArgs<A> {
    version: CommandLine,
    args: Vec<A>,
}

impl<A: AsRef<OsStr>> BorgArgs for WrittenArgs<A> {
    type Arg = A;

    fn version(&self) -> CommandLine {
        self.version
    }

    fn args(&self) -> &[A] {
        &self.args
    }
}

impl CommandLine {
    /// The version of the repository `env`, borg's variables, leads to.
    ///
    /// # Errors
    ///
    /// Returns an error if the variables name a version there is none of.
    pub fn of(env: &[(String, String)]) -> std::io::Result<Self> {
        env.iter()
            .rfind(|(name, _)| name == REPO_VERSION_ENV_KEY)
            .map_or(Ok(Self::V1), |(_, version)| version.parse())
            .map_err(|_| {
                std::io::Error::other(format!("{REPO_VERSION_ENV_KEY} names no borg version"))
            })
    }

    /// What the executable of this version is called where both are installed.
    #[must_use]
    pub const fn executable_name(self) -> &'static str {
        match self {
            Self::V1 => "borg",
            Self::V2 => BORG2_EXECUTABLE,
        }
    }

    /// `args`, whose version-dependent parts this command line wrote.
    pub fn args<A: AsRef<OsStr>>(self, args: impl Into<Vec<A>>) -> WrittenArgs<A> {
        WrittenArgs {
            version: self,
            args: args.into(),
        }
    }

    /// Where borg finds the repository at `repo_path`.
    ///
    /// A path is absolute, unless it starts with `./` or `~/`, which stand for
    /// the folder the user logs in to. Borg 2 has no such marks: its URLs name
    /// a path in that folder, and an absolute one by a second slash.
    #[must_use]
    pub fn repo_url(
        self,
        ssh_user: &str,
        ssh_host: &str,
        ssh_port: u16,
        repo_path: &str,
    ) -> String {
        match self {
            Self::V1 => build_repo_url(ssh_user, ssh_host, ssh_port, repo_path),
            Self::V2 => {
                let path = repo_path.trim_start_matches('/');
                let in_login_dir = path.strip_prefix("./").or_else(|| path.strip_prefix("~/"));
                let host = build_repo_url(ssh_user, ssh_host, ssh_port, "");
                in_login_dir.map_or_else(
                    || format!("{host}/{path}"),
                    |path| format!("{host}{}", path.trim_start_matches('/')),
                )
            }
        }
    }

    /// `rsh`, the remote shell command borg is given, for a host that listens on
    /// `ssh_port`. Borg 1.x adds the port of the repository's URL to it. Borg 2
    /// does so only without a command of its own, and would go to port 22.
    #[must_use]
    pub fn rsh(self, rsh: String, ssh_port: u16) -> String {
        match self {
            Self::V1 => rsh,
            Self::V2 => format!("{rsh} -p {ssh_port}"),
        }
    }

    /// Names the existing archive `name` and no other, in the repository at
    /// `repo`, or for an empty `repo` the one `BORG_REPO` names. Borg 2 always
    /// takes the repository from there.
    #[must_use]
    pub fn archive(self, repo: &str, name: &str) -> String {
        match self {
            Self::V1 => format!("{repo}::{name}"),
            // Without the prefix borg 2 reads a name such as `host:x` or
            // `re:x` as a search.
            Self::V2 => format!("name:id:{name}"),
        }
    }

    /// Names two existing archives of the repository at `repo` for a command
    /// that takes both. Borg 1.x takes the second one's plain name.
    #[must_use]
    pub fn two_archives(self, repo: &str, first: &str, second: &str) -> [String; 2] {
        let second = match self {
            Self::V1 => second.to_owned(),
            Self::V2 => self.archive(repo, second),
        };
        [self.archive(repo, first), second]
    }

    /// Names the archive a `borg create` writes to the repository `BORG_REPO`
    /// names.
    #[must_use]
    pub fn new_archive(self, name: &str) -> String {
        match self {
            Self::V1 => self.archive("", name),
            Self::V2 => name.to_owned(),
        }
    }

    /// The value of `-a` that picks the archives `glob` matches, a pattern of
    /// [`crate::archive_names`].
    #[must_use]
    pub fn archive_pattern(self, glob: &str) -> String {
        match self {
            Self::V1 => glob.to_owned(),
            Self::V2 => format!("re:{}", regex_of(glob)),
        }
    }

    /// The options that make a list of archives one of their names, a line
    /// each. Borg 2 lists their ids by `--short`.
    #[must_use]
    pub const fn names_only(self) -> &'static [&'static str] {
        match self {
            Self::V1 => &["--short"],
            Self::V2 => &["--format", "{name}{NL}"],
        }
    }

    /// The options that make `borg prune` apply its `--keep` rules to all the
    /// archives `glob` matches together. Borg 2 would otherwise apply them to
    /// the archives of each name apart, and keep every archive: each has a
    /// name of its own.
    #[must_use]
    pub fn prune_scope(self, glob: &str) -> Vec<String> {
        let pattern = ["-a".to_owned(), self.archive_pattern(glob)];
        match self {
            Self::V1 => pattern.into(),
            Self::V2 => ["--group-by".to_owned(), String::new()]
                .into_iter()
                .chain(pattern)
                .collect(),
        }
    }

    /// What `borg extract` needs to write into a folder that is not empty.
    #[must_use]
    pub const fn into_used_folder(self) -> &'static [&'static str] {
        match self {
            Self::V1 => &[],
            Self::V2 => &["--continue"],
        }
    }

    /// The path in `line`, a line `borg extract --list` logged. Borg 2 puts a
    /// status in front of it.
    #[must_use]
    pub fn listed_path(self, line: &str) -> &str {
        match self {
            Self::V1 => line,
            Self::V2 => line
                .split_once(' ')
                .filter(|(status, _)| status.chars().count() == 1)
                .map_or(line, |(_, path)| path),
        }
    }
}

/// The regular expression that matches what `glob` does. Borg 2's own shell
/// patterns also give `{`, `(` and `|` a meaning, which `glob` does not.
fn regex_of(glob: &str) -> String {
    let mut regex = String::with_capacity(glob.len());
    let mut rest = glob;
    while let Some(c) = rest.chars().next() {
        let after = rest.get(c.len_utf8()..).unwrap_or_default();
        rest = after;
        match c {
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' => {
                // The first character is the set's own, even a `]`.
                let closing = after.char_indices().skip(1).find(|&(_, c)| c == ']');
                if let Some((set, after)) = closing.and_then(|(at, _)| {
                    let (set, closed) = after.split_at_checked(at)?;
                    Some((set, closed.strip_prefix(']')?))
                }) {
                    regex.push('[');
                    set.chars().for_each(|c| push_in_set(&mut regex, c));
                    regex.push(']');
                    rest = after;
                } else {
                    push_literal(&mut regex, c);
                }
            }
            _ => push_literal(&mut regex, c),
        }
    }
    regex
}

fn push_in_set(regex: &mut String, c: char) {
    if c == '-' {
        regex.push(c);
    } else {
        push_literal(regex, c);
    }
}

fn push_literal(regex: &mut String, c: char) {
    if c.is_ascii_punctuation() || c == ' ' {
        regex.push('\\');
    }
    regex.push(c);
}

/// Why this machine cannot run borg 2.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "this repository needs borg 2, {reason}. Install borg 2 as `{BORG2_EXECUTABLE}`, or set \
     {BORG2_BINARY_ENV_KEY} to its path"
)]
pub struct NoBorg2 {
    reason: String,
}

impl From<NoBorg2> for std::io::Error {
    fn from(error: NoBorg2) -> Self {
        Self::new(std::io::ErrorKind::Unsupported, error)
    }
}

/// Whether `status`, that of a machine's borg 2, lets it run borg 2.
///
/// # Errors
///
/// Returns [`NoBorg2`] with the reason if it does not.
pub fn runs_borg_2(status: Option<&BorgStatus>) -> Result<(), NoBorg2> {
    let reason = match status {
        Some(BorgStatus::Available { .. }) => return Ok(()),
        Some(BorgStatus::Missing { binary }) => format!("and `{binary}` is not installed"),
        Some(BorgStatus::Broken { binary, reason }) => {
            format!("and `{binary}` cannot be used: {reason}")
        }
        None => "which was not found".to_owned(),
    };
    Err(NoBorg2 { reason })
}

/// The borg 2 executable of this process, and what the last probe found it to
/// be, shared by its clones. Unlike [`InstalledBorg`], one that was not found
/// to be borg 2 is never run.
#[derive(Debug, Clone)]
pub struct Borg2 {
    binary: PathBuf,
    found: Arc<RwLock<Option<BorgStatus>>>,
}

impl Default for Borg2 {
    fn default() -> Self {
        Self::at(BORG2_EXECUTABLE)
    }
}

impl Borg2 {
    /// Borg 2 is `binary`.
    pub fn at(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            found: Arc::default(),
        }
    }

    /// The executable [`BORG2_BINARY_ENV_KEY`] names, or `borg2` on `PATH`.
    #[must_use]
    pub fn from_env() -> Self {
        std::env::var_os(BORG2_BINARY_ENV_KEY).map_or_else(Self::default, Self::at)
    }

    /// Asks the executable for its version within `timeout` and remembers
    /// whether it is borg 2. `env` and `parent_env` are as for
    /// [`InstalledBorg::probe`].
    pub async fn probe(
        &self,
        env: &[(String, String)],
        parent_env: ParentEnv,
        timeout: Duration,
    ) -> BorgStatus {
        let mut command = tokio::process::Command::new(&self.binary);
        parent_env.apply(command.as_std_mut(), env);
        let status = ask_version(command, &self.binary, timeout)
            .await
            .map_or_else(|status| status, |version| self.status_of(&version));
        *self.found.write().unwrap_or_else(PoisonError::into_inner) = Some(status.clone());
        status
    }

    fn status_of(&self, version: &BorgVersion) -> BorgStatus {
        match version.major() {
            BorgMajor::Two => BorgStatus::available(version.to_string()),
            BorgMajor::One | BorgMajor::Other(_) => BorgStatus::broken(
                self.binary.display().to_string(),
                format!("it is borg {version}, not borg 2"),
            ),
        }
    }

    /// The executable.
    ///
    /// # Errors
    ///
    /// Returns [`NoBorg2`] unless the last probe found it to be borg 2.
    pub fn supported(&self) -> Result<&Path, NoBorg2> {
        let found = self.found.read().unwrap_or_else(PoisonError::into_inner);
        runs_borg_2(found.as_ref()).map(|()| self.binary.as_path())
    }
}

/// The executable that runs `args` with `env`: `borg_1` or `borg_2`, whichever
/// the repository `env` leads to was created with.
///
/// # Errors
///
/// Returns an error if that borg is missing or not of its version, or if
/// `args` were written for the other version.
pub fn executable<'a>(
    args: &(impl BorgArgs + ?Sized),
    env: &[(String, String)],
    (binary_1, borg_1): (&'a Path, &InstalledBorg),
    borg_2: &'a Borg2,
) -> std::io::Result<&'a Path> {
    let repo = CommandLine::of(env)?;
    if repo != args.version() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!("this is not available for borg {repo} repositories"),
        ));
    }
    match repo {
        CommandLine::V1 => Ok(borg_1.supported(binary_1)?),
        CommandLine::V2 => {
            // Borg 2 is told the repository by its environment only.
            if !env.iter().any(|(name, _)| name == BORG_REPO_ENV_KEY) {
                return Err(std::io::Error::other(format!(
                    "{BORG_REPO_ENV_KEY} is not set for a borg 2 repository"
                )));
            }
            Ok(borg_2.supported()?)
        }
    }
}

#[cfg(test)]
mod tests;
