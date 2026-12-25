// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Single sign-on: the provider's settings, which account each of its users signs in to, and
//! the sign-ins that are under way.

use shared::sso::{SsoGroupMapping, SsoIdentity, SsoMappingTarget};
use sqlx::{PgConnection, PgPool};

use super::admin_guard::{AdminGuard, is_admin};
use crate::error::ApiError;

/// How long a user has to sign in at the provider.
pub const LOGIN_LIFETIME_MINUTES: i32 = 10;

/// The provider as stored.
#[derive(Clone)]
pub struct ProviderRow {
    /// Whether users can sign in through it.
    pub enabled: bool,
    /// Issuer URL.
    pub issuer: String,
    /// Client ID.
    pub client_id: String,
    /// Encrypted client secret.
    pub client_secret_encrypted: Option<Vec<u8>>,
    /// Scopes, separated by spaces.
    pub scopes: String,
    /// Label of the button on the login page.
    pub button_label: String,
    /// Claim a new account's username is taken from.
    pub username_claim: String,
    /// Claim that lists the user's groups.
    pub groups_claim: Option<String>,
    /// Whether users nobody linked get a new account.
    pub auto_provision: bool,
    /// The only user who can sign in with a password, if any.
    pub break_glass_user_id: Option<i64>,
}

shared::redacted_debug!(struct ProviderRow {
    enabled,
    issuer,
    client_id,
    client_secret_encrypted: _,
    scopes,
    button_label,
    username_claim,
    groups_claim,
    auto_provision,
    break_glass_user_id,
});

/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_provider(pool: &PgPool) -> Result<Option<ProviderRow>, ApiError> {
    Ok(sqlx::query_as!(
        ProviderRow,
        "SELECT enabled, issuer, client_id, client_secret_encrypted, scopes, button_label, \
         username_claim, groups_claim, auto_provision, break_glass_user_id FROM oidc_provider",
    )
    .fetch_optional(pool)
    .await?)
}

/// What groups at the provider map to.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_mappings(pool: &PgPool) -> Result<Vec<SsoGroupMapping>, ApiError> {
    let rows =
        sqlx::query!("SELECT claim_value, role_id, group_id FROM oidc_group_mappings ORDER BY id")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let target = row
                .role_id
                .map(SsoMappingTarget::Role)
                .or(row.group_id.map(SsoMappingTarget::Group))?;
            Some(SsoGroupMapping {
                claim_value: row.claim_value,
                target,
            })
        })
        .collect())
}

/// Replaces the provider's settings and its mappings, all at once.
///
/// # Errors
///
/// - [`ApiError::Conflict`] if single sign-on would become required without a working way in:
///   the emergency account has to be an admin with a password, and somebody has to have signed
///   in through this provider before.
/// - [`ApiError::BadRequest`] if a mapping names a role or group that does not exist.
/// - [`ApiError::Database`] if a query fails.
pub async fn save_provider(
    pool: &PgPool,
    provider: &ProviderRow,
    mappings: &[SsoGroupMapping],
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    // Held so the emergency account cannot lose its admin rights at the same moment.
    let _guard = AdminGuard::acquire(&mut tx).await?;
    if let Some(user_id) = provider.break_glass_user_id {
        check_requirable(&mut tx, user_id, &provider.issuer).await?;
    }
    sqlx::query!(
        "INSERT INTO oidc_provider (singleton, enabled, issuer, client_id, \
         client_secret_encrypted, scopes, button_label, username_claim, groups_claim, \
         auto_provision, break_glass_user_id) VALUES (TRUE, $1, $2, $3, $4, $5, $6, $7, $8, $9, \
         $10) ON CONFLICT (singleton) DO UPDATE SET enabled = EXCLUDED.enabled, issuer = \
         EXCLUDED.issuer, client_id = EXCLUDED.client_id, client_secret_encrypted = \
         EXCLUDED.client_secret_encrypted, scopes = EXCLUDED.scopes, button_label = \
         EXCLUDED.button_label, username_claim = EXCLUDED.username_claim, groups_claim = \
         EXCLUDED.groups_claim, auto_provision = EXCLUDED.auto_provision, break_glass_user_id = \
         EXCLUDED.break_glass_user_id, updated_at = NOW()",
        provider.enabled,
        provider.issuer,
        provider.client_id,
        provider.client_secret_encrypted.as_deref(),
        provider.scopes,
        provider.button_label,
        provider.username_claim,
        provider.groups_claim,
        provider.auto_provision,
        provider.break_glass_user_id,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM oidc_group_mappings")
        .execute(&mut *tx)
        .await?;
    for mapping in mappings {
        let (role_id, group_id) = match mapping.target {
            SsoMappingTarget::Role(id) => (Some(id), None),
            SsoMappingTarget::Group(id) => (None, Some(id)),
        };
        sqlx::query!(
            "INSERT INTO oidc_group_mappings (claim_value, role_id, group_id) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
            mapping.claim_value,
            role_id,
            group_id,
        )
        .execute(&mut *tx)
        .await
        .map_err(unknown_mapping_target)?;
    }
    tx.commit().await?;
    Ok(())
}

fn unknown_mapping_target(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation)
    {
        ApiError::BadRequest("a group mapping names a role or group that does not exist".to_owned())
    } else {
        ApiError::Database(error)
    }
}

/// Refuses to require single sign-on from everyone but `user_id` while that could lock
/// everyone out.
async fn check_requirable(
    conn: &mut PgConnection,
    user_id: i64,
    issuer: &str,
) -> Result<(), ApiError> {
    let has_password = sqlx::query_scalar!("SELECT has_password FROM users WHERE id = $1", user_id)
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or(false);
    if !has_password || !is_admin(conn, user_id).await? {
        return Err(ApiError::Conflict(
            "the emergency account has to be an admin who has a password".to_owned(),
        ));
    }
    let provider_works = sqlx::query_scalar!(
        "SELECT EXISTS(SELECT 1 FROM oidc_identities WHERE issuer = $1 AND last_login_at IS NOT \
         NULL) AS \"works!\"",
        issuer,
    )
    .fetch_one(conn)
    .await?;
    if !provider_works {
        return Err(ApiError::Conflict(
            "sign in through this provider once before requiring it, so a wrong setting cannot \
             lock everyone out"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Whether `user_id` may sign in with a password: always, unless single sign-on is required
/// and they are not the emergency account.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn password_login_allowed(pool: &PgPool, user_id: i64) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar!(
        "SELECT NOT EXISTS(SELECT 1 FROM oidc_provider WHERE break_glass_user_id <> $1) AS \
         \"allowed!\"",
        user_id,
    )
    .fetch_one(pool)
    .await?)
}

/// A sign-in on its way to the provider.
#[derive(Clone)]
pub struct PendingLogin {
    /// The nonce its ID token has to carry.
    pub nonce: String,
    /// The PKCE verifier its code is traded in with.
    pub pkce_verifier: String,
    /// The issuer it was sent to.
    pub issuer: String,
    /// The client it was sent for.
    pub client_id: String,
    /// The local page to show afterwards.
    pub redirect_to: String,
    /// The signed-in user who is linking their account, if that is what it is for.
    pub link_user_id: Option<i64>,
}

shared::redacted_debug!(struct PendingLogin {
    nonce: _,
    pkce_verifier: _,
    issuer,
    client_id,
    redirect_to,
    link_user_id,
});

/// What a sign-in is found by when the browser comes back: hashes of the state in the URL and
/// of the secret in the browser's cookie. Both have to match.
#[derive(Clone, Copy)]
pub struct LoginKey<'a> {
    /// Hash of the state.
    pub state_hash: &'a str,
    /// Hash of the browser's secret.
    pub browser_hash: &'a str,
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn insert_login(
    pool: &PgPool,
    key: LoginKey<'_>,
    login: &PendingLogin,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO oidc_logins (state_hash, browser_hash, nonce, pkce_verifier, issuer, \
         client_id, redirect_to, link_user_id, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7, \
         $8, NOW() + make_interval(mins => $9))",
        key.state_hash,
        key.browser_hash,
        login.nonce,
        login.pkce_verifier,
        login.issuer,
        login.client_id,
        login.redirect_to,
        login.link_user_id,
        LOGIN_LIFETIME_MINUTES,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Takes the sign-in `key` belongs to, which can happen only once. `None` if there is none, or
/// it has expired.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn take_login(
    pool: &PgPool,
    key: LoginKey<'_>,
) -> Result<Option<PendingLogin>, ApiError> {
    Ok(sqlx::query_as!(
        PendingLogin,
        "DELETE FROM oidc_logins WHERE state_hash = $1 AND browser_hash = $2 AND expires_at > \
         NOW() RETURNING nonce, pkce_verifier, issuer, client_id, redirect_to, link_user_id",
        key.state_hash,
        key.browser_hash,
    )
    .fetch_optional(pool)
    .await?)
}

/// Deletes the sign-ins nobody came back from in time.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn delete_expired_logins(pool: &PgPool) -> Result<u64, ApiError> {
    Ok(
        sqlx::query!("DELETE FROM oidc_logins WHERE expires_at <= NOW()")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

/// A user at a provider: what identifies them, and nothing else does.
#[derive(Debug, Clone, Copy)]
pub struct SubjectAt<'a> {
    /// The issuer.
    pub issuer: &'a str,
    /// The `sub` claim.
    pub subject: &'a str,
}

/// The account `subject` signs in to.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn find_linked_user(
    pool: &PgPool,
    subject: SubjectAt<'_>,
) -> Result<Option<i64>, ApiError> {
    Ok(sqlx::query_scalar!(
        "SELECT user_id FROM oidc_identities WHERE issuer = $1 AND subject = $2",
        subject.issuer,
        subject.subject,
    )
    .fetch_optional(pool)
    .await?)
}

/// The user at the provider `user_id` is linked to.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_identity(pool: &PgPool, user_id: i64) -> Result<Option<SsoIdentity>, ApiError> {
    Ok(sqlx::query_as!(
        SsoIdentity,
        "SELECT issuer, subject, linked_at, last_login_at FROM oidc_identities WHERE user_id = $1",
        user_id,
    )
    .fetch_optional(pool)
    .await?)
}

/// Whether anyone ever set a password for `user_id`.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the user does not exist, or [`ApiError::Database`] if the
/// query fails.
pub async fn has_password(pool: &PgPool, user_id: i64) -> Result<bool, ApiError> {
    sqlx::query_scalar!("SELECT has_password FROM users WHERE id = $1", user_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("user {user_id} not found")))
}

/// Links `user_id` to `subject`, in place of any user they were linked to before. Returns
/// `false`, changing nothing, if `subject` is linked to another account.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn link_identity(
    pool: &PgPool,
    user_id: i64,
    subject: SubjectAt<'_>,
) -> Result<bool, ApiError> {
    let linked = sqlx::query!(
        "INSERT INTO oidc_identities (user_id, issuer, subject) VALUES ($1, $2, $3) ON CONFLICT \
         (user_id) DO UPDATE SET issuer = EXCLUDED.issuer, subject = EXCLUDED.subject, linked_at \
         = NOW(), last_login_at = NULL",
        user_id,
        subject.issuer,
        subject.subject,
    )
    .execute(pool)
    .await;
    match linked {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(false),
        Err(e) => Err(ApiError::Database(e)),
    }
}

/// Unlinks `user_id` from the provider and returns who they were there.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn unlink_identity(pool: &PgPool, user_id: i64) -> Result<Option<SsoIdentity>, ApiError> {
    Ok(sqlx::query_as!(
        SsoIdentity,
        "DELETE FROM oidc_identities WHERE user_id = $1 RETURNING issuer, subject, linked_at, \
         last_login_at",
        user_id,
    )
    .fetch_optional(pool)
    .await?)
}

/// Notes that `user_id` just signed in through the provider.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn touch_identity(pool: &PgPool, user_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE oidc_identities SET last_login_at = NOW() WHERE user_id = $1",
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Creates an account named `username` for `subject`, with the viewer role, which can see and
/// do nothing until it is granted a repository. `password_hash` is of a password nobody knows.
/// Returns `None`, changing nothing, if an account has that name already in any letter case:
/// the name does not make it theirs.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn provision_user(
    pool: &PgPool,
    username: &str,
    password_hash: &str,
    subject: SubjectAt<'_>,
) -> Result<Option<i64>, ApiError> {
    let mut tx = pool.begin().await?;
    let Some(user_id) = sqlx::query_scalar!(
        "INSERT INTO users (username, password_hash, has_password) SELECT $1, $2, FALSE WHERE NOT \
         EXISTS (SELECT 1 FROM users WHERE LOWER(username) = LOWER($1)) ON CONFLICT DO NOTHING \
         RETURNING id",
        username,
        password_hash,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    sqlx::query!(
        "INSERT INTO user_roles (user_id, role_id) SELECT $1, id FROM roles WHERE name = 'viewer'",
        user_id,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO oidc_identities (user_id, issuer, subject) VALUES ($1, $2, $3)",
        user_id,
        subject.issuer,
        subject.subject,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(user_id))
}

/// The names of the roles a user holds and the groups they are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    /// Role names.
    pub roles: Vec<String>,
    /// Group names.
    pub groups: Vec<String>,
}

/// What a sign-in changed about a user's access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessChange {
    /// What they had.
    pub before: Access,
    /// What they have now.
    pub after: Access,
    /// Whether they kept a role that makes them an admin although the provider no longer gives
    /// it to them, because the change was refused by the [`AdminGuard`].
    pub admin_role_kept: bool,
}

/// Gives `user_id` the mapped roles and groups `provider_groups` stand for, and takes the
/// mapped ones they do not stand for. Roles and groups no mapping names stay as they are.
///
/// If that would leave the server without an admin, or take the admin rights of the emergency
/// account, the user keeps the roles that make them one.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn sync_access(
    pool: &PgPool,
    user_id: i64,
    provider_groups: &[String],
) -> Result<AccessChange, ApiError> {
    match try_sync_access(pool, user_id, provider_groups, false).await {
        Err(ApiError::Conflict(_)) => try_sync_access(pool, user_id, provider_groups, true).await,
        result => result,
    }
}

async fn try_sync_access(
    pool: &PgPool,
    user_id: i64,
    provider_groups: &[String],
    keep_admin_roles: bool,
) -> Result<AccessChange, ApiError> {
    let mut tx = pool.begin().await?;
    let guard = AdminGuard::acquire(&mut tx).await?;
    let before = access_of(&mut tx, user_id).await?;
    sqlx::query!(
        "DELETE FROM user_roles ur USING roles r WHERE ur.user_id = $1 AND r.id = ur.role_id AND \
         r.id IN (SELECT role_id FROM oidc_group_mappings) AND NOT EXISTS (SELECT 1 FROM \
         oidc_group_mappings m WHERE m.role_id = r.id AND m.claim_value = ANY($2)) AND NOT ($3 \
         AND r.can_delete_repo)",
        user_id,
        provider_groups,
        keep_admin_roles,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO user_roles (user_id, role_id) SELECT DISTINCT $1::BIGINT, role_id FROM \
         oidc_group_mappings WHERE role_id IS NOT NULL AND claim_value = ANY($2) ON CONFLICT DO \
         NOTHING",
        user_id,
        provider_groups,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM user_groups ug WHERE ug.user_id = $1 AND ug.group_id IN (SELECT group_id \
         FROM oidc_group_mappings) AND NOT EXISTS (SELECT 1 FROM oidc_group_mappings m WHERE \
         m.group_id = ug.group_id AND m.claim_value = ANY($2))",
        user_id,
        provider_groups,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO user_groups (user_id, group_id) SELECT DISTINCT $1::BIGINT, group_id FROM \
         oidc_group_mappings WHERE group_id IS NOT NULL AND claim_value = ANY($2) ON CONFLICT DO \
         NOTHING",
        user_id,
        provider_groups,
    )
    .execute(&mut *tx)
    .await?;
    guard.ensure_an_admin_remains(&mut tx).await?;
    let after = access_of(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(AccessChange {
        before,
        after,
        admin_role_kept: keep_admin_roles,
    })
}

async fn access_of(conn: &mut PgConnection, user_id: i64) -> Result<Access, ApiError> {
    Ok(Access {
        roles: sqlx::query_scalar!(
            "SELECT r.name FROM user_roles ur JOIN roles r ON r.id = ur.role_id WHERE ur.user_id \
             = $1 ORDER BY r.name",
            user_id,
        )
        .fetch_all(&mut *conn)
        .await?,
        groups: sqlx::query_scalar!(
            "SELECT g.name FROM user_groups ug JOIN groups g ON g.id = ug.group_id WHERE \
             ug.user_id = $1 ORDER BY g.name",
            user_id,
        )
        .fetch_all(conn)
        .await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unknown_role_or_group_is_the_callers_mistake() {
        let error = unknown_mapping_target(sqlx::Error::PoolClosed);
        assert!(matches!(error, ApiError::Database(_)), "{error:?}");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_link_is_not_a_taken_subject(pool: PgPool) {
        pool.close().await;
        let subject = SubjectAt {
            issuer: "https://id.example",
            subject: "user-1",
        };
        let result = link_identity(&pool, 1, subject).await;
        assert!(matches!(result, Err(ApiError::Database(_))), "{result:?}");
    }
}
