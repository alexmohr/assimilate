// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether the borg a [`super::GracefulChild`] had to kill provably holds its
//! repository's lock, so that `borg break-lock` never removes a lock that
//! another borg, on this host or another one, still holds.
//!
//! Borg 1.x keeps a repository's lock in the repository itself: a directory
//! `lock.exclusive` holding one file named `<host id>.<pid>-<thread>` for the
//! process that has it, and a JSON file `lock.roster` listing every holder as
//! `[host id, pid, thread]` under `exclusive` and `shared`. The host id is
//! `BORG_HOST_ID` when that is set, otherwise `<fqdn>@<node id>`.

use std::{
    ffi::{OsStr, OsString},
    fmt,
    path::{Path, PathBuf},
};

use super::{BreakLockEnv, ParentEnv};

/// Where a `BORG_REPO` value keeps the repository's lock.
#[derive(Debug, PartialEq, Eq)]
enum RepoLocation {
    /// On this host's filesystem, at this path.
    Local(PathBuf),
    /// Somewhere this host cannot read: an `ssh://` or `host:path`
    /// repository, locked by the `borg serve` on the repository's host,
    /// never by the borg this host ran.
    Remote,
}

impl RepoLocation {
    fn parse(repo: &str) -> Self {
        let path = Path::new(repo.strip_prefix("file://").unwrap_or(repo));
        if path.is_absolute() {
            Self::Local(path.to_path_buf())
        } else {
            Self::Remote
        }
    }
}

/// One holder of a repository lock, as borg names it.
#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
pub(super) struct LockHolder {
    host_id: String,
    pid: u32,
    #[serde(rename = "thread")]
    _thread: u64,
}

impl LockHolder {
    /// The holder a `lock.exclusive` entry, `<host id>.<pid>-<thread>`, names.
    fn from_exclusive_entry(name: &OsStr) -> Option<Self> {
        let (host_id, process) = name.to_str()?.rsplit_once('.')?;
        let (pid, thread) = process.split_once('-')?;
        Some(Self {
            host_id: host_id.to_owned(),
            pid: pid.parse().ok()?,
            _thread: u64::from_str_radix(thread, 16).ok()?,
        })
    }
}

impl fmt::Display for LockHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "process {} on {}", self.pid, self.host_id)
    }
}

/// Borg's `lock.roster`.
#[derive(Default, serde::Deserialize)]
struct Roster {
    #[serde(default)]
    exclusive: Vec<LockHolder>,
    #[serde(default)]
    shared: Vec<LockHolder>,
}

/// The holders of a local repository's lock: those `lock.exclusive` names,
/// and those `lock.roster` lists.
#[derive(Default)]
struct LockFiles {
    exclusive: Vec<LockHolder>,
    roster: Vec<LockHolder>,
}

impl LockFiles {
    async fn read(repo: &Path) -> Result<Self, Unproven> {
        let mut files = Self::default();
        match tokio::fs::read_dir(repo.join("lock.exclusive")).await {
            Ok(mut entries) => {
                while let Some(entry) = entries.next_entry().await.map_err(Unproven::Unreadable)? {
                    let name = entry.file_name();
                    let holder = LockHolder::from_exclusive_entry(&name)
                        .ok_or(Unproven::UnknownEntry(name))?;
                    files.exclusive.push(holder);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Unproven::Unreadable(e)),
        }
        match tokio::fs::read(repo.join("lock.roster")).await {
            Ok(bytes) => {
                let roster: Roster =
                    serde_json::from_slice(&bytes).map_err(Unproven::UnknownRoster)?;
                files.roster = roster.exclusive.into_iter().chain(roster.shared).collect();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Unproven::Unreadable(e)),
        }
        Ok(files)
    }
}

/// How this host names itself in a lock.
struct ThisHost {
    /// `BORG_HOST_ID` as the killed borg saw it, which borg then used as is.
    borg_host_id: Option<OsString>,
    /// This host's name, if it has one this process can read.
    hostname: Option<OsString>,
}

impl ThisHost {
    fn of(env: &BreakLockEnv) -> Self {
        let given = env
            .vars
            .iter()
            .find(|(k, _)| k == BORG_HOST_ID)
            .map(|(_, v)| OsString::from(v));
        let inherited = match env.parent {
            ParentEnv::Inherited => std::env::var_os(BORG_HOST_ID),
            ParentEnv::Cleared => None,
        };
        Self {
            borg_host_id: given.or(inherited),
            hostname: hostname(),
        }
    }

    /// Whether `host_id` is this host's: `BORG_HOST_ID` itself when borg ran
    /// with one, otherwise `<fqdn>@<node id>` whose first name label is this
    /// host's.
    fn is(&self, host_id: &str) -> bool {
        if let Some(own) = &self.borg_host_id {
            return own.as_os_str() == OsStr::new(host_id);
        }
        let Some(hostname) = self.hostname.as_ref().and_then(|h| h.to_str()) else {
            return false;
        };
        let Some((fqdn, _node)) = host_id.rsplit_once('@') else {
            return false;
        };
        first_label(fqdn).eq_ignore_ascii_case(first_label(hostname))
    }
}

const BORG_HOST_ID: &str = "BORG_HOST_ID";

fn first_label(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

#[cfg(unix)]
fn hostname() -> Option<OsString> {
    nix::unistd::gethostname().ok()
}

/// Windows: this process does not learn the name borg's Python gives the
/// host, so only `BORG_HOST_ID` can attribute a lock to it.
#[cfg(windows)]
fn hostname() -> Option<OsString> {
    None
}

/// Why a lock is left in place.
#[derive(Debug)]
pub(super) enum Unproven {
    /// The repository is on another host.
    Remote,
    /// The lock files could not be read.
    Unreadable(std::io::Error),
    /// `lock.exclusive` holds an entry borg would not have written.
    UnknownEntry(OsString),
    /// `lock.roster` is not borg's.
    UnknownRoster(serde_json::Error),
    /// Some holder is another process, or one on another host.
    HeldByAnother(Vec<LockHolder>),
    /// Only `lock.roster` names the killed borg. Without `lock.exclusive`,
    /// another borg can take the lock between this check and break-lock.
    NotExclusive,
}

impl fmt::Display for Unproven {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote => f.write_str(
                "the repository is on another host, where `borg serve` holds the lock: it \
                 releases the lock when the connection drops, and borg on that host clears it \
                 when that process is gone",
            ),
            Self::Unreadable(e) => write!(f, "the lock could not be read: {e}"),
            Self::UnknownEntry(name) => {
                write!(
                    f,
                    "lock.exclusive holds an unknown entry {}",
                    name.display()
                )
            }
            Self::UnknownRoster(e) => write!(f, "lock.roster could not be parsed: {e}"),
            Self::HeldByAnother(holders) => {
                f.write_str("the lock is held by ")?;
                for (i, holder) in holders.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{holder}")?;
                }
                Ok(())
            }
            Self::NotExclusive => f.write_str("the killed borg held a shared lock only"),
        }
    }
}

/// Who holds `repo`'s lock after borg process `pid` was killed.
#[derive(Debug)]
pub(super) enum LockOwner {
    /// Nobody: there is nothing to break.
    Free,
    /// The killed borg, and only it: breaking the lock cannot hurt anyone.
    Killed,
    /// Maybe someone else; the lock stays.
    Unproven(Unproven),
}

impl LockOwner {
    /// Reads `repo`'s lock for killed borg process `pid`, which ran with
    /// `env`. `pid` must not have been reaped yet, so that no other process
    /// can carry it.
    pub(super) async fn of(repo: &str, pid: u32, env: &BreakLockEnv) -> Self {
        let RepoLocation::Local(dir) = RepoLocation::parse(repo) else {
            return Self::Unproven(Unproven::Remote);
        };
        let files = match LockFiles::read(&dir).await {
            Ok(files) => files,
            Err(why) => return Self::Unproven(why),
        };
        let host = ThisHost::of(env);
        let held_exclusively = !files.exclusive.is_empty();
        let (killed, others): (Vec<_>, Vec<_>) = files
            .exclusive
            .into_iter()
            .chain(files.roster)
            .partition(|holder| holder.pid == pid && host.is(&holder.host_id));
        if !others.is_empty() {
            Self::Unproven(Unproven::HeldByAnother(others))
        } else if killed.is_empty() {
            Self::Free
        } else if held_exclusively {
            Self::Killed
        } else {
            Self::Unproven(Unproven::NotExclusive)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_with_host_id(host_id: &str) -> BreakLockEnv {
        BreakLockEnv {
            vars: vec![(BORG_HOST_ID.to_owned(), host_id.to_owned())],
            parent: ParentEnv::Cleared,
        }
    }

    async fn repo_with_lock(exclusive: &[&str], roster: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        if !exclusive.is_empty() {
            let lock = dir.path().join("lock.exclusive");
            tokio::fs::create_dir(&lock).await.unwrap();
            for name in exclusive {
                tokio::fs::write(lock.join(name), b"").await.unwrap();
            }
        }
        if let Some(roster) = roster {
            tokio::fs::write(dir.path().join("lock.roster"), roster)
                .await
                .unwrap();
        }
        dir
    }

    async fn owner(dir: &tempfile::TempDir, pid: u32, env: &BreakLockEnv) -> LockOwner {
        LockOwner::of(dir.path().to_str().unwrap(), pid, env).await
    }

    /// Why `dir`'s lock is left in place after borg process 42 on host `me`
    /// was killed, or `None` when it is free or that borg's own.
    async fn kept_because(dir: &tempfile::TempDir) -> Option<String> {
        match owner(dir, 42, &env_with_host_id("me")).await {
            LockOwner::Unproven(why) => Some(why.to_string()),
            LockOwner::Free | LockOwner::Killed => None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_an_absolute_path_is_a_repository_this_host_can_read() {
        assert_eq!(
            RepoLocation::parse("/srv/borg/r"),
            RepoLocation::Local(PathBuf::from("/srv/borg/r"))
        );
        assert_eq!(
            RepoLocation::parse("file:///srv/borg/r"),
            RepoLocation::Local(PathBuf::from("/srv/borg/r"))
        );
        assert_eq!(
            RepoLocation::parse("ssh://u@h:22/./r"),
            RepoLocation::Remote
        );
        assert_eq!(RepoLocation::parse("u@h:r"), RepoLocation::Remote);
        assert_eq!(RepoLocation::parse("relative/r"), RepoLocation::Remote);
    }

    #[test]
    fn an_exclusive_entry_names_host_pid_and_thread() {
        assert_eq!(
            LockHolder::from_exclusive_entry(OsStr::new("box.example.org@1234.42-1f")),
            Some(LockHolder {
                host_id: "box.example.org@1234".to_owned(),
                pid: 42,
                _thread: 0x1F,
            })
        );
        for bad in ["nodot", "h@1.notapid-0", "h@1.42-nothex", "h@1.42"] {
            assert_eq!(LockHolder::from_exclusive_entry(OsStr::new(bad)), None);
        }
    }

    #[test]
    fn this_host_is_borg_host_id_when_set_and_the_hostname_otherwise() {
        let with_id = ThisHost {
            borg_host_id: Some(OsString::from("mine")),
            hostname: Some(OsString::from("box")),
        };
        assert!(with_id.is("mine"));
        assert!(!with_id.is("box@1"));

        let by_name = ThisHost {
            borg_host_id: None,
            hostname: Some(OsString::from("Box.lan")),
        };
        assert!(by_name.is("box.example.org@1234"));
        assert!(by_name.is("box@1234"));
        assert!(!by_name.is("other.example.org@1234"));
        assert!(!by_name.is("box"));

        let nameless = ThisHost {
            borg_host_id: None,
            hostname: None,
        };
        assert!(!nameless.is("box@1"));
    }

    #[test]
    fn borg_host_id_comes_from_the_child_or_the_environment_it_inherited() {
        assert_eq!(
            ThisHost::of(&env_with_host_id("given")).borg_host_id,
            Some(OsString::from("given"))
        );
        let cleared = BreakLockEnv {
            vars: Vec::new(),
            parent: ParentEnv::Cleared,
        };
        assert_eq!(ThisHost::of(&cleared).borg_host_id, None);
        let inherited = BreakLockEnv::default();
        assert_eq!(
            ThisHost::of(&inherited).borg_host_id,
            std::env::var_os(BORG_HOST_ID)
        );
    }

    #[tokio::test]
    async fn a_remote_repository_is_never_attributed() {
        let owner = LockOwner::of("ssh://u@h:22/./r", 42, &env_with_host_id("me")).await;
        assert!(matches!(owner, LockOwner::Unproven(Unproven::Remote)));
    }

    #[tokio::test]
    async fn a_repository_without_lock_files_is_free() {
        let dir = repo_with_lock(&[], None).await;
        assert!(matches!(
            owner(&dir, 42, &env_with_host_id("me")).await,
            LockOwner::Free
        ));
        assert_eq!(kept_because(&dir).await, None);
    }

    #[tokio::test]
    async fn a_lock_held_only_by_the_killed_borg_is_its_own() {
        let dir = repo_with_lock(
            &["me.42-0"],
            Some(r#"{"exclusive": [["me", 42, 0]], "shared": []}"#),
        )
        .await;
        assert!(matches!(
            owner(&dir, 42, &env_with_host_id("me")).await,
            LockOwner::Killed
        ));
    }

    #[tokio::test]
    async fn a_lock_with_another_holder_is_not_the_killed_borgs() {
        // Another host has the exclusive lock the killed borg was waiting for.
        let dir = repo_with_lock(&["other.7-0"], None).await;
        let why = kept_because(&dir).await;
        assert_eq!(
            why.as_deref(),
            Some("the lock is held by process 7 on other")
        );

        // The same process id on another host is another process.
        let dir = repo_with_lock(&["me.42-0"], Some(r#"{"shared": [["other", 42, 0]]}"#)).await;
        let why = kept_because(&dir).await;
        assert_eq!(
            why.as_deref(),
            Some("the lock is held by process 42 on other")
        );

        // Another process on this host.
        let dir = repo_with_lock(&["me.42-0", "me.43-0"], None).await;
        assert!(matches!(
            owner(&dir, 42, &env_with_host_id("me")).await,
            LockOwner::Unproven(Unproven::HeldByAnother(_))
        ));

        // Every other holder is named.
        let dir = repo_with_lock(&["me.43-0"], Some(r#"{"shared": [["other", 7, 0]]}"#)).await;
        assert_eq!(
            kept_because(&dir).await.as_deref(),
            Some("the lock is held by process 43 on me, process 7 on other")
        );
    }

    #[tokio::test]
    async fn a_shared_lock_alone_is_not_broken() {
        let dir = repo_with_lock(&[], Some(r#"{"shared": [["me", 42, 0]]}"#)).await;
        let why = kept_because(&dir).await;
        assert_eq!(
            why.as_deref(),
            Some("the killed borg held a shared lock only")
        );
    }

    #[tokio::test]
    async fn lock_files_borg_did_not_write_leave_the_lock_alone() {
        let dir = repo_with_lock(&["not-a-holder"], None).await;
        let why = kept_because(&dir).await;
        assert_eq!(
            why.as_deref(),
            Some("lock.exclusive holds an unknown entry not-a-holder")
        );

        let dir = repo_with_lock(&["me.42-0"], Some("not json")).await;
        let why = kept_because(&dir).await;
        assert!(
            why.unwrap()
                .starts_with("lock.roster could not be parsed: ")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_lock_is_left_alone() {
        // `lock.exclusive` as a file, which cannot be listed.
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("lock.exclusive"), b"")
            .await
            .unwrap();
        let why = kept_because(&dir).await;
        assert!(why.unwrap().starts_with("the lock could not be read: "));

        // `lock.roster` as a directory, which cannot be read.
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(dir.path().join("lock.roster"))
            .await
            .unwrap();
        assert!(matches!(
            owner(&dir, 42, &env_with_host_id("me")).await,
            LockOwner::Unproven(Unproven::Unreadable(_))
        ));
    }

    #[test]
    fn a_remote_lock_says_who_releases_it() {
        assert!(Unproven::Remote.to_string().contains("borg serve"));
    }
}
