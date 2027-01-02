// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Rebuilding the server from one of its backups and the recovery kit.

use std::{collections::HashMap, path::Path};

use shared::{
    server_backup::{ARCHIVE_PREFIX, is_server_backup},
    time::Timestamp,
};
use sqlx::PgPool;
use tempfile::TempDir;

use super::{
    bundle::{self, Binding, BundleError, DUMP_FILE, SEALED_FILE, SealedServer},
    kit::{KitContents, KitRepo},
    pg::{self, PgConnection, PgToolError, PgTools},
    run_borg,
};
use crate::{
    borg::Borg,
    error::ApiError,
    maintenance::listing::Listing,
    secret_key::{SecretKey, SecretKeyError},
};

/// What to recover from. By default the first repository of the kit that can
/// be read and holds a server backup, and the newest one there that the server
/// wrote under that name.
#[derive(Debug, Clone, Default)]
pub struct Source {
    /// The repository's name.
    pub repository: Option<String>,
    /// The archive's name.
    pub archive: Option<String>,
}

/// A recovered server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// The repository it came from.
    pub repository: String,
    /// The archive it came from.
    pub archive: String,
    /// When the server wrote it.
    pub created_at: Timestamp,
    /// The version of the server that wrote it.
    pub server_version: String,
    /// The archives named like a newer backup that were not taken, and why.
    pub passed_over: Vec<(String, String)>,
    /// The environment variables the old server ran with, for the admin to
    /// compare with the new one's.
    pub settings: Vec<(String, String)>,
}

/// Why the server could not be recovered.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    /// The database already holds something.
    #[error(
        "the database is not empty; recovery only fills an empty one, so that it cannot overwrite \
         a server in use"
    )]
    DatabaseInUse,
    /// The database cannot be reached.
    #[error("could not use the database: {0}")]
    Database(#[from] sqlx::Error),
    /// The kit names no such repository.
    #[error("the recovery kit holds no repository {0:?}; it holds: {1}")]
    UnknownRepository(String, String),
    /// No repository of the kit gave a server backup.
    #[error("no server backup could be read:\n{0}")]
    NoBackup(String),
    /// The secret in the kit is not one a server starts with.
    #[error(transparent)]
    SecretKey(#[from] SecretKeyError),
    /// The key could not be derived from the secret.
    #[error("could not derive the server's key: {0}")]
    Crypto(#[from] shared::crypto::CryptoError),
    /// The archive could not be extracted.
    #[error("could not extract the backup: {0}")]
    Extract(ApiError),
    /// The archive's files do not hold up.
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// The dump could not be restored.
    #[error(transparent)]
    Restore(#[from] PgToolError),
}

/// Whether the database holds any table of its own.
async fn is_empty(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT NOT EXISTS (
               SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
               WHERE c.relkind IN ('r', 'p') AND n.nspname <> 'information_schema'
                 AND n.nspname NOT LIKE 'pg\_%'
           ) AS "empty!""#
    )
    .fetch_one(pool)
    .await
}

/// A repository as borg reaches it from the new server.
struct Opened {
    url: String,
    env: HashMap<String, String>,
    borg: Borg,
}

async fn open(repo: &KitRepo) -> Result<Opened, ApiError> {
    let env = crate::api::helpers::borg_env_for_repo(
        &repo.passphrase,
        repo.repo_id,
        &repo.ssh_host,
        repo.ssh_port,
        repo.ssh_host_key.as_deref(),
        repo.provider,
    )
    .await?;
    Ok(Opened {
        url: shared::types::build_repo_url(
            &repo.ssh_user,
            &repo.ssh_host,
            repo.ssh_port,
            &repo.repo_path,
        ),
        env,
        borg: Borg::new(),
    })
}

impl Opened {
    async fn run(
        &self,
        what: &str,
        args: &[&str],
        dir: Option<&Path>,
    ) -> Result<std::process::Output, ApiError> {
        run_borg(&self.borg, what, &super::args(args), &self.env, dir).await
    }

    /// The archives named like server backups, or `wanted` alone if it is
    /// there. The names end in a time, and the latest comes first.
    async fn find(&self, wanted: Option<&str>) -> Result<Vec<String>, ApiError> {
        let glob = format!("{ARCHIVE_PREFIX}*");
        let args = ["list", "--json", "--glob-archives", &glob, &self.url];
        let output = self.run("borg list failed", &args, None).await?;
        let mut names: Vec<String> = Listing::parse(&output.stdout)?
            .names()
            .into_iter()
            .filter(|name| is_server_backup(name) && wanted.is_none_or(|wanted| wanted == name))
            .collect();
        names.sort_unstable_by(|a, b| b.cmp(a));
        Ok(names)
    }

    async fn extract(&self, archive: &str, file: &str, dir: &Path) -> Result<(), RecoverError> {
        let archive = format!("{}::{archive}", self.url);
        self.run(
            "borg extract failed",
            &["extract", &archive, file],
            Some(dir),
        )
        .await
        .map(drop)
        .map_err(RecoverError::Extract)
    }

    /// Takes the sealed part out of `archive` and opens it.
    async fn open_backup(
        &self,
        archive: &str,
        encryption_key: &[u8; 32],
    ) -> Result<(Backup, Binding), RecoverError> {
        let staging = bundle::staging_dir()?;
        self.extract(archive, SEALED_FILE, staging.path()).await?;
        let sealed = bundle::open(staging.path(), encryption_key).await?;
        let binding = sealed.check_archive(archive)?;
        let backup = Backup {
            archive: archive.to_owned(),
            staging,
            sealed,
        };
        Ok((backup, binding))
    }

    /// The first of `archives`, the latest name first, that the server wrote
    /// under that name, and those passed over before it. Every agent backing up
    /// into the repository can add archives, so a name proves nothing.
    ///
    /// The backups of a server that did not say yet which archive they are for
    /// come after all that do, by the time they were written.
    async fn newest_genuine(
        &self,
        archives: &[String],
        encryption_key: &[u8; 32],
    ) -> Result<(Backup, Vec<(String, BundleError)>), RecoverError> {
        let mut refused = Vec::new();
        let mut unnamed: Option<Backup> = None;
        for archive in archives {
            match self.open_backup(archive, encryption_key).await {
                Ok((backup, Binding::Bound)) => return Ok((backup, refused)),
                Ok((backup, Binding::Unnamed)) => {
                    if unnamed
                        .as_ref()
                        .is_none_or(|newest| newest.sealed.created_at < backup.sealed.created_at)
                    {
                        unnamed = Some(backup);
                    }
                }
                // The server did write this one, so an older one in its place
                // would lose data without need.
                Err(RecoverError::Bundle(error @ BundleError::TooNew(_))) => {
                    return Err(error.into());
                }
                Err(RecoverError::Bundle(error)) => {
                    tracing::warn!(%archive, %error, "not a backup the server wrote");
                    refused.push((archive.clone(), error));
                }
                Err(error) => return Err(error),
            }
        }
        match unnamed {
            Some(backup) => Ok((backup, refused)),
            None => Err(RecoverError::NoBackup(
                refused
                    .iter()
                    .map(|(archive, error)| format!("{archive}: {error}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
        }
    }
}

/// A backup whose sealed part was opened.
struct Backup {
    archive: String,
    staging: TempDir,
    sealed: SealedServer,
}

/// Looks for the backup asked for in one repository.
async fn look(repo: &KitRepo, wanted: Option<&str>) -> Result<(Opened, Vec<String>), ApiError> {
    let opened = open(repo).await?;
    let archives = opened.find(wanted).await?;
    Ok((opened, archives))
}

/// The first of the kit's repositories that holds the backup asked for, and
/// what is named like it there, the latest first.
async fn find(
    kit: &KitContents,
    source: &Source,
) -> Result<(Opened, String, Vec<String>), RecoverError> {
    let asked: Vec<&KitRepo> = kit
        .repos
        .iter()
        .filter(|repo| {
            source
                .repository
                .as_ref()
                .is_none_or(|name| *name == repo.name)
        })
        .collect();
    if let (true, Some(name)) = (asked.is_empty(), &source.repository) {
        let names: Vec<&str> = kit.repos.iter().map(|repo| repo.name.as_str()).collect();
        return Err(RecoverError::UnknownRepository(
            name.clone(),
            names.join(", "),
        ));
    }
    let mut problems = Vec::new();
    for repo in asked {
        match look(repo, source.archive.as_deref()).await {
            Ok((_, archives)) if archives.is_empty() => {
                problems.push(format!("{}: no such server backup", repo.name));
            }
            Ok((opened, archives)) => return Ok((opened, repo.name.clone(), archives)),
            Err(error) => problems.push(format!("{}: {error}", repo.name)),
        }
    }
    Err(RecoverError::NoBackup(problems.join("\n")))
}

/// Fills the empty database behind `pool` and `key_dir` from a server backup.
///
/// The keys are put in place first and the database, all of it or nothing,
/// last. So whatever fails, it can be run again.
///
/// # Errors
///
/// Returns a [`RecoverError`] saying what is in the way.
pub async fn recover(
    pool: &PgPool,
    kit: &KitContents,
    source: &Source,
    key_dir: &Path,
) -> Result<Recovered, RecoverError> {
    let secret = SecretKey::new(kit.secret_key.clone())?;
    let encryption_key = shared::crypto::derive_key(secret.as_bytes())?;
    if !is_empty(pool).await? {
        return Err(RecoverError::DatabaseInUse);
    }
    let (repo, repository, archives) = find(kit, source).await?;
    let (backup, refused) = repo.newest_genuine(&archives, &encryption_key).await?;
    let Backup {
        archive, staging, ..
    } = backup;
    tracing::info!(%repository, %archive, "recovering the server");

    repo.extract(&archive, DUMP_FILE, staging.path()).await?;
    let sealed = bundle::unseal(staging.path(), &encryption_key).await?;
    sealed.install_keys(key_dir).await?;
    let tools = PgTools::from_env(pg::server_major(pool).await?);
    let connection = PgConnection::of(&pool.connect_options());
    tools
        .restore(&connection, &staging.path().join(DUMP_FILE))
        .await?;
    Ok(Recovered {
        repository,
        archive,
        created_at: sealed.created_at,
        server_version: sealed.server_version,
        passed_over: refused
            .into_iter()
            .map(|(archive, error)| (archive, error.to_string()))
            .collect(),
        settings: sealed.settings.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{borg::acquire_test_binary_gate, test_support::install_fake_borg};

    fn kit(names: &[&str]) -> KitContents {
        KitContents {
            secret_key: "0123456789abcdef".repeat(4),
            repos: names
                .iter()
                .map(|name| KitRepo {
                    repo_id: 1,
                    name: (*name).to_owned(),
                    ssh_user: "borg".to_owned(),
                    ssh_host: format!("{name}.local"),
                    ssh_port: 22,
                    repo_path: "/srv/repo".to_owned(),
                    ssh_host_key: None,
                    provider: shared::provider::HostProvider::default(),
                    passphrase: "secret".to_owned(),
                })
                .collect(),
        }
    }

    /// Lists two server backups and an agent's archive, except in the
    /// repository on `broken.local`.
    const LISTING: &str = r#"#!/bin/sh
case "$*" in
*broken.local*) echo "Connection refused" >&2; exit 2 ;;
*) echo '{"archives":[
  {"name":"assimilate-server:2026-12-26T03:15:00","id":"b"},
  {"name":"web-1-s3-2026-12-27T03:15:00","id":"c"},
  {"name":"assimilate-server:2026-12-25T03:15:00","id":"a"}]}' ;;
esac
"#;

    fn source(repository: Option<&str>, archive: Option<&str>) -> Source {
        Source {
            repository: repository.map(str::to_owned),
            archive: archive.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn the_newest_backup_of_the_first_readable_repository_is_taken() {
        let _gate = acquire_test_binary_gate().await;
        let (_dir, _borg) = install_fake_borg(LISTING).await;
        let kit = kit(&["broken", "offsite"]);

        let (_, repository, archives) = find(&kit, &Source::default()).await.ok().unwrap();
        assert_eq!(repository, "offsite");
        assert_eq!(
            archives,
            [
                "assimilate-server:2026-12-26T03:15:00",
                "assimilate-server:2026-12-25T03:15:00"
            ]
        );

        let older = source(
            Some("offsite"),
            Some("assimilate-server:2026-12-25T03:15:00"),
        );
        let (_, _, archives) = find(&kit, &older).await.ok().unwrap();
        assert_eq!(archives, ["assimilate-server:2026-12-25T03:15:00"]);
    }

    const KEY: [u8; 32] = [7; 32];
    const REAL: &str = "assimilate-server:2026-12-26T03:15:00";
    const OLDER: &str = "assimilate-server:2026-12-25T03:15:00";
    const FORGED: &str = "assimilate-server:9999-01-01T00:00:00";

    /// Extracts `server.enc` from what lies under the archive's name in the
    /// directory of the program itself, and fails without it.
    const EXTRACT: &str = r#"#!/bin/sh
cp "$(dirname "$0")/${2##*::}" server.enc || exit 2
"#;

    /// The sealed part a server writes for `archive`, or for none if it is
    /// older than that, on `day` of December.
    fn sealed(archive: Option<&str>, day: u8, format: u32) -> Vec<u8> {
        let json = serde_json::json!({
            "format": format,
            "server_version": "9.9.9",
            "created_at": format!("2026-12-{day:02}T03:15:00Z"),
            "archive_name": archive,
            "dump_sha256": "",
            "settings": {},
            "keys": [],
        });
        shared::crypto::encrypt_passphrase(&json.to_string(), &KEY).unwrap()
    }

    /// Which of the archives, given by name with their sealed parts, is taken.
    async fn chosen(
        archives: &[(&str, Vec<u8>)],
    ) -> Result<(String, Vec<(String, BundleError)>), RecoverError> {
        let _gate = acquire_test_binary_gate().await;
        let (dir, _borg) = install_fake_borg(EXTRACT).await;
        for (name, sealed) in archives {
            tokio::fs::write(dir.path().join(name), sealed)
                .await
                .unwrap();
        }
        let names: Vec<String> = archives
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        let repo = kit(&["offsite"]).repos.remove(0);
        let opened = open(&repo).await.unwrap();
        let (backup, refused) = opened.newest_genuine(&names, &KEY).await?;
        Ok((backup.archive, refused))
    }

    #[tokio::test]
    async fn an_old_backup_under_a_newer_name_is_passed_over() {
        let (archive, refused) = chosen(&[
            (FORGED, sealed(Some(OLDER), 25, 1)),
            (
                "assimilate-server:2027-01-01T00:00:00",
                b"no backup".to_vec(),
            ),
            (REAL, sealed(Some(REAL), 26, 1)),
            (OLDER, sealed(Some(OLDER), 25, 1)),
        ])
        .await
        .unwrap();

        assert_eq!(archive, REAL);
        assert!(
            matches!(
                refused.as_slice(),
                [(first, BundleError::OtherArchive(own)), (_, BundleError::Crypto(_))]
                    if first == FORGED && own == OLDER
            ),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn backups_that_do_not_say_their_name_go_by_when_they_were_written() {
        // The forged one is a copy of the older one.
        let unnamed = [
            (FORGED, sealed(None, 25, 1)),
            (REAL, sealed(None, 26, 1)),
            (OLDER, sealed(None, 25, 1)),
        ];
        assert_eq!(chosen(&unnamed).await.unwrap().0, REAL);

        // One that says its name comes before any that does not.
        let mixed = [
            (FORGED, sealed(None, 26, 1)),
            (OLDER, sealed(Some(OLDER), 25, 1)),
        ];
        assert_eq!(chosen(&mixed).await.unwrap().0, OLDER);
    }

    #[tokio::test]
    async fn what_keeps_every_backup_from_being_used_is_said() {
        let error = chosen(&[(FORGED, sealed(Some(OLDER), 25, 1))])
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(FORGED) && error.contains(OLDER), "{error}");

        // Neither a newer server's backup nor one that cannot be read makes
        // way for an older one.
        let older = (OLDER, sealed(Some(OLDER), 25, 1));
        let error = chosen(&[(REAL, sealed(Some(REAL), 26, 99)), older.clone()])
            .await
            .unwrap_err();
        assert!(
            matches!(error, RecoverError::Bundle(BundleError::TooNew(_))),
            "{error}"
        );
        let _gate = acquire_test_binary_gate().await;
        let (_dir, _borg) = install_fake_borg(EXTRACT).await;
        let opened = open(&kit(&["offsite"]).repos.remove(0)).await.unwrap();
        let error = opened
            .newest_genuine(&[REAL.to_owned(), OLDER.to_owned()], &KEY)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, RecoverError::Extract(_)), "{error}");
    }

    #[tokio::test]
    async fn what_kept_a_backup_from_being_found_is_said() {
        let _gate = acquire_test_binary_gate().await;
        let (_dir, _borg) = install_fake_borg(LISTING).await;
        let kit = kit(&["broken", "offsite"]);
        let error = async |source| find(&kit, &source).await.err().unwrap().to_string();

        let unknown = error(source(Some("other"), None)).await;
        assert!(unknown.contains("broken, offsite"), "{unknown}");
        let missing = error(source(None, Some("web-1-s3-2026-12-27T03:15:00"))).await;
        assert!(
            missing.contains("offsite: no such server backup"),
            "{missing}"
        );
        assert!(missing.contains("broken: "), "{missing}");
    }
}
