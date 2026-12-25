// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::net::{IpAddr, SocketAddr};

use axum::{
    Extension,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{AppendHeaders, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use shared::{
    audit::{AuditEvent, LoginMethod},
    sso::SsoError,
};

use super::{CALLBACK_PATH, enabled_provider, provider_config};
use crate::{
    AppState,
    api::{
        audit_trail::{self, Actor, AuditTarget},
        auth::{self, SessionOrigin, SessionUse},
        helpers::{self, MaxLen},
        tokens::hash_token,
    },
    cookies,
    db::{
        self,
        oidc::{self as store, LoginKey, PendingLogin, ProviderRow, SubjectAt},
    },
    error::ApiError,
    oidc::{AuthorizationResponse, OidcClient, OidcError, RANDOM_BYTES, VerifiedIdentity},
};

/// What the provider sends the browser back with.
#[derive(Deserialize)]
pub struct CallbackParams {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    /// Who answers (RFC 9207). Not every provider says.
    iss: Option<String>,
}

shared::redacted_debug!(struct CallbackParams { state: _, code: _, error: _, iss });

/// Why a callback failed: what the user is told, and what the log says.
struct Failure {
    shown: SsoError,
    reason: String,
}

impl Failure {
    fn new(shown: SsoError, reason: impl Into<String>) -> Self {
        Self {
            shown,
            reason: reason.into(),
        }
    }
}

impl From<ApiError> for Failure {
    fn from(error: ApiError) -> Self {
        Self::new(SsoError::Internal, error.to_string())
    }
}

impl From<OidcError> for Failure {
    fn from(error: OidcError) -> Self {
        let shown = match &error {
            OidcError::BlockedUrl(_)
            | OidcError::Unreachable(_)
            | OidcError::Status { .. }
            | OidcError::TooLarge(_)
            | OidcError::Malformed(_)
            | OidcError::DiscoveryIssuerMismatch
            | OidcError::NoClientAuthentication => SsoError::ProviderUnavailable,
            OidcError::UnknownKey
            | OidcError::InvalidSignature
            | OidcError::MalformedToken
            | OidcError::WrongIssuer
            | OidcError::WrongAudience
            | OidcError::Expired
            | OidcError::WrongIssueTime
            | OidcError::WrongNonce => SsoError::InvalidResponse,
        };
        Self::new(shown, error.to_string())
    }
}

/// Where a finished sign-in leads, and the session it opened, if it did.
struct Success {
    page: String,
    session_cookie: Option<HeaderValue>,
}

#[utoipa::path(
    get,
    path = "/api/auth/sso/callback",
    tag = "Authentication",
    operation_id = "ssoCallback",
    params(
        ("state" = Option<String>, Query, description = "The state the sign-in started with"),
        ("code" = Option<String>, Query, description = "The authorization code"),
        ("error" = Option<String>, Query, description = "Why the provider refused"),
        ("iss" = Option<String>, Query, description = "The issuer that answers"),
    ),
    responses(
        (status = 303, description = "To a page of this server, with `sso_error` set on failure"),
        (status = 429, description = "Too many sign-ins from this address"),
    )
)]
/// Where the provider sends the browser back to. It finishes the sign-in and redirects to a
/// page of this server, whatever happened.
pub async fn callback(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Extension(oidc): Extension<OidcClient>,
    Query(params): Query<CallbackParams>,
) -> Response {
    let ip = state.client_ip_resolver.resolve(peer.ip(), &headers);
    let mut failure_page = "/login";
    let result = async {
        let login = take_login(&state, &headers, &params).await?;
        if login.link_user_id.is_some() {
            failure_page = "/profile";
        }
        finish(&state, &oidc, &headers, &params, login, ip).await
    }
    .await;
    let (page, session_cookie) = match result {
        Ok(success) => (success.page, success.session_cookie),
        Err(failure) => {
            tracing::warn!(%ip, reason = %failure.reason, "single sign-on failed");
            let code = failure.shown.as_ref();
            (format!("{failure_page}?sso_error={code}"), None)
        }
    };
    let finished = cookies::sso_login_set_cookie(None, 0, state.cookie_security).ok();
    let set_cookies = AppendHeaders(
        [finished, session_cookie]
            .into_iter()
            .flatten()
            .map(|cookie| (header::SET_COOKIE, cookie)),
    );
    (set_cookies, Redirect::to(&page)).into_response()
}

/// The sign-in the browser came back from, which is used up by this.
async fn take_login(
    state: &AppState,
    headers: &HeaderMap,
    params: &CallbackParams,
) -> Result<PendingLogin, Failure> {
    let unknown = || {
        Failure::new(
            SsoError::Expired,
            "the sign-in is unknown, expired, used already or another browser's",
        )
    };
    let browser_secret = cookies::sso_login_cookie(headers).ok_or_else(unknown)?;
    let login_state = params.state.as_deref().ok_or_else(unknown)?;
    let key = LoginKey {
        state_hash: &hash_token(login_state),
        browser_hash: &hash_token(&browser_secret),
    };
    store::take_login(&state.pool, key)
        .await?
        .ok_or_else(unknown)
}

async fn finish(
    state: &AppState,
    oidc: &OidcClient,
    headers: &HeaderMap,
    params: &CallbackParams,
    login: PendingLogin,
    ip: IpAddr,
) -> Result<Success, Failure> {
    let provider = enabled_provider(&state.pool).await?;
    // The settings changed on the way: this answer is not from the provider that would check it.
    if provider.issuer != login.issuer || provider.client_id != login.client_id {
        return Err(Failure::new(
            SsoError::Expired,
            "the provider was changed during the sign-in",
        ));
    }
    if params.iss.as_ref().is_some_and(|iss| *iss != login.issuer) {
        return Err(OidcError::WrongIssuer.into());
    }
    // The text of `error` is anyone's to choose, so it is not logged.
    let (None, Some(code)) = (&params.error, &params.code) else {
        return Err(Failure::new(
            SsoError::Denied,
            "the provider did not sign the user in",
        ));
    };
    let identity = oidc
        .finish(
            &provider_config(state, &provider).await?,
            AuthorizationResponse {
                code,
                nonce: &login.nonce,
                pkce_verifier: &login.pkce_verifier,
            },
        )
        .await?;
    match login.link_user_id {
        Some(user_id) => link(state, headers, &provider, &identity, user_id, ip).await,
        None => sign_in(state, &provider, &identity, login.redirect_to, ip).await,
    }
}

/// Links the account of the user who asked for it, who still has to be signed in here.
async fn link(
    state: &AppState,
    headers: &HeaderMap,
    provider: &ProviderRow,
    identity: &VerifiedIdentity,
    user_id: i64,
    ip: IpAddr,
) -> Result<Success, Failure> {
    let signed_out = || {
        Failure::new(
            SsoError::Expired,
            "the user who started linking is not signed in any more",
        )
    };
    let cookie = cookies::session_cookie(headers).ok_or_else(signed_out)?;
    let user = auth::authenticate_session(state, cookie, CALLBACK_PATH, SessionUse::Recheck)
        .await
        .ok()
        .filter(|user| user.user_id == user_id)
        .ok_or_else(signed_out)?;
    let subject = SubjectAt {
        issuer: &provider.issuer,
        subject: &identity.subject,
    };
    if !store::link_identity(&state.pool, user_id, subject).await? {
        return Err(Failure::new(
            SsoError::AlreadyLinked,
            "the user at the provider is linked to another account",
        ));
    }
    audit_trail::record(
        &state.pool,
        Actor {
            user_id,
            username: &user.username,
            ip: Some(ip),
        },
        Some(AuditTarget::User(user_id)),
        AuditEvent::LinkSsoIdentity {
            username: user.username.clone(),
            issuer: provider.issuer.clone(),
            subject: identity.subject.clone(),
        },
    )
    .await;
    Ok(Success {
        page: "/profile?sso=linked".to_owned(),
        session_cookie: None,
    })
}

/// Signs in the account linked to `identity`, creating it if that is allowed.
async fn sign_in(
    state: &AppState,
    provider: &ProviderRow,
    identity: &VerifiedIdentity,
    page: String,
    ip: IpAddr,
) -> Result<Success, Failure> {
    let subject = SubjectAt {
        issuer: &provider.issuer,
        subject: &identity.subject,
    };
    let linked = store::find_linked_user(&state.pool, subject).await?;
    let user_id = match linked {
        Some(user_id) => user_id,
        None if provider.auto_provision => provision(state, identity, subject, ip).await?,
        None => {
            return Err(Failure::new(
                SsoError::NotLinked,
                "no account is linked to the user at the provider",
            ));
        }
    };
    let user = db::get_user_by_id(&state.pool, user_id).await?;
    let actor = Actor {
        user_id,
        username: &user.username,
        ip: Some(ip),
    };
    if provider.groups_claim.is_some() {
        sync_access(state, actor, &identity.groups).await?;
    }
    store::touch_identity(&state.pool, user_id).await?;
    let session = auth::open_session(
        state,
        user_id,
        &user.username,
        false,
        SessionOrigin {
            ip,
            method: LoginMethod::Sso,
        },
    )
    .await?;
    Ok(Success {
        page,
        session_cookie: Some(session.cookie),
    })
}

/// Creates an account for a user nobody linked.
async fn provision(
    state: &AppState,
    identity: &VerifiedIdentity,
    subject: SubjectAt<'_>,
    ip: IpAddr,
) -> Result<i64, Failure> {
    let unusable = |reason| Failure::new(SsoError::UsernameUnavailable, reason);
    let username = identity
        .username
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .filter(|name| helpers::validate_max_len(name, "username", MaxLen::Name).is_ok())
        .ok_or_else(|| unusable("the provider sent no usable username"))?;
    let password_hash = helpers::hash_password(helpers::generate_random_hex(RANDOM_BYTES)).await?;
    let user_id = store::provision_user(&state.pool, username, &password_hash, subject)
        .await?
        .ok_or_else(|| unusable("an account with that username exists and is not linked"))?;
    audit_trail::record(
        &state.pool,
        Actor {
            user_id,
            username,
            ip: Some(ip),
        },
        Some(AuditTarget::User(user_id)),
        AuditEvent::ProvisionSsoUser {
            username: username.to_owned(),
            issuer: subject.issuer.to_owned(),
            subject: subject.subject.to_owned(),
        },
    )
    .await;
    Ok(user_id)
}

/// Gives the user the roles and groups their groups at the provider map to.
async fn sync_access(
    state: &AppState,
    actor: Actor<'_>,
    provider_groups: &[String],
) -> Result<(), ApiError> {
    let change = store::sync_access(&state.pool, actor.user_id, provider_groups).await?;
    if change.admin_role_kept {
        tracing::warn!(
            user_id = actor.user_id,
            "the provider no longer makes this user an admin, but no other admin with a password \
             would be left, so they keep the role"
        );
    }
    if change.before == change.after {
        return Ok(());
    }
    audit_trail::record(
        &state.pool,
        actor,
        Some(AuditTarget::User(actor.user_id)),
        AuditEvent::SyncSsoAccess {
            username: actor.username.to_owned(),
            roles_before: change.before.roles,
            roles_after: change.after.roles,
            groups_before: change.before.groups,
            groups_after: change.after.groups,
            admin_role_kept: change.admin_role_kept,
        },
    )
    .await;
    Ok(())
}
