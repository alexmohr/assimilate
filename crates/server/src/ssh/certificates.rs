// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's own SSH certificate authority, and the certificates it signs.
//!
//! A certificate names the key the agents borrow, one SSH user, and the one
//! command the login may run: `borg serve --append-only` for the repositories
//! it is for. The host enforces all three and the end of its validity, so a
//! certificate cannot do more than the job it was signed for.
//!
//! The authority's private key is stored encrypted in the database, like a
//! repository passphrase. It is never written to `SSH_KEY_DIR` and never
//! loaded into the SSH agent the relay offers to agents: whoever has it can
//! log in to every host that trusts it.

use rand::{Rng as _, rand_core::UnwrapErr, rngs::SysRng};
use shared::{
    crypto::{CryptoError, decrypt_passphrase, encrypt_passphrase},
    provider::RemoteBorg,
    time::{SignedDuration, Timestamp, hours, minutes},
};
use sqlx::PgPool;
use ssh_key::{
    Certificate, PrivateKey, PublicKey,
    certificate::{Builder, CertType},
};

use super::{
    SshError,
    authorized_keys::{self, AuthorizedKeysError},
    keys,
};
use crate::{db, error::ApiError};

/// How long before it is signed a certificate is already valid: how far a
/// host's clock may be behind the server's.
pub const CLOCK_TOLERANCE: SignedDuration = minutes(5);

/// How long an agent's certificate is good for a login. A connection opened
/// in time stays open.
const JOB_VALIDITY: SignedDuration = minutes(5);

/// How long a certificate for the server's own borg is good for: some of
/// its operations log in again and again, hours after they began.
const SERVER_VALIDITY: SignedDuration = hours(24);

/// Why a certificate could not be signed. None of them carries key material.
#[derive(Debug, thiserror::Error)]
pub enum CertificateError {
    /// The authority's key could not be read from or written to the database.
    #[error(transparent)]
    Database(#[from] ApiError),
    /// The authority's stored key does not decrypt.
    #[error("the SSH certificate authority's key could not be used: {0}")]
    Crypto(#[from] CryptoError),
    /// The certificate could not be built or encoded.
    #[error("the SSH certificate could not be signed: {0}")]
    Key(#[from] ssh_key::Error),
    /// A key of the server's could not be read or stored.
    #[error(transparent)]
    Ssh(#[from] SshError),
    /// A repository's path cannot be put in the forced command.
    #[error(transparent)]
    Path(#[from] AuthorizedKeysError),
}

impl From<CertificateError> for ApiError {
    fn from(error: CertificateError) -> Self {
        match error {
            CertificateError::Database(e) => e,
            CertificateError::Crypto(_)
            | CertificateError::Key(_)
            | CertificateError::Ssh(_)
            | CertificateError::Path(_) => Self::Internal(error.to_string()),
        }
    }
}

/// The server's certificate authority.
pub struct Authority(PrivateKey);

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Authority({}, [REDACTED])",
            keys::fingerprint(self.0.public_key())
        )
    }
}

/// Who a certificate is for.
#[derive(Debug, Clone, Copy)]
pub enum Holder<'a> {
    /// An agent, for the logins of its jobs.
    Agent {
        /// The agent's id.
        id: i64,
        /// Its hostname.
        hostname: &'a str,
    },
    /// The server's own borg.
    Server,
    /// The server trying whether a host accepts certificates.
    Check,
}

impl Holder<'_> {
    /// The name the certificate goes by in the host's log.
    fn key_id(self) -> String {
        match self {
            Self::Agent { id, hostname } => format!("assimilate agent {id} ({hostname})"),
            Self::Server => "assimilate server".to_owned(),
            Self::Check => "assimilate connection check".to_owned(),
        }
    }

    fn validity(self) -> SignedDuration {
        match self {
            // A check finds the hosts an agent's certificate would fail on.
            Self::Agent { .. } | Self::Check => JOB_VALIDITY,
            Self::Server => SERVER_VALIDITY,
        }
    }
}

/// What a certificate allows: borg, append-only, on these repositories.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    /// The SSH user it logs in as.
    pub user: &'a str,
    /// The borg the host's provider needs, or `None` for plain `borg`.
    pub remote_borg: Option<RemoteBorg>,
    /// The repositories.
    pub repo_paths: &'a [String],
}

impl Authority {
    /// The authority, created first if the server has none yet.
    ///
    /// # Errors
    ///
    /// Fails if its key cannot be read, decrypted or stored.
    pub async fn load(pool: &PgPool, encryption_key: &[u8; 32]) -> Result<Self, CertificateError> {
        if let Some(authority) = Self::existing(pool, encryption_key).await? {
            return Ok(authority);
        }
        let encrypted = Self::generate()?.encrypted(encryption_key)?;
        let stored = db::ssh_ca::keep_first(pool, &encrypted).await?;
        Self::decrypted(&stored, encryption_key)
    }

    /// The authority, if the server has one yet.
    ///
    /// # Errors
    ///
    /// Fails if its key cannot be read or decrypted.
    pub async fn existing(
        pool: &PgPool,
        encryption_key: &[u8; 32],
    ) -> Result<Option<Self>, CertificateError> {
        db::ssh_ca::get_private_key(pool)
            .await?
            .map(|stored| Self::decrypted(&stored, encryption_key))
            .transpose()
    }

    fn decrypted(stored: &[u8], encryption_key: &[u8; 32]) -> Result<Self, CertificateError> {
        let pem = decrypt_passphrase(stored, encryption_key)?;
        Ok(Self(PrivateKey::from_openssh(&pem)?))
    }

    /// A new authority, not stored yet.
    ///
    /// # Errors
    ///
    /// Fails if no key can be generated.
    pub fn generate() -> Result<Self, CertificateError> {
        let (key, _) = keys::generate()?;
        Ok(Self(key))
    }

    fn encrypted(&self, encryption_key: &[u8; 32]) -> Result<Vec<u8>, CertificateError> {
        let pem = self.0.to_openssh(ssh_key::LineEnding::LF)?;
        Ok(encrypt_passphrase(&pem, encryption_key)?)
    }

    /// Makes this the server's authority in place of the one it has.
    ///
    /// # Errors
    ///
    /// Fails if its key cannot be encrypted or stored; the old one then stays.
    pub async fn store(
        &self,
        pool: &PgPool,
        encryption_key: &[u8; 32],
    ) -> Result<(), CertificateError> {
        db::ssh_ca::replace(pool, &self.encrypted(encryption_key)?).await?;
        Ok(())
    }

    /// The public half, which hosts trust.
    #[must_use]
    pub fn public_key(&self) -> &PublicKey {
        self.0.public_key()
    }

    /// Signs a certificate for `key`, valid from [`CLOCK_TOLERANCE`] ago.
    ///
    /// It always carries the forced command and exactly one user: a
    /// certificate without them would open a shell, or every login.
    ///
    /// # Errors
    ///
    /// Fails for a path that cannot be put in the command, or no path at all.
    pub fn sign(
        &self,
        key: &PublicKey,
        holder: Holder<'_>,
        scope: Scope<'_>,
    ) -> Result<Certificate, CertificateError> {
        self.sign_at(key, holder, scope, Timestamp::now())
    }

    pub(crate) fn sign_at(
        &self,
        key: &PublicKey,
        holder: Holder<'_>,
        scope: Scope<'_>,
        now: Timestamp,
    ) -> Result<Certificate, CertificateError> {
        let command = authorized_keys::forced_command(scope.remote_borg, scope.repo_paths)?;
        let mut rng = UnwrapErr(SysRng);
        let from = unix_secs(now.saturating_sub(CLOCK_TOLERANCE));
        let until = unix_secs(now.saturating_add(holder.validity()));
        let key = key.key_data().clone();
        let mut certificate = Builder::new_with_random_nonce(&mut rng, key, from, until)?;
        certificate
            .serial(rng.next_u64())?
            .key_id(holder.key_id())?
            .cert_type(CertType::User)?
            .valid_principal(scope.user)?
            .critical_option("force-command", command)?;
        Ok(certificate.sign(&self.0)?)
    }
}

fn unix_secs(at: Timestamp) -> u64 {
    u64::try_from(at.unix_secs()).unwrap_or_default()
}

/// When `certificate` stops being good for a login.
#[must_use]
pub fn valid_before(certificate: &Certificate) -> Timestamp {
    i64::try_from(certificate.valid_before())
        .ok()
        .and_then(Timestamp::from_unix_secs)
        .unwrap_or(Timestamp::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::generate_ed25519_key;

    const KEY: [u8; 32] = [7; 32];

    fn scope(paths: &[String]) -> Scope<'_> {
        Scope {
            user: "u123",
            remote_borg: Some(RemoteBorg::HetznerBorg14),
            repo_paths: paths,
        }
    }

    const AGENT: Holder<'static> = Holder::Agent {
        id: 4,
        hostname: "web-01",
    };

    #[test]
    fn a_certificate_allows_one_user_the_append_only_borg_and_nothing_else() {
        let authority = Authority::generate().unwrap();
        let key = generate_ed25519_key();
        let paths = ["./backups/it's".to_owned(), "/srv/b".to_owned()];
        let now = Timestamp::now();

        let certificate = authority
            .sign_at(key.public_key(), AGENT, scope(&paths), now)
            .unwrap();

        assert_eq!(certificate.public_key(), key.public_key().key_data());
        assert_eq!(certificate.cert_type(), CertType::User);
        assert_eq!(certificate.valid_principals(), ["u123".to_owned()]);
        assert_eq!(certificate.key_id(), "assimilate agent 4 (web-01)");
        assert!(certificate.extensions().is_empty());
        let options: Vec<_> = certificate.critical_options().iter().collect();
        let command =
            authorized_keys::forced_command(Some(RemoteBorg::HetznerBorg14), &paths).unwrap();
        assert!(command.starts_with("borg-1.4 serve --append-only --restrict-to-repository "));
        assert_eq!(options, [(&"force-command".to_owned(), &command)]);
        assert_eq!(certificate.valid_after(), unix_secs(now) - 300);
        assert_eq!(certificate.valid_before(), unix_secs(now) + 300);
        let ca = authority.public_key().fingerprint(ssh_key::HashAlg::Sha256);
        certificate.validate_at(unix_secs(now), &[ca]).unwrap();
        let secs = Timestamp::from_unix_secs(now.unix_secs()).unwrap();
        assert_eq!(valid_before(&certificate), secs.saturating_add(minutes(5)));
    }

    #[test]
    fn a_path_that_would_break_out_of_the_command_gets_no_certificate() {
        let authority = Authority::generate().unwrap();
        let key = generate_ed25519_key();
        for path in ["/srv/\"; sh", "/srv/a\nb", "/srv/a\\"] {
            let signed = authority.sign(key.public_key(), AGENT, scope(&[path.to_owned()]));
            assert!(
                matches!(signed, Err(CertificateError::Path(_))),
                "{signed:?}"
            );
        }
        let nothing = authority.sign(key.public_key(), Holder::Server, scope(&[]));
        assert!(matches!(
            nothing,
            Err(CertificateError::Path(AuthorizedKeysError::NoRepositories))
        ));
    }

    #[test]
    fn the_servers_own_certificate_lasts_a_day() {
        let authority = Authority::generate().unwrap();
        let key = generate_ed25519_key();
        let now = Timestamp::now();
        let certificate = authority
            .sign_at(
                key.public_key(),
                Holder::Server,
                scope(&["/srv/a".to_owned()]),
                now,
            )
            .unwrap();
        assert_eq!(certificate.key_id(), "assimilate server");
        let secs = Timestamp::from_unix_secs(now.unix_secs()).unwrap();
        assert_eq!(valid_before(&certificate), secs.saturating_add(hours(24)));
    }

    #[test]
    fn an_authority_never_prints_its_key() {
        let authority = Authority::generate().unwrap();
        let printed = format!("{authority:?}");
        assert!(printed.starts_with("Authority(SHA256:"), "{printed}");
        assert!(printed.ends_with("[REDACTED])"), "{printed}");
    }

    #[test]
    fn a_failure_keeps_its_kind_in_an_answer() {
        let not_found = CertificateError::Database(ApiError::NotFound("x".to_owned()));
        assert!(matches!(ApiError::from(not_found), ApiError::NotFound(_)));
        let crypto = CertificateError::Crypto(CryptoError::DecryptionFailed);
        assert!(matches!(ApiError::from(crypto), ApiError::Internal(_)));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_authority_is_created_once_and_stored_encrypted(pool: PgPool) {
        let (first, second) =
            tokio::join!(Authority::load(&pool, &KEY), Authority::load(&pool, &KEY));
        let first = first.unwrap();
        assert_eq!(first.public_key(), second.unwrap().public_key());

        let stored = db::ssh_ca::get_private_key(&pool).await.unwrap().unwrap();
        let readable = String::from_utf8_lossy(&stored);
        assert!(!readable.contains("OPENSSH"), "stored in the clear");
        let other_key = Authority::load(&pool, &[8; 32]).await;
        assert!(matches!(other_key, Err(CertificateError::Crypto(_))));

        let replacement = Authority::generate().unwrap();
        replacement.store(&pool, &KEY).await.unwrap();
        let loaded = Authority::load(&pool, &KEY).await.unwrap();
        assert_eq!(loaded.public_key(), replacement.public_key());
        assert_ne!(loaded.public_key(), first.public_key());
    }
}
