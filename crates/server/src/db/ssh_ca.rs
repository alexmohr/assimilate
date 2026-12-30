// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's SSH certificate authority: its encrypted private key.

use sqlx::PgPool;

use crate::error::ApiError;

/// The encrypted private key, if there is one yet.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_private_key(pool: &PgPool) -> Result<Option<Vec<u8>>, ApiError> {
    sqlx::query_scalar!("SELECT private_key_encrypted FROM ssh_certificate_authority")
        .fetch_optional(pool)
        .await
        .map_err(ApiError::Database)
}

/// Stores the first private key and returns the one to use: `encrypted`, or
/// the one another request stored first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn keep_first(pool: &PgPool, encrypted: &[u8]) -> Result<Vec<u8>, ApiError> {
    sqlx::query_scalar!(
        "INSERT INTO ssh_certificate_authority (singleton, private_key_encrypted) VALUES (TRUE, \
         $1) ON CONFLICT (singleton) DO UPDATE SET private_key_encrypted = \
         ssh_certificate_authority.private_key_encrypted RETURNING private_key_encrypted",
        encrypted,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Replaces the private key.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn replace(pool: &PgPool, encrypted: &[u8]) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO ssh_certificate_authority (singleton, private_key_encrypted) VALUES (TRUE, \
         $1) ON CONFLICT (singleton) DO UPDATE SET private_key_encrypted = \
         EXCLUDED.private_key_encrypted, created_at = NOW()",
        encrypted,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}
