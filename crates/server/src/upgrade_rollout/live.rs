// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The [`UpgradeDriver`] the server runs rollouts with: agents update
//! themselves through the WebSocket, or are deployed over SSH by the same
//! machinery as **Deploy agent**.

use shared::{
    audit::{AgentSelfUpdateOutcome, AuditEvent},
    protocol::ServerToUi,
    responses::UpgradeMethod,
};

use super::{
    Progress, UpgradeDriver, UpgradeJob,
    self_update::{self, Agent, Timeouts},
};
use crate::{
    AppState,
    api::{
        audit_trail::{self, AuditTarget},
        deploy::{self, DeployRequester},
    },
};

/// Upgrades hosts for real, on behalf of the user who started the rollout.
pub struct LiveDriver {
    state: AppState,
    requester: DeployRequester,
}

impl LiveDriver {
    /// A driver acting for `requester`.
    #[must_use]
    pub fn new(state: AppState, requester: DeployRequester) -> Self {
        Self { state, requester }
    }

    async fn self_update(&self, job: &UpgradeJob, progress: &Progress) -> Result<(), String> {
        let agent = Agent {
            registry: &self.state.registry,
            pending: &self.state.pending_agent_updates,
            versions: &self.state.pool,
            id: job.agent_id,
        };
        let result =
            self_update::update(&agent, &job.target_version, Timeouts::default(), progress)
                .await
                .map_err(|e| e.to_string());
        if let Err(error) = &result {
            // The error can quote the agent, so it is logged escaped.
            tracing::warn!(hostname = %job.hostname, error = ?error, "agent self-update failed");
        }
        let outcome = match &result {
            Ok(()) => AgentSelfUpdateOutcome::Succeeded,
            Err(_) => AgentSelfUpdateOutcome::Failed,
        };
        audit_trail::record(
            &self.state.pool,
            self.requester.actor(),
            Some(AuditTarget::Agent(job.agent_id)),
            AuditEvent::FinishAgentSelfUpdate {
                hostname: job.hostname.clone(),
                domain: job.domain.clone(),
                from_version: job.from_version.clone(),
                to_version: job.target_version.clone(),
                outcome,
                error: result.as_ref().err().cloned(),
            },
        )
        .await;
        result
    }
}

impl UpgradeDriver for LiveDriver {
    async fn is_connected(&self, agent_id: i64) -> bool {
        self.state.registry.is_connected(agent_id).await
    }

    async fn is_busy(&self, agent_id: i64) -> bool {
        self.state.repo_op_tracker.agent_is_busy(agent_id).await
    }

    async fn upgrade(&self, job: UpgradeJob, progress: Progress) -> Result<(), String> {
        match job.method {
            UpgradeMethod::SelfUpdate => self.self_update(&job, &progress).await,
            UpgradeMethod::Ssh => {
                let ssh = job
                    .ssh
                    .as_ref()
                    .ok_or_else(|| "no SSH details were given for this host".to_owned())?;
                deploy::upgrade_over_ssh(&self.state, &self.requester, job.agent_id, ssh, &progress)
                    .await
            }
        }
    }

    fn changed(&self) {
        self.state.ui_broadcast.send(ServerToUi::DataChanged);
    }
}

#[cfg(test)]
mod tests {
    use shared::{
        audit::{AgentSelfUpdateOutcome, AuditEvent},
        protocol::{RepoOpKind, ServerToAgent, ServerToUi},
        responses::UpgradeMethod,
    };
    use sqlx::PgPool;

    use super::{LiveDriver, UpgradeDriver};
    use crate::{
        AppState,
        api::{audit_trail::ClientIp, deploy::DeployRequester},
        db,
        pending::Claim,
        test_support::{audit_events, build_test_state, insert_auth_user},
        upgrade_rollout::{Progress, SelfUpdateReply, SshTarget, UpgradeJob},
    };

    const TARGET: &str = "2.0.0";

    async fn driver(pool: &PgPool) -> (AppState, LiveDriver) {
        let state = build_test_state(pool.clone(), b"live-driver-test-key");
        let user = insert_auth_user(pool, "rollout-starter").await;
        let driver = LiveDriver::new(
            state.clone(),
            DeployRequester::new(&user, ClientIp::default()),
        );
        (state, driver)
    }

    async fn agent(pool: &PgPool, hostname: &str) -> db::AgentRow {
        let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
            .await
            .unwrap();
        db::update_last_seen_and_version(pool, agent.id, "1.0.0", None, None, None)
            .await
            .unwrap();
        db::get_agent_by_id(pool, agent.id).await.unwrap()
    }

    fn job(agent: &db::AgentRow, method: UpgradeMethod, ssh: Option<SshTarget>) -> UpgradeJob {
        UpgradeJob {
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
            domain: agent.domain.clone(),
            from_version: agent.agent_version.clone(),
            method,
            ssh,
            target_version: TARGET.to_owned(),
        }
    }

    /// The driver asks the registry whether an agent is connected, the
    /// operation tracker whether it is busy, and tells the UI of changes.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_driver_sees_the_agent_its_backups_and_tells_the_ui(pool: PgPool) {
        let (state, driver) = driver(&pool).await;
        let agent = agent(&pool, "observed-host").await;
        let mut ui = state.ui_broadcast.subscribe();
        assert!(!driver.is_connected(agent.id).await);

        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        state
            .registry
            .register(agent.id, sender, false, None, None)
            .await;
        assert!(driver.is_connected(agent.id).await);
        assert!(!driver.is_busy(agent.id).await);
        state
            .repo_op_tracker
            .set(
                1,
                RepoOpKind::AgentBackup,
                "observed-host".to_owned(),
                Some(agent.id),
            )
            .await;
        assert!(driver.is_busy(agent.id).await);

        driver.changed();
        assert!(matches!(ui.try_recv(), Ok(ServerToUi::DataChanged)));
    }

    /// An agent that is not connected cannot update itself; the failure is
    /// audited with its reason.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_self_update_of_an_agent_that_is_gone_fails_and_is_audited(pool: PgPool) {
        let (_state, driver) = driver(&pool).await;
        let agent = agent(&pool, "gone-host").await;

        let result = driver
            .upgrade(
                job(&agent, UpgradeMethod::SelfUpdate, None),
                Progress::detached(),
            )
            .await;

        assert_eq!(result, Err("the agent is not connected".to_owned()));
        assert_eq!(
            audit_events(&pool).await.first(),
            Some(&AuditEvent::FinishAgentSelfUpdate {
                hostname: "gone-host".to_owned(),
                domain: None,
                from_version: Some("1.0.0".to_owned()),
                to_version: TARGET.to_owned(),
                outcome: AgentSelfUpdateOutcome::Failed,
                error: Some("the agent is not connected".to_owned()),
            })
        );
    }

    /// An agent that stages the build and comes back running it has updated
    /// itself, and that is audited.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_self_update_that_comes_back_on_the_target_is_audited_as_succeeded(pool: PgPool) {
        let (state, driver) = driver(&pool).await;
        let agent = agent(&pool, "updating-host").await;
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        state
            .registry
            .register(agent.id, sender, false, None, Some("old".to_owned()))
            .await;

        let update = tokio::spawn({
            let job = job(&agent, UpgradeMethod::SelfUpdate, None);
            async move { driver.upgrade(job, Progress::detached()).await }
        });
        let Some(ServerToAgent::UpdateAgent {
            request_id,
            version,
        }) = receiver.recv().await
        else {
            panic!("the agent is asked to update itself");
        };
        assert_eq!(version, TARGET);
        let Claim::Claimed(reply) = state
            .pending_agent_updates
            .claim(&request_id, agent.id)
            .await
        else {
            panic!("the request waits for the agent's answer");
        };
        reply
            .send(SelfUpdateReply::Staged {
                version: TARGET.to_owned(),
            })
            .unwrap();
        db::update_last_seen_and_version(&pool, agent.id, TARGET, None, None, None)
            .await
            .unwrap();
        let (sender, _receiver) = tokio::sync::mpsc::channel(4);
        state
            .registry
            .register(agent.id, sender, false, None, Some("new".to_owned()))
            .await;

        assert_eq!(update.await.unwrap(), Ok(()));
        assert_eq!(
            audit_events(&pool).await.first(),
            Some(&AuditEvent::FinishAgentSelfUpdate {
                hostname: "updating-host".to_owned(),
                domain: None,
                from_version: Some("1.0.0".to_owned()),
                to_version: TARGET.to_owned(),
                outcome: AgentSelfUpdateOutcome::Succeeded,
                error: None,
            })
        );
    }

    /// A host upgraded over SSH needs SSH details, and is deployed with them.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_upgrade_over_ssh_needs_and_uses_ssh_details(pool: PgPool) {
        let (_state, driver) = driver(&pool).await;
        let agent = agent(&pool, "ssh-host").await;

        let without = driver
            .upgrade(job(&agent, UpgradeMethod::Ssh, None), Progress::detached())
            .await;
        assert_eq!(
            without,
            Err("no SSH details were given for this host".to_owned())
        );

        let ssh = SshTarget {
            host: "127.0.0.1".to_owned(),
            user: "root".to_owned(),
            port: 1,
            password: None,
        };
        let gone = UpgradeJob {
            agent_id: agent.id.saturating_add(1000),
            ..job(&agent, UpgradeMethod::Ssh, Some(ssh))
        };
        let deployed = driver.upgrade(gone, Progress::detached()).await;
        assert!(
            deployed
                .as_ref()
                .is_err_and(|error| error.contains("not found")),
            "{deployed:?}"
        );
    }
}
