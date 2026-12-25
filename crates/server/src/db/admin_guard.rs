// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps at least one administrator on the server.
//!
//! An administrator is a user holding a role that grants `can_delete_repo`.
//! The server can only bootstrap a new one while it has no users at all, so
//! losing the last one would need the database edited by hand. One without a
//! password does not count: they depend on the single sign-on provider.

use sqlx::PgConnection;

use crate::error::ApiError;

/// Why a change that would leave the server without an administrator is refused.
pub(crate) const LAST_ADMIN_MESSAGE: &str = "this change would leave no user with admin rights (a \
                                             role granting Delete Repo) and a password; give \
                                             another user an admin role first";

/// Why a change that would leave single sign-on required without a working
/// emergency account is refused.
pub(crate) const BREAK_GLASS_MESSAGE: &str = "this user is the emergency account that can still \
                                              sign in with a password while single sign-on is \
                                              required, so it has to keep its admin rights; \
                                              choose another emergency account first";

/// Held, inside a transaction, by every change that can take admin rights
/// away: replacing a user's roles, changing or deleting a role, and deleting
/// a user.
///
/// Acquiring it locks `user_roles` in `SHARE ROW EXCLUSIVE` mode, which
/// conflicts with itself, so two such changes run one after the other and the
/// second counts the administrators the first one left. Plain reads are not
/// blocked.
pub(crate) struct AdminGuard {
    admins_before: i64,
    /// The one admin who can still sign in with a password, while single
    /// sign-on is required.
    break_glass_user: Option<i64>,
}

impl AdminGuard {
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if the lock or the count fails.
    pub(crate) async fn acquire(conn: &mut PgConnection) -> Result<Self, ApiError> {
        sqlx::query!("LOCK TABLE user_roles IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *conn)
            .await?;
        Ok(Self {
            admins_before: count_admins(conn).await?,
            break_glass_user: sqlx::query_scalar!(
                "SELECT break_glass_user_id AS \"id!\" FROM oidc_provider WHERE \
                 break_glass_user_id IS NOT NULL"
            )
            .fetch_optional(conn)
            .await?,
        })
    }

    /// Checks, after the change ran in the same transaction, that it left an
    /// administrator. A server that had none before is let through, so it can
    /// still be repaired.
    ///
    /// # Errors
    ///
    /// - [`ApiError::Conflict`] if the change removed the last administrator,
    ///   or the admin rights of the emergency account; the caller drops the
    ///   transaction, which rolls the change back.
    /// - [`ApiError::Database`] if the count fails.
    pub(crate) async fn ensure_an_admin_remains(
        self,
        conn: &mut PgConnection,
    ) -> Result<(), ApiError> {
        if self.admins_before > 0 && count_admins(conn).await? == 0 {
            return Err(ApiError::Conflict(LAST_ADMIN_MESSAGE.to_owned()));
        }
        if let Some(user_id) = self.break_glass_user
            && !is_admin(conn, user_id).await?
        {
            return Err(ApiError::Conflict(BREAK_GLASS_MESSAGE.to_owned()));
        }
        Ok(())
    }
}

/// Whether `user_id` exists and holds a role that makes them an administrator.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub(crate) async fn is_admin(conn: &mut PgConnection, user_id: i64) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar!(
        "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id WHERE \
         ur.user_id = $1 AND r.can_delete_repo) AS \"admin!\"",
        user_id,
    )
    .fetch_one(conn)
    .await?)
}

async fn count_admins(conn: &mut PgConnection) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar!(
        "SELECT COUNT(DISTINCT ur.user_id) AS \"count!\" FROM user_roles ur JOIN roles r ON r.id \
         = ur.role_id JOIN users u ON u.id = ur.user_id WHERE r.can_delete_repo AND u.has_password"
    )
    .fetch_one(conn)
    .await?)
}

/// The first of `requested` that is not in `known`, for refusing a list that
/// names a row that does not exist.
pub(crate) fn first_unknown(requested: &[i64], known: &[i64]) -> Option<i64> {
    requested.iter().copied().find(|id| !known.contains(id))
}
