// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    audit::AuditEvent,
    sso::{SetSsoIdentityRequest, SsoAccount},
};
use sqlx::PgPool;

use super::enabled_provider;
use crate::{
    AppState,
    api::{
        audit_trail::{self, Actor, AuditTarget, ClientIp},
        auth::{AuthUser, RequireAdmin},
        helpers::{self, MaxLen},
    },
    db::{
        self,
        oidc::{self as store, SubjectAt},
    },
    error::{ApiError, ApiJson},
};

async fn account_of(pool: &PgPool, user_id: i64) -> Result<Json<SsoAccount>, ApiError> {
    Ok(Json(SsoAccount {
        enabled: store::get_provider(pool)
            .await?
            .is_some_and(|provider| provider.enabled),
        has_password: store::has_password(pool, user_id).await?,
        identity: store::get_identity(pool, user_id).await?,
    }))
}

/// Unlinks `user_id` and records that `actor` did it.
async fn unlink(pool: &PgPool, actor: Actor<'_>, user_id: i64) -> Result<StatusCode, ApiError> {
    let user = db::get_user_by_id(pool, user_id).await?;
    let identity = store::unlink_identity(pool, user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("the account is not linked".to_owned()))?;
    audit_trail::record(
        pool,
        actor,
        Some(AuditTarget::User(user_id)),
        AuditEvent::UnlinkSsoIdentity {
            username: user.username,
            issuer: identity.issuer,
            subject: identity.subject,
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/auth/sso/account",
    tag = "Authentication",
    operation_id = "getSsoAccount",
    responses(
        (status = 200, description = "Single sign-on for the signed-in user", body = SsoAccount),
        (status = 401, description = "Not authenticated"),
    )
)]
/// Whether the signed-in user's account is linked to the provider.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn get_own(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<SsoAccount>, ApiError> {
    auth.require_account_access()?;
    account_of(&state.pool, auth.user_id).await
}

#[utoipa::path(
    delete,
    path = "/api/auth/sso/account",
    tag = "Authentication",
    operation_id = "unlinkSsoAccount",
    responses(
        (status = 204, description = "Unlinked"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Called with a restricted API token"),
        (status = 404, description = "The account is not linked"),
        (status = 409, description = "The provider is the user's only way to sign in"),
    )
)]
/// Unlink the signed-in user's account from the provider.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if they could not sign in any more without it, or
/// [`ApiError::NotFound`] if the account is not linked.
pub async fn unlink_own(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
) -> Result<StatusCode, ApiError> {
    auth.require_account_access()?;
    if !store::has_password(&state.pool, auth.user_id).await?
        || !store::password_login_allowed(&state.pool, auth.user_id).await?
    {
        return Err(ApiError::Conflict(
            "the provider is the only way to sign in to this account".to_owned(),
        ));
    }
    unlink(&state.pool, Actor::new(&auth, ip), auth.user_id).await
}

#[utoipa::path(
    get,
    path = "/api/users/{user_id}/sso",
    tag = "Users",
    operation_id = "getUserSsoAccount",
    params(("user_id" = i64, Path, description = "User ID")),
    responses(
        (status = 200, description = "How single sign-on concerns the user", body = SsoAccount),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "User not found"),
    )
)]
/// Whether a user's account is linked to the provider (admin only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the user does not exist.
pub async fn get_user(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(user_id): Path<i64>,
) -> Result<Json<SsoAccount>, ApiError> {
    account_of(&state.pool, user_id).await
}

/// Refuses an admin their own account: linking it through the profile asks for
/// the password, and unlinking there checks that another way to sign in is
/// left. Without this, a stolen admin session could link the account to the
/// thief's own user at the provider.
fn refuse_own_account(admin: &AuthUser, user_id: i64) -> Result<(), ApiError> {
    if user_id == admin.user_id {
        return Err(ApiError::BadRequest(
            "link or unlink your own account on your profile".to_owned(),
        ));
    }
    Ok(())
}

#[utoipa::path(
    put,
    path = "/api/users/{user_id}/sso",
    tag = "Users",
    operation_id = "linkUserSsoAccount",
    params(("user_id" = i64, Path, description = "User ID")),
    request_body = SetSsoIdentityRequest,
    responses(
        (status = 204, description = "Linked"),
        (status = 400, description = "The subject is empty or too long, or it is the caller's own \
            account"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "User not found"),
        (status = 409, description = "Single sign-on is off, or the subject is taken"),
    )
)]
/// Link a user's account to a user at the provider by their `sub` claim (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an unusable subject or the caller's own account,
/// [`ApiError::NotFound`] if the user does not exist, or [`ApiError::Conflict`] if single sign-on
/// is off or the subject is linked to another account.
pub async fn link_user(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(user_id): Path<i64>,
    ApiJson(req): ApiJson<SetSsoIdentityRequest>,
) -> Result<StatusCode, ApiError> {
    refuse_own_account(&admin, user_id)?;
    let subject = req.subject.trim();
    helpers::validate_non_empty(subject, "subject")?;
    helpers::validate_max_len(subject, "subject", MaxLen::Name)?;
    let user = db::get_user_by_id(&state.pool, user_id).await?;
    let issuer = enabled_provider(&state.pool).await?.issuer;
    let linked = store::link_identity(
        &state.pool,
        user_id,
        SubjectAt {
            issuer: &issuer,
            subject,
        },
    )
    .await?;
    if !linked {
        return Err(ApiError::Conflict(
            "this subject is linked to another account".to_owned(),
        ));
    }
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::User(user_id)),
        AuditEvent::LinkSsoIdentity {
            username: user.username,
            issuer,
            subject: subject.to_owned(),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/api/users/{user_id}/sso",
    tag = "Users",
    operation_id = "unlinkUserSsoAccount",
    params(("user_id" = i64, Path, description = "User ID")),
    responses(
        (status = 204, description = "Unlinked; every session of the user is signed out"),
        (status = 400, description = "The caller's own account"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "User not found, or their account is not linked"),
    )
)]
/// Unlink a user's account from the provider and sign them out everywhere (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for the caller's own account, or [`ApiError::NotFound`] if
/// the user does not exist or is not linked.
pub async fn unlink_user(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(user_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    refuse_own_account(&admin, user_id)?;
    let status = unlink(&state.pool, Actor::new(&admin, ip), user_id).await?;
    db::delete_user_sessions(&state.pool, user_id).await?;
    Ok(status)
}
