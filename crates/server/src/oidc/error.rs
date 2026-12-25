// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use crate::notifications::net::HttpError;

/// Why talking to an `OpenID` Connect provider, or checking what it sent, failed. No variant
/// carries a token, a code, the client secret or the text of a provider's answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OidcError {
    /// A provider URL is not one the server may send requests to.
    #[error("the provider URL cannot be used: {0}")]
    BlockedUrl(String),
    /// The request never got an answer.
    #[error("the provider could not be reached: {0}")]
    Unreachable(#[from] HttpError),
    /// The provider answered with a status other than success.
    #[error("the provider's {endpoint} answered with status {status}")]
    Status {
        /// Which endpoint answered.
        endpoint: Endpoint,
        /// The status.
        status: u16,
    },
    /// The provider's answer is longer than the server reads.
    #[error("the provider's {0} sent an answer that is too long")]
    TooLarge(Endpoint),
    /// The provider's answer is not the JSON document expected.
    #[error("the provider's {0} sent an answer this server does not understand")]
    Malformed(Endpoint),
    /// The discovery document is another issuer's.
    #[error(
        "the provider's discovery document names another issuer; enter the issuer URL exactly as \
         the provider names it, including a trailing slash"
    )]
    DiscoveryIssuerMismatch,
    /// The token endpoint offers no way to authenticate the client that is supported.
    #[error("the provider offers neither client_secret_basic nor client_secret_post")]
    NoClientAuthentication,
    /// The ID token is signed with no key the provider publishes for that.
    #[error("the ID token is not signed with a usable key of the provider")]
    UnknownKey,
    /// The ID token's signature does not match, or uses another algorithm than its key.
    #[error("the ID token's signature is invalid")]
    InvalidSignature,
    /// The ID token is not a token, or lacks a required claim or has it in the wrong form.
    #[error("the ID token is malformed or lacks a required claim")]
    MalformedToken,
    /// The ID token is another issuer's.
    #[error("the ID token was issued by another issuer")]
    WrongIssuer,
    /// The ID token is for another client.
    #[error("the ID token was issued for another client")]
    WrongAudience,
    /// The ID token has expired.
    #[error("the ID token has expired")]
    Expired,
    /// The ID token is not valid yet, or was issued in the future or long ago.
    #[error("the ID token was not issued just now; check the clocks of both servers")]
    WrongIssueTime,
    /// The ID token answers another login.
    #[error("the ID token belongs to another sign-in")]
    WrongNonce,
}

/// The endpoints of a provider the server sends requests to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::Display)]
pub enum Endpoint {
    /// `.well-known/openid-configuration`.
    #[strum(to_string = "discovery document")]
    Discovery,
    /// `jwks_uri`.
    #[strum(to_string = "key set")]
    Keys,
    /// `token_endpoint`.
    #[strum(to_string = "token endpoint")]
    Token,
}
