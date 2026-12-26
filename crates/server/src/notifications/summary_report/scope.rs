// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a channel's summary report may tell.
//!
//! The channels that send reports go to addresses and chats, not to users of
//! Assimilate, so there is no account whose permissions could be looked up.
//! What such a channel may tell is its scope, which only an admin can set.
//!
//! An event that names no repository passes a scope that asks for one. A
//! report may not be that lenient: it lists hosts and repositories by name on
//! its own accord. So a report leaves out whatever is not known to be in
//! scope:
//!
//! - a run or a check names its schedule, agent and repository, and each has
//!   to be one the scope lists, where it lists any. One started by hand has no
//!   schedule, so a scope that lists schedules leaves it out;
//! - a repository or an agent on its own also has to be tied to the other
//!   things the scope lists: a scope of one repository only tells about the
//!   agents a schedule backs up to it.

use std::collections::HashSet;

use shared::notifications::ChannelScope;

use crate::db::summary_reports::ScheduleLinkRow;

/// The ids a scope lists for one kind of thing; `None` when it lists none,
/// which limits nothing.
type Listed = Option<HashSet<i64>>;

fn listed(ids: Option<&Vec<i64>>) -> Listed {
    ids.filter(|ids| !ids.is_empty())
        .map(|ids| ids.iter().copied().collect())
}

fn allows(listed: &Listed, id: i64) -> bool {
    listed.as_ref().is_none_or(|ids| ids.contains(&id))
}

/// A channel's scope, worked out against the schedules there are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReportScope {
    /// What the scope lists.
    schedules: Listed,
    agents: Listed,
    repos: Listed,
    /// What that leaves of the agents and repositories on their own.
    lone_agents: Listed,
    lone_repos: Listed,
}

impl ReportScope {
    pub(super) fn new(scope: &ChannelScope, links: &[ScheduleLinkRow]) -> Self {
        let schedules = listed(scope.schedule_ids.as_ref());
        let agents = listed(scope.agent_ids.as_ref());
        let repos = listed(scope.repo_ids.as_ref());
        let linked = |id: fn(&ScheduleLinkRow) -> i64| -> HashSet<i64> {
            links
                .iter()
                .filter(|link| {
                    allows(&schedules, link.schedule_id)
                        && allows(&agents, link.agent_id)
                        && allows(&repos, link.repo_id)
                })
                .map(id)
                .collect()
        };
        let lone_agents = if schedules.is_some() || repos.is_some() {
            Some(linked(|link| link.agent_id))
        } else {
            agents.clone()
        };
        let lone_repos = if schedules.is_some() || agents.is_some() {
            Some(linked(|link| link.repo_id))
        } else {
            repos.clone()
        };
        Self {
            schedules,
            agents,
            repos,
            lone_agents,
            lone_repos,
        }
    }

    /// Whether the report may tell of a run by `agent` on `repo`, for
    /// `schedule` or by hand.
    pub(super) fn allows_run(&self, schedule: Option<i64>, agent: i64, repo: i64) -> bool {
        schedule.map_or(self.schedules.is_none(), |id| allows(&self.schedules, id))
            && allows(&self.agents, agent)
            && allows(&self.repos, repo)
    }

    /// Whether the report may tell of this agent on its own.
    pub(super) fn allows_agent(&self, id: i64) -> bool {
        allows(&self.lone_agents, id)
    }

    /// Whether the report may tell of this repository on its own.
    pub(super) fn allows_repo(&self, id: i64) -> bool {
        allows(&self.lone_repos, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schedule 1 backs agents 10 and 11 up to repository 100 and its copy
    /// 101; schedule 2 backs agent 12 up to repository 102.
    fn links() -> Vec<ScheduleLinkRow> {
        [
            (1, 10, 100),
            (1, 10, 101),
            (1, 11, 100),
            (1, 11, 101),
            (2, 12, 102),
        ]
        .map(|(schedule_id, agent_id, repo_id)| ScheduleLinkRow {
            schedule_id,
            agent_id,
            repo_id,
            is_backup: true,
        })
        .to_vec()
    }

    fn agents(scope: &ReportScope) -> Vec<i64> {
        (10..=13).filter(|id| scope.allows_agent(*id)).collect()
    }

    fn repos(scope: &ReportScope) -> Vec<i64> {
        (100..=103).filter(|id| scope.allows_repo(*id)).collect()
    }

    #[test]
    fn a_channel_without_a_scope_tells_everything() {
        for scope in [
            ChannelScope::default(),
            ChannelScope {
                repo_ids: Some(Vec::new()),
                agent_ids: Some(Vec::new()),
                schedule_ids: Some(Vec::new()),
            },
        ] {
            let scope = ReportScope::new(&scope, &links());
            assert_eq!(agents(&scope), [10, 11, 12, 13]);
            assert_eq!(repos(&scope), [100, 101, 102, 103]);
            assert!(scope.allows_run(None, 13, 103));
            assert!(scope.allows_run(Some(9), 13, 103));
        }
    }

    #[test]
    fn a_repository_scope_only_tells_of_agents_backed_up_to_it() {
        let scope = ChannelScope {
            repo_ids: Some(vec![101, 103]),
            ..ChannelScope::default()
        };
        let scope = ReportScope::new(&scope, &links());
        assert_eq!(repos(&scope), [101, 103], "listed ones need no schedule");
        assert_eq!(agents(&scope), [10, 11]);
        assert!(scope.allows_run(None, 13, 101));
        assert!(!scope.allows_run(Some(1), 10, 100));
    }

    #[test]
    fn an_agent_scope_only_tells_of_repositories_it_is_backed_up_to() {
        let scope = ChannelScope {
            agent_ids: Some(vec![12, 13]),
            ..ChannelScope::default()
        };
        let scope = ReportScope::new(&scope, &links());
        assert_eq!(agents(&scope), [12, 13]);
        assert_eq!(repos(&scope), [102]);
        assert!(!scope.allows_run(Some(2), 10, 102));
    }

    #[test]
    fn a_schedule_scope_leaves_out_runs_started_by_hand() {
        let scope = ChannelScope {
            schedule_ids: Some(vec![1]),
            ..ChannelScope::default()
        };
        let scope = ReportScope::new(&scope, &links());
        assert_eq!(agents(&scope), [10, 11]);
        assert_eq!(repos(&scope), [100, 101]);
        assert!(scope.allows_run(Some(1), 10, 100));
        assert!(!scope.allows_run(Some(2), 12, 102));
        assert!(!scope.allows_run(None, 10, 100));
    }

    #[test]
    fn a_scope_of_things_that_never_meet_tells_nothing() {
        let scope = ChannelScope {
            repo_ids: Some(vec![100]),
            agent_ids: Some(vec![12]),
            schedule_ids: None,
        };
        let scope = ReportScope::new(&scope, &links());
        assert_eq!((agents(&scope).len(), repos(&scope).len()), (0, 0));
    }
}
