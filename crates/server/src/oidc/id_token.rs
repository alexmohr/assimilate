// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Checking an ID token (`OpenID` Connect Core 1.0, section 3.1.3.7).

use jsonwebtoken::{Validation, errors::ErrorKind};
use serde::Deserialize;
use serde_json::{Map, Value};
use shared::time::Timestamp;

use super::{OidcError, ProviderConfig, VerifiedIdentity, keys::SigningKey};

/// How far the provider's clock may be off, in seconds.
const CLOCK_SKEW_SECS: u32 = 60;

/// How long ago a token may have been issued, in seconds. The server fetches it itself, right
/// after the provider made it, so an old one is not the answer to this login.
const MAX_AGE_SECS: i64 = 10 * 60;

/// How much younger than now a token may seem: [`CLOCK_SKEW_SECS`] in the future.
const EARLIEST_AGE_SECS: i64 = -60;

/// The longest `sub` the specification allows.
const MAX_SUBJECT_LEN: usize = 255;

/// The claims every ID token must have. `exp` is required by [`validation`].
#[derive(Deserialize)]
struct RequiredClaims {
    /// Read as text, so a list of issuers is refused.
    iss: String,
    sub: String,
    aud: Audience,
    iat: i64,
    nonce: String,
    azp: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn clients(&self) -> &[String] {
        match self {
            Self::One(client) => std::slice::from_ref(client),
            Self::Many(clients) => clients,
        }
    }
}

fn validation(key: &SigningKey, config: &ProviderConfig) -> Validation {
    let mut validation = Validation::new(key.algorithm);
    validation.leeway = u64::from(CLOCK_SKEW_SECS);
    validation.validate_nbf = true;
    validation.set_audience(&[&config.client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation
}

/// Verifies `token`'s signature with `key` and its claims against `config` and `nonce`.
pub(super) fn verify(
    token: &str,
    key: &SigningKey,
    config: &ProviderConfig,
    nonce: &str,
) -> Result<VerifiedIdentity, OidcError> {
    let claims =
        jsonwebtoken::decode::<Map<String, Value>>(token, &key.key, &validation(key, config))
            .map_err(|e| OidcError::from(e.kind()))?
            .claims;
    let required: RequiredClaims = serde_json::from_value(Value::Object(claims.clone()))
        .map_err(|_| OidcError::MalformedToken)?;

    if required.iss != config.issuer {
        return Err(OidcError::WrongIssuer);
    }
    // With several audiences, `azp` says which of them the token was issued to; when it is
    // there, it has to be this client either way.
    let issued_to_this_client = match &required.azp {
        Some(party) => *party == config.client_id,
        None => required.aud.clients().len() <= 1,
    };
    if !issued_to_this_client {
        return Err(OidcError::WrongAudience);
    }
    let age = Timestamp::now().unix_secs().saturating_sub(required.iat);
    if !(EARLIEST_AGE_SECS..=MAX_AGE_SECS).contains(&age) {
        return Err(OidcError::WrongIssueTime);
    }
    if required.nonce != nonce {
        return Err(OidcError::WrongNonce);
    }
    if required.sub.is_empty() || required.sub.len() > MAX_SUBJECT_LEN {
        return Err(OidcError::MalformedToken);
    }

    Ok(VerifiedIdentity {
        subject: required.sub,
        username: claims
            .get(&config.username_claim)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        groups: config
            .groups_claim
            .as_ref()
            .map_or(Ok(Vec::new()), |claim| groups(claims.get(claim)))?,
    })
}

/// The groups in `claim`: a list of names or a single one. A token without the claim is in no
/// group, so a user the provider took every group from loses what the groups gave them.
fn groups(claim: Option<&Value>) -> Result<Vec<String>, OidcError> {
    match claim {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(group)) => Ok(vec![group.clone()]),
        Some(Value::Array(groups)) => groups
            .iter()
            .map(|group| group.as_str().map(ToOwned::to_owned))
            .collect::<Option<_>>()
            .ok_or(OidcError::MalformedToken),
        Some(Value::Bool(_) | Value::Number(_) | Value::Object(_)) => {
            Err(OidcError::MalformedToken)
        }
    }
}

impl From<&ErrorKind> for OidcError {
    fn from(kind: &ErrorKind) -> Self {
        match kind {
            ErrorKind::ExpiredSignature => Self::Expired,
            ErrorKind::ImmatureSignature => Self::WrongIssueTime,
            ErrorKind::InvalidAudience => Self::WrongAudience,
            ErrorKind::InvalidSignature | ErrorKind::InvalidAlgorithm => Self::InvalidSignature,
            _ => Self::MalformedToken,
        }
    }
}
