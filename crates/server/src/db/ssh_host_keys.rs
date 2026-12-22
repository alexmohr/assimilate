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
    pool: impl sqlx::PgExecutor<'_>,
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
    let mut conn = pool.acquire().await?;
    pin_in(&mut conn, ssh_host, ssh_port, host_key).await
}

/// [`pin`] on `conn`: inside the transaction `conn` is in, if any.
///
/// # Errors
///
/// As [`pin`].
pub async fn pin_in(
    conn: &mut sqlx::PgConnection,
    ssh_host: &str,
    ssh_port: u16,
    host_key: &str,
) -> Result<Option<String>, sqlx::Error> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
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

/// Whose Activity Log entry a machine's SSH power step files under: the agent
/// it runs, or the repository whose login a repository host is shut down
/// with, so that only those who may see that see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerHostOwner {
    /// The agent of this host name.
    Agent(String),
    /// The repository of this id, on a repository host.
    Repository(i64),
}

/// A machine set to have its agent started or to be shut down over SSH, with
/// no key pinned for the address those steps log in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpinnedPowerHost {
    /// Where its Activity Log entry is filed.
    pub owner: PowerHostOwner,
    /// The host the server logs in to.
    pub ssh_host: String,
    /// The port the server logs in on.
    pub ssh_port: i32,
    /// Whether its agent is started over SSH before a backup.
    pub starts_agent: bool,
    /// Whether it is shut down over SSH after a backup that woke it.
    pub shuts_down: bool,
}

/// Every agent host and repository host whose power settings log in to it
/// over SSH, but whose address has no pinned key: agents by host name, then
/// repository hosts by address. A repository host with no repository has no
/// login to be shut down with, so it is left out.
///
/// # Errors
///
/// Returns an error if a query fails.
pub async fn list_unpinned_power_hosts(
    pool: &PgPool,
) -> Result<Vec<UnpinnedPowerHost>, sqlx::Error> {
    let agents = sqlx::query!(
        r#"SELECT a.hostname, a.ssh_host AS "ssh_host!", a.ssh_port, a.start_agent_enabled,
                  m.shutdown_after_backup
           FROM agents a
           JOIN machines m ON m.id = a.machine_id
           WHERE a.ssh_host IS NOT NULL AND a.ssh_host <> ''
             AND (a.start_agent_enabled OR m.shutdown_after_backup)
             AND NOT EXISTS (
                 SELECT 1 FROM ssh_host_keys k
                 WHERE LOWER(k.ssh_host) = LOWER(a.ssh_host) AND k.ssh_port = a.ssh_port
             )
           ORDER BY a.hostname"#
    )
    .fetch_all(pool)
    .await?;
    let repo_hosts = sqlx::query!(
        r#"SELECT h.ssh_host, h.ssh_port,
                  (SELECT MIN(r.id) FROM repos r WHERE r.repo_host_id = h.id) AS "repo_id!"
           FROM repo_hosts h
           JOIN machines m ON m.id = h.machine_id
           WHERE m.shutdown_after_backup
             AND EXISTS (SELECT 1 FROM repos r WHERE r.repo_host_id = h.id)
             AND NOT EXISTS (
                 SELECT 1 FROM ssh_host_keys k
                 WHERE LOWER(k.ssh_host) = LOWER(h.ssh_host) AND k.ssh_port = h.ssh_port
             )
           ORDER BY h.ssh_host, h.ssh_port"#
    )
    .fetch_all(pool)
    .await?;
    Ok(agents
        .into_iter()
        .map(|row| UnpinnedPowerHost {
            owner: PowerHostOwner::Agent(row.hostname),
            ssh_host: row.ssh_host,
            ssh_port: row.ssh_port,
            starts_agent: row.start_agent_enabled,
            shuts_down: row.shutdown_after_backup,
        })
        .chain(repo_hosts.into_iter().map(|row| UnpinnedPowerHost {
            owner: PowerHostOwner::Repository(row.repo_id),
            ssh_host: row.ssh_host,
            ssh_port: row.ssh_port,
            starts_agent: false,
            shuts_down: true,
        }))
        .collect())
}
