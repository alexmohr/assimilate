// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which database settings of the server a host uses.
//!
//! Three of them decide what the agent runs or removes: the directories the
//! client programs are started from, a kubeconfig, whose sign-in may be a
//! command, and the directory the dump pipes are created in. A host that
//! does not run the server's hook commands takes these only when they cannot
//! be a way around that: programs and kubeconfigs only root can write, and
//! dump pipes below the agent's own directory. A restore into an `SQLite`
//! file of the host then needs a database that is there already, so it never
//! creates a file in a directory that holds none.

#[cfg(unix)]
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use shared::database::{DEFAULT_DUMP_DIR, DatabaseRuntime, DumpFormat, is_absolute_posix_path};
use shared::{
    database::{DatabaseBackupConfig, DatabaseRestore, DatabaseRuntimes},
    host_policy::{HookPolicy, HostPolicy},
};

use super::PolicyRefusal;
#[cfg(unix)]
use super::trust::{Expect, TrustedOwner, check_path, open_nofollow};

/// The directory the agent keeps its own files in, restored ones included:
/// nothing in it says what the host's admin wants.
#[cfg(unix)]
const AGENT_DIR: &str = "/var/lib/assimilate";

/// What every `SQLite` database file starts with.
#[cfg(unix)]
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Which database settings the agent uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseRules {
    /// The host dumps and restores no databases.
    Off,
    /// Whatever the server sends.
    Any,
    /// Only what cannot run a command of the server's.
    #[cfg(unix)]
    Guarded(Guard),
}

/// What a host that limits hook commands holds the settings against.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    /// Who must own the programs and the kubeconfig.
    owner: TrustedOwner,
    /// The topmost directory whose owner is checked: `/`, or in tests the
    /// directory holding the files they make.
    top: PathBuf,
    /// The directory holding what the agent itself writes.
    agent_dir: PathBuf,
    /// The directory the dump pipes must lie in.
    dump_dir: PathBuf,
}

/// A database setting that is limited.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseSetting {
    PostgresqlPrograms,
    MysqlPrograms,
    MongodbPrograms,
    SqlitePrograms,
    Kubeconfig,
    DumpDir,
    SqliteFile,
}

#[cfg(unix)]
impl fmt::Display for DatabaseSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PostgresqlPrograms => "the PostgreSQL programs directory",
            Self::MysqlPrograms => "the MySQL programs directory",
            Self::MongodbPrograms => "the MongoDB programs directory",
            Self::SqlitePrograms => "the SQLite programs directory",
            Self::Kubeconfig => "the kubeconfig",
            Self::DumpDir => "the dump directory",
            Self::SqliteFile => "the SQLite database to restore",
        })
    }
}

impl DatabaseRules {
    pub fn new(policy: &HostPolicy) -> Self {
        if !policy.database_dumps {
            return Self::Off;
        }
        match policy.hooks {
            HookPolicy::Any => Self::Any,
            #[cfg(unix)]
            HookPolicy::Local | HookPolicy::Off => Self::Guarded(Guard::of_the_host()),
            // Only a Unix host has a policy file to ask for this in.
            #[cfg(not(unix))]
            HookPolicy::Local | HookPolicy::Off => Self::Off,
        }
    }

    /// Whether a backup may dump databases as `config` says.
    ///
    /// # Errors
    ///
    /// Returns the refusal, which names the setting and what is wrong with
    /// it.
    pub async fn check(&self, config: &DatabaseBackupConfig) -> Result<(), PolicyRefusal> {
        self.check_runtimes(&config.runtimes).await?;
        match self {
            Self::Off | Self::Any => Ok(()),
            #[cfg(unix)]
            Self::Guarded(guard) => guard.check_dump_dir(&config.dump_dir),
        }
    }

    /// Whether the databases `runtimes` names may be searched, dumped and
    /// restored into.
    ///
    /// # Errors
    ///
    /// Returns the refusal, which names the setting and what is wrong with
    /// it.
    pub async fn check_runtimes(&self, runtimes: &DatabaseRuntimes) -> Result<(), PolicyRefusal> {
        match self {
            Self::Off => Err(PolicyRefusal::DatabaseDumpsOff),
            #[cfg(unix)]
            Self::Guarded(guard) => guard.check_runtimes(runtimes).await,
            Self::Any => {
                std::future::ready(runtimes).await;
                Ok(())
            }
        }
    }

    /// Whether `restore` may write where it asks to.
    ///
    /// # Errors
    ///
    /// Returns the refusal, which names the file and what is wrong with it.
    pub async fn check_restore(&self, restore: &DatabaseRestore) -> Result<(), PolicyRefusal> {
        match self {
            Self::Off => Err(PolicyRefusal::DatabaseDumpsOff),
            #[cfg(unix)]
            Self::Guarded(guard) => guard.check_restore(restore).await,
            Self::Any => {
                std::future::ready(restore).await;
                Ok(())
            }
        }
    }
}

#[cfg(unix)]
impl Guard {
    fn of_the_host() -> Self {
        Self {
            owner: TrustedOwner::ROOT,
            top: PathBuf::from("/"),
            agent_dir: PathBuf::from(AGENT_DIR),
            dump_dir: PathBuf::from(DEFAULT_DUMP_DIR),
        }
    }

    /// A guard for the files a test makes below `top`.
    #[cfg(test)]
    pub fn below(top: &Path) -> Self {
        Self {
            owner: TrustedOwner::current(),
            top: top.to_owned(),
            agent_dir: top.join("agent"),
            dump_dir: top.join("agent/dumps"),
        }
    }

    async fn check_runtimes(&self, runtimes: &DatabaseRuntimes) -> Result<(), PolicyRefusal> {
        let DatabaseRuntimes {
            kubernetes,
            kubeconfig_path,
            host,
            host_bin_dir,
            host_mysql,
            host_mongodb,
            host_sqlite,
            ..
        } = runtimes;
        let programs = [
            (*host, host_bin_dir, DatabaseSetting::PostgresqlPrograms),
            (
                host_mysql.enabled,
                &host_mysql.bin_dir,
                DatabaseSetting::MysqlPrograms,
            ),
            (
                host_mongodb.enabled,
                &host_mongodb.bin_dir,
                DatabaseSetting::MongodbPrograms,
            ),
            (
                host_sqlite.enabled,
                &host_sqlite.bin_dir,
                DatabaseSetting::SqlitePrograms,
            ),
        ];
        for (used, dir, setting) in programs {
            if let Some(dir) = dir.as_deref().filter(|_| used) {
                self.check_owned(Path::new(dir), Expect::Directory, setting)
                    .await?;
            }
        }
        if let Some(file) = kubeconfig_path.as_deref().filter(|_| *kubernetes) {
            let setting = DatabaseSetting::Kubeconfig;
            self.check_owned(Path::new(file), Expect::File, setting)
                .await?;
        }
        Ok(())
    }

    /// Whether only root decides what `path` is and holds: every directory
    /// on the way to it belongs to root, no one else can write to any, and
    /// none is a symbolic link.
    async fn check_owned(
        &self,
        path: &Path,
        expect: Expect,
        setting: DatabaseSetting,
    ) -> Result<(), PolicyRefusal> {
        let refuse = |problem: String| PolicyRefusal::DatabaseSetting { setting, problem };
        if !is_absolute_posix_path(&path.to_string_lossy()) {
            return Err(refuse(format!(
                "{} is not an absolute path",
                path.display()
            )));
        }
        if path.starts_with(&self.agent_dir) {
            return Err(refuse(format!(
                "{} is among the files the agent writes",
                path.display()
            )));
        }
        let mut expected = expect;
        for part in path.ancestors().take_while(|at| at.starts_with(&self.top)) {
            check_path(part, expected, self.owner)
                .await
                .map_err(|e| refuse(e.to_string()))?;
            expected = Expect::Directory;
        }
        Ok(())
    }

    fn check_dump_dir(&self, dir: &str) -> Result<(), PolicyRefusal> {
        if is_absolute_posix_path(dir) && Path::new(dir).starts_with(&self.dump_dir) {
            return Ok(());
        }
        Err(PolicyRefusal::DatabaseSetting {
            setting: DatabaseSetting::DumpDir,
            problem: format!("{dir} is not {} or below it", self.dump_dir.display()),
        })
    }

    /// The folder above `file` that is a symbolic link, if one is. The folders
    /// belong to the application, which would choose what is overwritten. One that
    /// cannot be looked at keeps the file from being opened as well.
    async fn link_above<'a>(&self, file: &'a Path) -> Option<&'a Path> {
        let above = file.ancestors().skip(1);
        for folder in above.take_while(|at| at.starts_with(&self.top)) {
            let found = tokio::fs::symlink_metadata(folder).await;
            if found.is_ok_and(|found| found.is_symlink()) {
                return Some(folder);
            }
        }
        None
    }

    async fn check_restore(&self, restore: &DatabaseRestore) -> Result<(), PolicyRefusal> {
        let on_host = restore.source.runtime == DatabaseRuntime::Host;
        if !on_host || restore.format != DumpFormat::SqliteSql {
            return Ok(());
        }
        let file = Path::new(&restore.database);
        let problem = if file.starts_with(&self.agent_dir) {
            Some("is among the files the agent writes".to_owned())
        } else if let Some(link) = self.link_above(file).await {
            Some(format!(
                "leads through the symbolic link {}",
                link.display()
            ))
        } else {
            match is_sqlite(file).await {
                Ok(true) => None,
                Ok(false) => Some("is not an SQLite database".to_owned()),
                // What is at the other end is not the database the settings list.
                Err(e) if e.raw_os_error() == Some(nix::libc::ELOOP) => {
                    Some("is a symbolic link".to_owned())
                }
                Err(e) => Some(format!("cannot be read: {e}")),
            }
        };
        problem.map_or(Ok(()), |problem| {
            Err(PolicyRefusal::DatabaseSetting {
                setting: DatabaseSetting::SqliteFile,
                problem: format!("{} {problem}", file.display()),
            })
        })
    }
}

/// Whether `file` starts like an `SQLite` database.
#[cfg(unix)]
async fn is_sqlite(file: &Path) -> std::io::Result<bool> {
    use tokio::io::AsyncReadExt as _;

    let limit = u64::try_from(SQLITE_HEADER.len()).unwrap_or(u64::MAX);
    let mut head = Vec::new();
    let opened = open_nofollow(file).await?;
    opened.take(limit).read_to_end(&mut head).await?;
    Ok(head == SQLITE_HEADER)
}

#[cfg(unix)]
#[cfg(test)]
mod tests;
