// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! API tokens.

use std::str::FromStr;

use serde::Serialize;
use shared::{
    audit::{RepoPermission, RolePermission},
    time::Timestamp,
    types::{ApiTokenPermissions, ApiTokenScope},
};
use sqlx::PgPool;

use crate::error::ApiError;

/// A row from the `api_tokens` table (excluding the token hash).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ApiTokenRow {
    /// Unique identifier.
    pub id: i64,
    /// User ID that owns this token.
    pub user_id: i64,
    /// Human-readable token name.
    pub name: String,
    /// What the token may be used for.
    pub scope: ApiTokenScope,
    /// When the token was created.
    pub created_at: Timestamp,
    /// When the token was last used.
    pub last_used_at: Option<Timestamp>,
    /// When the token stops working; `None` for one that never expires.
    pub expires_at: Option<Timestamp>,
    /// What a restricted token may do; `None` for any other token.
    pub permissions: Option<ApiTokenPermissions>,
}

/// The `api_tokens` columns a restricted token keeps its permissions in, as
/// stored.
struct StoredPermissions {
    role_permissions: Option<Vec<String>>,
    repo_permissions: Option<Vec<String>>,
    repo_ids: Option<Vec<i64>>,
}

impl TryFrom<StoredPermissions> for Option<ApiTokenPermissions> {
    type Error = ApiError;

    fn try_from(stored: StoredPermissions) -> Result<Self, ApiError> {
        fn parse<T: FromStr>(values: &[String]) -> Result<Vec<T>, ApiError> {
            values
                .iter()
                .map(|value| {
                    T::from_str(value).map_err(|_| {
                        ApiError::Internal(format!("unknown token permission '{value}' stored"))
                    })
                })
                .collect()
        }
        let (Some(role), Some(repo)) = (stored.role_permissions, stored.repo_permissions) else {
            return Ok(None);
        };
        Ok(Some(ApiTokenPermissions {
            role_permissions: parse::<RolePermission>(&role)?,
            repo_permissions: parse::<RepoPermission>(&repo)?,
            repo_ids: stored.repo_ids,
        }))
    }
}

/// The raw `api_tokens` row the queries below read.
struct ApiTokenRecord {
    id: i64,
    user_id: i64,
    name: String,
    scope: ApiTokenScope,
    created_at: Timestamp,
    last_used_at: Option<Timestamp>,
    expires_at: Option<Timestamp>,
    role_permissions: Option<Vec<String>>,
    repo_permissions: Option<Vec<String>>,
    repo_ids: Option<Vec<i64>>,
}

impl TryFrom<ApiTokenRecord> for ApiTokenRow {
    type Error = ApiError;

    fn try_from(record: ApiTokenRecord) -> Result<Self, ApiError> {
        Ok(Self {
            permissions: StoredPermissions {
                role_permissions: record.role_permissions,
                repo_permissions: record.repo_permissions,
                repo_ids: record.repo_ids,
            }
            .try_into()?,
            id: record.id,
            user_id: record.user_id,
            name: record.name,
            scope: record.scope,
            created_at: record.created_at,
            last_used_at: record.last_used_at,
            expires_at: record.expires_at,
        })
    }
}

fn into_rows(records: Vec<ApiTokenRecord>) -> Result<Vec<ApiTokenRow>, ApiError> {
    records.into_iter().map(TryInto::try_into).collect()
}

/// A token to store: everything but its id and timestamps.
#[derive(Debug, Clone)]
pub struct NewApiToken<'a> {
    /// The user who owns it.
    pub user_id: i64,
    /// Its name.
    pub name: &'a str,
    /// The SHA-256 hash of the token; the token itself is never stored.
    pub token_hash: &'a str,
    /// What it may be used for.
    pub scope: ApiTokenScope,
    /// What a restricted token may do; `None` for any other token.
    pub permissions: Option<&'a ApiTokenPermissions>,
    /// When it stops working, or `None` for never.
    pub expires_at: Option<Timestamp>,
}

/// Inserts a full-scope API token.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_api_token(
    pool: &PgPool,
    user_id: i64,
    name: &str,
    token_hash: &str,
) -> Result<ApiTokenRow, ApiError> {
    insert_api_token_with_scope(pool, user_id, name, token_hash, ApiTokenScope::Full).await
}

/// Inserts an API token limited to `scope`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_api_token_with_scope(
    pool: &PgPool,
    user_id: i64,
    name: &str,
    token_hash: &str,
    scope: ApiTokenScope,
) -> Result<ApiTokenRow, ApiError> {
    insert_api_token_expiring(pool, user_id, name, token_hash, scope, None).await
}

/// Inserts an API token limited to `scope` that stops working at
/// `expires_at`, or never when that is `None`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert_api_token_expiring(
    pool: &PgPool,
    user_id: i64,
    name: &str,
    token_hash: &str,
    scope: ApiTokenScope,
    expires_at: Option<Timestamp>,
) -> Result<ApiTokenRow, ApiError> {
    insert_new_api_token(
        pool,
        &NewApiToken {
            user_id,
            name,
            token_hash,
            scope,
            permissions: None,
            expires_at,
        },
    )
    .await
}

/// Inserts `token`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, including
/// when a restricted token comes without permissions or another token with
/// them.
pub async fn insert_new_api_token(
    pool: &PgPool,
    token: &NewApiToken<'_>,
) -> Result<ApiTokenRow, ApiError> {
    let role_permissions: Option<Vec<String>> = token.permissions.map(|permissions| {
        permissions
            .role_permissions
            .iter()
            .map(ToString::to_string)
            .collect()
    });
    let repo_permissions: Option<Vec<String>> = token.permissions.map(|permissions| {
        permissions
            .repo_permissions
            .iter()
            .map(ToString::to_string)
            .collect()
    });
    let repo_ids = token
        .permissions
        .and_then(|permissions| permissions.repo_ids.clone());
    sqlx::query_as!(
        ApiTokenRecord,
        r#"INSERT INTO api_tokens
           (user_id, name, token_hash, scope, expires_at, role_permissions, repo_permissions,
            repo_ids)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
           RETURNING id, user_id, name, scope AS "scope: ApiTokenScope", created_at, last_used_at,
           expires_at, role_permissions, repo_permissions, repo_ids"#,
        token.user_id,
        token.name,
        token.token_hash,
        token.scope.to_string(),
        token.expires_at,
        role_permissions.as_deref(),
        repo_permissions.as_deref(),
        repo_ids.as_deref(),
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)?
    .try_into()
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_api_tokens_for_user(
    pool: &PgPool,
    user_id: i64,
) -> Result<Vec<ApiTokenRow>, ApiError> {
    into_rows(
        sqlx::query_as!(
            ApiTokenRecord,
            r#"SELECT id, user_id, name, scope AS "scope: ApiTokenScope", created_at,
               last_used_at, expires_at, role_permissions, repo_permissions, repo_ids
               FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC"#,
            user_id,
        )
        .fetch_all(pool)
        .await
        .map_err(ApiError::Database)?,
    )
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_all_api_tokens(pool: &PgPool) -> Result<Vec<ApiTokenRow>, ApiError> {
    into_rows(
        sqlx::query_as!(
            ApiTokenRecord,
            r#"SELECT id, user_id, name, scope AS "scope: ApiTokenScope", created_at,
               last_used_at, expires_at, role_permissions, repo_permissions, repo_ids
               FROM api_tokens ORDER BY created_at DESC"#,
        )
        .fetch_all(pool)
        .await
        .map_err(ApiError::Database)?,
    )
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Database`]: the database query fails
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn delete_api_token(pool: &PgPool, token_id: i64) -> Result<ApiTokenRow, ApiError> {
    sqlx::query_as!(
        ApiTokenRecord,
        r#"DELETE FROM api_tokens WHERE id = $1
           RETURNING id, user_id, name, scope AS "scope: ApiTokenScope", created_at, last_used_at,
           expires_at, role_permissions, repo_permissions, repo_ids"#,
        token_id
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?
    .ok_or_else(|| ApiError::NotFound(format!("api token {token_id} not found")))?
    .try_into()
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Database`]: the database query fails
pub async fn get_api_token_owner(pool: &PgPool, token_id: i64) -> Result<i64, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        user_id: i64,
    }

    let row = sqlx::query_as!(
        Row,
        "SELECT user_id FROM api_tokens WHERE id = $1",
        token_id
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::NotFound(format!("api token {token_id} not found")),
        other => ApiError::Database(other),
    })?;
    Ok(row.user_id)
}

/// Minimal row for API token lookup: who owns the token and what it may do.
#[derive(Debug, Clone)]
pub struct ApiTokenLookupRow {
    /// User ID that owns the token.
    pub user_id: i64,
    /// What the token may be used for.
    pub scope: ApiTokenScope,
    /// What a restricted token may do; `None` for any other token.
    pub permissions: Option<ApiTokenPermissions>,
}

/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Unauthorized`]: the caller is not authenticated
/// - [`ApiError::Database`]: the database query fails
pub async fn get_user_by_token_hash(
    pool: &PgPool,
    token_hash: &str,
) -> Result<ApiTokenLookupRow, ApiError> {
    let row = sqlx::query!(
        // An expired token is no token at all: the same 401 as an unknown one.
        r#"SELECT user_id, scope AS "scope: ApiTokenScope", role_permissions, repo_permissions,
           repo_ids FROM api_tokens
           WHERE token_hash = $1 AND (expires_at IS NULL OR expires_at > NOW())"#,
        token_hash,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::Unauthorized("invalid api token".to_string()),
        other => ApiError::Database(other),
    })?;
    Ok(ApiTokenLookupRow {
        user_id: row.user_id,
        scope: row.scope,
        permissions: StoredPermissions {
            role_permissions: row.role_permissions,
            repo_permissions: row.repo_permissions,
            repo_ids: row.repo_ids,
        }
        .try_into()?,
    })
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn update_api_token_last_used(pool: &PgPool, token_hash: &str) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE api_tokens SET last_used_at = NOW() WHERE token_hash = $1",
        token_hash,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Records a scrape by the monitoring token with `token_hash`, returning
/// whether such a token exists. A full-scope token with the same hash does not
/// count: `/metrics` accepts monitoring tokens only.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn touch_monitoring_token(pool: &PgPool, token_hash: &str) -> Result<bool, ApiError> {
    let id = sqlx::query_scalar!(
        "UPDATE api_tokens SET last_used_at = NOW() WHERE token_hash = $1 AND scope = $2 AND \
         (expires_at IS NULL OR expires_at > NOW()) RETURNING id",
        token_hash,
        ApiTokenScope::Monitoring.to_string(),
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(id.is_some())
}

#[cfg(test)]
mod tests {
    use shared::{
        audit::{RepoPermission, RolePermission},
        types::ApiTokenPermissions,
    };

    use super::StoredPermissions;
    use crate::error::ApiError;

    fn stored(role: &[&str], repo: &[&str]) -> StoredPermissions {
        StoredPermissions {
            role_permissions: Some(role.iter().map(|&value| value.to_owned()).collect()),
            repo_permissions: Some(repo.iter().map(|&value| value.to_owned()).collect()),
            repo_ids: Some(vec![4]),
        }
    }

    #[test]
    fn stored_permissions_read_back_as_the_token_was_given_them() {
        let read = Option::<ApiTokenPermissions>::try_from(stored(&["create_agent"], &["view"]));

        assert_eq!(
            read.unwrap(),
            Some(ApiTokenPermissions {
                role_permissions: vec![RolePermission::CreateAgent],
                repo_permissions: vec![RepoPermission::View],
                repo_ids: Some(vec![4]),
            })
        );
    }

    #[test]
    fn a_token_without_stored_permissions_is_not_restricted() {
        let unrestricted = StoredPermissions {
            role_permissions: None,
            repo_permissions: None,
            repo_ids: None,
        };

        assert_eq!(
            Option::<ApiTokenPermissions>::try_from(unrestricted).unwrap(),
            None
        );
    }

    // A name no permission answers to is a corrupt row, never a permission
    // quietly dropped or guessed at.
    #[test]
    fn a_stored_permission_nobody_knows_is_refused() {
        for unknown in [
            stored(&["rule_the_world"], &["view"]),
            stored(&[], &["wipe"]),
        ] {
            let read = Option::<ApiTokenPermissions>::try_from(unknown);

            assert!(matches!(read, Err(ApiError::Internal(_))), "{read:?}");
        }
    }
}
