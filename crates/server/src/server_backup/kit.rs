// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The recovery kit: what a fresh server needs to open the server backups,
//! sealed with a passphrase only the admin knows.
//!
//! The backups hold neither the server's secret key nor their repository's
//! passphrase in a form anyone could read without that key, so both have to be
//! kept somewhere else. The kit is a small text file for that place.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{
    crypto, provider::HostProvider, server_backup::MIN_RECOVERY_PASSPHRASE_CHARS, time::Timestamp,
};
use sqlx::PgPool;

use crate::{db, error::ApiError, secret_key::SecretKey};

/// The kit layout this version writes, and the newest it reads.
const FORMAT: u32 = 1;

/// How much work a guess at the recovery passphrase takes: 2 to this power
/// rounds of bcrypt, about a second.
pub const KDF_COST: u32 = 14;

/// A repository the server backs itself up into, with what it takes to open it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitRepo {
    /// Repository ID.
    pub repo_id: i64,
    /// Repository name.
    pub name: String,
    /// SSH user.
    pub ssh_user: String,
    /// SSH host.
    pub ssh_host: String,
    /// SSH port.
    pub ssh_port: u16,
    /// Path on the host.
    pub repo_path: String,
    /// The host's pinned SSH key.
    pub ssh_host_key: Option<String>,
    /// What kind of host it is.
    pub provider: HostProvider,
    /// The repository's passphrase.
    pub passphrase: String,
}

shared::redacted_debug!(struct KitRepo {
    repo_id,
    name,
    ssh_user,
    ssh_host,
    ssh_port,
    repo_path,
    ssh_host_key,
    provider,
    passphrase: _,
});

/// The secrets a kit protects.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitContents {
    /// `ASSIMILATE_SECRET_KEY`.
    pub secret_key: String,
    /// The repositories the server backs itself up into.
    pub repos: Vec<KitRepo>,
}

shared::redacted_debug!(struct KitContents { secret_key: _, repos });

/// How the key that opens a kit comes from the recovery passphrase.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "algorithm", rename_all = "kebab-case")]
enum Kdf {
    /// bcrypt over the passphrase's SHA-256 digest, which bcrypt does not cut
    /// off after 72 bytes as it would a long passphrase; HKDF then makes a key
    /// of it.
    BcryptSha256 { cost: u32, salt: String },
}

/// The kit file.
#[derive(Debug, Serialize, Deserialize)]
struct KitFile {
    /// What the file is, for whoever finds it.
    about: String,
    format: u32,
    created_at: Timestamp,
    server_version: String,
    kdf: Kdf,
    sealed: String,
}

/// Why a kit cannot be sealed or opened.
#[derive(Debug, thiserror::Error)]
pub enum KitError {
    /// The passphrase is too easy to guess.
    #[error(
        "the recovery passphrase must be at least {MIN_RECOVERY_PASSPHRASE_CHARS} characters long"
    )]
    WeakPassphrase,
    /// The text is not a recovery kit.
    #[error("this is not a recovery kit, or it is damaged")]
    Malformed,
    /// The kit is from a newer server.
    #[error("this recovery kit was exported by a newer version of the server ({0})")]
    TooNew(String),
    /// The passphrase does not open the kit.
    #[error("the recovery passphrase does not open this kit")]
    WrongPassphrase,
    /// The key could not be derived.
    #[error("could not derive the key: {0}")]
    Kdf(#[from] bcrypt::BcryptError),
    /// Encryption failed.
    #[error("could not encrypt the kit: {0}")]
    Crypto(#[from] crypto::CryptoError),
    /// The contents could not be written as JSON.
    #[error("could not write the kit: {0}")]
    Json(#[from] serde_json::Error),
}

impl Kdf {
    fn derive(&self, passphrase: &str) -> Result<[u8; 32], KitError> {
        let Self::BcryptSha256 { cost, salt } = self;
        let salt: [u8; 16] = BASE64
            .decode(salt)
            .ok()
            .and_then(|salt| salt.try_into().ok())
            .ok_or(KitError::Malformed)?;
        let digest = hex::encode(Sha256::digest(passphrase.as_bytes()));
        let hash = bcrypt::hash_with_salt(digest, *cost, salt)?;
        Ok(crypto::derive_key(hash.to_string().as_bytes())?)
    }
}

/// Seals `contents` with `passphrase` into the text of a kit file. Takes about
/// a second at [`KDF_COST`], so keep it off the async executor.
///
/// # Errors
///
/// Returns [`KitError::WeakPassphrase`] for a passphrase that is too short, and
/// another [`KitError`] if the encryption fails.
pub fn seal(contents: &KitContents, passphrase: &str, cost: u32) -> Result<String, KitError> {
    if passphrase.trim().chars().count() < MIN_RECOVERY_PASSPHRASE_CHARS {
        return Err(KitError::WeakPassphrase);
    }
    let kdf = Kdf::BcryptSha256 {
        cost,
        salt: BASE64.encode(rand::random::<[u8; 16]>()),
    };
    let key = kdf.derive(passphrase)?;
    let sealed = crypto::encrypt_passphrase(&serde_json::to_string(contents)?, &key)?;
    let file = KitFile {
        about: "Assimilate recovery kit. Together with its passphrase and a server backup it \
                rebuilds the server; keep it away from both."
            .to_owned(),
        format: FORMAT,
        created_at: Timestamp::now(),
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        kdf,
        sealed: BASE64.encode(sealed),
    };
    Ok(serde_json::to_string_pretty(&file)?)
}

/// Opens the kit file `text` with `passphrase`. As slow as [`seal`].
///
/// # Errors
///
/// Returns a [`KitError`] saying whether the text or the passphrase is wrong.
pub fn open(text: &str, passphrase: &str) -> Result<KitContents, KitError> {
    let file: KitFile = serde_json::from_str(text).map_err(|_| KitError::Malformed)?;
    if file.format > FORMAT {
        return Err(KitError::TooNew(file.server_version));
    }
    let key = file.kdf.derive(passphrase)?;
    let sealed = BASE64
        .decode(&file.sealed)
        .map_err(|_| KitError::Malformed)?;
    let contents =
        crypto::decrypt_passphrase(&sealed, &key).map_err(|_| KitError::WrongPassphrase)?;
    serde_json::from_str(&contents).map_err(|_| KitError::Malformed)
}

/// What a kit exported now would hold: the secret key and the chosen
/// repositories.
///
/// # Errors
///
/// Returns an [`ApiError`] if a repository cannot be read or its passphrase
/// not be decrypted.
pub async fn contents(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    secret_key: &SecretKey,
    repo_ids: &[i64],
) -> Result<KitContents, ApiError> {
    let mut repos = Vec::with_capacity(repo_ids.len());
    for &repo_id in repo_ids {
        let repo = db::get_repo_with_passphrase(pool, repo_id).await?;
        repos.push(KitRepo {
            repo_id,
            name: repo.name,
            ssh_user: repo.ssh_user,
            ssh_host: repo.ssh_host,
            ssh_port: u16::try_from(repo.ssh_port).unwrap_or(22),
            repo_path: repo.repo_path,
            ssh_host_key: repo.ssh_host_key,
            provider: repo.provider,
            passphrase: crypto::decrypt_passphrase(&repo.passphrase_encrypted, encryption_key)?,
        });
    }
    Ok(KitContents {
        secret_key: secret_key.as_str().to_owned(),
        repos,
    })
}

/// A digest that changes whenever a kit exported earlier would no longer do.
/// Keyed with `encryption_key`, so the stored value tells nothing about the
/// secrets that went in. A repository's name does not matter to it.
#[must_use]
pub fn fingerprint(contents: &KitContents, encryption_key: &[u8; 32]) -> Vec<u8> {
    let mut repos: Vec<&KitRepo> = contents.repos.iter().collect();
    repos.sort_by_key(|repo| repo.repo_id);
    let mut digest = Sha256::new_with_prefix(encryption_key);
    let fields = repos.into_iter().flat_map(|repo| {
        [
            repo.ssh_user.as_str(),
            &repo.ssh_host,
            &repo.repo_path,
            &repo.passphrase,
            repo.ssh_host_key.as_deref().unwrap_or_default(),
        ]
        .map(str::to_owned)
        .into_iter()
        .chain([repo.ssh_port.to_string()])
    });
    for field in fields {
        digest.update(Sha256::digest(field.as_bytes()));
    }
    digest.finalize().to_vec()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The least work bcrypt takes, so that tests are quick.
    pub(crate) const TEST_COST: u32 = 4;
    const PASSPHRASE: &str = "correct horse battery staple";

    fn contents() -> KitContents {
        KitContents {
            secret_key: "0123456789abcdef0123456789abcdef".to_owned(),
            repos: vec![KitRepo {
                repo_id: 7,
                name: "offsite".to_owned(),
                ssh_user: "borg".to_owned(),
                ssh_host: "nas.local".to_owned(),
                ssh_port: 22,
                repo_path: "/srv/server".to_owned(),
                ssh_host_key: Some("ssh-ed25519 AAAA".to_owned()),
                provider: HostProvider::default(),
                passphrase: "repo-secret".to_owned(),
            }],
        }
    }

    #[test]
    fn a_kit_opens_with_its_passphrase_only_and_shows_no_secret() {
        let kit = seal(&contents(), PASSPHRASE, TEST_COST).unwrap();

        assert!(!kit.contains("0123456789abcdef"));
        assert!(!kit.contains("repo-secret"));
        assert!(!kit.contains("nas.local"));
        assert_eq!(open(&kit, PASSPHRASE).unwrap(), contents());
        assert!(matches!(
            open(&kit, "correct horse battery stable"),
            Err(KitError::WrongPassphrase)
        ));
    }

    #[test]
    fn every_character_of_a_long_passphrase_counts() {
        let long = "x".repeat(100);
        let kit = seal(&contents(), &format!("{long}1"), TEST_COST).unwrap();
        assert!(matches!(
            open(&kit, &format!("{long}2")),
            Err(KitError::WrongPassphrase)
        ));
    }

    #[test]
    fn a_short_passphrase_is_refused() {
        let padded = format!("{}short", " ".repeat(20));
        for passphrase in ["", "fifteen letters", padded.as_str()] {
            assert!(matches!(
                seal(&contents(), passphrase, TEST_COST),
                Err(KitError::WeakPassphrase)
            ));
        }
    }

    #[test]
    fn a_text_that_is_no_usable_kit_is_refused() {
        let kit = seal(&contents(), PASSPHRASE, TEST_COST).unwrap();
        let changed = |key: &str, value: serde_json::Value| {
            let mut kit: serde_json::Value = serde_json::from_str(&kit).unwrap();
            *kit.get_mut(key).unwrap() = value;
            kit.to_string()
        };
        assert!(matches!(open("{}", PASSPHRASE), Err(KitError::Malformed)));
        assert!(matches!(
            open(&changed("format", 2.into()), PASSPHRASE),
            Err(KitError::TooNew(_))
        ));
        assert!(matches!(
            open(&changed("sealed", "%".into()), PASSPHRASE),
            Err(KitError::Malformed)
        ));
        for (cost, salt) in [(4, "c2hvcnQ="), (4, "%")] {
            let kdf = serde_json::json!({
                "algorithm": "bcrypt-sha256", "cost": cost, "salt": salt
            });
            assert!(matches!(
                open(&changed("kdf", kdf), PASSPHRASE),
                Err(KitError::Malformed)
            ));
        }
        let kdf = serde_json::json!({
            "algorithm": "bcrypt-sha256", "cost": 99, "salt": BASE64.encode([0; 16])
        });
        assert!(matches!(
            open(&changed("kdf", kdf), PASSPHRASE),
            Err(KitError::Kdf(_))
        ));
    }

    #[test]
    fn sealed_contents_of_another_kind_are_refused() {
        let kit = seal(&contents(), PASSPHRASE, TEST_COST).unwrap();
        let mut file: KitFile = serde_json::from_str(&kit).unwrap();
        let key = file.kdf.derive(PASSPHRASE).unwrap();
        file.sealed = BASE64.encode(crypto::encrypt_passphrase("[]", &key).unwrap());
        let kit = serde_json::to_string(&file).unwrap();
        assert!(matches!(open(&kit, PASSPHRASE), Err(KitError::Malformed)));
    }

    #[test]
    fn the_fingerprint_changes_with_what_recovery_needs_and_nothing_else() {
        let key = [1; 32];
        let before = fingerprint(&contents(), &key);

        let mut renamed = contents();
        renamed.repos.first_mut().unwrap().name = "renamed".to_owned();
        assert_eq!(fingerprint(&renamed, &key), before);

        assert_ne!(fingerprint(&contents(), &[2; 32]), before, "secret key");
        let changes: [fn(&mut KitRepo); 4] = [
            |repo| repo.passphrase.push('x'),
            |repo| repo.ssh_port = 23,
            |repo| repo.ssh_host_key = None,
            |repo| repo.repo_path.push('x'),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut changed = contents();
            change(changed.repos.first_mut().unwrap());
            assert_ne!(fingerprint(&changed, &key), before, "change {index}");
        }
        let mut fewer = contents();
        fewer.repos.clear();
        assert_ne!(fingerprint(&fewer, &key), before);
    }

    #[test]
    fn debug_output_hides_the_secrets() {
        let shown = format!("{:?}", contents());
        assert!(shown.contains("nas.local"));
        assert!(!shown.contains("0123456789abcdef"));
        assert!(!shown.contains("repo-secret"));
    }
}
