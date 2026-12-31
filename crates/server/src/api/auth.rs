// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Json,
    extract::{ConnectInfo, FromRequestParts, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use shared::{
    audit::{AuditEvent, LoginMethod},
    responses::{
        LoginResponse, MeResponse, RefreshSessionResponse, SessionListResponse, SessionResponse,
        UserPreferences, UserResponse,
    },
    time::Timestamp,
    types::{ApiTokenPermissions, ApiTokenScope},
};
use uuid::Uuid;

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    helpers,
    principal::Principal,
    users,
};
use crate::{
    AppState,
    api::tokens::hash_token,
    cookies, db,
    error::{ApiError, ApiJson},
};

mod fetch_site;

pub(crate) use fetch_site::is_mutating;

const MAX_LOGIN_ATTEMPTS: i64 = 5;
const LOGIN_WINDOW_MINUTES: i32 = 15;

/// Per-account lockout is triggered after this many consecutive failed attempts.
const MAX_ACCOUNT_FAILURES: i64 = 10;
/// Minimum time between `last_seen_at` writes for a single session. Sliding
/// the idle-timeout window on literally every authenticated request would
/// put a DB write on the hot path of every API call; throttling to once per
/// interval keeps the idle timeout accurate (any activity within the last
/// `session_idle_timeout_minutes` still counts) without the write
/// amplification.
const LAST_SEEN_UPDATE_THROTTLE_SECONDS: i64 = 60;

/// Used in place of a real password hash when a username doesn't exist, so
/// that `verify_password` below still runs a real bcrypt comparison and
/// takes comparable time to the real-user paths -- otherwise a nonexistent
/// username would short-circuit fast and be distinguishable from a real one
/// by response timing. Must be a valid bcrypt hash at the *same cost* as
/// [`helpers::hash_password`] ([`helpers::BCRYPT_COST`]); a mismatched cost
/// changes bcrypt's work factor exponentially and reopens the timing
/// side-channel this exists to close. Never matches any real password: the
/// digest is an arbitrary fixed one, not derived from user input.
const DUMMY_BCRYPT_HASH: &str = "$2b$12$C6uGFZbRgasN.5dBXeaw8eCCM2.6QkeETDzx5hiCGnRyfvdYRKmIO";

/// Authenticated user extracted from a session cookie or bearer token.
#[derive(Clone)]
pub struct AuthUser {
    /// The user's database ID.
    pub user_id: i64,
    /// The user's username.
    pub username: String,
    /// Session ID if authenticated via cookie, None if via bearer token. The
    /// part of the cookie that stays the same for the session's whole life;
    /// after a refresh it is not enough to authenticate with.
    pub session_id: Option<String>,
    /// What the restricted API token the request came with limits it to;
    /// `None` for a session or a full token.
    pub token: Option<Arc<ApiTokenPermissions>>,
}

shared::redacted_debug!(struct AuthUser { user_id, username, session_id: _, token });

impl AuthUser {
    /// Who permission checks for this request are made for.
    #[must_use]
    pub fn principal(&self) -> Principal<'_> {
        Principal {
            user_id: self.user_id,
            token: self.token.as_deref(),
        }
    }

    /// Requires a credential that may manage the user's account: their
    /// password, two-factor authentication, sessions, API tokens, push
    /// subscriptions and preferences. A restricted token may not, or it could
    /// mint itself a full token, lock its owner out, or have the owner's
    /// notifications, about repositories it cannot see, sent to itself.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Forbidden`] for a restricted API token.
    pub fn require_account_access(&self) -> Result<(), ApiError> {
        if self.token.is_some() {
            return Err(ApiError::Forbidden(
                "a restricted API token cannot manage the account".to_string(),
            ));
        }
        Ok(())
    }
}

const ALLOWED_PATHS_DURING_PASSWORD_CHANGE: &[&str] = &[
    "/api/auth/change-password",
    "/api/auth/logout",
    "/api/auth/me",
    "/api/auth/totp/setup",
    "/api/auth/totp/verify",
    "/api/auth/totp/disable",
];

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // If `auth_tracking_middleware` (rate_limit.rs) already extracted the
        // authenticated user, reuse it from request extensions -- avoids an
        // extra DB round trip on every request.
        if let Some(auth_user) = parts.extensions.get::<AuthUser>() {
            return Ok(auth_user.clone());
        }

        if let Some(token_user) = try_bearer_auth(parts, state).await? {
            return Ok(token_user);
        }

        let cookie = cookies::session_cookie(&parts.headers)
            .ok_or_else(|| ApiError::Unauthorized("not authenticated".to_string()))?;
        fetch_site::refuse_other_origins(parts)?;
        authenticate_session(state, cookie, parts.uri.path(), SessionUse::Request).await
    }
}

/// Separates the session ID in a session cookie from the secret a refresh adds.
const SESSION_SECRET_SEPARATOR: char = '.';

/// The session ID in a session cookie: all of it as set at login, or
/// `<session ID>.<secret>` once the session has been refreshed.
fn session_id_of(cookie: &str) -> &str {
    cookie
        .split_once(SESSION_SECRET_SEPARATOR)
        .map_or(cookie, |(session_id, _)| session_id)
}

/// Whether checking a session counts as the user being active on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionUse {
    /// A request the user made: slides the idle-timeout window forward.
    Request,
    /// A background re-check of a session that is already in use (a live
    /// WebSocket re-validating itself). It must not keep an idle session
    /// alive on its own, so it leaves `last_seen_at` alone.
    Recheck,
}

/// Authenticates a session cookie value with every check a fully signed-in
/// session has to pass: it exists and has not expired, the cookie has not been
/// replaced by a refresh (beyond a short grace period), it is not idle past
/// `session_idle_timeout_minutes` (unless it is a remember-me session), it is
/// not still waiting for TOTP verification, and its user is not required to
/// change their password first (outside [`ALLOWED_PATHS_DURING_PASSWORD_CHANGE`]).
///
/// The [`AuthUser`] extractor uses this for cookie authentication; the UI
/// WebSocket uses it on upgrade and again periodically for as long as the
/// socket stays open.
///
/// # Errors
///
/// Returns [`ApiError::Unauthorized`] if the session is unknown, expired,
/// refreshed since, idle or pending TOTP, and [`ApiError::Forbidden`] if the user must change
/// their password before using `path`.
pub async fn authenticate_session(
    state: &AppState,
    cookie: String,
    path: &str,
    session_use: SessionUse,
) -> Result<AuthUser, ApiError> {
    let session_id = session_id_of(&cookie);
    let hashed_id = hash_token(session_id);
    let credential = db::SessionCredential {
        session_id: &hashed_id,
        hash: &hash_token(&cookie),
    };
    let session = db::get_session_by_credential(&state.pool, credential).await?;
    let user = db::get_user_by_id(&state.pool, session.user_id).await?;

    // Idle timeout check using the cached value from AppState. Remember-me
    // sessions are exempt: the user explicitly opted into staying signed
    // in for the full `remember_me` duration (see `create_session_response`),
    // so cutting that short after a few hours of inactivity would defeat
    // the point of the checkbox. Those sessions are still bounded by their
    // `expires_at` (checked in `db::get_session_by_credential`), which the
    // client-side refresh moves out before it lapses, but never past
    // `db::MAX_SESSION_LIFETIME_HOURS` after login.
    let idle_timeout_minutes = state
        .session_idle_timeout_minutes
        .load(std::sync::atomic::Ordering::Relaxed);

    let idle_duration = Timestamp::now().since(session.last_seen_at);
    if !session.remember_me && idle_duration.as_mins() > idle_timeout_minutes {
        db::delete_session(&state.pool, &hashed_id).await?;
        return Err(ApiError::Unauthorized(
            "session expired due to inactivity".to_string(),
        ));
    }

    // Reject sessions pending TOTP verification - they are not fully authenticated.
    if session.pending_totp {
        return Err(ApiError::Unauthorized(
            "TOTP verification required".to_string(),
        ));
    }

    refuse_until_password_changed(&user, path)?;

    // Slide the idle-timeout window forward on authenticated requests,
    // not just `me()`/`refresh_session()` - otherwise a continuously
    // active user still gets force-logged-out once
    // `session_idle_timeout_minutes` has elapsed since login. Throttled
    // to avoid a DB write on every single request (see
    // LAST_SEEN_UPDATE_THROTTLE_SECONDS).
    if session_use == SessionUse::Request
        && idle_duration.as_secs() >= LAST_SEEN_UPDATE_THROTTLE_SECONDS
    {
        db::update_session_last_seen(&state.pool, &hashed_id).await?;
    }

    Ok(AuthUser {
        user_id: user.id,
        username: user.username,
        session_id: Some(session_id.to_owned()),
        token: None,
    })
}

/// Holds a user who must change their password first to
/// [`ALLOWED_PATHS_DURING_PASSWORD_CHANGE`], whatever they authenticated with.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for any other `path`.
fn refuse_until_password_changed(user: &db::UserRow, path: &str) -> Result<(), ApiError> {
    if user.must_change_password && !ALLOWED_PATHS_DURING_PASSWORD_CHANGE.contains(&path) {
        return Err(ApiError::Forbidden(
            "password change required before accessing this resource".to_string(),
        ));
    }
    Ok(())
}

/// The token in an `Authorization: Bearer <token>` header, if the request has
/// one.
#[must_use]
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn try_bearer_auth(parts: &Parts, state: &AppState) -> Result<Option<AuthUser>, ApiError> {
    let Some(token) = bearer_token(&parts.headers) else {
        return Ok(None);
    };

    let token_hash = hash_token(token);
    let lookup = db::get_user_by_token_hash(&state.pool, &token_hash).await?;
    let token = token_restriction(lookup.scope, lookup.permissions)?;
    db::update_api_token_last_used(&state.pool, &token_hash).await?;

    let user = db::get_user_by_id(&state.pool, lookup.user_id).await?;
    refuse_until_password_changed(&user, parts.uri.path())?;

    Ok(Some(AuthUser {
        user_id: user.id,
        username: user.username,
        session_id: None,
        token,
    }))
}

/// What a stored API token restricts its owner to: `None` for a full token,
/// the token's permissions for a restricted one.
///
/// # Errors
///
/// Returns [`ApiError::Unauthorized`] for a monitoring token, which
/// authenticates no user, and for a scope that does not match whether
/// permissions are stored (the table's constraints rule that out; refuse
/// rather than guess).
fn token_restriction(
    scope: ApiTokenScope,
    permissions: Option<ApiTokenPermissions>,
) -> Result<Option<Arc<ApiTokenPermissions>>, ApiError> {
    match (scope, permissions) {
        (ApiTokenScope::Full, None) => Ok(None),
        (ApiTokenScope::Restricted, Some(permissions)) => Ok(Some(Arc::new(permissions))),
        // A monitoring token only ever reads `/metrics`, which checks it
        // itself; every endpoint that authenticates a user refuses it.
        (ApiTokenScope::Monitoring, _) => Err(ApiError::Unauthorized(
            "monitoring tokens can only read /metrics".to_string(),
        )),
        (ApiTokenScope::Full, Some(_)) | (ApiTokenScope::Restricted, None) => {
            Err(ApiError::Unauthorized("invalid api token".to_string()))
        }
    }
}

/// Extractor that requires the current user to have admin (delete repo) permission.
pub struct RequireAdmin(pub AuthUser);

impl FromRequestParts<AppState> for RequireAdmin {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth_user = AuthUser::from_request_parts(parts, state).await?;
        require_admin(&state.pool, &auth_user).await?;
        Ok(Self(auth_user))
    }
}

/// Fails unless `auth_user` passes [`RequireAdmin`], for a handler only some
/// of whose requests are for admins.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] if the user is not an admin.
pub(super) async fn require_admin(
    pool: &sqlx::PgPool,
    auth_user: &AuthUser,
) -> Result<(), ApiError> {
    let effective =
        crate::api::principal::effective_permissions(pool, auth_user.principal()).await?;
    if !crate::api::principal::administers_repos(auth_user.principal(), &effective) {
        return Err(ApiError::Forbidden("admin access required".to_string()));
    }
    Ok(())
}

/// Login credentials.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct LoginRequest {
    /// Username.
    pub username: String,
    /// Password.
    pub password: String,
    /// Whether to extend the session for 7 days.
    #[serde(default)]
    pub remember_me: bool,
}

shared::redacted_debug!(struct LoginRequest { username, password: _, remember_me });

/// Response for a session refresh operation.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RefreshResponse {
    /// New session expiration timestamp.
    pub session_expires_at: Timestamp,
}

#[utoipa::path(
    post,
    path = "/api/auth/login",
    tag = "Authentication",
    operation_id = "login",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Login successful", body = LoginResponse),
        (status = 400, description = "Username longer than any account may have"),
        (status = 401, description = "Invalid credentials"),
        (status = 429, description = "Too many failed login attempts"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Log in with username and password.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the username is longer than any account's may be
/// - [`ApiError::TooManyRequests`]: the caller has exceeded a rate limit
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Unauthorized`]: the caller is not authenticated
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<Response, ApiError> {
    // Every attempt stores the username, so bound it by what `create_user`
    // accepts. The answer depends on the length alone, never on who exists.
    helpers::validate_max_len(&req.username, "username", helpers::MaxLen::Name)?;

    let client_ip = state.client_ip_resolver.resolve(peer.ip(), &headers);
    let ip = client_ip.to_string();

    // Reserve this attempt before checking the password: the per-(username,
    // IP) limit, the account's lock state and the stored attempt row are
    // decided in one serialized step, so concurrent requests cannot all see
    // a count under the limit and then each get a guess in.
    let limits = db::LoginLimits {
        max_per_source: MAX_LOGIN_ATTEMPTS,
        window_minutes: LOGIN_WINDOW_MINUTES,
        max_account_failures: MAX_ACCOUNT_FAILURES,
    };
    let attempt = match db::begin_login_attempt(&state.pool, &req.username, &ip, limits).await? {
        db::LoginGate::Throttled => {
            return Err(ApiError::TooManyRequests(
                "Too many failed login attempts. Try again later.".to_string(),
            ));
        }
        db::LoginGate::Admitted(attempt) => attempt,
    };

    // Everything between the reservation above and its outcome runs in
    // `check_password`, so an error there (a failed query, say) drops the
    // reservation instead of leaving it behind as a failed attempt that
    // counts toward the throttle and the account lockout.
    let (user_resp, totp_enabled) = match check_password(&state, &req, &attempt).await {
        Err(err) => return Err(db::abandon_login_attempt(&state.pool, attempt, err).await),
        // A wrong password, or a right one that the lockout refuses, both go
        // through the same DB path (the lockout logic no-ops its
        // re-lock/escalation while the account is still locked) and return
        // the identical 401, so neither the body nor the timing tells an
        // attacker whether the account is locked.
        Ok(PasswordVerdict::Rejected) => {
            db::record_login_failure(&state.pool, attempt, MAX_ACCOUNT_FAILURES).await?;
            return Err(ApiError::Unauthorized("invalid credentials".to_string()));
        }
        Ok(PasswordVerdict::Accepted { user, totp_enabled }) => (user, totp_enabled),
    };

    if totp_enabled {
        // Password check passed, but authentication isn't complete until the
        // TOTP step below also succeeds -- deliberately *not* clearing the
        // account lockout or recording a successful login_attempts row
        // here. Doing so this early would let a correct-password guess
        // reset the password-lockout escalation tier (and mark the audit
        // trail as "successful") before the caller has proven they also
        // hold the TOTP secret. `totp_verify_login` (totp.rs) records the
        // real success once the TOTP code is verified, so the reserved
        // attempt is dropped rather than left behind as a failure. Dropping
        // it is best effort: a right password must not turn into an error.
        db::release_login_attempt(&state.pool, attempt).await;
        let temp_token = Uuid::new_v4().to_string();
        let temp_hashed = hash_token(&temp_token);
        let temp_expires = Timestamp::now()
            .checked_add(shared::time::minutes(10))
            .ok_or_else(|| {
                ApiError::Internal("failed to compute temp session expiry".to_string())
            })?;
        db::insert_session(
            &state.pool,
            &temp_hashed,
            user_resp.id,
            temp_expires,
            req.remember_me,
            true,
        )
        .await?;

        let body = Json(LoginResponse {
            user: user_resp,
            session_expires_at: temp_expires,
            remember_me: req.remember_me,
            totp_required: true,
            temp_token: Some(temp_token),
        });
        return Ok(body.into_response());
    }

    // No TOTP step required, so this is the actual completion of login.
    db::record_login_success(&state.pool, attempt).await?;

    let response = create_session_response(
        &state,
        user_resp,
        req.remember_me,
        SessionOrigin {
            ip: client_ip,
            method: LoginMethod::Password,
        },
    )
    .await?;
    Ok(response)
}

/// What the password step of a login decided.
enum PasswordVerdict {
    /// The password is wrong, or the account lockout refuses this attempt.
    Rejected,
    /// The password is right and the lockout lets it through.
    Accepted {
        /// The user who logged in.
        user: UserResponse,
        /// Whether the login still waits for a second factor.
        totp_enabled: bool,
    },
}

/// Checks the password of an admitted login attempt and looks up what the
/// rest of the login needs.
///
/// # Errors
///
/// Returns the error of any lookup that fails, or [`ApiError::Unauthorized`]
/// if the stored hash cannot be checked at all. Either way no outcome was
/// decided, and the caller drops the reserved attempt.
async fn check_password(
    state: &AppState,
    req: &LoginRequest,
    attempt: &db::LoginAttempt,
) -> Result<PasswordVerdict, ApiError> {
    // Look up user. If not found, use a dummy hash so that the bcrypt
    // verification below runs in constant time regardless of whether the
    // username exists -- preventing a timing side-channel that could be used
    // to enumerate valid usernames.
    let (user, hash) = match db::get_user_password_hash(&state.pool, &req.username).await {
        Ok(result) => result,
        Err(ApiError::NotFound(_)) => {
            let dummy_user = db::UserRow {
                id: 0,
                username: req.username.clone(),
                must_change_password: false,
                created_at: Timestamp::now(),
                last_login_at: None,
                locked_until: None,
            };
            (dummy_user, DUMMY_BCRYPT_HASH.to_string())
        }
        Err(other) => return Err(other),
    };

    // Run the (real or dummy) bcrypt verification unconditionally, before
    // branching on lockout state, so that the locked/not-found/wrong-password
    // outcomes are indistinguishable by response timing. Branching on the
    // lock state before this call would let an attacker detect the exact
    // moment a candidate username gets locked out by watching responses go
    // fast again, re-opening the username-enumeration side channel.
    let password = req.password.clone();
    let valid = helpers::verify_password(password, hash.clone())
        .await
        .map_err(|_| ApiError::Unauthorized("invalid credentials".to_string()))?;

    // The lockout lets a right password through from an IP that has logged
    // in to the account before; see `LoginAttempt::refused_by_lockout`.
    // While single sign-on is required, a right password of anyone but the
    // emergency account gets the same answer as a wrong one, so the login
    // page does not confirm passwords it does not accept.
    let allowed = db::oidc::password_login_allowed(&state.pool, user.id).await?;
    if !valid || !allowed || attempt.refused_by_lockout() {
        return Ok(PasswordVerdict::Rejected);
    }
    upgrade_password_hash(&state.pool, user.id, &req.password, &hash).await;

    let user = users::user_row_to_response(&state.pool, user).await?;

    // Check if TOTP is enabled for this user
    let totp_fields = db::get_user_totp_fields(&state.pool, user.id).await?;
    Ok(PasswordVerdict::Accepted {
        user,
        totp_enabled: totp_fields.is_some_and(|f| f.enabled),
    })
}

/// Replaces the stored `hash` of a password that was just found right if it
/// was made at a lower cost than new ones are: only a login has the plaintext
/// that takes. Best effort: the old hash still works, so a failure is logged
/// and the next login tries again.
async fn upgrade_password_hash(pool: &sqlx::PgPool, user_id: i64, password: &str, hash: &str) {
    if !helpers::is_below_current_cost(hash) {
        return;
    }
    let upgraded = async {
        let stronger = helpers::hash_password(password.to_owned()).await?;
        db::replace_password_hash(pool, user_id, hash, &stronger).await
    };
    if let Err(e) = upgraded.await {
        tracing::warn!(user_id, error = %e, "failed to upgrade a password hash");
    }
}

/// Where a completed login came from, and how the user proved who they are.
#[derive(Debug, Clone, Copy)]
pub(super) struct SessionOrigin {
    /// The client's resolved IP address.
    pub ip: IpAddr,
    /// How the user authenticated.
    pub method: LoginMethod,
}

/// A session a completed login opened.
pub(super) struct OpenedSession {
    /// When it expires.
    pub expires_at: Timestamp,
    /// The `Set-Cookie` header that signs the browser in.
    pub cookie: HeaderValue,
}

/// Creates a new user session and audits the login.
///
/// This is the single point of session creation shared by every way to log
/// in: password, TOTP, recovery code and single sign-on.
pub(super) async fn open_session(
    state: &AppState,
    user_id: i64,
    username: &str,
    remember_me: bool,
    origin: SessionOrigin,
) -> Result<OpenedSession, ApiError> {
    let pool = &state.pool;
    let session_id = Uuid::new_v4().to_string();
    let (ttl_hours, max_age_secs) = if remember_me {
        (24 * 7, 7 * 86400)
    } else {
        (24, 86400)
    };
    let expires_at = Timestamp::now()
        .checked_add(shared::time::hours(ttl_hours))
        .unwrap_or_else(Timestamp::now);

    let hashed_id = hash_token(&session_id);
    db::insert_session(pool, &hashed_id, user_id, expires_at, remember_me, false).await?;
    db::update_last_login(pool, user_id).await?;
    audit_trail::record(
        pool,
        Actor {
            user_id,
            username,
            ip: Some(origin.ip),
        },
        Some(AuditTarget::User(user_id)),
        AuditEvent::Login {
            method: origin.method,
        },
    )
    .await;
    let cookie =
        cookies::session_set_cookie(Some(&session_id), max_age_secs, state.cookie_security)?;
    Ok(OpenedSession { expires_at, cookie })
}

/// Opens a session with [`open_session`] and returns the login response that
/// carries its cookie.
pub(super) async fn create_session_response(
    state: &AppState,
    user: UserResponse,
    remember_me: bool,
    origin: SessionOrigin,
) -> Result<Response, ApiError> {
    let session = open_session(state, user.id, &user.username, remember_me, origin).await?;
    let body = Json(LoginResponse {
        user,
        session_expires_at: session.expires_at,
        remember_me,
        totp_required: false,
        temp_token: None,
    });
    Ok(([(header::SET_COOKIE, session.cookie)], body).into_response())
}

#[utoipa::path(
    post,
    path = "/api/auth/logout",
    tag = "Authentication",
    operation_id = "logout",
    responses(
        (status = 204, description = "Logged out successfully"),
        (status = 400, description = "Cannot logout with token auth"),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Log out and invalidate the current session.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn logout(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
) -> Result<Response, ApiError> {
    let Some(session_id) = &auth.session_id else {
        return Err(ApiError::BadRequest(
            "cannot logout with token auth".to_string(),
        ));
    };
    db::delete_session(&state.pool, &hash_token(session_id)).await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::User(auth.user_id)),
        AuditEvent::Logout {},
    )
    .await;

    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookies::session_set_cookie(None, 0, state.cookie_security)
            .map_err(|e| ApiError::Internal(format!("failed to build cookie header: {e}")))?,
    );
    Ok(response)
}

#[utoipa::path(
    get,
    path = "/api/auth/me",
    tag = "Authentication",
    operation_id = "me",
    responses(
        (status = 200, description = "Current user info", body = MeResponse),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Get the currently authenticated user.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn me(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<MeResponse>, ApiError> {
    let user = db::get_user_by_id(&state.pool, auth.user_id).await?;
    let (session_expires_at, remember_me) = if let Some(ref session_id) = auth.session_id {
        let hashed_id = hash_token(session_id);
        // last_seen_at is already (throttled) updated by the AuthUser
        // extractor above - no need to update it again here.
        let session = db::get_session(&state.pool, &hashed_id).await?;
        (Some(session.expires_at), session.remember_me)
    } else {
        (None, false)
    };
    let role = users::get_user_role_string(&state.pool, auth.user_id).await?;
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;

    let can_view_wake_secrets =
        crate::api::principal::reads_every_repo(auth.principal(), &effective);
    let totp_fields = db::get_user_totp_fields(&state.pool, auth.user_id).await?;
    let totp_enabled = totp_fields.is_some_and(|f| f.enabled);

    Ok(Json(MeResponse {
        id: auth.user_id,
        username: auth.username,
        role,
        must_change_password: user.must_change_password,
        session_expires_at,
        remember_me,
        can_upgrade_agent: effective.can_upgrade_agent || effective.can_delete_repo,
        can_view_wake_secrets,
        totp_enabled,
    }))
}

#[utoipa::path(
    post,
    path = "/api/auth/refresh",
    tag = "Authentication",
    operation_id = "refresh_session",
    responses(
        (status = 200, description = "Session extended", body = RefreshSessionResponse),
        (status = 400, description = "Not a remember-me session or token auth"),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Extend a remember-me session before it expires.
///
/// The session gets another 7 days, but never more than 30 days in all since
/// login, and a new cookie; the one it replaces stops working after a minute.
/// When another request has just refreshed the session, nothing changes and no
/// cookie is set: the browser takes the one the other response carries.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn refresh_session(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some((session_id, cookie)) = auth.session_id.zip(cookies::session_cookie(&headers)) else {
        return Err(ApiError::BadRequest(
            "cannot refresh with token auth".to_string(),
        ));
    };

    let hashed_id = hash_token(&session_id);
    let session = db::get_session(&state.pool, &hashed_id).await?;
    if !session.remember_me {
        return Err(ApiError::BadRequest(
            "not a remember-me session".to_string(),
        ));
    }

    let secret = helpers::generate_random_hex(32);
    let new_cookie = format!("{session_id}{SESSION_SECRET_SEPARATOR}{secret}");
    let current = db::SessionCredential {
        session_id: &hashed_id,
        hash: &hash_token(&cookie),
    };
    let Some(refreshed) =
        db::refresh_session(&state.pool, current, &hash_token(&new_cookie)).await?
    else {
        let session = db::get_session(&state.pool, &hashed_id).await?;
        return Ok(Json(RefreshSessionResponse {
            session_expires_at: session.expires_at,
        })
        .into_response());
    };

    let mut response = Json(RefreshSessionResponse {
        session_expires_at: refreshed.expires_at,
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookies::session_set_cookie(
            Some(&new_cookie),
            refreshed.remaining_secs,
            state.cookie_security,
        )
        .map_err(|e| ApiError::Internal(format!("failed to build cookie header: {e}")))?,
    );
    Ok(response)
}

/// Request payload for changing the current user's password.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct ChangePasswordRequest {
    /// The password the account has now. Required, except while the account
    /// is being made to change its password.
    #[serde(default)]
    pub current_password: Option<String>,
    /// The new password (minimum 8 characters).
    pub new_password: String,
    /// Also delete every API token of the account.
    #[serde(default)]
    pub revoke_api_tokens: bool,
}

shared::redacted_debug!(struct ChangePasswordRequest {
    current_password: _,
    new_password: _,
    revoke_api_tokens,
});

#[utoipa::path(
    post,
    path = "/api/auth/change-password",
    tag = "Authentication",
    operation_id = "change_password",
    request_body = ChangePasswordRequest,
    responses(
        (status = 204, description = "Password changed; other sessions signed out"),
        (status = 400, description = "Password too short, or current password missing or wrong"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Called with an API token instead of a signed-in session"),
        (status = 429, description = "Too many wrong current passwords"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Change the current user's password.
///
/// The current password has to be given, so that a stolen session alone
/// cannot take the account over, and an API token cannot be used at all.
/// Every other session of the account is signed out, and its API tokens are
/// deleted too when `revoke_api_tokens` is set.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for a request authenticated with an API
/// token, [`ApiError::BadRequest`] for a short new password or a missing or
/// wrong current password, or [`ApiError::TooManyRequests`] while wrong
/// current passwords have locked the account.
pub async fn change_password(
    State(state): State<AppState>,
    auth: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<ChangePasswordRequest>,
) -> Result<StatusCode, ApiError> {
    let Some(session_id) = auth.session_id.as_deref() else {
        return Err(ApiError::Forbidden(
            "a password can only be changed from a signed-in session, not with an API token"
                .to_string(),
        ));
    };
    if req.new_password.len() < 8 {
        return Err(ApiError::BadRequest(
            "password must be at least 8 characters".to_string(),
        ));
    }
    let user = db::get_user_by_id(&state.pool, auth.user_id).await?;
    if !user.must_change_password {
        let Some(current) = req.current_password else {
            return Err(ApiError::BadRequest(
                "the current password is required".to_string(),
            ));
        };
        super::totp::verify_current_password(&state, &auth, peer, &headers, current).await?;
    }

    let hash = helpers::hash_password(req.new_password).await?;
    let keep_session = hash_token(session_id);
    db::change_user_password(
        &state.pool,
        auth.user_id,
        &hash,
        db::PasswordChangeEffects {
            keep_session: Some(&keep_session),
            revoke_api_tokens: req.revoke_api_tokens,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/auth/preferences",
    tag = "Authentication",
    operation_id = "get_preferences",
    responses(
        (status = 200, description = "User preferences", body = UserPreferences),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Get the current user's preferences.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_preferences(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<UserPreferences>, ApiError> {
    Ok(Json(
        db::get_user_preferences(&state.pool, auth.user_id).await?,
    ))
}

#[utoipa::path(
    put,
    path = "/api/auth/preferences",
    tag = "Authentication",
    operation_id = "update_preferences",
    request_body(content = UserPreferences, description = "The user's complete preferences"),
    responses(
        (status = 200, description = "Updated preferences", body = UserPreferences),
        (status = 400, description = "Invalid preferences"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "A restricted API token cannot manage the account"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Replace the current user's preferences.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid, and
/// [`ApiError::Forbidden`] for a restricted API token.
pub async fn update_preferences(
    auth: AuthUser,
    State(state): State<AppState>,
    ApiJson(preferences): ApiJson<UserPreferences>,
) -> Result<Json<UserPreferences>, ApiError> {
    auth.require_account_access()?;
    db::set_user_preferences(&state.pool, auth.user_id, &preferences).await?;
    Ok(Json(preferences))
}

#[utoipa::path(
    get,
    path = "/api/auth/sessions",
    tag = "Authentication",
    operation_id = "list_sessions",
    summary = "List all active sessions for the current user",
    responses(
        (status = 200, description = "List of active sessions", body = SessionListResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_sessions(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<SessionListResponse>, ApiError> {
    auth.require_account_access()?;
    let sessions = db::list_sessions_for_user(&state.pool, auth.user_id).await?;

    let current_session_id = auth.session_id.map(|s| hash_token(&s));
    let sessions: Vec<SessionResponse> = sessions
        .into_iter()
        .map(|s| SessionResponse {
            current: current_session_id.as_deref() == Some(&s.id),
            id: s.id,
            user_id: s.user_id,
            created_at: s.created_at,
            expires_at: s.expires_at,
            last_seen_at: s.last_seen_at,
            remember_me: s.remember_me,
        })
        .collect();

    Ok(Json(SessionListResponse { sessions }))
}

#[utoipa::path(
    delete,
    path = "/api/auth/sessions/{session_id}",
    tag = "Authentication",
    operation_id = "revoke_session",
    summary = "Revoke another active session (cannot revoke own current session)",
    responses(
        (status = 204, description = "Session revoked"),
        (status = 400, description = "Cannot revoke own current session"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Session not found"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, or
/// [`ApiError::NotFound`] if the session is not found, or
/// [`ApiError::BadRequest`] if the user tries to revoke their own session.
pub async fn revoke_session(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require_account_access()?;
    // The session_id from the path is already a hashed session ID (as returned
    // by list_sessions). Do NOT hash it again - the sessions table stores
    // hashed session IDs directly.
    let current_hashed = auth.session_id.map(|s| hash_token(&s));

    if current_hashed.as_deref() == Some(&session_id) {
        return Err(ApiError::BadRequest(
            "cannot revoke your own current session".to_string(),
        ));
    }

    let deleted = db::delete_session_by_id(&state.pool, &session_id, auth.user_id).await?;
    if !deleted {
        return Err(ApiError::NotFound("session not found".to_string()));
    }

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod hardening_tests;

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
mod tests {
    use shared::{
        responses::MeResponse,
        types::{ApiTokenPermissions, ApiTokenScope},
    };

    use super::{DUMMY_BCRYPT_HASH, helpers, token_restriction};
    use crate::error::ApiError;

    #[test]
    fn a_tokens_scope_decides_what_it_restricts_its_owner_to() {
        let permissions = ApiTokenPermissions {
            role_permissions: Vec::new(),
            repo_permissions: vec![shared::audit::RepoPermission::View],
            repo_ids: Some(vec![7]),
        };

        assert!(matches!(
            token_restriction(ApiTokenScope::Full, None),
            Ok(None)
        ));
        assert!(matches!(
            token_restriction(ApiTokenScope::Restricted, Some(permissions.clone())),
            Ok(Some(held)) if *held == permissions
        ));
        assert!(matches!(
            token_restriction(ApiTokenScope::Monitoring, None),
            Err(ApiError::Unauthorized(_))
        ));
        // What the table's constraints rule out is refused, never guessed at.
        assert!(matches!(
            token_restriction(ApiTokenScope::Full, Some(permissions)),
            Err(ApiError::Unauthorized(_))
        ));
        assert!(matches!(
            token_restriction(ApiTokenScope::Restricted, None),
            Err(ApiError::Unauthorized(_))
        ));
    }

    #[test]
    fn me_response_includes_can_upgrade_agent() {
        let response = MeResponse {
            id: 0,
            username: "test".to_string(),
            role: "admin".to_string(),
            must_change_password: false,
            session_expires_at: None,
            remember_me: false,
            can_upgrade_agent: true,
            can_view_wake_secrets: true,
            totp_enabled: false,
        };
        assert!(response.can_upgrade_agent);
    }

    #[test]
    fn dummy_bcrypt_hash_cost_matches_hash_password() {
        // hash_password() (helpers.rs) hashes real passwords at BCRYPT_COST. If
        // DUMMY_BCRYPT_HASH's cost ever drifts from that, bcrypt's
        // exponential work factor makes the nonexistent-username login path
        // measurably slower or faster than the real-user paths, reopening
        // the timing side-channel this constant exists to close. The cost
        // is encoded as the second '$'-delimited field of the hash string.
        let cost = DUMMY_BCRYPT_HASH
            .split('$')
            .nth(2)
            .expect("well-formed bcrypt hash has a cost field");
        assert_eq!(
            cost,
            helpers::BCRYPT_COST.to_string(),
            "dummy hash cost must match hash_password's cost"
        );
    }

    #[tokio::test]
    async fn verify_password_never_matches_the_dummy_hash() {
        // Doesn't measure timing; just confirms the dummy hash used to keep
        // the nonexistent-user login path running bcrypt (for timing
        // uniformity) never verifies as a match for any password.
        let result =
            helpers::verify_password("any-password".to_string(), DUMMY_BCRYPT_HASH.to_string())
                .await
                .unwrap();
        assert!(!result, "dummy hash must not match any password");
    }

    mod audit {
        use axum::{
            extract::{ConnectInfo, State},
            http::HeaderMap,
        };
        use shared::audit::{AuditEvent, LoginMethod};
        use sqlx::PgPool;

        use super::super::{AuthUser, ClientIp, LoginRequest, login, logout};
        use crate::{
            api::helpers,
            db,
            error::{ApiError, ApiJson},
            test_support::{audit_entries, audit_events, build_test_state},
        };

        const KEY: &[u8] = b"auth-audit-test-key";

        async fn attempt_login(pool: &PgPool, password: &str) -> Result<(), ApiError> {
            login(
                State(build_test_state(pool.clone(), KEY)),
                ConnectInfo("198.51.100.20:40000".parse().unwrap()),
                HeaderMap::new(),
                ApiJson(LoginRequest {
                    username: "login-user".to_owned(),
                    password: password.to_owned(),
                    remember_me: false,
                }),
            )
            .await
            .map(drop)
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_successful_password_login_is_audited_with_its_address(pool: PgPool) {
            let hash = helpers::hash_password("right-password".to_owned())
                .await
                .unwrap();
            let user = db::insert_user(&pool, "login-user", &hash).await.unwrap();

            attempt_login(&pool, "right-password").await.unwrap();

            let entries = audit_entries(&pool).await;
            let [entry] = entries.as_slice() else {
                panic!("expected exactly one audit entry, got {entries:?}");
            };
            assert_eq!(
                entry.event,
                AuditEvent::Login {
                    method: LoginMethod::Password
                }
            );
            assert_eq!(entry.user_id, Some(user.id));
            assert_eq!(entry.ip_address.as_deref(), Some("198.51.100.20"));
            assert!(
                !serde_json::to_string(&entries)
                    .unwrap()
                    .contains("right-password")
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_failed_login_is_left_to_the_login_attempts_table(pool: PgPool) {
            let hash = helpers::hash_password("right-password".to_owned())
                .await
                .unwrap();
            db::insert_user(&pool, "login-user", &hash).await.unwrap();

            let result = attempt_login(&pool, "wrong-password").await;

            assert!(matches!(result, Err(ApiError::Unauthorized(_))));
            assert_eq!(audit_events(&pool).await, Vec::<AuditEvent>::new());
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_logout_is_audited(pool: PgPool) {
            let user = db::insert_user(&pool, "leaving-user", "hash")
                .await
                .unwrap();

            logout(
                State(build_test_state(pool.clone(), KEY)),
                AuthUser {
                    user_id: user.id,
                    username: "leaving-user".to_owned(),
                    session_id: Some("session-being-ended".to_owned()),
                    token: None,
                },
                ClientIp(Some("203.0.113.9".parse().unwrap())),
            )
            .await
            .unwrap();

            let entries = audit_entries(&pool).await;
            let [entry] = entries.as_slice() else {
                panic!("expected exactly one audit entry, got {entries:?}");
            };
            assert_eq!(entry.event, AuditEvent::Logout {});
            assert_eq!(entry.target_type.as_deref(), Some("user"));
            assert_eq!(entry.ip_address.as_deref(), Some("203.0.113.9"));
        }
    }

    mod lockout {
        use axum::{
            extract::{ConnectInfo, State},
            http::HeaderMap,
        };
        use sqlx::PgPool;

        use super::super::{LoginRequest, login};
        use crate::{
            api::helpers,
            db,
            error::{ApiError, ApiJson},
            test_support::build_test_state,
        };

        const KEY: &[u8] = b"auth-lockout-test-key";
        const OWNER_ADDRESS: &str = "192.0.2.44:40000";

        async fn login_from(pool: &PgPool, address: &str, password: &str) -> Result<(), ApiError> {
            login(
                State(build_test_state(pool.clone(), KEY)),
                ConnectInfo(address.parse().unwrap()),
                HeaderMap::new(),
                ApiJson(LoginRequest {
                    username: "lockout-owner".to_owned(),
                    password: password.to_owned(),
                    remember_me: false,
                }),
            )
            .await
            .map(drop)
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn strangers_cannot_lock_the_owner_out_of_their_usual_address(pool: PgPool) {
            let hash = helpers::hash_password("owner-password".to_owned())
                .await
                .unwrap();
            db::insert_user(&pool, "lockout-owner", &hash)
                .await
                .unwrap();
            login_from(&pool, OWNER_ADDRESS, "owner-password")
                .await
                .unwrap();

            for address in ["203.0.113.1:1", "203.0.113.2:1"] {
                for _ in 0..5 {
                    let result = login_from(&pool, address, "guess").await;
                    assert!(matches!(result, Err(ApiError::Unauthorized(_))));
                }
            }

            let stranger = login_from(&pool, "203.0.113.3:1", "owner-password").await;
            assert!(
                matches!(stranger, Err(ApiError::Unauthorized(_))),
                "the lock still refuses a right password from an unknown address"
            );
            login_from(&pool, OWNER_ADDRESS, "owner-password")
                .await
                .expect("the owner's usual address passes the lock");
            let user = db::get_user_by_username(&pool, "lockout-owner")
                .await
                .unwrap();
            assert!(user.locked_until.is_none());
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn an_attempt_that_errors_before_its_outcome_is_not_counted(pool: PgPool) {
            // A stored hash bcrypt cannot read makes the password check fail
            // with an error after the attempt is reserved, standing in for
            // any lookup that fails between the reservation and its outcome.
            db::insert_user(&pool, "lockout-owner", "not-a-bcrypt-hash")
                .await
                .unwrap();

            for _ in 0..7 {
                let result = login_from(&pool, OWNER_ADDRESS, "owner-password").await;
                assert!(
                    matches!(result, Err(ApiError::Unauthorized(_))),
                    "an errored attempt must never be throttled: {result:?}"
                );
            }

            assert_eq!(
                db::count_failed_login_attempts(&pool, "lockout-owner", "192.0.2.44", 15)
                    .await
                    .unwrap(),
                0,
                "no reserved attempt may be left behind as a failure"
            );
            let user = db::get_user_by_username(&pool, "lockout-owner")
                .await
                .unwrap();
            assert!(user.locked_until.is_none());
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_failed_user_lookup_after_the_reservation_is_not_counted(pool: PgPool) {
            // Only the password lookup reads this column, so the attempt is
            // still reserved and its lookup then fails with a database error.
            db::insert_user(&pool, "lockout-owner", "not-a-bcrypt-hash")
                .await
                .unwrap();
            sqlx::query!("ALTER TABLE users RENAME COLUMN password_hash TO hidden_hash")
                .execute(&pool)
                .await
                .unwrap();

            let result = login_from(&pool, OWNER_ADDRESS, "owner-password").await;
            assert!(
                matches!(result, Err(ApiError::Database(_))),
                "the lookup's own error must reach the caller: {result:?}"
            );

            assert_eq!(
                db::count_failed_login_attempts(&pool, "lockout-owner", "192.0.2.44", 15)
                    .await
                    .unwrap(),
                0,
                "no reserved attempt may be left behind as a failure"
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_right_password_goes_on_to_totp_when_its_attempt_cannot_be_dropped(pool: PgPool) {
            let hash = helpers::hash_password("owner-password".to_owned())
                .await
                .unwrap();
            let user = db::insert_user(&pool, "lockout-owner", &hash)
                .await
                .unwrap();
            db::set_user_totp_secret(&pool, user.id, b"secret", &[])
                .await
                .unwrap();
            db::enable_user_totp(&pool, user.id, 0).await.unwrap();
            // Every delete from the table now fails, so the reserved attempt
            // of the right password below cannot be dropped.
            sqlx::query!(
                "CREATE RULE refuse_delete AS ON DELETE TO login_attempts DO INSTEAD SELECT 1 / 0"
            )
            .execute(&pool)
            .await
            .unwrap();

            login_from(&pool, OWNER_ADDRESS, "owner-password")
                .await
                .expect("a right password must not fail because its attempt was kept");

            let pending = sqlx::query_scalar!(
                "SELECT COUNT(*) AS \"count!\" FROM sessions WHERE user_id = $1 AND pending_totp",
                user.id,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(pending, 1, "the login must go on to its second factor");
        }
    }
}
