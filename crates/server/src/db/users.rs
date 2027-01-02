// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Users, sessions, TOTP, login attempts and lockout, and preferences.

use serde::Serialize;
use shared::{time::Timestamp, types::SystemEventType};
use sqlx::PgPool;

use super::{admin_guard::AdminGuard, insert_system_event};
use crate::error::ApiError;

/// Exponential backoff durations for account lockout (indexed by escalation level).
pub const LOCKOUT_DURATIONS: &[i64] = &[1, 5, 15, 60, 1440];

/// A row from the `users` table (excluding the password hash).
#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct UserRow {
    /// Unique identifier.
    pub id: i64,
    /// Username for login.
    pub username: String,
    /// Whether the user must change their password on next login.
    pub must_change_password: bool,
    /// When the user was created.
    pub created_at: Timestamp,
    /// When the user last logged in.
    pub last_login_at: Option<Timestamp>,
    /// When the account is locked until (if applicable).
    pub locked_until: Option<Timestamp>,
}

/// A row from the `sessions` table.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionRow {
    /// Session ID (token).
    pub id: String,
    /// User ID this session belongs to.
    pub user_id: i64,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When the session expires.
    pub expires_at: Timestamp,
    /// Whether the "remember me" flag was set.
    pub remember_me: bool,
    /// When the session was last used.
    pub last_seen_at: Timestamp,
    /// Whether this session is pending TOTP verification (pre-login temp session).
    pub pending_totp: bool,
}

/// How long after login a session can last at most, however often it is
/// refreshed: 30 days.
pub const MAX_SESSION_LIFETIME_HOURS: i32 = 30 * 24;

/// How far a refresh moves a remember-me session's expiry: 7 days, the same as
/// a remember-me login gets.
const SESSION_REFRESH_HOURS: i32 = 7 * 24;

/// How long the cookie a refresh replaced is still accepted, so requests that
/// were already under way with it (another tab, say) are not refused.
const REPLACED_CREDENTIAL_GRACE_MINUTES: i32 = 1;

/// The hashes a session cookie is looked up and checked by.
#[derive(Clone, Copy)]
pub struct SessionCredential<'a> {
    /// Hash of the session ID in the cookie: the key of its row.
    pub session_id: &'a str,
    /// Hash of the whole cookie value, which each refresh changes.
    pub hash: &'a str,
}

/// What a refresh gave a session.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RefreshedSession {
    /// When the session now expires.
    pub expires_at: Timestamp,
    /// Seconds from now until then, by the database's clock.
    pub remaining_secs: i64,
}

/// A session row returned for user-facing session listing.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionForUser {
    /// Hashed session ID.
    pub id: String,
    /// User ID the session belongs to.
    pub user_id: i64,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When the session expires.
    pub expires_at: Timestamp,
    /// When the session was last used.
    pub last_seen_at: Timestamp,
    /// Whether the "remember me" flag was set.
    pub remember_me: bool,
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_user(
    pool: &PgPool,
    username: &str,
    password_hash: &str,
) -> Result<UserRow, ApiError> {
    sqlx::query_as!(
        UserRow,
        "INSERT INTO users (username, password_hash) VALUES ($1, $2) RETURNING id, username, \
         must_change_password, created_at, last_login_at, locked_until",
        username,
        password_hash,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Database`]: the database query fails
pub async fn get_user_by_username(pool: &PgPool, username: &str) -> Result<UserRow, ApiError> {
    sqlx::query_as!(
        UserRow,
        "SELECT id, username, must_change_password, created_at, last_login_at, locked_until FROM \
         users WHERE username = $1",
        username,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::NotFound(format!("user '{username}' not found")),
        other => ApiError::Database(other),
    })
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Database`]: the database query fails
pub async fn get_user_password_hash(
    pool: &PgPool,
    username: &str,
) -> Result<(UserRow, String), ApiError> {
    #[derive(sqlx::FromRow)]
    struct FullRow {
        id: i64,
        username: String,
        password_hash: String,
        must_change_password: bool,
        created_at: Timestamp,
        last_login_at: Option<Timestamp>,
        locked_until: Option<Timestamp>,
    }

    let row = sqlx::query_as!(
        FullRow,
        "SELECT id, username, password_hash, must_change_password, created_at, last_login_at, \
         locked_until FROM users WHERE username = $1",
        username,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::NotFound(format!("user '{username}' not found")),
        other => ApiError::Database(other),
    })?;

    let user = UserRow {
        id: row.id,
        username: row.username,
        must_change_password: row.must_change_password,
        created_at: row.created_at,
        last_login_at: row.last_login_at,
        locked_until: row.locked_until,
    };
    Ok((user, row.password_hash))
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Database`]: the database query fails
pub async fn get_user_by_id(pool: &PgPool, user_id: i64) -> Result<UserRow, ApiError> {
    sqlx::query_as!(
        UserRow,
        "SELECT id, username, must_change_password, created_at, last_login_at, locked_until FROM \
         users WHERE id = $1",
        user_id,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::NotFound(format!("user {user_id} not found")),
        other => ApiError::Database(other),
    })
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_users(pool: &PgPool) -> Result<Vec<UserRow>, ApiError> {
    sqlx::query_as!(
        UserRow,
        "SELECT id, username, must_change_password, created_at, last_login_at, locked_until FROM \
         users ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The `(id, username)` of each of `user_ids` that exists, ordered by ID.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_usernames_by_ids(
    pool: &PgPool,
    user_ids: &[i64],
) -> Result<Vec<(i64, String)>, ApiError> {
    let rows = sqlx::query!(
        "SELECT id, username FROM users WHERE id = ANY($1) ORDER BY id",
        user_ids,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(rows.into_iter().map(|row| (row.id, row.username)).collect())
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Database`]: the database query fails
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Conflict`]: the user is the last administrator
pub async fn delete_user(pool: &PgPool, user_id: i64) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    let guard = AdminGuard::acquire(&mut tx).await?;
    let result = sqlx::query!("DELETE FROM users WHERE id = $1", user_id)
        .execute(&mut *tx)
        .await?;

    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound(format!("user {user_id} not found")));
    }
    guard.ensure_an_admin_remains(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Database`]: the database query fails
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn update_user_password(
    pool: &PgPool,
    user_id: i64,
    password_hash: &str,
) -> Result<(), ApiError> {
    let result = sqlx::query!(
        "UPDATE users SET password_hash = $2, must_change_password = false, has_password = true \
         WHERE id = $1",
        user_id,
        password_hash,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;

    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound(format!("user {user_id} not found")));
    }
    Ok(())
}

/// Stores a stronger hash of the password a user already has. Does nothing if
/// `current_hash` is no longer the stored one, so a password changed in the
/// meantime is never undone.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn replace_password_hash(
    pool: &PgPool,
    user_id: i64,
    current_hash: &str,
    new_hash: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE users SET password_hash = $3 WHERE id = $1 AND password_hash = $2",
        user_id,
        current_hash,
        new_hash,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// What else a password change takes away from the account, besides the old
/// password.
#[derive(Debug, Clone, Copy)]
pub struct PasswordChangeEffects<'a> {
    /// The session (its stored, hashed id) that stays signed in: the one
    /// making the change. `None` ends every session of the user.
    pub keep_session: Option<&'a str>,
    /// Whether the user's API tokens are deleted too.
    pub revoke_api_tokens: bool,
}

/// What a password change ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordChangeOutcome {
    /// How many sessions were signed out.
    pub sessions_ended: u64,
    /// How many API tokens were deleted.
    pub api_tokens_revoked: u64,
}

/// Sets a user's password and, in the same transaction, signs out their
/// other sessions and, when asked, deletes their API tokens - so whoever held
/// the account before the change does not keep it.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Database`]: a query fails
/// - [`ApiError::NotFound`]: the user does not exist
pub async fn change_user_password(
    pool: &PgPool,
    user_id: i64,
    password_hash: &str,
    effects: PasswordChangeEffects<'_>,
) -> Result<PasswordChangeOutcome, ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    let updated = sqlx::query!(
        "UPDATE users SET password_hash = $2, must_change_password = false, has_password = true \
         WHERE id = $1",
        user_id,
        password_hash,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::NotFound(format!("user {user_id} not found")));
    }
    let sessions_ended = sqlx::query!(
        "DELETE FROM sessions WHERE user_id = $1 AND ($2::TEXT IS NULL OR id <> $2)",
        user_id,
        effects.keep_session,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?
    .rows_affected();
    let api_tokens_revoked = if effects.revoke_api_tokens {
        sqlx::query!("DELETE FROM api_tokens WHERE user_id = $1", user_id)
            .execute(&mut *tx)
            .await
            .map_err(ApiError::Database)?
            .rows_affected()
    } else {
        0
    };
    tx.commit().await.map_err(ApiError::Database)?;
    Ok(PasswordChangeOutcome {
        sessions_ended,
        api_tokens_revoked,
    })
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn update_last_login(pool: &PgPool, user_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE users SET last_login_at = NOW() WHERE id = $1",
        user_id
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get_user_totp_fields(
    pool: &PgPool,
    user_id: i64,
) -> Result<Option<UserTotpFields>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        secret_encrypted: Option<Vec<u8>>,
        enabled: bool,
        recovery_codes: Option<Vec<String>>,
        last_verified_step: Option<i64>,
    }

    let row = sqlx::query_as!(
        Row,
        "SELECT totp_secret_encrypted AS secret_encrypted, totp_enabled AS enabled, \
         totp_recovery_codes AS recovery_codes, totp_last_verified_step AS last_verified_step \
         FROM users WHERE id = $1",
        user_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;

    Ok(match row {
        Some(r) => {
            if r.secret_encrypted.is_some() {
                Some(UserTotpFields {
                    secret_encrypted: r.secret_encrypted,
                    enabled: r.enabled,
                    recovery_codes: r.recovery_codes.unwrap_or_default(),
                    last_verified_step: r.last_verified_step,
                })
            } else {
                None
            }
        }
        None => None,
    })
}

/// TOTP configuration fields for a user.
pub struct UserTotpFields {
    /// Encrypted TOTP secret (AES-256-GCM).
    pub secret_encrypted: Option<Vec<u8>>,
    /// Whether TOTP is enabled for this user.
    pub enabled: bool,
    /// Hashed recovery codes.
    pub recovery_codes: Vec<String>,
    /// The most recent TOTP time-step (`unix_time / step`) successfully
    /// consumed during login, used for replay protection.
    pub last_verified_step: Option<i64>,
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn set_user_totp_secret(
    pool: &PgPool,
    user_id: i64,
    encrypted_secret: &[u8],
    recovery_codes: &[String],
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE users SET totp_secret_encrypted = $2, totp_recovery_codes = $3 WHERE id = $1",
        user_id,
        encrypted_secret,
        recovery_codes,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn enable_user_totp(
    pool: &PgPool,
    user_id: i64,
    verified_step: i64,
) -> Result<(), ApiError> {
    // Record the step consumed by the enrollment code itself, so it can't be
    // replayed against the login endpoint for the rest of its validity window.
    sqlx::query!(
        "UPDATE users SET totp_enabled = true, totp_last_verified_step = $2 WHERE id = $1",
        user_id,
        verified_step,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn disable_user_totp(pool: &PgPool, user_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE users SET totp_enabled = false, totp_secret_encrypted = NULL, totp_recovery_codes \
         = NULL, totp_last_verified_step = NULL WHERE id = $1",
        user_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn replace_totp_recovery_codes(
    pool: &PgPool,
    user_id: i64,
    recovery_codes: &[String],
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE users SET totp_recovery_codes = $2 WHERE id = $1",
        user_id,
        recovery_codes,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Atomically removes exactly one recovery code (matched by its stored
/// hash) from a user's recovery-code list, in a single statement rather
/// than a read-modify-write of the whole array, so two requests racing the
/// same code can't both observe it as still present before either write
/// commits. Returns `true` if the hash was found and removed, `false` if it
/// was already gone (e.g. consumed by a concurrent request).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn try_consume_totp_recovery_code(
    pool: &PgPool,
    user_id: i64,
    code_hash: &str,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "UPDATE users SET totp_recovery_codes = array_remove(totp_recovery_codes, $2) WHERE id = \
         $1 AND $2 = ANY(totp_recovery_codes)",
        user_id,
        code_hash,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Atomically checks and records the TOTP step consumed by a login, in a
/// single statement rather than a separate read-then-write, so two
/// concurrent requests racing the same code can't both pass the replay
/// check before either write commits. Returns `true` if `step` was newer
/// than whatever was previously recorded (and is now recorded), `false` if
/// it was a replay (at or before the recorded step) and the row was left
/// unchanged.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn try_consume_totp_step(
    pool: &PgPool,
    user_id: i64,
    step: i64,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "UPDATE users SET totp_last_verified_step = $2 WHERE id = $1 AND (totp_last_verified_step \
         IS NULL OR totp_last_verified_step < $2)",
        user_id,
        step,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn update_session_last_seen(pool: &PgPool, session_id: &str) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE sessions SET last_seen_at = NOW() WHERE id = $1",
        session_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_sessions_for_user(
    pool: &PgPool,
    user_id: i64,
) -> Result<Vec<SessionForUser>, ApiError> {
    sqlx::query_as!(
        SessionForUser,
        "SELECT id, user_id, created_at, expires_at, last_seen_at, remember_me FROM sessions \
         WHERE user_id = $1 AND expires_at > NOW() AND pending_totp = false ORDER BY created_at \
         DESC",
        user_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_session_by_id(
    pool: &PgPool,
    session_id: &str,
    user_id: i64,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "DELETE FROM sessions WHERE id = $1 AND user_id = $2",
        session_id,
        user_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get_user_password_hash_by_id(pool: &PgPool, user_id: i64) -> Result<String, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        password_hash: String,
    }

    let row = sqlx::query_as!(
        Row,
        "SELECT password_hash FROM users WHERE id = $1",
        user_id,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::NotFound(format!("user {user_id} not found")),
        other => ApiError::Database(other),
    })?;
    Ok(row.password_hash)
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_session(
    pool: &PgPool,
    session_id: &str,
    user_id: i64,
    expires_at: Timestamp,
    remember_me: bool,
    pending_totp: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO sessions (id, user_id, expires_at, remember_me, last_seen_at, pending_totp) \
         VALUES ($1, $2, $3, $4, NOW(), $5)",
        session_id,
        user_id,
        expires_at,
        remember_me,
        pending_totp,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Unauthorized`]: the caller is not authenticated
/// - [`ApiError::Database`]: the database query fails
pub async fn get_session(pool: &PgPool, session_id: &str) -> Result<SessionRow, ApiError> {
    sqlx::query_as!(
        SessionRow,
        "SELECT id, user_id, created_at, expires_at, remember_me, last_seen_at, pending_totp FROM \
         sessions WHERE id = $1 AND expires_at > NOW()",
        session_id,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => {
            ApiError::Unauthorized("session expired or invalid".to_string())
        }
        other => ApiError::Database(other),
    })
}

/// Looks up the session a cookie belongs to. Unlike [`get_session`], this also
/// checks the cookie itself: it must be the session's current one, or the one
/// the last refresh replaced within its short grace period.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Unauthorized`]: no such session, it has expired, or the cookie was replaced
/// - [`ApiError::Database`]: the database query fails
pub async fn get_session_by_credential(
    pool: &PgPool,
    credential: SessionCredential<'_>,
) -> Result<SessionRow, ApiError> {
    sqlx::query_as!(
        SessionRow,
        "SELECT id, user_id, created_at, expires_at, remember_me, last_seen_at, pending_totp FROM \
         sessions WHERE id = $1 AND expires_at > NOW() AND (COALESCE(credential_hash, id) = $2 OR \
         (previous_credential_hash = $2 AND previous_credential_expires_at > NOW()))",
        credential.session_id,
        credential.hash,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?
    .ok_or_else(|| ApiError::Unauthorized("session expired or invalid".to_string()))
}

/// Renews a remember-me session and replaces its cookie, in one statement:
/// the expiry moves [`SESSION_REFRESH_HOURS`] out but never past
/// [`MAX_SESSION_LIFETIME_HOURS`] after login, and from now on `new_hash` is
/// the hash of its cookie.
///
/// Returns `None`, changing nothing, unless `current` is still the session's
/// current cookie. Of two refreshes at the same moment exactly one succeeds.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn refresh_session(
    pool: &PgPool,
    current: SessionCredential<'_>,
    new_hash: &str,
) -> Result<Option<RefreshedSession>, ApiError> {
    sqlx::query_as!(
        RefreshedSession,
        "UPDATE sessions SET expires_at = LEAST(NOW() + make_interval(hours => $4), created_at + \
         make_interval(hours => $5)), credential_hash = $3, previous_credential_hash = $2, \
         previous_credential_expires_at = NOW() + make_interval(mins => $6), last_seen_at = NOW() \
         WHERE id = $1 AND COALESCE(credential_hash, id) = $2 AND remember_me AND expires_at > \
         NOW() RETURNING expires_at, FLOOR(EXTRACT(EPOCH FROM expires_at - NOW()))::BIGINT AS \
         \"remaining_secs!\"",
        current.session_id,
        current.hash,
        new_hash,
        SESSION_REFRESH_HOURS,
        MAX_SESSION_LIFETIME_HOURS,
        REPLACED_CREDENTIAL_GRACE_MINUTES,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Moves a session's expiry to `new_expires_at`, but never past
/// [`MAX_SESSION_LIFETIME_HOURS`] after login.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn extend_session(
    pool: &PgPool,
    session_id: &str,
    new_expires_at: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE sessions SET expires_at = LEAST($1, created_at + make_interval(hours => $3)) \
         WHERE id = $2",
        new_expires_at,
        session_id,
        MAX_SESSION_LIFETIME_HOURS,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_session(pool: &PgPool, session_id: &str) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM sessions WHERE id = $1", session_id)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(())
}

/// Signs `user_id` out of every session.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_user_sessions(pool: &PgPool, user_id: i64) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM sessions WHERE user_id = $1", user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_expired_sessions(pool: &PgPool) -> Result<u64, ApiError> {
    let result = sqlx::query!("DELETE FROM sessions WHERE expires_at <= NOW()")
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn user_count(pool: &PgPool) -> Result<i64, ApiError> {
    #[derive(sqlx::FromRow)]
    struct CountRow {
        count: Option<i64>,
    }

    let row = sqlx::query_as!(CountRow, "SELECT COUNT(*) as count FROM users")
        .fetch_one(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(row.count.unwrap_or(0))
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn count_failed_login_attempts<'e, E>(
    executor: E,
    username: &str,
    ip: &str,
    window_minutes: i32,
) -> Result<i64, ApiError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    #[derive(sqlx::FromRow)]
    struct CountRow {
        count: Option<i64>,
    }

    let row = sqlx::query_as!(
        CountRow,
        "SELECT COUNT(*) as count FROM login_attempts WHERE username = $1 AND ip = $2 AND success \
         = false AND attempted_at > NOW() - ($3 || ' minutes')::INTERVAL",
        username,
        ip,
        window_minutes.to_string(),
    )
    .fetch_one(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(row.count.unwrap_or(0))
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_login_attempt(
    pool: &PgPool,
    username: &str,
    ip: &str,
    success: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO login_attempts (username, ip, success) VALUES ($1, $2, $3)",
        username,
        ip,
        success,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// The failures that count against an attempt from `ip`: its own if a login to
/// the account was completed from there before, and otherwise everybody's.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
async fn count_failed_totp_attempts<'e, E>(
    executor: E,
    user_id: i64,
    ip: &str,
    window_minutes: i32,
) -> Result<i64, ApiError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    #[derive(sqlx::FromRow)]
    struct CountRow {
        count: Option<i64>,
    }

    let row = sqlx::query_as!(
        CountRow,
        "SELECT COUNT(*) as count FROM totp_attempts WHERE user_id = $1 AND success = false AND \
         attempted_at > NOW() - ($2 || ' minutes')::INTERVAL AND (ip = $3 OR NOT EXISTS (SELECT 1 \
         FROM login_attempts l JOIN users u ON u.username = l.username WHERE u.id = $1 AND l.ip = \
         $3 AND l.success))",
        user_id,
        window_minutes.to_string(),
        ip,
    )
    .fetch_one(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(row.count.unwrap_or(0))
}

/// Clear the lockout for an account and reset its lockout-escalation
/// counter. Called after a successful login so a future lockout starts
/// back at the shortest tier.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn clear_account_lockout<'e, E>(executor: E, username: &str) -> Result<(), ApiError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query!(
        "UPDATE users SET locked_until = NULL, lockout_escalation_level = 0 WHERE username = $1",
        username,
    )
    .execute(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Records a fully-completed successful login: clears any account lockout
/// and resets the escalation counter, inserts a `success = true`
/// `login_attempts` row, and drops the failed second-factor attempts the
/// account made from `ip`. Wraps the writes in one transaction (matching
/// [`record_failed_login_and_check_lockout`]'s treatment of the failure
/// path) so a mid-write DB error can't wipe the lockout state without also
/// recording the successful login that justified clearing it.
///
/// Callers must only invoke this once authentication has *fully* completed
/// -- i.e. after any required TOTP step, not merely after the password
/// check -- since this both resets the password-lockout escalation tier and
/// records the attempt as successful in the audit trail.
///
/// Second-factor failures from other addresses stay: those may be someone
/// else's guesses, who would otherwise get a fresh set of attempts each time
/// the owner logs in.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_successful_login(
    pool: &PgPool,
    username: &str,
    ip: &str,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;

    clear_account_lockout(&mut *tx, username).await?;

    sqlx::query!(
        "INSERT INTO login_attempts (username, ip, success) VALUES ($1, $2, true)",
        username,
        ip,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    sqlx::query!(
        "DELETE FROM totp_attempts WHERE user_id = (SELECT id FROM users WHERE username = $1) AND \
         ip = $2 AND NOT success",
        username,
        ip,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    tx.commit().await.map_err(ApiError::Database)?;
    Ok(())
}

/// Count failed login attempts since the last successful login for the given
/// username. If there has never been a successful login, counts all failures.
/// Generic over the executor so callers running inside a transaction (e.g.
/// [`record_failed_login_and_check_lockout`]) can reuse this instead of
/// re-embedding the same query against a `&mut Transaction`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn count_failed_attempts_since_last_success<'e, E>(
    executor: E,
    username: &str,
) -> Result<i64, ApiError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    #[derive(sqlx::FromRow)]
    struct CountRow {
        count: Option<i64>,
    }

    let row = sqlx::query_as!(
        CountRow,
        "SELECT COUNT(*) as count FROM login_attempts WHERE username = $1 AND success = false AND \
         attempted_at > COALESCE((SELECT MAX(attempted_at) FROM login_attempts WHERE username = \
         $1 AND success = true), '-infinity'::TIMESTAMPTZ)",
        username,
    )
    .fetch_one(executor)
    .await
    .map_err(ApiError::Database)?;

    Ok(row.count.unwrap_or(0))
}

/// Counts failed attempts that belong to the *current* lockout cycle --
/// i.e. failures recorded after the later of the last successful login or
/// `locked_until` (the account's most recent lock, whether still active or
/// already expired).
///
/// This is deliberately narrower than
/// [`count_failed_attempts_since_last_success`]: `login()`'s locked-account
/// branch calls [`record_failed_login_and_check_lockout`] on every attempt
/// against a locked account (for timing-uniformity reasons), so those
/// attempts get recorded as failures too. If the escalation gate counted
/// *all* failures since the last success, that count would never reset on
/// its own -- once an account first crosses `max_account_failures`, the
/// count is already inflated past the threshold forever, so the very next
/// failed attempt after any future lockout expires (not a fresh batch of
/// `max_account_failures`) would immediately re-trigger escalation. That
/// both lets an attacker keep an account locked at the maximum tier
/// indefinitely with roughly one low-frequency attempt per cycle, and lets
/// a locked-out legitimate user ratchet their own account up through
/// repeated retries. Excluding everything up to and including
/// `locked_until` means each lock's window (which is always at least
/// `LOCKOUT_DURATIONS[0]` long) guarantees every attempt from the prior
/// cycle -- including ones made while locked -- falls at or before the
/// cutoff, so a genuinely fresh `max_account_failures` is required to
/// escalate again after each lock expires.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
async fn count_failed_attempts_in_current_cycle<'e, E>(
    executor: E,
    username: &str,
    locked_until: Option<Timestamp>,
) -> Result<i64, ApiError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    #[derive(sqlx::FromRow)]
    struct CountRow {
        count: Option<i64>,
    }

    let row = sqlx::query_as!(
        CountRow,
        "SELECT COUNT(*) as count FROM login_attempts WHERE username = $1 AND success = false AND \
         attempted_at > GREATEST(COALESCE((SELECT MAX(attempted_at) FROM login_attempts WHERE \
         username = $1 AND success = true), '-infinity'::TIMESTAMPTZ), COALESCE($2::TIMESTAMPTZ, \
         '-infinity'::TIMESTAMPTZ))",
        username,
        locked_until,
    )
    .fetch_one(executor)
    .await
    .map_err(ApiError::Database)?;

    Ok(row.count.unwrap_or(0))
}

/// Record a failed login attempt and check if the account should be locked.
///
/// Escalates the lockout duration by lockout *cycle*, not by raw failure
/// count: `users.lockout_escalation_level` only advances when this call
/// actually establishes a new lockout (the account isn't already locked),
/// and the threshold check itself only counts failures from the current
/// cycle (see [`count_failed_attempts_in_current_cycle`]) so a fresh
/// `max_account_failures` is required every cycle, not just once ever.
///
/// The login handler reserves its attempt row up front with
/// [`begin_login_attempt`] and finishes a failure with
/// [`record_login_failure`] instead; this records a brand-new failure row
/// and applies the same lockout rules.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn record_failed_login_and_check_lockout(
    pool: &PgPool,
    username: &str,
    ip: &str,
    max_account_failures: i64,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;

    sqlx::query!(
        "INSERT INTO login_attempts (username, ip, success) VALUES ($1, $2, false)",
        username,
        ip,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    commit_and_apply_lockout(pool, tx, username, max_account_failures).await
}

/// A lockout that [`lock_account_if_over_threshold`] just put in place.
struct NewLockout {
    locked_until: Timestamp,
    failures: i64,
}

/// Applies the lockout rules inside `tx`, commits it, and audits a lockout
/// it put in place.
async fn commit_and_apply_lockout(
    pool: &PgPool,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    username: &str,
    max_account_failures: i64,
) -> Result<(), ApiError> {
    let lockout = lock_account_if_over_threshold(&mut tx, username, max_account_failures).await?;
    tx.commit().await.map_err(ApiError::Database)?;

    let Some(NewLockout {
        locked_until,
        failures,
    }) = lockout
    else {
        return Ok(());
    };

    // Spawned rather than awaited: this insert is pure audit logging,
    // not part of the login response's correctness, and awaiting it
    // here would make the threshold-crossing attempt measurably slower
    // than every attempt before it -- a narrow timing signal an
    // attacker could use to detect exactly which attempt locked the
    // account, in the same spirit as the timing-uniformity work
    // elsewhere in the login handler.
    let pool = pool.clone();
    let message = format!(
        "Account '{username}' locked until {locked_until} after {failures} failed attempts"
    );
    tokio::spawn(async move {
        let _ = insert_system_event(&pool, SystemEventType::AccountLocked, None, &message).await;
    });
    Ok(())
}

/// Locks the account when the current cycle's failures, which must already
/// include the attempt being recorded, reach `max_account_failures`.
async fn lock_account_if_over_threshold(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    username: &str,
    max_account_failures: i64,
) -> Result<Option<NewLockout>, ApiError> {
    // Lock the user row (a no-op if the username doesn't exist -- the
    // dummy-hash path) so concurrent failed attempts for the same account
    // serialize here: without this, two concurrent transactions could each
    // count the failures committed so far, both land just under
    // `max_account_failures`, and both skip escalation even though their
    // combined total already crossed the threshold. Also read back
    // `locked_until` while holding the lock, needed to scope the count
    // below to the current cycle.
    let locked_until_before: Option<Timestamp> = sqlx::query_scalar!(
        "SELECT locked_until FROM users WHERE username = $1 FOR UPDATE",
        username
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(ApiError::Database)?
    .flatten();

    // Count failures in the current cycle only -- see
    // count_failed_attempts_in_current_cycle's doc comment for why this
    // must exclude attempts made before/during the most recent lock rather
    // than counting everything since the last successful login.
    let failures =
        count_failed_attempts_in_current_cycle(&mut **tx, username, locked_until_before).await?;
    if failures < max_account_failures {
        return Ok(None);
    }

    // Advance the per-cycle escalation counter only if the account isn't
    // already locked. `login`'s locked-account branch records every
    // attempt (to keep DB work -- and therefore response timing --
    // identical to the wrong-password branch), so this guard is
    // load-bearing: without it, continued brute-forcing against an
    // already-locked account would keep extending `locked_until` and
    // advancing the escalation tier further on every single attempt,
    // rather than only once per lockout cycle.
    let escalated: Option<i32> = sqlx::query_scalar!(
        "UPDATE users SET lockout_escalation_level = lockout_escalation_level + 1 WHERE username \
         = $1 AND (locked_until IS NULL OR locked_until <= NOW()) RETURNING \
         lockout_escalation_level",
        username,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(ApiError::Database)?;

    // `None` means either the user doesn't exist (the bcrypt dummy-hash
    // path) or the account is already locked -- nothing further to do.
    let Some(escalated) = escalated else {
        return Ok(None);
    };

    // The counter was just incremented, so this lockout's tier is one
    // less than the new value -- the first lockout uses index 0, the
    // shortest duration.
    let escalation_level = i64::from(escalated).saturating_sub(1);
    let duration_minutes = LOCKOUT_DURATIONS
        .get(usize::try_from(escalation_level).unwrap_or(0))
        .copied()
        .unwrap_or(*LOCKOUT_DURATIONS.last().unwrap_or(&1));
    let locked_until = Timestamp::now()
        .checked_add(shared::time::minutes(duration_minutes))
        .unwrap_or(Timestamp::now());

    sqlx::query!(
        "UPDATE users SET locked_until = $1 WHERE username = $2",
        locked_until,
        username,
    )
    .execute(&mut **tx)
    .await
    .map_err(ApiError::Database)?;

    Ok(Some(NewLockout {
        locked_until,
        failures,
    }))
}

/// Limits a password login is checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginLimits {
    /// Failed attempts one client IP may make against one username within
    /// [`Self::window_minutes`] before it is throttled.
    pub max_per_source: i64,
    /// Length of the per-source window, in minutes.
    pub window_minutes: i32,
    /// Failed attempts in one lockout cycle that lock the account.
    pub max_account_failures: i64,
}

/// Whether the account was locked when a login attempt was admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountLock {
    /// The account is not locked.
    Unlocked,
    /// The account is locked, or its current cycle already holds enough
    /// failed attempts (some possibly still in flight) to lock it.
    Locked,
}

/// What the server knows about the client IP an attempt comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginSource {
    /// A login to this account has succeeded from this IP before.
    KnownGood,
    /// No login to this account has succeeded from this IP.
    Unknown,
}

/// Database id of a reserved `login_attempts` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginAttemptId(i64);

/// A password login attempt whose `login_attempts` row is already stored,
/// as a failure, by [`begin_login_attempt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginAttempt {
    /// The reserved row.
    pub id: LoginAttemptId,
    /// The username the attempt is for.
    pub username: String,
    /// The account's lock state when the attempt was admitted.
    pub lock: AccountLock,
    /// Whether the attempt comes from a known-good IP.
    pub source: LoginSource,
}

impl LoginAttempt {
    /// Whether the account lockout refuses this attempt even when the
    /// password is right. A locked account still lets a correct password
    /// through from an IP that has logged in to it before, so attackers
    /// elsewhere can lock the account against strangers but cannot keep
    /// its owner out.
    #[must_use]
    pub fn refused_by_lockout(&self) -> bool {
        matches!(
            (self.lock, self.source),
            (AccountLock::Locked, LoginSource::Unknown)
        )
    }
}

/// The outcome of [`begin_login_attempt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginGate {
    /// This client IP has used up its failed attempts against the username.
    /// Nothing was recorded.
    Throttled,
    /// The attempt was recorded and may go on to the password check.
    Admitted(LoginAttempt),
}

/// Reserves a password login attempt before the password is checked.
///
/// The per-(username, IP) count, the account's lock state and the insert of
/// the attempt's row happen in one transaction under a per-username
/// advisory lock. Concurrent attempts for one username therefore take their
/// turn, each one sees every attempt admitted before it (still in flight or
/// not), and no burst can get more than `limits.max_per_source` attempts per
/// IP, or more than `limits.max_account_failures` attempts per lockout cycle
/// from unknown IPs, past the password check.
///
/// The row is stored as a failure. Finish it with exactly one of
/// [`record_login_failure`], [`record_login_success`],
/// [`release_login_attempt`] or, when an error stops the attempt before its
/// outcome is known, [`abandon_login_attempt`]. Only a wrong guess may stay
/// a failure: every other way out marks the row successful or drops it,
/// even when a write after the check fails, unless the database refuses the
/// drop as well, which is then logged.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn begin_login_attempt(
    pool: &PgPool,
    username: &str,
    ip: &str,
    limits: LoginLimits,
) -> Result<LoginGate, ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;

    // Held until commit, so the count below and the insert at the end are
    // one step for every other attempt on this username.
    sqlx::query!(
        "SELECT 1 AS \"locked!\" FROM (SELECT pg_advisory_xact_lock(hashtextextended('login:' || \
         $1, 0))) AS advisory",
        username,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    let failures_from_source =
        count_failed_login_attempts(&mut *tx, username, ip, limits.window_minutes).await?;
    if failures_from_source >= limits.max_per_source {
        tx.commit().await.map_err(ApiError::Database)?;
        return Ok(LoginGate::Throttled);
    }

    let locked_until: Option<Timestamp> = sqlx::query_scalar!(
        "SELECT locked_until FROM users WHERE username = $1",
        username
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::Database)?
    .flatten();
    let cycle_failures =
        count_failed_attempts_in_current_cycle(&mut *tx, username, locked_until).await?;
    let lock = if locked_until.is_some_and(|until| until > Timestamp::now())
        || cycle_failures >= limits.max_account_failures
    {
        AccountLock::Locked
    } else {
        AccountLock::Unlocked
    };

    let known_good = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM login_attempts WHERE username = $1 AND ip = $2 AND success) \
         AS \"known_good!\"",
        username,
        ip,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    let source = if known_good {
        LoginSource::KnownGood
    } else {
        LoginSource::Unknown
    };

    let id = sqlx::query_scalar!(
        "INSERT INTO login_attempts (username, ip, success) VALUES ($1, $2, false) RETURNING id",
        username,
        ip,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    tx.commit().await.map_err(ApiError::Database)?;
    Ok(LoginGate::Admitted(LoginAttempt {
        id: LoginAttemptId(id),
        username: username.to_owned(),
        lock,
        source,
    }))
}

/// Finishes a reserved attempt as a failure: its row already says so, so
/// this only applies the account lockout rules of
/// [`record_failed_login_and_check_lockout`].
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn record_login_failure(
    pool: &PgPool,
    attempt: LoginAttempt,
    max_account_failures: i64,
) -> Result<(), ApiError> {
    let tx = pool.begin().await.map_err(ApiError::Database)?;
    commit_and_apply_lockout(pool, tx, &attempt.username, max_account_failures).await
}

/// Finishes a reserved attempt as a completed login: marks its row
/// successful and clears the account lockout, the same as
/// [`record_successful_login`].
///
/// The password was right, so the reserved row must never stay behind as a
/// failure: if the two writes cannot be committed, the row is dropped (best
/// effort, see [`release_login_attempt`]) before the error is returned. No
/// session may be granted then, since the success was not recorded.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn record_login_success(pool: &PgPool, attempt: LoginAttempt) -> Result<(), ApiError> {
    let id = attempt.id;
    match mark_login_successful(pool, attempt).await {
        Ok(()) => Ok(()),
        Err(err) => Err(abandon_login_attempt_id(pool, id, err).await),
    }
}

async fn mark_login_successful(pool: &PgPool, attempt: LoginAttempt) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;

    sqlx::query!(
        "UPDATE login_attempts SET success = true, attempted_at = NOW() WHERE id = $1",
        attempt.id.0,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    clear_account_lockout(&mut *tx, &attempt.username).await?;

    tx.commit().await.map_err(ApiError::Database)?;
    Ok(())
}

/// Drops a reserved attempt without recording an outcome. A row already
/// marked successful is kept, so an attempt whose success may have been
/// committed is never erased.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn discard_login_attempt(pool: &PgPool, attempt: LoginAttempt) -> Result<(), ApiError> {
    delete_login_attempt(pool, attempt.id).await
}

async fn delete_login_attempt(pool: &PgPool, id: LoginAttemptId) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM login_attempts WHERE id = $1 AND NOT success",
        id.0
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Drops a reserved attempt whose password was right but whose login still
/// waits for its second factor, which records the outcome itself.
///
/// Best effort: the password was right, so a failure to drop the row is
/// logged rather than allowed to turn the accepted attempt into an error.
/// The row then stays behind as one failure until it ages out of the window.
pub async fn release_login_attempt(pool: &PgPool, attempt: LoginAttempt) {
    log_kept_attempt(
        delete_login_attempt(pool, attempt.id).await,
        AttemptKind::Login,
    );
}

/// Drops a reserved attempt that an error stopped before its outcome was
/// known, and hands that error back. Nothing was judged, so the attempt must
/// not count toward the throttle or the account lockout.
///
/// Dropping the row is best effort: the caller is already failing with
/// `err`, so a failure here is logged instead of replacing it.
pub async fn abandon_login_attempt(
    pool: &PgPool,
    attempt: LoginAttempt,
    err: ApiError,
) -> ApiError {
    abandon_login_attempt_id(pool, attempt.id, err).await
}

async fn abandon_login_attempt_id(pool: &PgPool, id: LoginAttemptId, err: ApiError) -> ApiError {
    log_kept_attempt(delete_login_attempt(pool, id).await, AttemptKind::Login);
    err
}

/// Which kind of reserved attempt could not be dropped, for the log.
#[derive(Debug, Clone, Copy)]
enum AttemptKind {
    Login,
    SecondFactor,
}

/// Logs a failure to drop a reserved attempt. Callers drop attempts only
/// where the outcome must not be replaced by this error, so it is reported
/// and otherwise ignored. The error carries no secret: it is a database
/// error about a row id.
fn log_kept_attempt(result: Result<(), ApiError>, kind: AttemptKind) {
    if let Err(err) = result {
        tracing::warn!(error = %err, ?kind, "failed to drop a reserved attempt");
    }
}

/// Database id of a reserved `totp_attempts` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TotpAttemptId {
    id: i64,
    is_last: bool,
}

impl TotpAttemptId {
    /// Whether no further attempt is admitted if this one turns out wrong.
    #[must_use]
    pub fn is_last(self) -> bool {
        self.is_last
    }
}

/// The outcome of [`begin_totp_attempt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TotpGate {
    /// The failed attempts are used up. Nothing was recorded.
    Throttled,
    /// The attempt was recorded as a failure and may go on to the check.
    Admitted(TotpAttemptId),
}

/// Reserves a second-factor (or password re-entry) attempt for `user_id`
/// before the secret is checked.
///
/// The failure count and the insert of the attempt's row, stored as a
/// failure, happen in one transaction under a per-user advisory lock, so
/// concurrent requests cannot get more than `max_attempts` guesses within
/// `window_minutes` past the check. A guess that turns out right is undone
/// with [`release_totp_attempt`]; a wrong one needs nothing more. An attempt
/// that an error stops before the guess is judged is undone with
/// [`abandon_totp_attempt`].
///
/// All addresses share one count, except those a login to the account was
/// completed from before, which each have their own. Whoever knows the
/// password could otherwise keep the owner out with wrong codes.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn begin_totp_attempt(
    pool: &PgPool,
    user_id: i64,
    ip: &str,
    max_attempts: i64,
    window_minutes: i32,
) -> Result<TotpGate, ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;

    sqlx::query!(
        "SELECT 1 AS \"locked!\" FROM (SELECT pg_advisory_xact_lock(hashtextextended('totp:' || \
         $1::BIGINT::TEXT, 0))) AS advisory",
        user_id,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    let failures = count_failed_totp_attempts(&mut *tx, user_id, ip, window_minutes).await?;
    if failures >= max_attempts {
        tx.commit().await.map_err(ApiError::Database)?;
        return Ok(TotpGate::Throttled);
    }

    let id = sqlx::query_scalar!(
        "INSERT INTO totp_attempts (user_id, ip, success) VALUES ($1, $2, false) RETURNING id",
        user_id,
        ip,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::Database)?;

    tx.commit().await.map_err(ApiError::Database)?;
    Ok(TotpGate::Admitted(TotpAttemptId {
        id,
        is_last: failures.saturating_add(1) >= max_attempts,
    }))
}

/// Records a system event for the account `user_id`, whose wrong second
/// factors or passwords just used up the attempts [`begin_totp_attempt`]
/// admits.
///
/// # Errors
///
/// Returns an [`ApiError`] if the account is gone or a query fails.
pub async fn record_totp_limit_reached(
    pool: &PgPool,
    user_id: i64,
    window_minutes: i32,
) -> Result<(), ApiError> {
    let username = get_user_by_id(pool, user_id).await?.username;
    let message = format!(
        "Two-factor codes and password checks for account '{username}' are refused for up to \
         {window_minutes} minutes after too many wrong ones; whoever entered them knows the \
         password or has a session"
    );
    insert_system_event(pool, SystemEventType::AccountLocked, None, &message)
        .await
        .map(drop)
}

/// Drops a reserved second-factor attempt whose guess was right.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn discard_totp_attempt(pool: &PgPool, id: TotpAttemptId) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM totp_attempts WHERE id = $1", id.id)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(())
}

/// Drops a reserved second-factor attempt whose guess was right, as
/// [`release_login_attempt`] does for password logins: best effort, so a
/// failure to drop the row never turns a right guess into an error.
pub async fn release_totp_attempt(pool: &PgPool, id: TotpAttemptId) {
    log_kept_attempt(
        discard_totp_attempt(pool, id).await,
        AttemptKind::SecondFactor,
    );
}

/// Drops a reserved second-factor attempt that an error stopped before its
/// guess was judged, and hands that error back, as
/// [`abandon_login_attempt`] does for password logins.
pub async fn abandon_totp_attempt(pool: &PgPool, id: TotpAttemptId, err: ApiError) -> ApiError {
    release_totp_attempt(pool, id).await;
    err
}

/// Prunes old login-attempt history by age. `record_failed_login_and_check_lockout`
/// now also records attempts against nonexistent usernames (needed for the
/// constant-time dummy-hash login path), so this table grows without bound
/// otherwise. A 90-day cutoff is far longer than the longest lockout tier
/// (24h), so this cannot interfere with an in-progress lockout escalation in
/// practice.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_login_attempts_before(
    pool: &PgPool,
    before: Timestamp,
) -> Result<u64, ApiError> {
    let result = sqlx::query!("DELETE FROM login_attempts WHERE attempted_at < $1", before)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// Get user preferences.
///
/// A user's stored preferences, or the defaults when they have none.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, or [`ApiError::Internal`] if
/// the stored preferences cannot be read.
pub async fn get_user_preferences(
    pool: &PgPool,
    user_id: i64,
) -> Result<shared::responses::UserPreferences, ApiError> {
    let row: Option<serde_json::Value> =
        sqlx::query_scalar!("SELECT preferences FROM users WHERE id = $1", user_id)
            .fetch_optional(pool)
            .await
            .map_err(ApiError::Database)?;
    row.map_or_else(
        || Ok(shared::responses::UserPreferences::default()),
        |stored| {
            serde_json::from_value(stored).map_err(|e| {
                ApiError::Internal(format!(
                    "user {user_id} has invalid stored preferences: {e}"
                ))
            })
        },
    )
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, or [`ApiError::Internal`] if
/// the preferences cannot be serialized.
pub async fn set_user_preferences(
    pool: &PgPool,
    user_id: i64,
    preferences: &shared::responses::UserPreferences,
) -> Result<(), ApiError> {
    let stored = serde_json::to_value(preferences)
        .map_err(|e| ApiError::Internal(format!("failed to serialize preferences: {e}")))?;
    sqlx::query!(
        "UPDATE users SET preferences = $1 WHERE id = $2",
        stored,
        user_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}
