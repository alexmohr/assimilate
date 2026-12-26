// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the job queue reports: how many jobs wait and for what, and how long
//! the waits are.

use shared::{job_queue::JobWaitReason, time::Timestamp};

use super::{
    collect::queue_wait_labels,
    exposition::{Family, Sample},
};
use crate::{db::metrics::QueueWaitMetricsRow, job_queue::JobQueue};

const LABEL_REASON: &str = "reason";

const fn reason_label(reason: JobWaitReason) -> &'static str {
    match reason {
        JobWaitReason::OverallLimit => "overall_limit",
        JobWaitReason::RepositoryHostLimit => "repository_host_limit",
        JobWaitReason::AgentLimit => "agent_limit",
        JobWaitReason::Repository => "repository",
    }
}

/// The queue's metric families at `now`.
pub(super) fn families(
    queue: &JobQueue,
    last_waits: &[QueueWaitMetricsRow],
    now: Timestamp,
) -> Vec<Family> {
    let (by_reason, oldest) = queue.waits();

    let mut waiting = Family::gauge(
        "assimilate_job_queue_waiting",
        "Jobs in the job queue that wait, by what they wait for. A job that waits for several \
         things counts for each.",
    );
    for reason in [
        JobWaitReason::OverallLimit,
        JobWaitReason::RepositoryHostLimit,
        JobWaitReason::AgentLimit,
        JobWaitReason::Repository,
    ] {
        let count = by_reason.get(&reason).copied().unwrap_or(0);
        let count = i64::try_from(count).unwrap_or(i64::MAX);
        waiting.push(Sample::new(count).label(LABEL_REASON, reason_label(reason)));
    }

    let mut longest = Family::gauge(
        "assimilate_job_queue_oldest_wait_seconds",
        "How long the job that has waited longest has been in the job queue, 0 when none waits.",
    );
    let since = oldest.unwrap_or(now).unix_secs();
    longest.push(Sample::new(now.unix_secs().saturating_sub(since).max(0)));

    let mut last = Family::gauge(
        "assimilate_last_run_queue_seconds",
        "How long the last run of a schedule target waited in the job queue before it started.",
    );
    for row in last_waits {
        last.push(queue_wait_labels(Sample::new(row.seconds), row));
    }

    vec![waiting, longest, last]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::exposition::render;

    #[test]
    fn an_empty_queue_reports_zeroes() {
        let text = render(&families(&JobQueue::default(), &[], Timestamp::now()));

        assert!(text.contains("assimilate_job_queue_waiting{reason=\"overall_limit\"} 0\n"));
        assert!(text.contains("assimilate_job_queue_oldest_wait_seconds 0\n"));
        assert!(!text.contains("assimilate_last_run_queue_seconds"));
    }

    #[test]
    fn a_targets_last_wait_carries_its_labels() {
        let row = QueueWaitMetricsRow {
            schedule_id: 4,
            schedule_name: "nightly".to_owned(),
            hostname: "web-01".to_owned(),
            domain: Some("example.org".to_owned()),
            repo_name: "offsite".to_owned(),
            repo_host: "storage.local".to_owned(),
            seconds: 95,
        };

        let text = render(&families(&JobQueue::default(), &[row], Timestamp::now()));

        assert!(
            text.contains(
                "assimilate_last_run_queue_seconds{schedule_id=\"4\",schedule=\"nightly\",host=\"\
                 web-01.example.org\",repository=\"offsite\",repository_host=\"storage.local\"} \
                 95\n"
            ),
            "{text}"
        );
    }
}
