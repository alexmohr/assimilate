// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Signing in with an `OpenID` Connect provider: discovery, the authorization-code flow with
//! PKCE, and checking the ID token.
//!
//! This module is the whole protocol. Its callers hand it a [`ProviderConfig`], send the
//! browser to [`AuthorizationRequest::url`] and trade what comes back for a
//! [`VerifiedIdentity`]; they never see an endpoint, a key or a token. So the inside can be
//! replaced by a protocol library without changing them.
//!
//! Tokens, codes and the client secret are secrets: none appears in a `Debug` rendering, a log
//! line or an [`OidcError`].

mod error;
mod http;
mod id_token;
mod keys;
#[cfg(test)]
pub(crate) mod stand_in;
#[cfg(test)]
mod tests;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;

pub use self::{
    error::{Endpoint, OidcError},
    http::OutboundPolicy,
};
use self::{
    http::{Fetcher, RequestLimits},
    keys::{KeySetDocument, SigningKeys},
};
use crate::api::helpers::generate_random_hex;

/// How long the discovery document and the keys are used before they are fetched again. It
/// bounds how long a key the provider withdrew is still accepted.
const CACHE_LIFETIME: Duration = Duration::from_mins(10);

/// The least time between two fetches of the key set for a token that names an unknown key, so
/// made-up tokens cannot make this server flood the provider.
const KEY_REFRESH_INTERVAL: Duration = Duration::from_mins(1);

/// Bytes of randomness in a state, nonce, PKCE verifier and browser secret.
pub(crate) const RANDOM_BYTES: usize = 32;

/// The provider to sign in with, and this server's client there.
#[derive(Clone)]
pub struct ProviderConfig {
    /// The issuer URL, exactly as the provider names itself.
    pub issuer: String,
    /// The client ID.
    pub client_id: String,
    /// The client secret.
    pub client_secret: String,
    /// The scopes to ask for, separated by spaces.
    pub scopes: String,
    /// Where the provider sends the browser back to.
    pub redirect_uri: String,
    /// The claim a new account's username is taken from.
    pub username_claim: String,
    /// The claim that lists the user's groups, if groups are mapped.
    pub groups_claim: Option<String>,
}

shared::redacted_debug!(struct ProviderConfig {
    issuer,
    client_id,
    client_secret: _,
    scopes,
    redirect_uri,
    username_claim,
    groups_claim,
});

/// A login to start: where to send the browser, and what its answer is checked against.
pub struct AuthorizationRequest {
    /// The provider's page to send the browser to.
    pub url: String,
    /// Comes back with the browser.
    pub state: String,
    /// Comes back inside the ID token.
    pub nonce: String,
    /// Proves to the provider that the code is traded in by who asked for it.
    pub pkce_verifier: String,
}

shared::redacted_debug!(
    struct AuthorizationRequest {
        url: _,
        state: _,
        nonce: _,
        pkce_verifier: _,
    }
);

/// The code the browser came back with, and the secrets of the login it belongs to.
#[derive(Clone, Copy)]
pub struct AuthorizationResponse<'a> {
    /// The authorization code.
    pub code: &'a str,
    /// [`AuthorizationRequest::nonce`] of that login.
    pub nonce: &'a str,
    /// [`AuthorizationRequest::pkce_verifier`] of that login.
    pub pkce_verifier: &'a str,
}

/// Who the provider says signed in. Every check has passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// The user's permanent ID at this issuer. The only thing that identifies them.
    pub subject: String,
    /// The username they have there. The provider may let them change it, so it is good for
    /// naming a new account and nothing else.
    pub username: Option<String>,
    /// The groups they are in.
    pub groups: Vec<String>,
}

/// The parts of a discovery document the flow uses.
#[derive(Debug, Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    token_endpoint_auth_methods_supported: Option<Vec<ClientAuthentication>>,
}

/// How a client proves to the token endpoint who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClientAuthentication {
    ClientSecretBasic,
    ClientSecretPost,
    #[serde(other)]
    Unsupported,
}

impl Metadata {
    /// The supported way to authenticate. Basic is preferred, and the default when the
    /// provider does not say.
    fn client_authentication(&self) -> Result<ClientAuthentication, OidcError> {
        let Some(offered) = &self.token_endpoint_auth_methods_supported else {
            return Ok(ClientAuthentication::ClientSecretBasic);
        };
        [
            ClientAuthentication::ClientSecretBasic,
            ClientAuthentication::ClientSecretPost,
        ]
        .into_iter()
        .find(|method| offered.contains(method))
        .ok_or(OidcError::NoClientAuthentication)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}

/// What is known about a provider.
#[derive(Clone)]
struct Provider {
    metadata: Arc<Metadata>,
    keys: Arc<SigningKeys>,
    fetched_at: Instant,
    keys_fetched_at: Instant,
}

/// Talks to the configured provider, remembering its discovery document and keys for a while.
#[derive(Clone)]
pub struct OidcClient {
    fetcher: Fetcher,
    cache_lifetime: Duration,
    key_refresh_interval: Duration,
    cached: Arc<Mutex<Option<Provider>>>,
}

impl OidcClient {
    /// A client for providers `policy` allows.
    #[must_use]
    pub fn new(policy: OutboundPolicy) -> Self {
        Self {
            fetcher: Fetcher {
                policy,
                limits: RequestLimits::DEFAULT,
            },
            cache_lifetime: CACHE_LIFETIME,
            key_refresh_interval: KEY_REFRESH_INTERVAL,
            cached: Arc::new(Mutex::new(None)),
        }
    }

    /// Fetches the discovery document and keys of `issuer`, to check that it is one.
    ///
    /// # Errors
    ///
    /// Returns an [`OidcError`] if the provider cannot be reached or used.
    pub async fn discover(&self, issuer: &str) -> Result<(), OidcError> {
        self.fetch(issuer).await.map(|_provider| ())
    }

    /// Makes a login at the provider for a browser to be sent to.
    ///
    /// # Errors
    ///
    /// Returns an [`OidcError`] if the provider cannot be reached or used.
    pub async fn start(&self, config: &ProviderConfig) -> Result<AuthorizationRequest, OidcError> {
        let provider = self.provider(&config.issuer).await?;
        let [state, nonce, pkce_verifier] =
            std::array::from_fn(|_| generate_random_hex(RANDOM_BYTES));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&pkce_verifier));
        let mut url = self
            .fetcher
            .parse_url(&provider.metadata.authorization_endpoint)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", &config.redirect_uri)
            .append_pair("scope", &config.scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(AuthorizationRequest {
            url: url.into(),
            state,
            nonce,
            pkce_verifier,
        })
    }

    /// Trades the code for an ID token and checks it.
    ///
    /// # Errors
    ///
    /// Returns an [`OidcError`] if the provider refuses the code or the token fails a check.
    pub async fn finish(
        &self,
        config: &ProviderConfig,
        response: AuthorizationResponse<'_>,
    ) -> Result<VerifiedIdentity, OidcError> {
        let provider = self.provider(&config.issuer).await?;
        let token = self
            .exchange(&provider.metadata, config, response)
            .await?
            .id_token;
        let key_id = jsonwebtoken::decode_header(&token)
            .map_err(|_| OidcError::MalformedToken)?
            .kid;
        let keys = match provider.keys.find(key_id.as_deref()) {
            Some(_) => provider.keys,
            None => self.refresh_keys(&provider.metadata).await?,
        };
        let key = keys.find(key_id.as_deref()).ok_or(OidcError::UnknownKey)?;
        id_token::verify(&token, key, config, response.nonce)
    }

    async fn exchange(
        &self,
        metadata: &Metadata,
        config: &ProviderConfig,
        response: AuthorizationResponse<'_>,
    ) -> Result<TokenResponse, OidcError> {
        let method = metadata.client_authentication()?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", response.code),
            ("redirect_uri", &config.redirect_uri),
            ("code_verifier", response.pkce_verifier),
        ];
        if method == ClientAuthentication::ClientSecretPost {
            form.extend([
                ("client_id", config.client_id.as_str()),
                ("client_secret", config.client_secret.as_str()),
            ]);
        }
        self.fetcher
            .json(Endpoint::Token, &metadata.token_endpoint, |client, url| {
                let request = client.post(url).form(&form);
                if method == ClientAuthentication::ClientSecretBasic {
                    request.basic_auth(
                        form_encoded(&config.client_id),
                        Some(form_encoded(&config.client_secret)),
                    )
                } else {
                    request
                }
            })
            .await
    }

    /// The provider at `issuer`, from the cache if it was fetched recently.
    async fn provider(&self, issuer: &str) -> Result<Provider, OidcError> {
        let cached = self.cached.lock().await.clone().filter(|provider| {
            provider.metadata.issuer == issuer
                && provider.fetched_at.elapsed() < self.cache_lifetime
        });
        match cached {
            Some(provider) => Ok(provider),
            None => self.fetch(issuer).await,
        }
    }

    async fn fetch(&self, issuer: &str) -> Result<Provider, OidcError> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let metadata: Metadata = self
            .fetcher
            .json(Endpoint::Discovery, &url, |client, url| client.get(url))
            .await?;
        if metadata.issuer != issuer {
            return Err(OidcError::DiscoveryIssuerMismatch);
        }
        self.fetcher.parse_url(&metadata.authorization_endpoint)?;
        metadata.client_authentication()?;
        let keys = self.fetch_keys(&metadata).await?;
        let now = Instant::now();
        let provider = Provider {
            metadata: Arc::new(metadata),
            keys: Arc::new(keys),
            fetched_at: now,
            keys_fetched_at: now,
        };
        *self.cached.lock().await = Some(provider.clone());
        Ok(provider)
    }

    async fn fetch_keys(&self, metadata: &Metadata) -> Result<SigningKeys, OidcError> {
        self.fetcher
            .json::<KeySetDocument>(Endpoint::Keys, &metadata.jwks_uri, |client, url| {
                client.get(url)
            })
            .await
            .map(SigningKeys::from)
    }

    /// Fetches the key set again because a token names a key that is not in it, unless that
    /// was done a moment ago.
    async fn refresh_keys(&self, metadata: &Metadata) -> Result<Arc<SigningKeys>, OidcError> {
        {
            let mut cached = self.cached.lock().await;
            let provider = cached
                .as_mut()
                .filter(|provider| provider.keys_fetched_at.elapsed() >= self.key_refresh_interval)
                .ok_or(OidcError::UnknownKey)?;
            // Set before the request, so that logins at the same time send only one.
            provider.keys_fetched_at = Instant::now();
        }
        let keys = Arc::new(self.fetch_keys(metadata).await?);
        if let Some(provider) = self.cached.lock().await.as_mut()
            && provider.metadata.issuer == metadata.issuer
        {
            provider.keys = Arc::clone(&keys);
        }
        Ok(keys)
    }
}

/// `value` as RFC 6749 section 2.3.1 wants the client's ID and secret encoded before they go
/// into a Basic header.
fn form_encoded(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                char::from(byte).to_string()
            }
            b' ' => "+".to_owned(),
            other => format!("%{other:02X}"),
        })
        .collect()
}
