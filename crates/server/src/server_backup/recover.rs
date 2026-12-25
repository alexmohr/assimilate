// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Rebuilding the server from one of its backups and the recovery kit.

use std::{collections::HashMap, path::Path};

use shared::server_backup::{ARCHIVE_PREFIX, is_server_backup};
use sqlx::PgPool;

use super::{
    bundle::{self, BundleError, DUMP_FILE, SEALED_FILE},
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
/// be read and holds a server backup, and its newest one.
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
    /// The version of the server that wrote it.
    pub server_version: String,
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

    /// The newest server backup, or `wanted` if it is there. Their names end in
    /// the time they were made, so the newest is the last by name.
    async fn find(&self, wanted: Option<&str>) -> Result<Option<String>, ApiError> {
        let glob = format!("{ARCHIVE_PREFIX}*");
        let args = ["list", "--json", "--glob-archives", &glob, &self.url];
        let output = self.run("borg list failed", &args, None).await?;
        Ok(Listing::parse(&output.stdout)?
            .names()
            .into_iter()
            .filter(|name| is_server_backup(name) && wanted.is_none_or(|wanted| wanted == name))
            .max())
    }
}

/// Looks for the backup asked for in one repository.
async fn look(repo: &KitRepo, wanted: Option<&str>) -> Result<Option<(Opened, String)>, ApiError> {
    let opened = open(repo).await?;
    let archive = opened.find(wanted).await?;
    Ok(archive.map(|archive| (opened, archive)))
}

/// The first of the kit's repositories that holds the backup asked for.
async fn find(
    kit: &KitContents,
    source: &Source,
) -> Result<(Opened, String, String), RecoverError> {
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
            Ok(Some((opened, archive))) => return Ok((opened, repo.name.clone(), archive)),
            Ok(None) => problems.push(format!("{}: no such server backup", repo.name)),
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
    let (repo, repository, archive) = find(kit, source).await?;
    tracing::info!(%repository, %archive, "recovering the server");

    let staging = bundle::staging_dir()?;
    let extracted = format!("{}::{archive}", repo.url);
    let args = ["extract", &extracted, DUMP_FILE, SEALED_FILE];
    repo.run("borg extract failed", &args, Some(staging.path()))
        .await
        .map_err(RecoverError::Extract)?;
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
        server_version: sealed.server_version,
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

        let (_, repository, archive) = find(&kit, &Source::default()).await.ok().unwrap();
        assert_eq!(repository, "offsite");
        assert_eq!(archive, "assimilate-server:2026-12-26T03:15:00");

        let older = source(
            Some("offsite"),
            Some("assimilate-server:2026-12-25T03:15:00"),
        );
        let (_, _, archive) = find(&kit, &older).await.ok().unwrap();
        assert_eq!(archive, "assimilate-server:2026-12-25T03:15:00");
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
