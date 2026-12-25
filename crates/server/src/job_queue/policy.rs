// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which waiting job starts next, and what keeps the others waiting.
//!
//! Decisions only: nothing here waits, locks or reads the clock.

use std::collections::HashMap;

use shared::{job_queue::JobWaitReason, time::Timestamp};

/// How many jobs may run at the same time; `None` is no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobLimits {
    /// On the whole server.
    pub overall: Option<usize>,
    /// Per host that holds repositories.
    pub per_repo_host: Option<usize>,
    /// Per agent.
    pub per_agent: Option<usize>,
}

impl JobLimits {
    /// Whether no limit is set, so every job starts at once.
    #[must_use]
    pub const fn is_unlimited(self) -> bool {
        self.overall.is_none() && self.per_repo_host.is_none() && self.per_agent.is_none()
    }
}

/// What a job uses while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSite {
    /// The repository it opens.
    pub repo_id: i64,
    /// The host that repository is on, if it is known.
    pub repo_host_id: Option<i64>,
    /// The agent it runs on; `None` for a job the server runs itself.
    pub agent_id: Option<i64>,
}

/// The jobs that share their turns, so that one with many jobs does not keep
/// everything else waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobGroup {
    /// All jobs of one schedule.
    Schedule(i64),
    /// The jobs of one repository that no schedule started.
    Repository(i64),
}

/// A job that waits for its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitingJob {
    /// What it uses.
    pub site: JobSite,
    /// Which jobs it shares its turns with.
    pub group: JobGroup,
    /// When it was meant to run.
    pub due_at: Timestamp,
    /// Its place in the order jobs joined the queue.
    pub sequence: u64,
}

/// When each group last had a turn.
pub type LastTurns = HashMap<JobGroup, Timestamp>;

/// What keeps `job` from starting next to the jobs that already have a turn;
/// empty when nothing does.
///
/// Without a limit nothing waits here, the repository in use included: such a
/// job waits on the repository's lock, as it always has. With one, a job that
/// could only wait for its repository must not take up a turn meanwhile.
#[must_use]
pub fn blocked_by(limits: JobLimits, admitted: &[JobSite], job: JobSite) -> Vec<JobWaitReason> {
    if limits.is_unlimited() {
        return Vec::new();
    }
    let used = |uses: &dyn Fn(&JobSite) -> bool| admitted.iter().filter(|site| uses(site)).count();
    let same_host =
        |site: &JobSite| site.repo_host_id.is_some() && site.repo_host_id == job.repo_host_id;
    let same_agent = |site: &JobSite| site.agent_id.is_some() && site.agent_id == job.agent_id;
    let reached = |limit: Option<usize>, used: usize| limit.is_some_and(|limit| used >= limit);
    [
        (
            JobWaitReason::OverallLimit,
            reached(limits.overall, admitted.len()),
        ),
        (
            JobWaitReason::RepositoryHostLimit,
            reached(limits.per_repo_host, used(&same_host)),
        ),
        (
            JobWaitReason::AgentLimit,
            reached(limits.per_agent, used(&same_agent)),
        ),
        (
            JobWaitReason::Repository,
            admitted.iter().any(|site| site.repo_id == job.repo_id),
        ),
    ]
    .into_iter()
    .filter_map(|(reason, blocks)| blocks.then_some(reason))
    .collect()
}

/// What the queue is ordered by: when the job was due, or when its schedule
/// last had a turn if that was later. A schedule with many targets due long
/// ago therefore steps behind the ones that have been waiting since before
/// its last turn. Jobs that tie go in the order they joined.
#[must_use]
pub fn turn(job: &WaitingJob, last_turns: &LastTurns) -> (Timestamp, u64) {
    let due = last_turns
        .get(&job.group)
        .map_or(job.due_at, |last| job.due_at.max(*last));
    (due, job.sequence)
}

/// The sequence number of the job to start next, if one of `waiting` can. A
/// job that is held back does not hold up those behind it that are not.
#[must_use]
pub fn next_to_start(
    limits: JobLimits,
    admitted: &[JobSite],
    waiting: &[WaitingJob],
    last_turns: &LastTurns,
) -> Option<u64> {
    waiting
        .iter()
        .filter(|job| blocked_by(limits, admitted, job.site).is_empty())
        .min_by_key(|job| turn(job, last_turns))
        .map(|job| job.sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNLIMITED: JobLimits = JobLimits {
        overall: None,
        per_repo_host: None,
        per_agent: None,
    };

    fn at(minute: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_760_000_000i64.saturating_add(minute.saturating_mul(60)))
            .unwrap()
    }

    fn site(repo_id: i64, repo_host_id: i64, agent_id: i64) -> JobSite {
        JobSite {
            repo_id,
            repo_host_id: Some(repo_host_id),
            agent_id: Some(agent_id),
        }
    }

    fn job(sequence: u64, schedule: i64, due: i64, site: JobSite) -> WaitingJob {
        WaitingJob {
            site,
            group: JobGroup::Schedule(schedule),
            due_at: at(due),
            sequence,
        }
    }

    /// The order in which `waiting` starts when only one job may run and each
    /// takes a minute, beginning at minute `from`.
    fn order_one_at_a_time(mut waiting: Vec<WaitingJob>, from: i64) -> Vec<u64> {
        let limits = JobLimits {
            overall: Some(1),
            ..UNLIMITED
        };
        let mut last_turns = LastTurns::new();
        let mut order = Vec::new();
        while let Some(next) = next_to_start(limits, &[], &waiting, &last_turns) {
            let minute = from.saturating_add(i64::try_from(order.len()).unwrap());
            last_turns.extend(
                waiting
                    .iter()
                    .filter(|job| job.sequence == next)
                    .map(|job| (job.group, at(minute))),
            );
            waiting.retain(|job| job.sequence != next);
            order.push(next);
        }
        order
    }

    #[test]
    fn without_limits_nothing_waits_even_for_a_repository_in_use() {
        assert!(UNLIMITED.is_unlimited());
        assert_eq!(
            blocked_by(UNLIMITED, &[site(1, 1, 1); 50], site(1, 1, 1)).len(),
            0
        );
    }

    #[test]
    fn each_limit_counts_only_the_jobs_it_is_about() {
        let admitted = [site(1, 10, 100), site(2, 10, 200)];
        let overall = JobLimits {
            overall: Some(2),
            ..UNLIMITED
        };
        let per_host = JobLimits {
            per_repo_host: Some(2),
            ..UNLIMITED
        };
        let per_agent = JobLimits {
            per_agent: Some(1),
            ..UNLIMITED
        };

        assert_eq!(
            blocked_by(overall, &admitted, site(3, 30, 300)),
            [JobWaitReason::OverallLimit]
        );
        assert_eq!(
            blocked_by(per_host, &admitted, site(3, 10, 300)),
            [JobWaitReason::RepositoryHostLimit]
        );
        assert_eq!(blocked_by(per_host, &admitted, site(3, 30, 300)).len(), 0);
        assert_eq!(
            blocked_by(per_agent, &admitted, site(3, 30, 200)),
            [JobWaitReason::AgentLimit]
        );
        assert_eq!(blocked_by(per_agent, &admitted, site(3, 30, 300)).len(), 0);
    }

    #[test]
    fn a_job_is_told_everything_it_waits_for() {
        let limits = JobLimits {
            overall: Some(1),
            per_repo_host: Some(1),
            per_agent: Some(1),
        };

        assert_eq!(
            blocked_by(limits, &[site(1, 10, 100)], site(1, 10, 100)),
            [
                JobWaitReason::OverallLimit,
                JobWaitReason::RepositoryHostLimit,
                JobWaitReason::AgentLimit,
                JobWaitReason::Repository,
            ]
        );
    }

    #[test]
    fn jobs_without_an_agent_or_a_known_host_share_neither() {
        let limits = JobLimits {
            overall: None,
            per_repo_host: Some(1),
            per_agent: Some(1),
        };
        let server_job = |repo_id| JobSite {
            repo_id,
            repo_host_id: None,
            agent_id: None,
        };

        assert_eq!(blocked_by(limits, &[server_job(1)], server_job(2)).len(), 0);
    }

    #[test]
    fn a_limit_makes_a_job_wait_for_its_repository_without_taking_a_turn() {
        let limits = JobLimits {
            overall: Some(5),
            ..UNLIMITED
        };

        assert_eq!(
            blocked_by(limits, &[site(1, 10, 100)], site(1, 10, 200)),
            [JobWaitReason::Repository]
        );
    }

    #[test]
    fn the_job_due_first_starts_first_whenever_it_joined() {
        let waiting = vec![
            job(1, 1, 30, site(1, 1, 1)),
            job(2, 2, 10, site(2, 2, 2)),
            job(3, 3, 10, site(3, 3, 3)),
        ];

        assert_eq!(order_one_at_a_time(waiting, 40), [2, 3, 1]);
    }

    #[test]
    fn a_job_that_is_held_back_does_not_hold_up_the_next_one() {
        let limits = JobLimits {
            per_agent: Some(1),
            ..UNLIMITED
        };
        let waiting = [job(1, 1, 0, site(2, 1, 1)), job(2, 2, 5, site(3, 1, 2))];

        let next = next_to_start(limits, &[site(1, 1, 1)], &waiting, &LastTurns::new());

        assert_eq!(next, Some(2));
    }

    #[test]
    fn a_schedule_with_many_jobs_lets_the_others_have_a_turn() {
        let many = (1..=4).map(|n| job(n, 1, 0, site(1, 1, 1)));
        let others = [job(5, 2, 1, site(2, 2, 2)), job(6, 3, 2, site(3, 3, 3))];
        let waiting: Vec<_> = many.chain(others).collect();

        // Started at minute 10, after everything was due.
        assert_eq!(order_one_at_a_time(waiting, 10), [1, 5, 6, 2, 3, 4]);
    }

    #[test]
    fn jobs_no_schedule_started_take_turns_by_repository() {
        let maintenance = |sequence, repo_id| WaitingJob {
            group: JobGroup::Repository(repo_id),
            ..job(sequence, 0, 0, site(repo_id, 1, 1))
        };
        let waiting = vec![maintenance(1, 7), maintenance(2, 7), maintenance(3, 8)];

        assert_eq!(order_one_at_a_time(waiting, 10), [1, 3, 2]);
    }

    #[test]
    fn nothing_starts_while_everything_is_held_back() {
        let limits = JobLimits {
            overall: Some(1),
            ..UNLIMITED
        };
        let waiting = [job(1, 1, 0, site(2, 1, 1))];

        assert_eq!(
            next_to_start(limits, &[site(1, 1, 1)], &waiting, &LastTurns::new()),
            None
        );
    }
}
