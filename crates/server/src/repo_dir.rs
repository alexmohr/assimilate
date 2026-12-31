// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a repository's directory is on its host, and what is there.
//!
//! Borg reads the path of an `ssh://` URL its own way: `/./x` and `/~/x` are
//! relative to the login's home directory and everything else is absolute,
//! with or without the leading slash the path was typed with. Whatever else
//! touches the directory over SSH has to resolve it alike, or it works on
//! another one than borg does.

use russh::client::Handle;
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::StatusCode,
};
use shared::borg::CommandLine;
use tokio::io::AsyncReadExt;

use crate::ssh::{self, SshClientHandler, SshError, shell_escape};

/// How much of a repository's `config` is read to recognize it. Borg writes
/// the section it is recognized by first.
const CONFIG_HEAD: u64 = 4096;

/// What a borg path is relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    Root,
    /// The login's home directory, where SSH commands and SFTP start.
    Home,
    /// Another user's home directory (`~user/x`), which only borg resolves.
    OtherHome,
}

/// A repository's stored path, read the way borg reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoDir {
    base: Base,
    path: String,
}

impl From<&str> for RepoDir {
    fn from(repo_path: &str) -> Self {
        let path = repo_path.trim_matches('/');
        let home = path.strip_prefix("./").or_else(|| path.strip_prefix("~/"));
        let (base, path) = match home {
            Some(rest) => (Base::Home, rest.trim_start_matches('/')),
            None if path.starts_with('~') => (Base::OtherHome, path),
            None => (Base::Root, path),
        };
        Self {
            base,
            path: path.to_owned(),
        }
    }
}

/// Why a directory cannot be moved or deleted by its stored path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UnsafeRepoPath {
    /// `/`, the home directory itself, or no path at all.
    #[error("its path names no directory of its own")]
    NoDirectory,
    /// A `..` component.
    #[error("its path contains '..'")]
    ParentDirectory,
    /// `~user/...`.
    #[error("its path is in another user's home directory")]
    OtherHome,
    /// `{...}`, which borg replaces.
    #[error("its path contains a borg placeholder")]
    Placeholder,
}

/// A component of a path, as far as it matters where the path leads.
enum Component<'a> {
    Nothing,
    Parent,
    Name(&'a str),
}

impl<'a> From<&'a str> for Component<'a> {
    fn from(component: &'a str) -> Self {
        match component {
            "" | "." => Self::Nothing,
            ".." => Self::Parent,
            name => Self::Name(name),
        }
    }
}

impl RepoDir {
    /// The directory as SFTP takes it.
    #[must_use]
    pub fn sftp(&self) -> String {
        match self.base {
            Base::Home => self.path.clone(),
            Base::Root | Base::OtherHome => format!("/{}", self.path),
        }
    }

    /// The directory as `borg serve` takes it in a restriction, which it
    /// resolves from the home directory it starts in.
    #[must_use]
    pub fn restriction(&self) -> String {
        match self.base {
            Base::Home => format!("./{}", self.path),
            Base::Root | Base::OtherHome => format!("/{}", self.path),
        }
    }

    /// The directory for a command that moves or deletes it, starting with
    /// `/` or `./` and free of empty and `.` components.
    ///
    /// # Errors
    ///
    /// Returns [`UnsafeRepoPath`] for a path that does not clearly name one
    /// directory, or that only borg can resolve.
    pub fn location(&self) -> Result<String, UnsafeRepoPath> {
        if self.path.contains(['{', '}']) {
            return Err(UnsafeRepoPath::Placeholder);
        }
        let names = self
            .path
            .split('/')
            .filter_map(|component| match Component::from(component) {
                Component::Nothing => None,
                Component::Parent => Some(Err(UnsafeRepoPath::ParentDirectory)),
                Component::Name(name) => Some(Ok(name)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if names.is_empty() {
            return Err(UnsafeRepoPath::NoDirectory);
        }
        let names = names.join("/");
        match self.base {
            Base::Root => Ok(format!("/{names}")),
            Base::Home => Ok(format!("./{names}")),
            Base::OtherHome => Err(UnsafeRepoPath::OtherHome),
        }
    }
}

/// What is at a repository's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// A borg repository: its `config` and its `data` directory, or the
    /// directories of a borg 2 one.
    Repository,
    /// Nothing at all.
    Nothing,
    /// A symbolic link. Deleting it would leave what it points to.
    SymbolicLink,
    /// Another directory, or a file.
    SomethingElse,
}

/// Directories every borg 2 repository has.
const BORG_2_DIRS: [&str; 4] = ["archives", "config", "keys", "packs"];

/// The borg version of the repository whose directory holds the directories
/// `dirs`, taken for borg 1.x's unless it is clearly borg 2's.
#[must_use]
pub fn version_by_dirs(dirs: &[&str]) -> CommandLine {
    if BORG_2_DIRS.iter().all(|dir| dirs.contains(dir)) {
        CommandLine::V2
    } else {
        CommandLine::V1
    }
}

/// The section borg starts a repository's `config` with.
#[derive(strum_macros::EnumString)]
enum ConfigSection {
    #[strum(serialize = "[repository]")]
    Repository,
}

/// A repository host logged in to, to look at its directories: over SFTP, or
/// with shell commands where the host has no SFTP.
pub struct RepoHost {
    session: Handle<SshClientHandler>,
    sftp: Option<SftpSession>,
}

impl RepoHost {
    /// Logs in with the key the server uses there.
    ///
    /// # Errors
    ///
    /// Returns an error if the host cannot be reached or refuses the login.
    pub async fn connect(
        host: &str,
        user: &str,
        port: u16,
        host_key: Option<String>,
    ) -> Result<Self, SshError> {
        let session = ssh::connect_with_key(host, user, port, host_key).await?;
        let sftp = ssh::open_sftp(&session)
            .await
            .inspect_err(|e| tracing::info!(host, error = %e, "no SFTP, using the shell"))
            .ok();
        Ok(Self { session, sftp })
    }

    /// What is at `path`, a [`RepoDir::location`].
    ///
    /// # Errors
    ///
    /// Returns an error if the host does not say.
    pub async fn look_at(&self, path: &str) -> Result<Found, SshError> {
        let Some(sftp) = &self.sftp else {
            return match self.run(&look_script(path)).await? {
                40 => Ok(Found::Repository),
                41 => Ok(Found::SymbolicLink),
                42 => Ok(Found::Nothing),
                43 => Ok(Found::SomethingElse),
                status => Err(unclear(path, status)),
            };
        };
        // An error here comes up again when the directory is listed.
        let link = sftp.symlink_metadata(path).await;
        if link.is_ok_and(|metadata| metadata.is_symlink()) {
            return Ok(Found::SymbolicLink);
        }
        let Some(listing) = unless_missing(path, sftp.read_dir(path).await)? else {
            return Ok(Found::Nothing);
        };
        let dirs: Vec<String> = listing
            .filter(|entry| entry.file_type().is_dir())
            .map(|entry| entry.file_name())
            .collect();
        let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        if version_by_dirs(&dirs) == CommandLine::V2 {
            return Ok(Found::Repository);
        }
        let data = format!("{path}/data");
        let data = unless_missing(&data, sftp.metadata(data.as_str()).await)?;
        let config = format!("{path}/config");
        let Some(file) = unless_missing(&config, sftp.open(config.as_str()).await)? else {
            return Ok(Found::SomethingElse);
        };
        let mut head = Vec::new();
        file.take(CONFIG_HEAD)
            .read_to_end(&mut head)
            .await
            .map_err(|e| SshError::Sftp(format!("failed to read {config}: {e}")))?;
        let is_repository = data.is_some_and(|data| data.is_dir())
            && String::from_utf8_lossy(&head)
                .lines()
                .any(|line| line.trim().parse::<ConfigSection>().is_ok());
        Ok(if is_repository {
            Found::Repository
        } else {
            Found::SomethingElse
        })
    }

    /// Whether there is anything at `path`, a dangling link included.
    ///
    /// # Errors
    ///
    /// Returns an error if the host does not say.
    pub async fn exists(&self, path: &str) -> Result<bool, SshError> {
        match &self.sftp {
            Some(sftp) => unless_missing(path, sftp.symlink_metadata(path).await)
                .map(|metadata| metadata.is_some()),
            None => match self.run(&exists_script(path)).await? {
                40 => Ok(true),
                42 => Ok(false),
                status => Err(unclear(path, status)),
            },
        }
    }

    /// `wanted`, or the first of `wanted-2`, `wanted-3`... nothing is at.
    ///
    /// # Errors
    ///
    /// Returns an error if the host does not say, or if all are taken.
    pub async fn free_path(&self, wanted: &str) -> Result<String, SshError> {
        if !self.exists(wanted).await? {
            return Ok(wanted.to_owned());
        }
        for number in 2..=MAX_COPIES {
            let path = format!("{wanted}-{number}");
            if !self.exists(&path).await? {
                return Ok(path);
            }
        }
        Err(SshError::Exec(format!(
            "{wanted} and its numbered variants already exist"
        )))
    }

    /// Runs a script and returns its exit status.
    async fn run(&self, script: &str) -> Result<u32, SshError> {
        // The login's shell need not be a POSIX one.
        let command = format!("sh -c {}", shell_escape(script));
        let (status, _stdout, _stderr) = ssh::exec_command(&self.session, &command).await?;
        Ok(status)
    }
}

/// How many directories of the same name [`RepoHost::free_path`] tells apart.
const MAX_COPIES: u32 = 100;

/// Says by its exit status what is at `path`; see [`RepoHost::look_at`]. The
/// status is never 0, which a command cut off before it answered has too.
fn look_script(path: &str) -> String {
    let borg_2 = BORG_2_DIRS
        .map(|dir| format!("test -d \"$p/{dir}\""))
        .join(" && ");
    format!(
        "p={}; if test -L \"$p\"; then exit 41; elif test ! -e \"$p\"; then exit 42; elif test -d \
         \"$p/data\" && grep -q '^\\[repository\\]' \"$p/config\"; then exit 40; elif {borg_2}; \
         then exit 40; else exit 43; fi",
        shell_escape(path)
    )
}

fn exists_script(path: &str) -> String {
    format!(
        "p={}; if test -e \"$p\" || test -L \"$p\"; then exit 40; else exit 42; fi",
        shell_escape(path)
    )
}

fn unclear(path: &str, status: u32) -> SshError {
    SshError::Exec(format!(
        "the host did not say what is at {path} (exit status {status})"
    ))
}

/// `None` if there is nothing at `path`.
fn unless_missing<T>(path: &str, result: Result<T, SftpError>) -> Result<Option<T>, SshError> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
        Err(e) => Err(SshError::Sftp(format!("failed to look at {path}: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::append_only_tests::{Fixture, HostOptions};

    #[test]
    fn a_repository_is_located_where_borg_opens_it() {
        for (stored, location) in [
            ("/srv/borg/web", "/srv/borg/web"),
            ("srv/borg/web", "/srv/borg/web"),
            ("//srv//borg/./web/", "/srv/borg/web"),
            ("./backups/web", "./backups/web"),
            ("/./backups/web", "./backups/web"),
            ("~/web", "./web"),
            ("/~/web/", "./web"),
            (".backups/web", "/.backups/web"),
            ("./~/web", "./~/web"),
            ("/srv/it's/a b", "/srv/it's/a b"),
            ("/srv/..web", "/srv/..web"),
        ] {
            assert_eq!(
                RepoDir::from(stored).location().as_deref(),
                Ok(location),
                "{stored}"
            );
        }
    }

    #[test]
    fn a_path_that_names_no_directory_of_its_own_is_refused() {
        use UnsafeRepoPath::{NoDirectory, OtherHome, ParentDirectory, Placeholder};
        for (stored, reason) in [
            ("", NoDirectory),
            ("/", NoDirectory),
            ("//", NoDirectory),
            (".", NoDirectory),
            ("./", NoDirectory),
            ("/./.", NoDirectory),
            ("~", OtherHome),
            ("~/", OtherHome),
            ("/~root/web", OtherHome),
            ("..", ParentDirectory),
            ("/srv/borg/..", ParentDirectory),
            ("./../web", ParentDirectory),
            ("~/../web", ParentDirectory),
            ("/srv/{hostname}", Placeholder),
        ] {
            assert_eq!(RepoDir::from(stored).location(), Err(reason), "{stored:?}");
        }
    }

    #[test]
    fn a_restriction_names_a_home_directory_path_relative_to_it() {
        assert_eq!(RepoDir::from("/~/web").restriction(), "./web");
        assert_eq!(RepoDir::from("~root/web").restriction(), "/~root/web");
    }

    async fn connect(host: &Fixture) -> RepoHost {
        host.scoped(RepoHost::connect("127.0.0.1", "borg", host.port, None))
            .await
            .unwrap()
    }

    async fn host_with(files: &[(&str, &str)]) -> Fixture {
        let host = Fixture::start(HostOptions::default()).await;
        host.put("/srv/other", Vec::new(), 1);
        for (path, text) in files {
            host.put(path, text.as_bytes().to_vec(), 1);
        }
        host
    }

    const CONFIG: &str = "[repository]\nversion = 1\n";

    #[tokio::test]
    async fn a_repository_is_told_from_other_directories_over_sftp() {
        for (files, found) in [
            (
                &[("/srv/web/config", CONFIG), ("/srv/web/data/0/1", "x")][..],
                Found::Repository,
            ),
            (&[], Found::Nothing),
            (&[("/srv/web/config", CONFIG)], Found::SomethingElse),
            (&[("/srv/web/data/0/1", "x")], Found::SomethingElse),
            (
                &[
                    ("/srv/web/config", "[server]\n"),
                    ("/srv/web/data/0/1", "x"),
                ],
                Found::SomethingElse,
            ),
        ] {
            let host = host_with(files).await;
            let looked = connect(&host).await.look_at("/srv/web").await.unwrap();
            assert_eq!(looked, found, "{files:?}");
        }
    }

    fn borg_2_files() -> [String; 4] {
        BORG_2_DIRS.map(|dir| format!("/srv/web/{dir}/x"))
    }

    #[tokio::test]
    async fn a_borg_2_repository_is_recognised_by_its_directories() {
        let files = borg_2_files();
        let files = files.each_ref().map(|file| (file.as_str(), ""));
        for (files, found) in [
            (&files[..], Found::Repository),
            (&files[1..], Found::SomethingElse),
        ] {
            let host = host_with(files).await;
            // A real one's `config` is a directory, which cannot be opened.
            let looked = connect(&host).await.look_at("/srv/web").await.unwrap();
            assert_eq!(looked, found, "{files:?}");
        }
        assert_eq!(version_by_dirs(&BORG_2_DIRS), CommandLine::V2);
        assert_eq!(version_by_dirs(&["config", "data"]), CommandLine::V1);
    }

    /// The script, run by this machine's own shell.
    #[tokio::test]
    async fn the_script_recognises_a_borg_2_repository() {
        let dir = tempfile::tempdir().unwrap();
        let script = look_script(&dir.path().display().to_string());
        for (name, status) in BORG_2_DIRS.into_iter().zip([43, 43, 43, 40]) {
            tokio::fs::create_dir(dir.path().join(name)).await.unwrap();
            let mut shell = tokio::process::Command::new("sh");
            let exit = shell.args(["-c", &script]).status().await.unwrap();
            assert_eq!(exit.code(), Some(status), "with {name}");
        }
    }

    #[tokio::test]
    async fn a_symbolic_link_is_not_taken_for_the_repository_behind_it() {
        let host = host_with(&[("/srv/web/config", CONFIG), ("/srv/web/data/0/1", "x")]).await;
        host.fault(|f| f.symlink = Some("/srv/web".to_owned()));
        let looked = connect(&host).await.look_at("/srv/web").await.unwrap();
        assert_eq!(looked, Found::SymbolicLink);
    }

    #[tokio::test]
    async fn a_directory_that_cannot_be_read_is_an_error_not_a_guess() {
        let host = host_with(&[("/srv/web/config", CONFIG), ("/srv/web/data/0/1", "x")]).await;
        let connected = connect(&host).await;
        host.fault(|f| f.fail_reads_of = Some("/srv/web/config".to_owned()));
        let error = connected.look_at("/srv/web").await.unwrap_err();
        assert!(
            error.to_string().contains("failed to read /srv/web/config"),
            "{error}"
        );
        host.fault(|f| f.deny_listing = Some("/srv/web".to_owned()));
        let error = connected.look_at("/srv/web").await.unwrap_err();
        assert!(
            error.to_string().contains("failed to look at /srv/web"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_host_without_sftp_is_asked_with_the_shell() {
        let host = Fixture::start(HostOptions::default()).await;
        host.fault(|f| f.without_sftp = true);
        let connected = connect(&host).await;
        for (status, found) in [
            (40, Found::Repository),
            (41, Found::SymbolicLink),
            (42, Found::Nothing),
            (43, Found::SomethingElse),
        ] {
            host.fault(|f| f.exit_status = status);
            assert_eq!(connected.look_at("/srv/web").await.unwrap(), found);
        }
        for (status, exists) in [(40, true), (42, false)] {
            host.fault(|f| f.exit_status = status);
            assert_eq!(connected.exists("/srv/web").await.unwrap(), exists);
        }
        // Cut off, and a login that runs only some commands.
        for status in [0, 127] {
            host.fault(|f| f.exit_status = status);
            for error in [
                connected.look_at("/srv/web").await.unwrap_err(),
                connected.exists("/srv/web").await.unwrap_err(),
            ] {
                let expected = format!("exit status {status}");
                assert!(error.to_string().contains(&expected), "{error}");
            }
        }
    }

    /// The scripts, run by this machine's own shell.
    #[tokio::test]
    async fn the_scripts_tell_a_repository_from_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("it's a \"$HOME\" dir");
        let repo = root.join("repo");
        tokio::fs::create_dir_all(repo.join("data")).await.unwrap();
        tokio::fs::write(repo.join("config"), CONFIG).await.unwrap();
        tokio::fs::create_dir_all(root.join("web/data"))
            .await
            .unwrap();
        tokio::fs::symlink(&repo, root.join("link")).await.unwrap();
        tokio::fs::symlink(root.join("gone"), root.join("dangling"))
            .await
            .unwrap();
        for (name, look, exists) in [
            ("repo", 40, 40),
            ("link", 41, 40),
            ("dangling", 41, 40),
            ("missing", 42, 42),
            ("web", 43, 40),
        ] {
            let path = root.join(name).display().to_string();
            for (script, status) in [(look_script(&path), look), (exists_script(&path), exists)] {
                // As the login's shell runs it.
                let output = tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(format!("sh -c {}", shell_escape(&script)))
                    .output()
                    .await
                    .unwrap();
                assert_eq!(output.status.code(), Some(status), "{name}: {script}");
            }
        }
    }

    #[tokio::test]
    async fn a_taken_path_is_numbered() {
        let host = host_with(&[]).await;
        let connected = connect(&host).await;
        let free = connected.free_path("/srv/web").await.unwrap();
        assert_eq!(free, "/srv/web");
        host.put("/srv/web", Vec::new(), 1);
        host.put("/srv/web-2", Vec::new(), 1);
        let free = connected.free_path("/srv/web").await.unwrap();
        assert_eq!(free, "/srv/web-3");
        for number in 3..=MAX_COPIES {
            host.put(&format!("/srv/web-{number}"), Vec::new(), 1);
        }
        let error = connected.free_path("/srv/web").await.unwrap_err();
        assert!(error.to_string().contains("already exist"), "{error}");
    }
}
