// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Reporting refused logins to the admin, as `security_violation` events in
//! the activity log.
//!
//! An agent, or whoever holds its token, can ask for logins as fast as the
//! relay answers, so each agent gets one event at a time: the first refusal,
//! then none for [`QUIET_PERIOD`], then the next one with a count of what was
//! left out. Every refusal is in the server log regardless.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use shared::types::SystemEventType;
use sqlx::PgPool;
use tokio::sync::Mutex;

use super::scope::Refusal;

/// How long after an event further refusals of the same agent are only
/// counted.
const QUIET_PERIOD: Duration = Duration::from_hours(1);

/// The last event of one agent.
#[derive(Debug)]
struct Reported {
    at: Instant,
    left_out: u64,
}

/// When each agent's refused logins were last reported.
#[derive(Debug, Clone, Default)]
pub struct RefusalReports {
    last: Arc<Mutex<HashMap<i64, Reported>>>,
}

impl RefusalReports {
    /// How many refusals were left out since the last event, if this one is
    /// due an event; `None` when it is left out too.
    async fn admit(&self, agent_id: i64, now: Instant) -> Option<u64> {
        let mut last = self.last.lock().await;
        if let Some(reported) = last.get_mut(&agent_id)
            && now.saturating_duration_since(reported.at) < QUIET_PERIOD
        {
            reported.left_out = reported.left_out.saturating_add(1);
            return None;
        }
        let previous = last.insert(
            agent_id,
            Reported {
                at: now,
                left_out: 0,
            },
        );
        Some(previous.map_or(0, |reported| reported.left_out))
    }

    /// Reports that `agent_id` on `hostname` was refused a login for
    /// `refusal`, unless that agent was reported within [`QUIET_PERIOD`].
    pub(super) async fn report(
        &self,
        pool: &PgPool,
        agent_id: i64,
        hostname: &str,
        refusal: &Refusal,
    ) {
        let Some(left_out) = self.admit(agent_id, Instant::now()).await else {
            return;
        };
        let more = if left_out == 0 {
            String::new()
        } else {
            format!(" ({left_out} more refused since the last report)")
        };
        let message = format!(
            "Refused to sign an SSH login for agent '{hostname}' (id={agent_id}): {refusal}{more}"
        );
        if let Err(e) = crate::db::insert_system_event(
            pool,
            SystemEventType::SecurityViolation,
            Some(hostname),
            &message,
        )
        .await
        {
            tracing::error!(error = %e, "failed to insert security_violation system event");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repo_jobs::NoJob, test_support::formatted_logs_while};

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_later_event_says_how_many_refusals_were_left_out(pool: PgPool) {
        let reports = RefusalReports::default();
        let refusal = Refusal::NoJob(NoJob::Idle);
        let an_hour_ago = Instant::now().checked_sub(QUIET_PERIOD).unwrap();
        assert_eq!(reports.admit(1, an_hour_ago).await, Some(0));
        assert_eq!(reports.admit(1, an_hour_ago).await, None);

        reports.report(&pool, 1, "refused-host", &refusal).await;
        reports.report(&pool, 1, "refused-host", &refusal).await;

        let messages = sqlx::query_scalar!(
            "SELECT message FROM system_events WHERE event_type = 'security_violation' ORDER BY id"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            messages,
            [
                "Refused to sign an SSH login for agent 'refused-host' (id=1): the agent has no \
                 job that needs a repository (1 more refused since the last report)"
            ]
        );

        pool.close().await;
        let ((), logs) =
            formatted_logs_while(reports.report(&pool, 2, "other-host", &refusal)).await;
        assert!(
            logs.contains("failed to insert security_violation system event"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn an_agent_is_reported_once_per_quiet_period_with_what_was_left_out() {
        let reports = RefusalReports::default();
        let start = Instant::now();
        let later = start + QUIET_PERIOD;

        assert_eq!(reports.admit(1, start).await, Some(0));
        assert_eq!(reports.admit(1, start).await, None);
        assert_eq!(reports.admit(1, start).await, None);
        assert_eq!(reports.admit(2, start).await, Some(0), "another agent");
        assert_eq!(reports.admit(1, later).await, Some(2));
        assert_eq!(reports.admit(1, later).await, None);
        assert_eq!(reports.admit(1, later + QUIET_PERIOD).await, Some(1));
    }
}
