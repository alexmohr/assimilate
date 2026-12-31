// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The VAPID key pair web push notifications are signed with.
//!
//! The database is the only place the pair is read from at runtime. The
//! `VAPID_PUBLIC_KEY`/`VAPID_PRIVATE_KEY` environment variables are a one-time
//! bootstrap seed: at startup, if the database holds no pair yet, a complete
//! pair from the environment is copied into it; otherwise a fresh pair is
//! generated. Once the database holds a pair, the environment is ignored, and
//! the pair is replaced only through `PUT /api/notifications/push/vapid-key`.
//!
//! The private key is encrypted under the server's key. Older versions stored
//! it in plaintext; the first start after the upgrade encrypts it.

use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD};
use shared::crypto::{CryptoError, decrypt_passphrase, encrypt_passphrase};

use super::{NotificationError, NotificationService};

/// The `system_settings` key holding the URL-safe base64 private key.
pub const PRIVATE_KEY_SETTING: &str = "vapid_private_key";
/// The `system_settings` key holding the URL-safe base64 public key.
pub const PUBLIC_KEY_SETTING: &str = "vapid_public_key";

/// What a stored private key starts with once it is encrypted. A key in
/// plaintext is URL-safe base64, which has no colon.
const SEALED_PREFIX: &str = "enc:v1:";

/// The private key as `system_settings` holds it.
pub(crate) enum StoredPrivateKey {
    /// Encrypted under the server's key.
    Sealed(Vec<u8>),
    /// In plaintext, as older versions stored it.
    Plain(String),
}

/// A stored value that claims to be encrypted but is not base64.
#[derive(Debug, thiserror::Error)]
#[error("the stored VAPID private key is damaged")]
pub(crate) struct DamagedPrivateKey;

impl std::str::FromStr for StoredPrivateKey {
    type Err = DamagedPrivateKey;

    fn from_str(stored: &str) -> Result<Self, Self::Err> {
        match stored.strip_prefix(SEALED_PREFIX) {
            Some(encoded) => STANDARD
                .decode(encoded)
                .map(Self::Sealed)
                .map_err(|_| DamagedPrivateKey),
            None => Ok(Self::Plain(stored.to_owned())),
        }
    }
}

/// The value to store for an already encrypted private key.
pub(crate) fn sealed_setting(encrypted: &[u8]) -> String {
    format!("{SEALED_PREFIX}{}", STANDARD.encode(encrypted))
}

/// Encrypts `private_key` into the value to store for it.
///
/// # Errors
///
/// Returns [`CryptoError`] if the encryption fails.
pub fn seal(private_key: &str, encryption_key: &[u8; 32]) -> Result<String, CryptoError> {
    encrypt_passphrase(private_key, encryption_key).map(|sealed| sealed_setting(&sealed))
}

/// The private key a stored value holds.
pub(super) fn unseal(stored: &str, encryption_key: &[u8; 32]) -> Result<String, NotificationError> {
    match stored.parse() {
        Ok(StoredPrivateKey::Plain(private_key)) => Ok(private_key),
        Ok(StoredPrivateKey::Sealed(encrypted)) => decrypt_passphrase(&encrypted, encryption_key)
            .map_err(|e| {
                NotificationError::Config(format!(
                    "the stored VAPID private key cannot be decrypted: {e}"
                ))
            }),
        Err(e @ DamagedPrivateKey) => Err(NotificationError::Config(e.to_string())),
    }
}

const PUBLIC_KEY_ENV: &str = "VAPID_PUBLIC_KEY";
const PRIVATE_KEY_ENV: &str = "VAPID_PRIVATE_KEY";

/// What the environment offers to seed an empty database with.
#[derive(PartialEq, Eq)]
pub enum VapidEnvSeed {
    /// Neither variable is set.
    Absent,
    /// Only one of the two variables is set; a lone key cannot sign anything
    /// a browser would accept, so it is ignored.
    Incomplete,
    /// Both keys, trimmed.
    Pair {
        /// URL-safe base64 public key.
        public_key: String,
        /// URL-safe base64 private key.
        private_key: String,
    },
}

impl fmt::Debug for VapidEnvSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("Absent"),
            Self::Incomplete => f.write_str("Incomplete"),
            Self::Pair { .. } => f.write_str("Pair { [REDACTED] }"),
        }
    }
}

impl From<(Option<String>, Option<String>)> for VapidEnvSeed {
    /// Builds the seed from `(public, private)`; a blank value counts as unset.
    fn from((public_key, private_key): (Option<String>, Option<String>)) -> Self {
        let present = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        match (present(public_key), present(private_key)) {
            (Some(public_key), Some(private_key)) => Self::Pair {
                public_key,
                private_key,
            },
            (None, None) => Self::Absent,
            (Some(_), None) | (None, Some(_)) => Self::Incomplete,
        }
    }
}

impl VapidEnvSeed {
    /// Reads `VAPID_PUBLIC_KEY` and `VAPID_PRIVATE_KEY` from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from((
            std::env::var(PUBLIC_KEY_ENV).ok(),
            std::env::var(PRIVATE_KEY_ENV).ok(),
        ))
    }
}

/// A freshly generated pair, URL-safe base64 encoded as browsers expect.
fn generate_pair() -> (String, String) {
    use p256::{ecdsa::SigningKey, elliptic_curve::Generate};
    use rand::{rand_core::UnwrapErr, rngs::SysRng};

    let signing_key = SigningKey::generate_from_rng(&mut UnwrapErr(SysRng));
    let public_bytes = signing_key.verifying_key().to_sec1_point(false);

    let encoder = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    (
        encoder.encode(public_bytes.as_bytes()),
        encoder.encode(signing_key.to_bytes()),
    )
}

impl NotificationService {
    /// Makes sure the database holds a VAPID key pair, seeding it from `seed`
    /// when it holds none yet and generating one when `seed` has no complete pair.
    /// Encrypts a private key an older version stored in plaintext.
    ///
    /// # Errors
    ///
    /// Returns [`NotificationError::Config`] if the database cannot be read or written, or
    /// the private key cannot be encrypted.
    pub async fn ensure_vapid_keys(&self, seed: VapidEnvSeed) -> Result<(), NotificationError> {
        let existing = crate::db::get_setting(&self.pool, PRIVATE_KEY_SETTING)
            .await
            .map_err(|e| NotificationError::Config(format!("DB error: {e}")))?;

        if let Some(stored) = existing {
            if let Ok(StoredPrivateKey::Plain(private_key)) = stored.parse() {
                self.store(&[(PRIVATE_KEY_SETTING, &self.seal(&private_key)?)])
                    .await?;
                tracing::info!("encrypted the VAPID private key stored in plaintext");
            }
            if matches!(seed, VapidEnvSeed::Pair { .. } | VapidEnvSeed::Incomplete) {
                tracing::info!(
                    "ignoring {PUBLIC_KEY_ENV}/{PRIVATE_KEY_ENV}: the database already holds a \
                     VAPID key pair"
                );
            }
            return Ok(());
        }

        let (public_key, private_key) = match seed {
            VapidEnvSeed::Pair {
                public_key,
                private_key,
            } => {
                tracing::info!(
                    "seeding the VAPID key pair from {PUBLIC_KEY_ENV}/{PRIVATE_KEY_ENV}"
                );
                (public_key, private_key)
            }
            VapidEnvSeed::Incomplete => {
                tracing::warn!(
                    "only one of {PUBLIC_KEY_ENV}/{PRIVATE_KEY_ENV} is set; generating a new \
                     VAPID key pair instead"
                );
                generate_pair()
            }
            VapidEnvSeed::Absent => {
                tracing::info!("generating VAPID key pair for web push notifications");
                generate_pair()
            }
        };

        // Both halves in one statement: two servers starting at once against a
        // fresh database can each get past the check above, and separate writes
        // could then interleave into a public key from one pair and a private
        // key from the other. One statement leaves one writer's whole pair.
        self.store(&[
            (PUBLIC_KEY_SETTING, public_key.as_str()),
            (PRIVATE_KEY_SETTING, &self.seal(&private_key)?),
        ])
        .await?;

        tracing::info!("VAPID keys stored in database");
        Ok(())
    }

    fn seal(&self, private_key: &str) -> Result<String, NotificationError> {
        seal(private_key, &self.encryption_key)
            .map_err(|e| NotificationError::Config(format!("encrypting the VAPID key: {e}")))
    }

    async fn store(&self, settings: &[(&str, &str)]) -> Result<(), NotificationError> {
        crate::db::set_settings(&self.pool, settings)
            .await
            .map_err(|e| NotificationError::Config(format!("DB error saving the key pair: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::db;

    fn pair(public_key: &str, private_key: &str) -> VapidEnvSeed {
        VapidEnvSeed::Pair {
            public_key: public_key.to_owned(),
            private_key: private_key.to_owned(),
        }
    }

    /// The stored pair, the private key decrypted: it is never in plaintext.
    async fn stored(pool: &PgPool) -> (Option<String>, Option<String>) {
        let key = crate::test_support::test_notification_service(pool.clone()).encryption_key;
        let private_key = db::get_setting(pool, PRIVATE_KEY_SETTING).await.unwrap();
        (
            db::get_setting(pool, PUBLIC_KEY_SETTING).await.unwrap(),
            private_key.map(|stored| {
                assert!(stored.starts_with(SEALED_PREFIX), "{stored}");
                unseal(&stored, &key).unwrap()
            }),
        )
    }

    #[test]
    fn a_sealed_key_opens_only_with_the_key_it_was_sealed_under() {
        let sealed = seal("private-material", &[1; 32]).unwrap();
        assert!(!sealed.contains("private-material"), "{sealed}");
        assert_eq!(unseal(&sealed, &[1; 32]).unwrap(), "private-material");
        assert_eq!(unseal("still-plain", &[1; 32]).unwrap(), "still-plain");

        let other = unseal(&sealed, &[2; 32]).unwrap_err().to_string();
        assert!(other.contains("cannot be decrypted"), "{other}");
        let damaged = unseal("enc:v1:%", &[1; 32]).unwrap_err().to_string();
        assert!(damaged.contains("is damaged"), "{damaged}");
    }

    #[test]
    fn seed_needs_both_keys() {
        assert_eq!(VapidEnvSeed::from((None, None)), VapidEnvSeed::Absent);
        assert_eq!(
            VapidEnvSeed::from((Some("pub".to_owned()), None)),
            VapidEnvSeed::Incomplete
        );
        assert_eq!(
            VapidEnvSeed::from((None, Some("priv".to_owned()))),
            VapidEnvSeed::Incomplete
        );
        assert_eq!(
            VapidEnvSeed::from((Some(" pub ".to_owned()), Some("priv\n".to_owned()))),
            pair("pub", "priv")
        );
    }

    #[test]
    fn blank_values_count_as_unset() {
        assert_eq!(
            VapidEnvSeed::from((Some("  ".to_owned()), Some(String::new()))),
            VapidEnvSeed::Absent
        );
        assert_eq!(
            VapidEnvSeed::from((Some("pub".to_owned()), Some(" ".to_owned()))),
            VapidEnvSeed::Incomplete
        );
    }

    #[test]
    fn debug_never_shows_a_key() {
        let shown = format!("{:?}", pair("public-material", "private-material"));
        assert!(!shown.contains("material"), "{shown}");
        assert!(shown.contains("[REDACTED]"), "{shown}");
        assert_eq!(format!("{:?}", VapidEnvSeed::Absent), "Absent");
        assert_eq!(format!("{:?}", VapidEnvSeed::Incomplete), "Incomplete");
    }

    #[test]
    fn generated_pairs_are_fresh_and_well_formed() {
        let (public_key, private_key) = generate_pair();
        let decode = |v: &str| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(v)
                .unwrap()
        };
        assert_eq!(decode(&public_key).len(), 65);
        assert_eq!(decode(&private_key).len(), 32);
        assert_ne!(generate_pair().1, private_key);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_empty_database_is_seeded_from_a_complete_env_pair(pool: PgPool) {
        let service = crate::test_support::test_notification_service(pool.clone());
        service
            .ensure_vapid_keys(pair("env-public", "env-private"))
            .await
            .unwrap();
        assert_eq!(
            stored(&pool).await,
            (
                Some("env-public".to_owned()),
                Some("env-private".to_owned())
            )
        );
    }

    /// Two servers starting at once against a fresh database both get past
    /// the "already have a pair" check; what they leave behind must still be
    /// one writer's whole pair, never one's public key with the other's
    /// private key.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn concurrent_first_starts_leave_one_whole_pair(pool: PgPool) {
        let first = crate::test_support::test_notification_service(pool.clone());
        let second = crate::test_support::test_notification_service(pool.clone());
        let (a, b) = tokio::join!(
            first.ensure_vapid_keys(pair("a-public", "a-private")),
            second.ensure_vapid_keys(pair("b-public", "b-private")),
        );
        a.unwrap();
        b.unwrap();

        let whole_a = (Some("a-public".to_owned()), Some("a-private".to_owned()));
        let whole_b = (Some("b-public".to_owned()), Some("b-private".to_owned()));
        let left = stored(&pool).await;
        assert!(left == whole_a || left == whole_b, "{left:?}");
    }

    /// An earlier start that stopped between the two halves left a public key
    /// with no private key; the next start replaces it with a whole pair.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_half_written_pair_is_replaced_whole(pool: PgPool) {
        db::set_setting(&pool, PUBLIC_KEY_SETTING, "orphan-public")
            .await
            .unwrap();
        let service = crate::test_support::test_notification_service(pool.clone());
        service
            .ensure_vapid_keys(pair("env-public", "env-private"))
            .await
            .unwrap();
        assert_eq!(
            stored(&pool).await,
            (
                Some("env-public".to_owned()),
                Some("env-private".to_owned())
            )
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_stored_pair_wins_over_the_environment(pool: PgPool) {
        db::set_setting(&pool, PUBLIC_KEY_SETTING, "db-public")
            .await
            .unwrap();
        db::set_setting(&pool, PRIVATE_KEY_SETTING, "db-private")
            .await
            .unwrap();
        let service = crate::test_support::test_notification_service(pool.clone());
        service
            .ensure_vapid_keys(pair("env-public", "env-private"))
            .await
            .unwrap();
        assert_eq!(
            stored(&pool).await,
            (Some("db-public".to_owned()), Some("db-private".to_owned()))
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_encrypted_key_is_not_written_again(pool: PgPool) {
        let service = crate::test_support::test_notification_service(pool.clone());
        let sealed = service.seal("db-private").unwrap();
        db::set_setting(&pool, PRIVATE_KEY_SETTING, &sealed)
            .await
            .unwrap();
        service
            .ensure_vapid_keys(VapidEnvSeed::Absent)
            .await
            .unwrap();
        let left = db::get_setting(&pool, PRIVATE_KEY_SETTING).await.unwrap();
        assert_eq!(left, Some(sealed));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn without_a_complete_env_pair_a_new_pair_is_generated(pool: PgPool) {
        let service = crate::test_support::test_notification_service(pool.clone());
        service
            .ensure_vapid_keys(VapidEnvSeed::Incomplete)
            .await
            .unwrap();
        let (Some(public_key), Some(private_key)) = stored(&pool).await else {
            panic!("a generated pair must be stored");
        };
        assert_eq!(public_key.len(), 87);
        assert_eq!(private_key.len(), 43);

        // A second start keeps the pair it generated the first time.
        service
            .ensure_vapid_keys(VapidEnvSeed::Absent)
            .await
            .unwrap();
        assert_eq!(stored(&pool).await, (Some(public_key), Some(private_key)));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn without_any_env_keys_an_empty_database_gets_a_generated_pair(pool: PgPool) {
        let service = crate::test_support::test_notification_service(pool.clone());
        service
            .ensure_vapid_keys(VapidEnvSeed::Absent)
            .await
            .unwrap();
        let (Some(public_key), Some(private_key)) = stored(&pool).await else {
            panic!("a generated pair must be stored");
        };
        assert_eq!(public_key.len(), 87);
        assert_eq!(private_key.len(), 43);
    }
}
