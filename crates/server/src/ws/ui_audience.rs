// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which live UI events one signed-in user may receive.
//!
//! Every UI socket subscribes to the same broadcast, so each one filters the
//! stream down to the agents and repositories its user can see through the
//! list endpoints (`GET /api/agents`, `GET /api/repos`), under the rules in
//! [`crate::api::read_scope`]: an admin sees everything, anyone else only the
//! agents they can see and the repositories they may read.
//!
//! Agents are matched by id, never by hostname: a hostname is unique only per
//! domain (`agents_hostname_domain_idx`), so a visible agent and a hidden one
//! can share it.

use std::collections::HashSet;

use shared::protocol::ServerToUi;

use crate::{
    api::{
        principal::Principal,
        read_scope::{readable_repos, visible_agents},
    },
    db,
    error::ApiError,
};

/// The agents and repositories one UI socket's user may see events for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAudience {
    /// An admin: every event is delivered.
    Everything,
    /// Anyone else: only events whose agent and repository are both visible.
    Limited(VisibleScope),
}

/// The agents and repositories a non-admin user can see.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VisibleScope {
    /// Ids of the visible agents.
    pub agent_ids: HashSet<i64>,
    /// Ids of the visible repositories.
    pub repo_ids: HashSet<i64>,
    /// Names of the visible repositories. Events that name a repository by
    /// its display name only (`target_name`) are matched against this.
    pub repo_names: HashSet<String>,
}

impl VisibleScope {
    fn repo(&self, repo_id: i64) -> bool {
        self.repo_ids.contains(&repo_id)
    }

    fn repo_name(&self, name: &str) -> bool {
        self.repo_names.contains(name)
    }

    fn agent(&self, agent_id: i64) -> bool {
        self.agent_ids.contains(&agent_id)
    }

    /// Whether every agent and repository `event` names is visible.
    fn covers(&self, event: &ServerToUi) -> bool {
        match event {
            ServerToUi::AgentConnected { agent_id, .. }
            | ServerToUi::AgentDisconnected { agent_id, .. }
            | ServerToUi::ConfigUpdated { agent_id, .. }
            | ServerToUi::TunnelStatusChanged { agent_id, .. } => self.agent(*agent_id),
            ServerToUi::BackupStarted {
                agent_id,
                target_name,
                ..
            }
            | ServerToUi::CheckCompleted {
                agent_id,
                target_name,
                ..
            }
            | ServerToUi::VerifyCompleted {
                agent_id,
                target_name,
                ..
            }
            | ServerToUi::CanaryVerified {
                agent_id,
                target_name,
                ..
            } => self.agent(*agent_id) && self.repo_name(target_name),
            ServerToUi::BackupCompleted {
                agent_id,
                target_name,
                report,
                ..
            } => {
                self.agent(*agent_id) && self.repo_name(target_name) && self.repo(report.repo_id.0)
            }
            ServerToUi::BackupStopped {
                agent_id,
                target_name,
                repo_id,
                ..
            } => self.agent(*agent_id) && self.repo_name(target_name) && self.repo(*repo_id),
            ServerToUi::BackupLog {
                agent_id, repo_id, ..
            }
            | ServerToUi::DatabaseDump {
                agent_id, repo_id, ..
            }
            | ServerToUi::RunEvent {
                agent_id, repo_id, ..
            } => self.agent(*agent_id) && self.repo(*repo_id),
            ServerToUi::ImportProgress { repo_id, .. }
            | ServerToUi::RepoOpChanged { repo_id, .. }
            | ServerToUi::MountsChanged { repo_id }
            | ServerToUi::ArchiveDeleted { repo_id, .. } => self.repo(*repo_id),
            // Carry no agent or repository: a bare "refetch" signal, and a
            // restore's id and status only (its details stay admin-only
            // behind `GET /api/restores/{id}`).
            ServerToUi::DataChanged | ServerToUi::RestoreRunChanged { .. } => true,
        }
    }
}

impl UiAudience {
    /// Loads what `user_id` may see, using the same visibility rules as the
    /// agent and repository list endpoints.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if a query fails.
    pub async fn load(pool: &sqlx::PgPool, user_id: i64) -> Result<Self, ApiError> {
        let effective = db::get_effective_permissions(pool, user_id).await?;
        if effective.can_delete_repo {
            return Ok(Self::Everything);
        }

        // The UI socket only ever authenticates a session, which acts with
        // everything its user holds.
        let principal = Principal::user(user_id);
        let agents = visible_agents(pool, principal).await?;
        let repos = readable_repos(pool, principal).await?;
        // A hidden agent stays out of every audience but an admin's.
        let agent_ids = db::list_agents(pool, false)
            .await?
            .into_iter()
            .map(|agent| agent.id)
            .filter(|id| agents.allows(*id))
            .collect();
        let (repo_ids, repo_names) = db::list_all_repos(pool)
            .await?
            .into_iter()
            .filter(|repo| repos.allows(repo.id))
            .map(|repo| (repo.id, repo.name))
            .unzip();
        Ok(Self::Limited(VisibleScope {
            agent_ids,
            repo_ids,
            repo_names,
        }))
    }

    /// Whether this audience may see a backup by agent `agent_id` into
    /// `repo_id`. Used to replay a running backup's snapshot, whose
    /// repository name can be empty when the snapshot was started from a
    /// progress line.
    #[must_use]
    pub fn may_see_backup(&self, agent_id: i64, repo_id: i64) -> bool {
        match self {
            Self::Everything => true,
            Self::Limited(scope) => scope.agent(agent_id) && scope.repo(repo_id),
        }
    }

    /// Whether this audience may receive `event`.
    #[must_use]
    pub fn may_see(&self, event: &ServerToUi) -> bool {
        match self {
            Self::Everything => true,
            Self::Limited(scope) => scope.covers(event),
        }
    }
}

#[cfg(test)]
mod tests {
    use shared::{
        protocol::TunnelStatus,
        time::Timestamp,
        types::{RestoreRunStatus, RunEventTarget, RunEventType},
    };

    use super::*;

    /// The agent the limited user can see.
    const MINE: i64 = 1;
    /// An agent hidden from them.
    const THEIRS: i64 = 2;
    /// A hostname both agents report, from different domains.
    const SHARED_HOST: &str = "web-01";

    fn scope() -> VisibleScope {
        VisibleScope {
            agent_ids: HashSet::from([MINE]),
            repo_ids: HashSet::from([10]),
            repo_names: HashSet::from(["my-repo".to_owned()]),
        }
    }

    fn limited() -> UiAudience {
        UiAudience::Limited(scope())
    }

    fn backup_log(agent_id: i64, repo_id: i64) -> ServerToUi {
        ServerToUi::BackupLog {
            hostname: SHARED_HOST.to_owned(),
            agent_id,
            schedule_id: None,
            repo_id,
            line: "/home/someone/secret.txt".to_owned(),
        }
    }

    fn started(agent_id: i64, target_name: &str) -> ServerToUi {
        ServerToUi::BackupStarted {
            hostname: SHARED_HOST.to_owned(),
            agent_id,
            target_name: target_name.to_owned(),
            archive_name: None,
            schedule_id: None,
            started_at: Timestamp::now(),
        }
    }

    fn check_completed(agent_id: i64, target_name: &str) -> ServerToUi {
        ServerToUi::CheckCompleted {
            hostname: SHARED_HOST.to_owned(),
            agent_id,
            target_name: target_name.to_owned(),
            success: true,
            error_message: None,
        }
    }

    fn run_event(agent_id: i64, repo_id: i64) -> ServerToUi {
        ServerToUi::RunEvent {
            run_id: "run".to_owned(),
            target: RunEventTarget::Source,
            event_type: RunEventType::WakeSent,
            message: String::new(),
            occurred_at: Timestamp::now(),
            hostname: SHARED_HOST.to_owned(),
            agent_id,
            repo_id,
        }
    }

    fn report(repo_id: i64) -> Box<shared::types::BackupReport> {
        Box::new(crate::test_support::backup_report(1, repo_id, None))
    }

    /// Every event that names an agent, for `agent_id` on [`SHARED_HOST`]
    /// writing to the visible repository.
    fn agent_events(agent_id: i64) -> Vec<ServerToUi> {
        let hostname = || SHARED_HOST.to_owned();
        let target_name = || "my-repo".to_owned();
        vec![
            ServerToUi::AgentConnected {
                hostname: hostname(),
                agent_id,
            },
            ServerToUi::AgentDisconnected {
                hostname: hostname(),
                agent_id,
            },
            ServerToUi::ConfigUpdated {
                hostname: hostname(),
                agent_id,
            },
            started(agent_id, "my-repo"),
            ServerToUi::BackupCompleted {
                hostname: hostname(),
                agent_id,
                target_name: target_name(),
                report: report(10),
            },
            ServerToUi::BackupStopped {
                hostname: hostname(),
                agent_id,
                target_name: target_name(),
                repo_id: 10,
                schedule_id: None,
            },
            check_completed(agent_id, "my-repo"),
            ServerToUi::VerifyCompleted {
                hostname: hostname(),
                agent_id,
                target_name: target_name(),
                success: true,
                error_message: None,
            },
            ServerToUi::CanaryVerified {
                hostname: hostname(),
                agent_id,
                target_name: target_name(),
                success: true,
                error_message: None,
            },
            backup_log(agent_id, 10),
            ServerToUi::TunnelStatusChanged {
                agent_id,
                hostname: hostname(),
                status: TunnelStatus::Connected,
            },
            run_event(agent_id, 10),
        ]
    }

    #[test]
    fn an_admin_sees_events_for_any_agent_or_repo() {
        assert!(UiAudience::Everything.may_see(&backup_log(THEIRS, 99)));
        assert!(UiAudience::Everything.may_see(&started(THEIRS, "their-repo")));
    }

    #[test]
    fn a_limited_user_sees_events_for_their_own_agent_and_repo() {
        let audience = limited();
        assert!(audience.may_see(&ServerToUi::RepoOpChanged {
            repo_id: 10,
            op: None
        }));
        for event in &agent_events(MINE) {
            assert!(audience.may_see(event), "{event:?}");
        }
    }

    #[test]
    fn a_dump_report_is_seen_by_who_sees_both_the_agent_and_the_repo() {
        let audience = limited();
        let dump = |agent_id, repo_id| ServerToUi::DatabaseDump {
            hostname: SHARED_HOST.to_owned(),
            agent_id,
            schedule_id: None,
            repo_id,
            dump: crate::test_support::running_dump("influxdb"),
        };
        assert!(audience.may_see(&dump(MINE, 10)));
        assert!(!audience.may_see(&dump(THEIRS, 10)));
        assert!(!audience.may_see(&dump(MINE, 99)));
    }

    /// Two agents report the same hostname from different domains, and the
    /// user can see only one of them: every event of the hidden one is
    /// withheld, though its hostname matches the visible agent's.
    #[test]
    fn a_hidden_agent_sharing_a_visible_agents_hostname_stays_hidden() {
        let audience = limited();
        for event in &agent_events(THEIRS) {
            assert!(!audience.may_see(event), "{event:?}");
        }
    }

    #[test]
    fn a_limited_user_does_not_see_their_host_writing_to_a_hidden_repo() {
        let audience = limited();
        assert!(!audience.may_see(&backup_log(MINE, 99)));
        assert!(!audience.may_see(&started(MINE, "their-repo")));
        assert!(!audience.may_see(&check_completed(MINE, "their-repo")));
        assert!(!audience.may_see(&run_event(MINE, 99)));
    }

    #[test]
    fn a_limited_user_sees_only_their_own_repos_mounts_change() {
        let audience = limited();
        assert!(audience.may_see(&ServerToUi::MountsChanged { repo_id: 10 }));
        assert!(!audience.may_see(&ServerToUi::MountsChanged { repo_id: 99 }));
    }

    #[test]
    fn a_limited_user_does_not_see_hidden_repos_by_id() {
        let audience = limited();
        assert!(!audience.may_see(&ServerToUi::ImportProgress {
            repo_id: 99,
            progress: 1,
            total: 2,
            message: None,
        }));
        assert!(!audience.may_see(&ServerToUi::ArchiveDeleted {
            repo_id: 99,
            archive_name: "a".to_owned(),
        }));
    }

    /// Every maintenance and completion event is shown only when both its
    /// agent and its repository are visible.
    #[test]
    fn completion_events_need_both_their_agent_and_their_repo() {
        let audience = limited();
        for (agent_id, target_name, repo_id, visible) in [
            (MINE, "my-repo", 10, true),
            (THEIRS, "my-repo", 10, false),
            (MINE, "their-repo", 10, false),
            (MINE, "my-repo", 99, false),
        ] {
            let events = [
                ServerToUi::VerifyCompleted {
                    hostname: SHARED_HOST.to_owned(),
                    agent_id,
                    target_name: target_name.to_owned(),
                    success: true,
                    error_message: None,
                },
                ServerToUi::CanaryVerified {
                    hostname: SHARED_HOST.to_owned(),
                    agent_id,
                    target_name: target_name.to_owned(),
                    success: true,
                    error_message: None,
                },
                ServerToUi::BackupCompleted {
                    hostname: SHARED_HOST.to_owned(),
                    agent_id,
                    target_name: target_name.to_owned(),
                    report: report(repo_id),
                },
                ServerToUi::BackupStopped {
                    hostname: SHARED_HOST.to_owned(),
                    agent_id,
                    target_name: target_name.to_owned(),
                    repo_id,
                    schedule_id: None,
                },
            ];
            for event in &events {
                // VerifyCompleted and CanaryVerified carry no repo id, so
                // only the repo-id case differs between them and the rest.
                let names_repo_id = matches!(
                    event,
                    ServerToUi::BackupCompleted { .. } | ServerToUi::BackupStopped { .. }
                );
                let expected = visible || (repo_id == 99 && !names_repo_id);
                assert_eq!(audience.may_see(event), expected, "{event:?}");
            }
        }
    }

    #[test]
    fn a_running_backup_is_replayed_by_agent_and_repo_id() {
        let audience = limited();
        assert!(audience.may_see_backup(MINE, 10));
        assert!(!audience.may_see_backup(THEIRS, 10));
        assert!(!audience.may_see_backup(MINE, 99));
        assert!(UiAudience::Everything.may_see_backup(THEIRS, 99));
    }

    #[test]
    fn events_that_name_no_agent_or_repo_reach_everyone() {
        let nobody = UiAudience::Limited(VisibleScope::default());
        assert!(nobody.may_see(&ServerToUi::DataChanged));
        assert!(nobody.may_see(&ServerToUi::RestoreRunChanged {
            id: "r".to_owned(),
            status: RestoreRunStatus::Pending,
        }));
    }
}
