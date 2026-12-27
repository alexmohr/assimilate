// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the scheduled summary reports read, and when each channel's was last
//! sent. Overdue schedules, quotas and hosts come from the dashboard's own
//! queries; here is only what no other page asks for.

use shared::{
    summary_report::SummaryReportSettings,
    time::Timestamp,
    types::{ReportStatus, ScheduleType},
};
use sqlx::PgPool;

use super::IMPORTED_TOKEN_HASH;
use crate::error::ApiError;

/// A channel as far as its summary report goes: where it is sent, what it may
/// tell and when it is due.
#[derive(sqlx::FromRow)]
pub struct ReportChannelRow {
    /// Channel ID.
    pub id: i64,
    /// Transport.
    pub channel_type: String,
    /// The transport's configuration.
    pub config: serde_json::Value,
    /// An email channel's encrypted SMTP password.
    pub smtp_password_encrypted: Option<Vec<u8>>,
    /// A messaging service channel's encrypted secret.
    pub secret_encrypted: Option<Vec<u8>>,
    /// Which repositories, agents and schedules the channel is limited to.
    pub scope: serde_json::Value,
    /// Where the channel's notifications link to.
    pub link_target: String,
    /// The address of a custom link.
    pub link_url: Option<String>,
    /// How often the report is sent.
    pub report_frequency: String,
    /// The day of a weekly report.
    pub report_weekday: String,
    /// The time of day.
    pub report_time: String,
    /// The last scheduled time a report was sent for.
    pub report_covered_until: Timestamp,
}

shared::redacted_debug!(struct ReportChannelRow {
    id,
    channel_type,
    config: _,
    smtp_password_encrypted: _,
    secret_encrypted: _,
    scope,
    link_target,
    link_url,
    report_frequency,
    report_weekday,
    report_time,
    report_covered_until,
});

/// Channel `id`, or, without one, every channel that is on and sends reports.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn report_channels(
    pool: &PgPool,
    id: Option<i64>,
) -> Result<Vec<ReportChannelRow>, ApiError> {
    sqlx::query_as!(
        ReportChannelRow,
        "SELECT id, channel_type, config, smtp_password_encrypted, secret_encrypted, scope, \
         link_target, link_url, report_frequency, report_weekday, report_time, \
         report_covered_until FROM notification_channels WHERE CASE WHEN $1::bigint IS NULL THEN \
         enabled AND report_frequency <> 'off' ELSE id = $1 END ORDER BY id",
        id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets when channel `id` sends its report. A changed schedule counts from
/// now, so the report is next sent at its first time from now on; saving the
/// same settings again changes nothing. Returns whether the channel exists.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn set_report_settings(
    executor: impl sqlx::PgExecutor<'_>,
    id: i64,
    settings: SummaryReportSettings,
) -> Result<bool, ApiError> {
    let updated = sqlx::query!(
        "UPDATE notification_channels SET report_covered_until = CASE WHEN (report_frequency, \
         report_weekday, report_time) = ($2::text, $3::text, $4::text) THEN report_covered_until \
         ELSE NOW() END, report_frequency = $2, report_weekday = $3, report_time = $4, updated_at \
         = NOW() WHERE id = $1",
        id,
        settings.frequency.to_string(),
        settings.weekday.to_string(),
        settings.time.to_string(),
    )
    .execute(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(updated.rows_affected() > 0)
}

/// Records that a summary report is about to be sent through a channel, and
/// returns the id of its entry in the delivery history. An earlier one still
/// pending was cut off by the server stopping, and is marked failed.
///
/// Written before the report is sent, so a database that takes no writes
/// keeps it from being sent rather than from being remembered, which would
/// send it again every minute.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn begin_report_delivery(
    pool: &PgPool,
    channel_id: i64,
    event_type: &str,
    payload: &serde_json::Value,
) -> Result<i64, ApiError> {
    sqlx::query!(
        "UPDATE notification_deliveries SET status = 'failed', error_message = 'the server \
         stopped while this was being sent' WHERE channel_id = $1 AND event_type = $2 AND status \
         = 'pending'",
        channel_id,
        event_type,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query_scalar!(
        "INSERT INTO notification_deliveries (channel_id, event_type, payload, status, \
         attempted_at) VALUES ($1, $2, $3, 'pending', NOW()) RETURNING id",
        channel_id,
        event_type,
        payload,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// A report that was sent, or could not be.
#[derive(Debug, Clone, Copy)]
pub struct FinishedReport<'a> {
    /// The channel.
    pub channel_id: i64,
    /// Its entry from [`begin_report_delivery`].
    pub delivery_id: i64,
    /// Why it could not be sent; `None` when it was.
    pub error: Option<&'a str>,
    /// The channel's `report_covered_until` when the report came due.
    pub covered_from: Timestamp,
    /// The scheduled time the report was sent for.
    pub covered_until: Timestamp,
}

/// Records how sending a report went and that its scheduled time is done
/// with. A schedule changed in the meantime keeps counting from that change.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn finish_report_delivery(
    pool: &PgPool,
    report: FinishedReport<'_>,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    sqlx::query!(
        "UPDATE notification_deliveries SET status = CASE WHEN $2::text IS NULL THEN 'sent' ELSE \
         'failed' END, error_message = $2 WHERE id = $1",
        report.delivery_id,
        report.error,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "UPDATE notification_channels SET report_covered_until = $3 WHERE id = $1 AND \
         report_covered_until = $2",
        report.channel_id,
        report.covered_from,
        report.covered_until,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    tx.commit().await.map_err(ApiError::Database)
}

/// One finished backup run.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FinishedRunRow {
    /// Schedule it ran for; `None` for a run started by hand.
    pub schedule_id: Option<i64>,
    /// Schedule name; empty for one without a name.
    pub schedule_name: Option<String>,
    /// Agent it ran on.
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// Repository it wrote to.
    pub repo_id: i64,
    /// That repository's name.
    pub repo_name: String,
    /// How it ended.
    pub status: ReportStatus,
    /// The run's id.
    pub run_id: Option<String>,
}

/// The backup runs that finished after `from` and no later than `to`, latest
/// first. Hidden and imported agents are left out, as in the Activity Log.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn finished_runs(
    pool: &PgPool,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<FinishedRunRow>, ApiError> {
    sqlx::query_as!(
        FinishedRunRow,
        "SELECT br.schedule_id, s.name AS \"schedule_name?\", a.id AS agent_id, a.hostname, r.id \
         AS repo_id, r.name AS repo_name, br.status AS \"status: ReportStatus\", br.run_id FROM \
         backup_reports br JOIN agents a ON a.id = br.agent_id JOIN repos r ON r.id = br.repo_id \
         LEFT JOIN schedules s ON s.id = br.schedule_id WHERE br.finished_at > $1 AND \
         br.finished_at <= $2 AND br.status IN ('success', 'warning', 'failed') AND NOT \
         a.is_hidden AND a.agent_token_hash <> $3 ORDER BY br.finished_at DESC, br.id DESC",
        from,
        to,
        IMPORTED_TOKEN_HASH,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// A repository's measured size at the start and the end of a period.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RepoGrowthRow {
    /// Repository ID.
    pub repo_id: i64,
    /// Repository name.
    pub repo_name: String,
    /// The size at the start; `None` for one first measured in the period.
    pub size_before: Option<i64>,
    /// The size at the end.
    pub size_after: i64,
}

/// How much space each repository took at `from` and at `to`, by the same
/// measure as the storage trend charts: what the latest archive until then
/// found the whole repository to take. Those charts count whole UTC days, so
/// they cannot answer for the time between two reports. A repository never
/// measured until `to` is left out.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn repo_growth(
    pool: &PgPool,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<RepoGrowthRow>, ApiError> {
    sqlx::query_as!(
        RepoGrowthRow,
        "SELECT r.id AS repo_id, r.name AS repo_name, before.size AS \"size_before?\", after.size \
         AS \"size_after!\" FROM repos r JOIN LATERAL (SELECT br.repo_unique_csize AS size FROM \
         backup_reports br WHERE br.repo_id = r.id AND br.status = 'success' AND \
         br.repo_unique_csize > 0 AND br.finished_at <= $2 ORDER BY br.finished_at DESC LIMIT 1) \
         after ON true LEFT JOIN LATERAL (SELECT br.repo_unique_csize AS size FROM backup_reports \
         br WHERE br.repo_id = r.id AND br.status = 'success' AND br.repo_unique_csize > 0 AND \
         br.finished_at <= $1 ORDER BY br.finished_at DESC LIMIT 1) before ON true WHERE \
         r.enabled ORDER BY r.name",
        from,
        to,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// A finished check or verification by an agent, as it is recorded.
#[derive(Debug, Clone, Copy)]
pub struct CheckResult {
    /// Agent that ran it.
    pub agent_id: i64,
    /// Repository it looked at.
    pub repo_id: i64,
    /// [`ScheduleType::Check`] or [`ScheduleType::Verify`].
    pub kind: ScheduleType,
    /// Whether it found nothing wrong.
    pub success: bool,
}

/// Records a finished check or verification, on the agent's schedule for that
/// kind of run on that repository, if it still has one.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn insert_check_result(pool: &PgPool, result: CheckResult) -> Result<(), ApiError> {
    let schedule =
        super::get_schedule_for_agent_repo(pool, result.agent_id, result.repo_id, result.kind)
            .await?;
    sqlx::query!(
        "INSERT INTO check_results (repo_id, agent_id, schedule_id, kind, success) VALUES ($1, \
         $2, $3, $4, $5)",
        result.repo_id,
        result.agent_id,
        schedule.map(|schedule| schedule.id),
        result.kind.to_string(),
        result.success,
    )
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(ApiError::Database)
}

/// Deletes check and verification results from before `before`, except the
/// latest of each kind on each repository, which the protection score reads.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_check_results_before(
    pool: &PgPool,
    before: Timestamp,
) -> Result<u64, ApiError> {
    let deleted = sqlx::query!(
        "DELETE FROM check_results c WHERE c.finished_at < $1 AND EXISTS (SELECT 1 FROM \
         check_results newer WHERE newer.repo_id = c.repo_id AND newer.kind = c.kind AND \
         (newer.finished_at, newer.id) > (c.finished_at, c.id))",
        before
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(deleted.rows_affected())
}

/// One finished check or verification by an agent.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CheckResultRow {
    /// The schedule it ran for, if it still exists.
    pub schedule_id: Option<i64>,
    /// Agent that ran it.
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// Repository it looked at.
    pub repo_id: i64,
    /// That repository's name.
    pub repo_name: String,
    /// Whether it was a verification rather than a check.
    pub is_verify: bool,
    /// Whether it found nothing wrong.
    pub success: bool,
}

/// The checks and verifications agents finished after `from` and no later
/// than `to`, latest first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn check_results(
    pool: &PgPool,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<CheckResultRow>, ApiError> {
    sqlx::query_as!(
        CheckResultRow,
        "SELECT c.schedule_id, a.id AS agent_id, a.hostname, c.repo_id, r.name AS repo_name, \
         c.kind = 'verify' AS \"is_verify!\", c.success FROM check_results c JOIN agents a ON \
         a.id = c.agent_id JOIN repos r ON r.id = c.repo_id WHERE c.finished_at > $1 AND \
         c.finished_at <= $2 AND NOT a.is_hidden ORDER BY c.finished_at DESC, c.id DESC",
        from,
        to,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// One finished maintenance run of an append-only repository.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MaintenanceResultRow {
    /// Repository ID.
    pub repo_id: i64,
    /// Repository name.
    pub repo_name: String,
    /// Whether it ran to its end and found nothing wrong.
    pub success: bool,
}

/// The maintenance runs of append-only repositories, which the server checks
/// itself, that finished after `from` and no later than `to`, latest first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn maintenance_results(
    pool: &PgPool,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<MaintenanceResultRow>, ApiError> {
    sqlx::query_as!(
        MaintenanceResultRow,
        "SELECT m.repo_id, r.name AS repo_name, m.outcome = 'ok' AS \"success!\" FROM \
         repo_maintenance_runs m JOIN repos r ON r.id = m.repo_id WHERE m.finished_at > $1 AND \
         m.finished_at <= $2 ORDER BY m.finished_at DESC, m.id DESC",
        from,
        to,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// A schedule, one agent it runs on and one repository it writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct ScheduleLinkRow {
    /// Schedule ID.
    pub schedule_id: i64,
    /// Agent ID.
    pub agent_id: i64,
    /// Repository ID, the schedule's primary one or a further copy.
    pub repo_id: i64,
    /// Whether it takes backups rather than checking or verifying them.
    pub is_backup: bool,
}

/// Every schedule with each of its agents and repositories.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn schedule_links(pool: &PgPool) -> Result<Vec<ScheduleLinkRow>, ApiError> {
    sqlx::query_as!(
        ScheduleLinkRow,
        "SELECT st.schedule_id, st.agent_id, sr.repo_id, s.schedule_type = 'backup' AS \
         \"is_backup!\" FROM schedule_targets st JOIN schedule_repos sr ON sr.schedule_id = \
         st.schedule_id JOIN schedules s ON s.id = st.schedule_id",
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

#[cfg(test)]
mod tests {
    use shared::time::days;

    use super::*;
    use crate::test_support::{build_test_state, insert_test_repo};

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn old_check_results_are_deleted(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"check-result-test-key");
        let repo_id = insert_test_repo(&state, "offsite").await;
        let agent = crate::db::insert_agent(&pool, "web-01", None, "hash", None, None)
            .await
            .unwrap();
        for success in [true, false] {
            let result = CheckResult {
                agent_id: agent.id,
                repo_id,
                kind: ScheduleType::Check,
                success,
            };
            insert_check_result(&pool, result).await.unwrap();
        }
        let now = Timestamp::now();
        sqlx::query!(
            "UPDATE check_results SET finished_at = $1 WHERE success",
            now.saturating_sub(days(100)),
        )
        .execute(&pool)
        .await
        .unwrap();

        let deleted = delete_check_results_before(&pool, now.saturating_sub(days(90))).await;
        assert_eq!(deleted.unwrap(), 1);
        let left = check_results(&pool, Timestamp::UNIX_EPOCH, Timestamp::MAX)
            .await
            .unwrap();
        assert_eq!(
            left.iter().map(|row| row.success).collect::<Vec<_>>(),
            [false]
        );
    }

    /// The latest result of each kind stays however old it is, and one of no
    /// agent, or of an agent that is gone, still tells how the repository is.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_latest_check_results_stay(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"check-result-test-key");
        let repo_id = insert_test_repo(&state, "offsite").await;
        let agent = crate::db::insert_agent(&pool, "web-01", None, "hash", None, None)
            .await
            .unwrap();
        crate::db::repo_checks::remember_server_check(&pool, repo_id, true).await;
        for (kind, success) in [(ScheduleType::Check, true), (ScheduleType::Verify, false)] {
            let result = CheckResult {
                agent_id: agent.id,
                repo_id,
                kind,
                success,
            };
            insert_check_result(&pool, result).await.unwrap();
        }
        sqlx::query!("DELETE FROM agents WHERE id = $1", agent.id)
            .execute(&pool)
            .await
            .unwrap();
        let long_ago = Timestamp::now().saturating_sub(days(100));
        sqlx::query!("UPDATE check_results SET finished_at = $1", long_ago)
            .execute(&pool)
            .await
            .unwrap();

        let deleted = delete_check_results_before(&pool, Timestamp::now()).await;
        assert_eq!(deleted.unwrap(), 1);
        let checks = crate::db::repo_checks::list(&pool).await.unwrap();
        let checks = checks.first().unwrap();
        assert!(checks.failed, "the verification did not pass");
        assert!(checks.last_passed_at.is_some(), "the check did");
        let reported = check_results(&pool, Timestamp::UNIX_EPOCH, Timestamp::MAX).await;
        assert!(reported.unwrap().is_empty(), "no agent to name");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn maintenance_runs_count_once_they_are_finished(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"check-result-test-key");
        let repo_id = insert_test_repo(&state, "vault").await;
        for outcome in ["ok", "stopped"] {
            sqlx::query!(
                "INSERT INTO repo_maintenance_runs (repo_id, outcome, finished_at) VALUES ($1, \
                 $2, NOW())",
                repo_id,
                outcome,
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let runs = maintenance_results(&pool, Timestamp::UNIX_EPOCH, Timestamp::MAX)
            .await
            .unwrap();
        assert_eq!(
            runs.iter().map(|run| run.success).collect::<Vec<_>>(),
            [false, true]
        );
        let none = maintenance_results(&pool, Timestamp::now(), Timestamp::MAX).await;
        assert_eq!(none.unwrap().len(), 0);
    }
}
