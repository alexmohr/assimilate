// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which borg is installed, and the command line it takes. Borg 2 renamed
//! commands and addresses repositories and archives differently (see
//! `docs/contributing/borg-2.md`), so a [`CommandLine`] is only given out for
//! a version whose command line Assimilate writes.

use std::{
    fmt,
    path::Path,
    str::FromStr,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{BorgStatus, ParentEnv};

/// The borg release series CI runs the tests with a real borg against
/// (`.github/actions/setup-test-borg`), and the installers and the Windows
/// agent ship. Borg of another 1.x series is used all the same, with a
/// warning on the host's page.
pub const TESTED_SERIES: &str = "1.4";

/// How long a borg gets to print its version. The probe sits in front of the
/// agent's `Hello` and of the server's start, so a borg that hangs (a broken
/// mount, a stuck wrapper script) must not hold either up.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// A borg major version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorgMajor {
    /// Borg 1.x.
    One,
    /// Borg 2.x, pre-releases included.
    Two,
    /// Any other.
    Other(u32),
}

impl From<u32> for BorgMajor {
    fn from(major: u32) -> Self {
        match major {
            1 => Self::One,
            2 => Self::Two,
            other => Self::Other(other),
        }
    }
}

/// A borg version such as `1.4.1` or `2.0.0b25`, shown as borg wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BorgVersion {
    major: BorgMajor,
    text: String,
}

/// The text is not a borg version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a borg version")]
pub struct InvalidBorgVersion(String);

impl FromStr for BorgVersion {
    type Err = InvalidBorgVersion;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.find(|c: char| !c.is_ascii_digit());
        let (major, _) = text.split_at(digits.unwrap_or(text.len()));
        let major: u32 = major
            .parse()
            .map_err(|_| InvalidBorgVersion(text.to_owned()))?;
        Ok(Self {
            major: major.into(),
            text: text.to_owned(),
        })
    }
}

impl fmt::Display for BorgVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl BorgVersion {
    /// The version out of `borg --version` output such as `borg 1.4.1`.
    #[must_use]
    pub fn from_output(stdout: &str) -> Option<Self> {
        BorgStatus::version_from_output(stdout)?.parse().ok()
    }

    /// Whether this is a release of [`TESTED_SERIES`].
    #[must_use]
    pub fn is_tested(&self) -> bool {
        self.text
            .strip_prefix(TESTED_SERIES)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
    }

    /// The major version, which decides the [`CommandLine`].
    #[must_use]
    pub const fn major(&self) -> BorgMajor {
        self.major
    }
}

/// Assimilate does not write the command line this borg takes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "borg {0} is not supported, Assimilate needs borg 1.x: install borg 1.4, or set BORG_BINARY \
     to the path of a borg 1.x executable"
)]
pub struct UnsupportedBorg(BorgVersion);

impl From<UnsupportedBorg> for std::io::Error {
    fn from(error: UnsupportedBorg) -> Self {
        Self::new(std::io::ErrorKind::Unsupported, error)
    }
}

/// The command line of one borg major version, which is also the version a
/// repository was created with: neither reads the other's repositories. Its
/// methods build the commands that depend on that version, here and in
/// [`super::repo_version`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
    strum_macros::AsRefStr,
    strum_macros::EnumIter,
)]
#[ts(export, rename = "RepoBorgVersion")]
#[schema(as = RepoBorgVersion)]
pub enum CommandLine {
    /// Borg 1.x.
    #[default]
    #[serde(rename = "1")]
    #[strum(serialize = "1")]
    V1,
    /// Borg 2.x. Repositories of this version are run by an executable of
    /// their own, see [`super::Borg2`].
    #[serde(rename = "2")]
    #[strum(serialize = "2")]
    V2,
}

impl TryFrom<&BorgVersion> for CommandLine {
    type Error = UnsupportedBorg;

    fn try_from(version: &BorgVersion) -> Result<Self, Self::Error> {
        match version.major() {
            BorgMajor::One => Ok(Self::V1),
            BorgMajor::Two | BorgMajor::Other(_) => Err(UnsupportedBorg(version.clone())),
        }
    }
}

impl CommandLine {
    /// Creates `repo`.
    #[must_use]
    pub fn create_repo<'a>(self, encryption: &'a str, repo: &'a str) -> Vec<&'a str> {
        match self {
            Self::V1 => vec!["init", "--encryption", encryption, repo],
            Self::V2 => vec!["repo-create", "--encryption", encryption, "-r", repo],
        }
    }

    /// Describes a whole repository: `repo`, or the one `BORG_REPO` names.
    #[must_use]
    pub fn repo_info<'a>(self, options: &[&'a str], repo: Option<&'a str>) -> Vec<&'a str> {
        match self {
            Self::V1 => on_repo("info", options, repo),
            Self::V2 => on_repo_2("repo-info", options, repo),
        }
    }

    /// Lists the archives of a repository: `repo`, or the one `BORG_REPO`
    /// names.
    #[must_use]
    pub fn repo_list<'a>(self, options: &[&'a str], repo: Option<&'a str>) -> Vec<&'a str> {
        match self {
            Self::V1 => on_repo("list", options, repo),
            Self::V2 if options.contains(&"--format") => on_repo_2("repo-list", options, repo),
            // Without a format borg 2's JSON does not say when an archive was
            // started.
            Self::V2 => on_repo_2(
                "repo-list",
                &[&["--format", "{start}{hostname}{end}"], options].concat(),
                repo,
            ),
        }
    }

    /// Frees the space nothing in the repository at `repo` uses any more.
    #[must_use]
    pub fn compact<'a>(self, options: &[&'a str], repo: &'a str) -> Vec<&'a str> {
        self.on_repo("compact", options, repo)
    }

    /// Clears the locks on the repository at `repo`.
    #[must_use]
    pub fn break_lock<'a>(self, options: &[&'a str], repo: &'a str) -> Vec<&'a str> {
        self.on_repo("break-lock", options, repo)
    }

    /// `borg key COMMAND` on the repository at `repo`, with the file the key
    /// is read from, if `command` reads one.
    #[must_use]
    pub fn key<'a>(self, command: &'a str, repo: &'a str, file: Option<&'a str>) -> Vec<&'a str> {
        std::iter::once("key")
            .chain(self.on_repo(command, &[], repo))
            .chain(file)
            .collect()
    }

    /// A command that has the same name in every version.
    fn on_repo<'a>(self, command: &'a str, options: &[&'a str], repo: &'a str) -> Vec<&'a str> {
        match self {
            Self::V1 => on_repo(command, options, Some(repo)),
            Self::V2 => on_repo_2(command, options, Some(repo)),
        }
    }
}

fn on_repo<'a>(command: &'a str, options: &[&'a str], repo: Option<&'a str>) -> Vec<&'a str> {
    std::iter::once(command)
        .chain(options.iter().copied())
        .chain(repo)
        .collect()
}

/// What ends the options of a command, which some callers give before `repo`.
const END_OF_OPTIONS: &str = "--";

/// Borg 2 takes the repository as an option, never as an argument, and then
/// takes no end of the options either.
fn on_repo_2<'a>(command: &'a str, options: &[&'a str], repo: Option<&'a str>) -> Vec<&'a str> {
    std::iter::once(command)
        .chain(repo.into_iter().flat_map(|repo| ["-r", repo]))
        .chain(options.iter().copied())
        .filter(|&argument| argument != END_OF_OPTIONS)
        .collect()
}

/// The version the borg executable of this process was last found to have,
/// shared by its clones.
#[derive(Debug, Clone, Default)]
pub struct InstalledBorg(Arc<RwLock<Option<BorgVersion>>>);

impl InstalledBorg {
    /// Asks `binary` for its version within `timeout`, remembers the answer
    /// and says whether that borg can be used. `env` and `parent_env` are the
    /// environment it gets, as for [`super::spawn_guarded`].
    pub async fn probe(
        &self,
        binary: &Path,
        env: &[(String, String)],
        parent_env: ParentEnv,
        timeout: Duration,
    ) -> BorgStatus {
        let mut command = tokio::process::Command::new(binary);
        parent_env.apply(command.as_std_mut(), env);
        let answer = ask_version(command, binary, timeout).await;
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = answer.as_ref().ok().cloned();
        match answer {
            Ok(version) => match CommandLine::try_from(&version) {
                Ok(_) => BorgStatus::available(version.to_string()),
                Err(unsupported) => {
                    BorgStatus::broken(binary.display().to_string(), unsupported.to_string())
                }
            },
            Err(status) => status,
        }
    }

    /// The command line to write for the installed borg. One that did not say
    /// its version is taken for 1.x: running it then reports what is wrong
    /// with it.
    ///
    /// # Errors
    ///
    /// Returns [`UnsupportedBorg`] if the installed borg takes another
    /// command line than Assimilate writes.
    pub fn command_line(&self) -> Result<CommandLine, UnsupportedBorg> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(Ok(CommandLine::V1), CommandLine::try_from)
    }

    /// `binary`, unless the installed borg is unsupported. Everything that
    /// starts borg gets the executable through here.
    ///
    /// # Errors
    ///
    /// Returns [`UnsupportedBorg`] as [`Self::command_line`] does.
    pub fn supported<'a>(&self, binary: &'a Path) -> Result<&'a Path, UnsupportedBorg> {
        self.command_line().map(|_| binary)
    }
}

/// The version `command`, which runs `binary`, reports, or why it did not tell.
pub(super) async fn ask_version(
    mut command: tokio::process::Command,
    binary: &Path,
    timeout: Duration,
) -> Result<BorgVersion, BorgStatus> {
    let binary_name = binary.display().to_string();
    let output = tokio::time::timeout(
        timeout,
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let Ok(output) = output else {
        return Err(BorgStatus::broken(
            binary_name,
            format!(
                "`--version` did not answer within {} seconds",
                timeout.as_secs()
            ),
        ));
    };
    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            BorgVersion::from_output(&stdout).ok_or_else(|| {
                BorgStatus::broken(
                    binary_name,
                    format!("unexpected version output: {}", stdout.trim()),
                )
            })
        }
        Ok(output) => Err(BorgStatus::broken(
            binary_name,
            format!(
                "`--version` exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(BorgStatus::missing(binary_name))
        }
        Err(error) => Err(BorgStatus::broken(binary_name, error.to_string())),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod real_borg;

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> BorgVersion {
        text.parse().unwrap()
    }

    #[test]
    fn a_version_is_read_out_of_what_borg_prints() {
        for (output, major, shown) in [
            ("borg 1.4.1\n", BorgMajor::One, "1.4.1"),
            ("borg14 1.4.0", BorgMajor::One, "1.4.0"),
            (
                "borg.exe 1.2.8.dev3+g1a2b",
                BorgMajor::One,
                "1.2.8.dev3+g1a2b",
            ),
            ("borg 2.0.0b25\n", BorgMajor::Two, "2.0.0b25"),
            ("borg 2", BorgMajor::Two, "2"),
            ("borg 0.29.0", BorgMajor::Other(0), "0.29.0"),
            ("borg 12.0", BorgMajor::Other(12), "12.0"),
        ] {
            let version = BorgVersion::from_output(output).unwrap();
            assert_eq!(version.major(), major, "{output}");
            assert_eq!(version.to_string(), shown, "{output}");
        }
    }

    #[test]
    fn only_releases_of_the_tested_series_count_as_tested() {
        for (text, tested) in [
            ("1.4.0", true),
            ("1.4.12", true),
            ("1.4", true),
            ("1.4.5-win1", true),
            ("1.2.8", false),
            ("1.1.18", false),
            ("1.40.0", false),
            ("1.5.0", false),
            ("2.0.0b25", false),
        ] {
            assert_eq!(version(text).is_tested(), tested, "{text}");
        }
    }

    /// What the installers ship is pinned in `desktop/bundle.toml`.
    #[test]
    fn the_borgs_the_installers_ship_are_tested() {
        // Read by line: git checks the file out with CRLF on Windows.
        let mut pins = include_str!("../../../../desktop/bundle.toml").lines();
        assert!(pins.any(|line| line == "[borg]"));
        for key in ["version = \"", "name = \"borg-windows-"] {
            let pinned = pins.find_map(|line| line.strip_prefix(key)).unwrap();
            let (pinned, _) = pinned.split_once('"').unwrap();
            assert!(version(pinned).is_tested(), "{pinned}");
        }
    }

    #[test]
    fn what_is_not_a_version_is_refused() {
        for output in ["", "borg", "borg unknown", "borg 99999999999.0"] {
            assert_eq!(BorgVersion::from_output(output), None, "{output}");
        }
        assert_eq!(
            "b25".parse::<BorgVersion>().unwrap_err().to_string(),
            "`b25` is not a borg version"
        );
    }

    #[test]
    fn only_borg_1_gets_a_command_line() {
        assert_eq!(
            CommandLine::try_from(&version("1.4.1")),
            Ok(CommandLine::V1)
        );
        for unsupported in ["2.0.0b25", "0.29.0", "3.0"] {
            let error = CommandLine::try_from(&version(unsupported)).unwrap_err();
            let message = error.to_string();
            assert!(message.contains(unsupported), "{message}");
            assert!(message.contains("needs borg 1.x"), "{message}");
            assert_eq!(
                std::io::Error::from(error).kind(),
                std::io::ErrorKind::Unsupported
            );
        }
    }

    #[test]
    fn a_repository_is_named_as_each_version_takes_it() {
        let (one, two) = (CommandLine::V1, CommandLine::V2);
        assert_eq!(one.compact(&["-v"], "/r"), ["compact", "-v", "/r"]);
        assert_eq!(two.compact(&["-v"], "/r"), ["compact", "-r", "/r", "-v"]);
        assert_eq!(one.break_lock(&[], "/r"), ["break-lock", "/r"]);
        assert_eq!(two.break_lock(&[], "/r"), ["break-lock", "-r", "/r"]);
        assert_eq!(one.key("export", "/r", None), ["key", "export", "/r"]);
        assert_eq!(
            two.key("import", "/r", Some("-")),
            ["key", "import", "-r", "/r", "-"]
        );
    }

    #[test]
    fn borg_1_commands_are_written_as_borg_1_takes_them() {
        let line = CommandLine::V1;
        assert_eq!(
            line.create_repo("repokey-blake2", "ssh://b@h/./r"),
            ["init", "--encryption", "repokey-blake2", "ssh://b@h/./r"]
        );
        assert_eq!(
            line.repo_info(
                &["--json", "--lock-wait", "60", "--"],
                Some("ssh://b@h/./r")
            ),
            ["info", "--json", "--lock-wait", "60", "--", "ssh://b@h/./r"]
        );
        assert_eq!(
            line.repo_list(&["--json"], Some("ssh://b@h/./r")),
            ["list", "--json", "ssh://b@h/./r"]
        );
        assert_eq!(
            line.repo_list(&["--short", "-a", "web-*"], None),
            ["list", "--short", "-a", "web-*"]
        );
    }

    #[test]
    fn a_borg_of_unknown_version_is_driven_as_borg_1() {
        assert_eq!(InstalledBorg::default().command_line(), Ok(CommandLine::V1));
    }

    /// A shell writes it, so that no child another test forks can hold it
    /// open for writing, which makes running it fail with "Text file busy".
    #[cfg(unix)]
    async fn fake_borg(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("borg");
        let write = r#"printf '#!/bin/sh\n%s\n' "$1" > "$0" && chmod 755 "$0""#;
        let mut shell = tokio::process::Command::new("sh");
        shell.args(["-c", write]).arg(&path).arg(body);
        assert!(shell.status().await.unwrap().success());
        path
    }

    #[cfg(unix)]
    async fn probe(installed: &InstalledBorg, binary: &Path, timeout: Duration) -> BorgStatus {
        installed
            .probe(binary, &[], ParentEnv::Inherited, timeout)
            .await
    }

    /// Every clone sees what the last probe found: borg 2 is refused until
    /// a probe finds something else.
    #[cfg(unix)]
    #[tokio::test]
    async fn borg_2_is_refused_until_a_probe_finds_another_borg() {
        let dir = tempfile::tempdir().unwrap();
        let installed = InstalledBorg::default();
        let held = installed.clone();

        let binary = fake_borg(dir.path(), "echo 'borg 2.0.0b25'").await;
        let status = probe(&installed, &binary, PROBE_TIMEOUT).await;
        assert!(
            matches!(
                &status,
                BorgStatus::Broken { reason, .. }
                    if reason.contains("borg 2.0.0b25 is not supported")
            ),
            "{status:?}"
        );
        assert!(held.command_line().is_err());
        assert!(held.supported(&binary).is_err());

        let binary = fake_borg(dir.path(), "echo 'borg 1.4.1'").await;
        assert_eq!(
            probe(&installed, &binary, PROBE_TIMEOUT).await,
            BorgStatus::available("1.4.1".to_owned())
        );
        assert_eq!(held.command_line(), Ok(CommandLine::V1));
        assert_eq!(held.supported(&binary), Ok(binary.as_path()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_borg_that_tells_no_version_says_why() {
        let dir = tempfile::tempdir().unwrap();
        for (body, wanted) in [
            ("exec sleep 30", "did not answer"),
            ("echo hello", "unexpected version output"),
            ("echo boom >&2; exit 3", "boom"),
        ] {
            let binary = fake_borg(dir.path(), body).await;
            let status = probe(&InstalledBorg::default(), &binary, Duration::from_secs(1)).await;
            assert!(
                matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains(wanted)),
                "{status:?}"
            );
        }
        let installed = InstalledBorg::default();
        assert_eq!(
            probe(&installed, Path::new("/nonexistent/borg"), PROBE_TIMEOUT).await,
            BorgStatus::missing("/nonexistent/borg".to_owned())
        );
        // A directory cannot be run.
        assert!(matches!(
            probe(&installed, dir.path(), PROBE_TIMEOUT).await,
            BorgStatus::Broken { .. }
        ));
    }
}
