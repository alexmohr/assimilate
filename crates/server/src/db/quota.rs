// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde::{Deserialize, Serialize};
use shared::{time::Timestamp, types::QuotaAction};
use sqlx::PgPool;

/// Per-repository storage quota configuration.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct RepoQuota {
    /// Repository primary key.
    pub repo_id: i64,
    /// Warn threshold in bytes.
    pub warn_bytes: Option<i64>,
    /// Critical threshold in bytes.
    pub critical_bytes: Option<i64>,
    /// Action to take when the warn threshold is breached.
    pub warn_action: QuotaAction,
    /// Action to take when the critical threshold is breached.
    pub critical_action: QuotaAction,
    /// Whether this quota is enforced.
    pub enabled: bool,
    /// When this quota was last updated.
    pub updated_at: Timestamp,
}

/// Health classification of a storage quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
    /// Usage is below all thresholds.
    Ok,
    /// Usage exceeds the warn threshold.
    Warning,
    /// Usage exceeds the critical threshold.
    Critical,
}

/// Shared warn/critical threshold comparison used by both repo and server quotas.
#[must_use]
pub fn evaluate_thresholds(
    enabled: bool,
    warn_bytes: Option<i64>,
    critical_bytes: Option<i64>,
    usage_bytes: i64,
) -> QuotaStatus {
    if !enabled {
        return QuotaStatus::Ok;
    }

    if critical_bytes.is_some_and(|limit| usage_bytes >= limit) {
        return QuotaStatus::Critical;
    }

    if warn_bytes.is_some_and(|limit| usage_bytes >= limit) {
        return QuotaStatus::Warning;
    }

    QuotaStatus::Ok
}

/// Evaluate whether a repo's deduplicated size breaches its configured thresholds.
#[must_use]
pub fn evaluate_quota(quota: &RepoQuota, deduplicated_size: i64) -> QuotaStatus {
    evaluate_thresholds(
        quota.enabled,
        quota.warn_bytes,
        quota.critical_bytes,
        deduplicated_size,
    )
}

/// Shared warn/critical action lookup used by both repo and server quotas.
#[must_use]
pub fn action_for_status(
    status: QuotaStatus,
    warn_action: QuotaAction,
    critical_action: QuotaAction,
) -> Option<QuotaAction> {
    match status {
        QuotaStatus::Ok => None,
        QuotaStatus::Warning => Some(warn_action),
        QuotaStatus::Critical => Some(critical_action),
    }
}

impl RepoQuota {
    /// Current quota status for the given repository size.
    #[must_use]
    pub fn status(&self, deduplicated_size: i64) -> QuotaStatus {
        evaluate_quota(self, deduplicated_size)
    }

    /// Action configured for the given breach status, or `None` when the quota is not breached.
    #[must_use]
    pub fn action_for(&self, status: QuotaStatus) -> Option<QuotaAction> {
        action_for_status(status, self.warn_action, self.critical_action)
    }
}

/// # Errors
///
/// Returns an error if the database query fails.
pub async fn upsert_quota(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
    warn_bytes: Option<i64>,
    critical_bytes: Option<i64>,
    warn_action: QuotaAction,
    critical_action: QuotaAction,
    enabled: bool,
) -> Result<RepoQuota, sqlx::Error> {
    sqlx::query_as!(
        RepoQuota,
        r#"
        INSERT INTO repo_quotas
            (repo_id, warn_bytes, critical_bytes, warn_action, critical_action, enabled, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, NOW())
        ON CONFLICT (repo_id) DO UPDATE
        SET warn_bytes = EXCLUDED.warn_bytes,
            critical_bytes = EXCLUDED.critical_bytes,
            warn_action = EXCLUDED.warn_action,
            critical_action = EXCLUDED.critical_action,
            enabled = EXCLUDED.enabled,
            updated_at = NOW()
        RETURNING
            repo_id, warn_bytes, critical_bytes,
            warn_action AS "warn_action: QuotaAction",
            critical_action AS "critical_action: QuotaAction",
            enabled, updated_at
        "#,
        repo_id,
        warn_bytes,
        critical_bytes,
        warn_action.to_string(),
        critical_action.to_string(),
        enabled,
    )
    .fetch_one(pool)
    .await
}

/// # Errors
///
/// Returns an error if the database query fails.
pub async fn get_quota(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
) -> Result<Option<RepoQuota>, sqlx::Error> {
    let quota = sqlx::query_as!(
        RepoQuota,
        "SELECT repo_id, warn_bytes, critical_bytes, warn_action AS \"warn_action: QuotaAction\", \
         critical_action AS \"critical_action: QuotaAction\", enabled, updated_at FROM \
         repo_quotas WHERE repo_id = $1",
        repo_id,
    )
    .fetch_optional(pool)
    .await?;

    Ok(quota)
}

/// The repository's deduplicated size as the server itself last measured it
/// with `borg info` (`repo_stats`), or 0 when it has not measured it yet.
///
/// # Errors
///
/// Returns an error if the database query fails.
pub async fn measured_deduplicated_size(pool: &PgPool, repo_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT COALESCE((SELECT deduplicated_size FROM repo_stats WHERE repo_id = $1), 0) AS \
         \"size!\"",
        repo_id,
    )
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quota() -> RepoQuota {
        RepoQuota {
            repo_id: 1,
            warn_bytes: Some(100),
            critical_bytes: Some(200),
            warn_action: QuotaAction::BlockBackups,
            critical_action: QuotaAction::DisableSchedule,
            enabled: true,
            updated_at: Timestamp::now(),
        }
    }

    #[test]
    fn action_for_ok_is_none() {
        assert_eq!(sample_quota().action_for(QuotaStatus::Ok), None);
    }

    #[test]
    fn action_for_warning_and_critical_parse_configured_action() {
        let quota = sample_quota();
        assert_eq!(
            quota.action_for(QuotaStatus::Warning),
            Some(QuotaAction::BlockBackups)
        );
        assert_eq!(
            quota.action_for(QuotaStatus::Critical),
            Some(QuotaAction::DisableSchedule)
        );
    }
}
