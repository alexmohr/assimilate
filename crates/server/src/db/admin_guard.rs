// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps at least one administrator on the server.
//!
//! An administrator is a user holding a role that grants `can_delete_repo`.
//! The server can only bootstrap a new one while it has no users at all, so
//! losing the last one would need the database edited by hand.

use sqlx::PgConnection;

use crate::error::ApiError;

/// Why a change that would leave the server without an administrator is refused.
pub(crate) const LAST_ADMIN_MESSAGE: &str = "this change would leave no user with admin rights (a \
                                             role granting Delete Repo); give another user an \
                                             admin role first";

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
        })
    }

    /// Checks, after the change ran in the same transaction, that it left an
    /// administrator. A server that had none before is let through, so it can
    /// still be repaired.
    ///
    /// # Errors
    ///
    /// - [`ApiError::Conflict`] if the change removed the last administrator;
    ///   the caller drops the transaction, which rolls the change back.
    /// - [`ApiError::Database`] if the count fails.
    pub(crate) async fn ensure_an_admin_remains(
        self,
        conn: &mut PgConnection,
    ) -> Result<(), ApiError> {
        if self.admins_before > 0 && count_admins(conn).await? == 0 {
            return Err(ApiError::Conflict(LAST_ADMIN_MESSAGE.to_owned()));
        }
        Ok(())
    }
}

async fn count_admins(conn: &mut PgConnection) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar!(
        "SELECT COUNT(DISTINCT ur.user_id) AS \"count!\" FROM user_roles ur JOIN roles r ON r.id \
         = ur.role_id WHERE r.can_delete_repo"
    )
    .fetch_one(conn)
    .await?)
}

/// The first of `requested` that is not in `known`, for refusing a list that
/// names a row that does not exist.
pub(crate) fn first_unknown(requested: &[i64], known: &[i64]) -> Option<i64> {
    requested.iter().copied().find(|id| !known.contains(id))
}
