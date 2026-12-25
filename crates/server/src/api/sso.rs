// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Single sign-on: signing in through an `OpenID` Connect provider.
//!
//! A sign-in starts with a `POST` that answers with the provider's page to go to and leaves a
//! secret in a cookie. The provider sends the browser back to the callback, which accepts it
//! once, only from the browser with that cookie, and opens the same kind of session a password
//! does. The protocol itself is in [`crate::oidc`].

use std::net::SocketAddr;

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use shared::{
    crypto::decrypt_passphrase,
    sso::{LinkSsoRequest, SsoLoginOptions, SsoRedirect, StartSsoLoginRequest},
};
use sqlx::PgPool;

use super::{auth::AuthUser, helpers::generate_random_hex, tokens::hash_token, totp};
use crate::{
    AppState, cookies,
    db::oidc::{self as store, LoginKey, PendingLogin, ProviderRow},
    error::{ApiError, ApiJson},
    oidc::{OidcClient, ProviderConfig, RANDOM_BYTES},
};

/// Linking and unlinking accounts.
pub mod account;
/// Where the provider sends the browser back to.
pub mod callback;
mod local_path;
/// The provider's settings.
pub mod settings;
#[cfg(test)]
mod tests;

use self::local_path::LocalPath;

/// The path of the callback, which is registered at the provider.
pub const CALLBACK_PATH: &str = "/api/auth/sso/callback";

/// The provider if single sign-on is on.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if it is off.
async fn enabled_provider(pool: &PgPool) -> Result<ProviderRow, ApiError> {
    store::get_provider(pool)
        .await?
        .filter(|provider| provider.enabled)
        .ok_or_else(|| ApiError::Conflict("single sign-on is not enabled".to_owned()))
}

/// The redirect URI to register at the provider, once the public URL is set. It never comes
/// from a request, whose `Host` header the caller chooses.
async fn redirect_uri(pool: &PgPool) -> Result<Option<String>, ApiError> {
    Ok(crate::db::get_setting(pool, "public_url")
        .await?
        .filter(|origin| !origin.is_empty())
        .map(|origin| format!("{origin}{CALLBACK_PATH}")))
}

/// What the protocol needs to know to sign in through `provider`.
async fn provider_config(
    state: &AppState,
    provider: &ProviderRow,
) -> Result<ProviderConfig, ApiError> {
    let incomplete =
        || ApiError::Conflict("single sign-on needs a client secret and the public URL".to_owned());
    let client_secret = provider
        .client_secret_encrypted
        .as_ref()
        .ok_or_else(incomplete)?;
    Ok(ProviderConfig {
        issuer: provider.issuer.clone(),
        client_id: provider.client_id.clone(),
        client_secret: decrypt_passphrase(client_secret, &state.encryption_key)?,
        scopes: provider.scopes.clone(),
        redirect_uri: redirect_uri(&state.pool).await?.ok_or_else(incomplete)?,
        username_claim: provider.username_claim.clone(),
        groups_claim: provider.groups_claim.clone(),
    })
}

#[utoipa::path(
    get,
    path = "/api/auth/sso",
    tag = "Authentication",
    operation_id = "getSsoLoginOptions",
    responses(
        (status = 200, description = "How to sign in through the provider", body = SsoLoginOptions),
    )
)]
/// What the login page shows about single sign-on. Needs no authentication.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn login_options(
    State(state): State<AppState>,
) -> Result<Json<SsoLoginOptions>, ApiError> {
    let provider = store::get_provider(&state.pool)
        .await?
        .filter(|provider| provider.enabled);
    Ok(Json(SsoLoginOptions {
        required: provider
            .as_ref()
            .is_some_and(|provider| provider.break_glass_user_id.is_some()),
        button_label: provider.map(|provider| provider.button_label),
    }))
}

#[utoipa::path(
    post,
    path = "/api/auth/sso/login",
    tag = "Authentication",
    operation_id = "startSsoLogin",
    request_body = StartSsoLoginRequest,
    responses(
        (status = 200, description = "Where to send the browser", body = SsoRedirect),
        (status = 409, description = "Single sign-on is not enabled"),
        (status = 429, description = "Too many sign-ins from this address"),
        (status = 502, description = "The provider cannot be reached or used"),
    )
)]
/// Start signing in through the provider.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if single sign-on is off, or [`ApiError::BadGateway`] if the
/// provider cannot be reached or used.
pub async fn start_login(
    State(state): State<AppState>,
    Extension(oidc): Extension<OidcClient>,
    ApiJson(req): ApiJson<StartSsoLoginRequest>,
) -> Result<Response, ApiError> {
    let page = LocalPath::or_home(req.redirect.as_deref());
    start(&state, &oidc, page, None).await
}

#[utoipa::path(
    post,
    path = "/api/auth/sso/link",
    tag = "Authentication",
    operation_id = "startSsoLink",
    request_body = LinkSsoRequest,
    responses(
        (status = 200, description = "Where to send the browser", body = SsoRedirect),
        (status = 400, description = "Wrong password"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Called with an API token instead of a signed-in session"),
        (status = 409, description = "Single sign-on is not enabled"),
        (status = 429, description = "Too many wrong passwords"),
        (status = 502, description = "The provider cannot be reached or used"),
    )
)]
/// Start linking the signed-in user's account to the user they are at the provider.
///
/// The password has to be given, so that a stolen session alone cannot add another way in.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for an API token, [`ApiError::BadRequest`] for a wrong
/// password, [`ApiError::TooManyRequests`] after too many of them, [`ApiError::Conflict`] if
/// single sign-on is off, or [`ApiError::BadGateway`] if the provider cannot be reached or used.
pub async fn start_link(
    State(state): State<AppState>,
    auth: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Extension(oidc): Extension<OidcClient>,
    ApiJson(req): ApiJson<LinkSsoRequest>,
) -> Result<Response, ApiError> {
    if auth.session_id.is_none() {
        return Err(ApiError::Forbidden(
            "an account can only be linked from a signed-in session, not with an API token"
                .to_owned(),
        ));
    }
    totp::verify_current_password(&state, &auth, peer, &headers, req.current_password).await?;
    start(&state, &oidc, LocalPath::profile(), Some(auth.user_id)).await
}

/// Remembers a new sign-in and answers with the provider's page to go to and the cookie that
/// ties the sign-in to this browser.
async fn start(
    state: &AppState,
    oidc: &OidcClient,
    page: LocalPath,
    link_user_id: Option<i64>,
) -> Result<Response, ApiError> {
    let config = provider_config(state, &enabled_provider(&state.pool).await?).await?;
    // Whoever starts a sign-in may be anyone, so the reason stays in the log.
    let request = oidc.start(&config).await.map_err(|e| {
        tracing::warn!(error = %e, "single sign-on could not be started");
        ApiError::BadGateway("the sign-in provider cannot be reached".to_owned())
    })?;
    let browser_secret = generate_random_hex(RANDOM_BYTES);
    store::insert_login(
        &state.pool,
        LoginKey {
            state_hash: &hash_token(&request.state),
            browser_hash: &hash_token(&browser_secret),
        },
        &PendingLogin {
            nonce: request.nonce,
            pkce_verifier: request.pkce_verifier,
            issuer: config.issuer,
            client_id: config.client_id,
            redirect_to: page.into(),
            link_user_id,
        },
    )
    .await?;
    let max_age = i64::from(store::LOGIN_LIFETIME_MINUTES).saturating_mul(60);
    let security = state.cookie_security;
    let cookie = cookies::sso_login_set_cookie(Some(&browser_secret), max_age, security)?;
    let body = Json(SsoRedirect {
        authorization_url: request.url,
    });
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}
