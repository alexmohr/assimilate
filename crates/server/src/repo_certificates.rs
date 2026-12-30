// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Certificates for the server's own borg.
//!
//! A login that takes certificates no longer accepts the key the agents use
//! without one, and the server's borg uses that key too, except for
//! maintenance. So each environment built for borg names a certificate for
//! its one repository. The file is not a secret: it is of use only together
//! with the key, and the relay never signs with it for an agent.

use std::{collections::HashMap, path::PathBuf};

use sqlx::PgPool;

use crate::{
    db,
    error::ApiError,
    ssh::{
        self,
        certificates::{Authority, CertificateError, Holder, Scope},
        keys,
    },
};

/// Has borg in `env` log in to repository `repo_id` with a certificate, if
/// its login takes them.
///
/// # Errors
///
/// Returns an error if the certificate cannot be signed or written.
pub async fn authorize(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    env: &mut HashMap<String, String>,
) -> Result<(), ApiError> {
    if !db::append_only::repo_uses_certificates(pool, repo_id).await? {
        return Ok(());
    }
    let repo = db::get_repo_with_passphrase(pool, repo_id).await?;
    let scope = Scope {
        user: &repo.ssh_user,
        remote_borg: repo.provider.defaults().remote_borg,
        repo_paths: std::slice::from_ref(&repo.repo_path),
    };
    issue(
        pool,
        encryption_key,
        scope,
        &ssh::repo_certificate_name(repo_id),
        env,
    )
    .await?;
    Ok(())
}

/// A certificate for a repository that is not stored yet, written for as long
/// as it is being added.
#[must_use]
pub struct ForNewRepository(Option<PathBuf>);

impl ForNewRepository {
    /// Has borg in `env` log in with a certificate for the repository at
    /// `repo_path`, if the login takes them. Remove it with [`Self::remove`].
    ///
    /// # Errors
    ///
    /// Returns an error if the certificate cannot be signed or written.
    pub async fn authorize(
        pool: &PgPool,
        encryption_key: &[u8; 32],
        (ssh_host, ssh_user, repo_path): (&str, &str, &str),
        env: &mut HashMap<String, String>,
    ) -> Result<Self, ApiError> {
        let Some(host) = db::repo_hosts::find_repo_host_by_name(pool, ssh_host).await? else {
            return Ok(Self(None));
        };
        let login = db::append_only::get_login(pool, host.id, ssh_user).await?;
        if !login.is_some_and(|login| login.certificates) {
            return Ok(Self(None));
        }
        let scope = Scope {
            user: ssh_user,
            remote_borg: host.provider.defaults().remote_borg,
            repo_paths: &[repo_path.to_owned()],
        };
        let name = format!(
            "new-{}-cert.pub",
            crate::api::helpers::generate_random_hex(8)
        );
        issue(pool, encryption_key, scope, &name, env)
            .await
            .map(|path| Self(Some(path)))
    }

    /// Removes the file, once borg is done with it.
    pub async fn remove(self) {
        if let Some(path) = self.0 {
            ssh::remove_repo_file(&path).await;
        }
    }
}

/// Signs a certificate for `scope`, writes it as `name` and has borg in `env`
/// use it. Returns where it is.
async fn issue(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    scope: Scope<'_>,
    name: &str,
    env: &mut HashMap<String, String>,
) -> Result<PathBuf, ApiError> {
    let path = write(pool, encryption_key, scope, name)
        .await
        .map_err(ApiError::from)?;
    let rsh = env.remove("BORG_RSH").unwrap_or_else(shared::ssh::borg_rsh);
    env.insert(
        "BORG_RSH".to_owned(),
        shared::ssh::with_certificate(&rsh, &path),
    );
    Ok(path)
}

async fn write(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    scope: Scope<'_>,
    name: &str,
) -> Result<PathBuf, CertificateError> {
    let certificate = Authority::load(pool, encryption_key).await?.sign(
        &keys::read_backup_public_key().await?,
        Holder::Server,
        scope,
    )?;
    let text = format!("{}\n", certificate.to_openssh()?);
    Ok(ssh::write_repo_file(name, &text).await?)
}

#[cfg(test)]
mod tests {
    use ssh_key::Certificate;

    use super::*;
    use crate::ssh::TEST_KEY_DIR;

    const KEY: [u8; 32] = [9; 32];

    /// The certificate borg in `env` is told to use.
    async fn certificate(env: &HashMap<String, String>) -> Option<Certificate> {
        let rsh = env.get("BORG_RSH")?;
        let (_, path) = rsh.split_once("CertificateFile=")?;
        let text = tokio::fs::read_to_string(path).await.ok()?;
        Certificate::from_openssh(text.trim()).ok()
    }

    fn command(certificate: &Certificate) -> String {
        let options = certificate.critical_options();
        options.get("force-command").unwrap().clone()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn borg_gets_a_certificate_only_where_the_login_takes_them(pool: PgPool) {
        let keys = tempfile::tempdir().unwrap();
        let key = crate::test_support::generate_ed25519_key();
        let public = key.public_key().to_openssh().unwrap();
        tokio::fs::write(keys.path().join("id_ed25519.pub"), public)
            .await
            .unwrap();
        let params = db::InsertRepoParams {
            name: "vault",
            repo_path: "/srv/vault",
            ssh_user: "borg",
            ssh_host: "vault.lan",
            ssh_port: 22,
            passphrase_encrypted: b"encrypted",
            compression: "lz4",
            encryption: "repokey",
            owner_id: None,
            sync_schedule: None,
        };
        let repo = db::insert_repo(&pool, &params).await.unwrap();
        let new = ("vault.lan", "borg", "/srv/new");
        let elsewhere = ("other.lan", "borg", "/srv/new");

        TEST_KEY_DIR
            .scope(keys.path().to_owned(), async {
                let mut env = HashMap::new();
                authorize(&pool, &KEY, repo.id, &mut env).await.unwrap();
                for location in [new, elsewhere] {
                    let none = ForNewRepository::authorize(&pool, &KEY, location, &mut env).await;
                    none.unwrap().remove().await;
                }
                assert!(env.is_empty(), "{env:?}");

                db::append_only::upsert_login(&pool, repo.repo_host_id, "borg")
                    .await
                    .unwrap();
                db::append_only::set_certificates(&pool, repo.repo_host_id, "borg", true)
                    .await
                    .unwrap();
                authorize(&pool, &KEY, repo.id, &mut env).await.unwrap();
                let signed = certificate(&env).await.unwrap();
                assert!(command(&signed).ends_with("--restrict-to-repository '/srv/vault'"));
                assert_eq!(signed.valid_principals(), ["borg"]);

                let mut env = HashMap::from([("BORG_RSH".to_owned(), "ssh -p 1".to_owned())]);
                let added = ForNewRepository::authorize(&pool, &KEY, new, &mut env).await;
                let rsh = env.get("BORG_RSH").unwrap();
                assert!(rsh.starts_with("ssh -p 1 -o CertificateFile="), "{rsh}");
                let signed = certificate(&env).await.unwrap();
                assert!(command(&signed).ends_with("--restrict-to-repository '/srv/new'"));
                added.unwrap().remove().await;
                assert!(certificate(&env).await.is_none(), "the file is removed");

                let unusable = ("vault.lan", "borg", "/srv/\"new");
                let mut env = HashMap::new();
                let refused = ForNewRepository::authorize(&pool, &KEY, unusable, &mut env).await;
                assert!(refused.is_err() && env.is_empty(), "{env:?}");
            })
            .await;
    }
}
