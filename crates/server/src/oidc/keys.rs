// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The provider's signing keys. What a key may verify is decided here, from the key itself: a
//! token's header only names the key, never the algorithm.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{
    Algorithm, DecodingKey,
    jwk::{AlgorithmParameters, EllipticCurve, Jwk, KeyAlgorithm, PublicKeyUse},
};
use serde::Deserialize;

/// The shortest RSA modulus accepted: 2048 bits.
const MIN_RSA_MODULUS_BYTES: usize = 256;

/// A key set as the provider sends it. Entries are read one by one, so a kind of key this
/// server does not know does not make the others unusable.
#[derive(Deserialize)]
pub(super) struct KeySetDocument {
    keys: Vec<serde_json::Value>,
}

/// A key ID tokens may be signed with, and the one algorithm it is used with.
#[derive(Debug, Clone)]
pub(super) struct SigningKey {
    id: Option<String>,
    pub algorithm: Algorithm,
    pub key: DecodingKey,
}

/// The provider's usable signing keys.
#[derive(Debug, Clone, Default)]
pub(super) struct SigningKeys(Vec<SigningKey>);

impl From<KeySetDocument> for SigningKeys {
    fn from(document: KeySetDocument) -> Self {
        Self(
            document
                .keys
                .into_iter()
                .filter_map(|key| signing_key(&serde_json::from_value(key).ok()?))
                .collect(),
        )
    }
}

impl SigningKeys {
    /// The key a token names, or the only one there is if it names none.
    pub fn find(&self, id: Option<&str>) -> Option<&SigningKey> {
        match (id, self.0.as_slice()) {
            (Some(id), keys) => keys.iter().find(|key| key.id.as_deref() == Some(id)),
            (None, [only]) => Some(only),
            (None, _) => None,
        }
    }
}

/// `jwk` as a signing key. `None` for an encryption key, a shared secret, an RSA key that is
/// too short, and any algorithm that is not on the list.
fn signing_key(jwk: &Jwk) -> Option<SigningKey> {
    if !matches!(
        jwk.common.public_key_use,
        None | Some(PublicKeyUse::Signature)
    ) {
        return None;
    }
    Some(SigningKey {
        id: jwk.common.key_id.clone(),
        algorithm: algorithm_of(jwk)?,
        key: DecodingKey::from_jwk(jwk).ok()?,
    })
}

/// The algorithm `jwk` verifies: the one it names, or its type's usual one if it names none.
fn algorithm_of(jwk: &Jwk) -> Option<Algorithm> {
    let named = jwk.common.key_algorithm;
    match &jwk.algorithm {
        AlgorithmParameters::RSA(key) if is_long_enough(&key.n) => match named {
            None | Some(KeyAlgorithm::RS256) => Some(Algorithm::RS256),
            Some(KeyAlgorithm::RS384) => Some(Algorithm::RS384),
            Some(KeyAlgorithm::RS512) => Some(Algorithm::RS512),
            Some(KeyAlgorithm::PS256) => Some(Algorithm::PS256),
            Some(KeyAlgorithm::PS384) => Some(Algorithm::PS384),
            Some(KeyAlgorithm::PS512) => Some(Algorithm::PS512),
            Some(_) => None,
        },
        AlgorithmParameters::EllipticCurve(key) => match (&key.curve, named) {
            (EllipticCurve::P256, None | Some(KeyAlgorithm::ES256)) => Some(Algorithm::ES256),
            (EllipticCurve::P384, None | Some(KeyAlgorithm::ES384)) => Some(Algorithm::ES384),
            _ => None,
        },
        AlgorithmParameters::OctetKeyPair(key) => match (&key.curve, named) {
            (EllipticCurve::Ed25519, None | Some(KeyAlgorithm::EdDSA)) => Some(Algorithm::EdDSA),
            _ => None,
        },
        // A short RSA key, a shared secret, or a type this library learnt since.
        _ => None,
    }
}

fn is_long_enough(modulus: &str) -> bool {
    URL_SAFE_NO_PAD.decode(modulus).is_ok_and(|bytes| {
        bytes.iter().skip_while(|byte| **byte == 0).count() >= MIN_RSA_MODULUS_BYTES
    })
}
