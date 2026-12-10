// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use sqlx::PgPool;

/// Every pinned key, as (host, port, key), for loading at startup. A row
/// whose port does not fit a `u16` cannot exist (the table checks it) and is
/// skipped.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn list_pins(pool: &PgPool) -> Result<Vec<(String, u16, String)>, sqlx::Error> {
    let rows = sqlx::query!("SELECT ssh_host, ssh_port, host_key FROM ssh_host_keys")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            u16::try_from(row.ssh_port)
                .ok()
                .map(|port| (row.ssh_host, port, row.host_key))
        })
        .collect())
}

/// The key pinned for `ssh_host` (in any case) and `ssh_port`, if one is.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn get_pin(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: u16,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT host_key FROM ssh_host_keys WHERE LOWER(ssh_host) = LOWER($1) AND ssh_port = $2",
        ssh_host,
        i32::from(ssh_port),
    )
    .fetch_optional(pool)
    .await
}

/// Pins `host_key` for `ssh_host` and `ssh_port`, replacing the key pinned
/// there before, and returns that one.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn pin(
    pool: &PgPool,
    ssh_host: &str,
    ssh_port: u16,
    host_key: &str,
) -> Result<Option<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let previous = sqlx::query_scalar!(
        "SELECT host_key FROM ssh_host_keys
         WHERE LOWER(ssh_host) = LOWER($1) AND ssh_port = $2
         FOR UPDATE",
        ssh_host,
        i32::from(ssh_port),
    )
    .fetch_optional(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO ssh_host_keys (ssh_host, ssh_port, host_key)
         VALUES ($1, $2, $3)
         ON CONFLICT (LOWER(ssh_host), ssh_port)
         DO UPDATE SET host_key = EXCLUDED.host_key, pinned_at = NOW()",
        ssh_host,
        i32::from(ssh_port),
        host_key,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(previous)
}
