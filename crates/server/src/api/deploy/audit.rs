// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The audit trail of agent deploys: who started one, against which host, and
//! how it ended. Neither the SSH password nor the agent token is recorded.

use std::net::IpAddr;

use shared::audit::{AgentDeployOutcome, AuditEvent};
use sqlx::PgPool;

use crate::{
    api::{
        audit_trail::{self, Actor, AuditTarget, ClientIp},
        auth::AuthUser,
    },
    db,
};

/// The user a deploy runs for, kept past the request that started it so the
/// deploy's outcome is recorded against them too.
#[derive(Debug, Clone)]
pub struct DeployRequester {
    pub(super) user_id: i64,
    username: String,
    ip: Option<IpAddr>,
}

impl DeployRequester {
    /// The signed-in `user`, calling from `ip`.
    #[must_use]
    pub fn new(user: &AuthUser, ip: ClientIp) -> Self {
        Self {
            user_id: user.user_id,
            username: user.username.clone(),
            ip: ip.0,
        }
    }
}

/// Records one agent's deploy, from its start to its outcome.
pub(super) struct DeployAudit {
    pool: PgPool,
    requester: DeployRequester,
    agent_id: i64,
    hostname: String,
    domain: Option<String>,
}

impl DeployAudit {
    pub(super) fn new(pool: &PgPool, requester: &DeployRequester, agent: &db::AgentRow) -> Self {
        Self {
            pool: pool.clone(),
            requester: requester.clone(),
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
            domain: agent.domain.clone(),
        }
    }

    async fn record(&self, event: AuditEvent) {
        audit_trail::record(
            &self.pool,
            Actor {
                user_id: self.requester.user_id,
                username: &self.requester.username,
                ip: self.requester.ip,
            },
            Some(AuditTarget::Agent(self.agent_id)),
            event,
        )
        .await;
    }

    /// Records that the deploy `started` describes began.
    pub(super) async fn started(&self, started: StartedDeploy<'_>) {
        self.record(AuditEvent::StartAgentDeploy {
            hostname: self.hostname.clone(),
            domain: self.domain.clone(),
            ssh_host: started.ssh_host.to_owned(),
            ssh_user: started.ssh_user.to_owned(),
            ssh_port: started.ssh_port,
            server_url: started.server_url.to_owned(),
            install_path: started.install_path.to_owned(),
            custom_unit: started.custom_unit,
            force: started.force,
        })
        .await;
    }

    /// Records that nothing was deployed: the agent was already current.
    pub(super) async fn skipped(&self) {
        self.finished(AgentDeployOutcome::Skipped, None).await;
    }

    /// Records how a deploy that ran ended: `error` is why it failed, `None`
    /// when it succeeded.
    pub(super) async fn ended(&self, error: Option<String>) {
        let outcome = if error.is_some() {
            AgentDeployOutcome::Failed
        } else {
            AgentDeployOutcome::Succeeded
        };
        self.finished(outcome, error).await;
    }

    async fn finished(&self, outcome: AgentDeployOutcome, error: Option<String>) {
        self.record(AuditEvent::FinishAgentDeploy {
            hostname: self.hostname.clone(),
            domain: self.domain.clone(),
            outcome,
            error,
        })
        .await;
    }
}

/// Where a deploy goes and what it installs, as its start is recorded.
#[derive(Debug, Clone, Copy)]
pub(super) struct StartedDeploy<'a> {
    pub(super) ssh_host: &'a str,
    pub(super) ssh_user: &'a str,
    pub(super) ssh_port: u16,
    pub(super) server_url: &'a str,
    pub(super) install_path: &'a str,
    pub(super) custom_unit: bool,
    pub(super) force: bool,
}

#[cfg(test)]
mod tests {
    use shared::audit::{AgentDeployOutcome, AuditEvent};
    use sqlx::PgPool;

    use super::{DeployAudit, DeployRequester, StartedDeploy};
    use crate::{
        api::audit_trail::ClientIp,
        db,
        test_support::{audit_events, insert_auth_user},
    };

    /// A deploy that ran is recorded as succeeded or failed, with why.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_deploy_that_ran_records_whether_it_succeeded(pool: PgPool) {
        let agent = db::insert_agent(&pool, "audited-run", None, "hash", None, None)
            .await
            .expect("insert agent");
        let user = insert_auth_user(&pool, "run-auditor").await;
        let audit = DeployAudit::new(
            &pool,
            &DeployRequester::new(&user, ClientIp::default()),
            &agent,
        );

        audit.ended(None).await;
        audit.ended(Some("refused".to_owned())).await;

        let finished = |outcome, error: Option<&str>| AuditEvent::FinishAgentDeploy {
            hostname: "audited-run".to_owned(),
            domain: None,
            outcome,
            error: error.map(str::to_owned),
        };
        // Newest first, as the audit log lists them.
        assert_eq!(
            audit_events(&pool).await,
            [
                finished(AgentDeployOutcome::Failed, Some("refused")),
                finished(AgentDeployOutcome::Succeeded, None),
            ]
        );
    }

    /// The outcome is recorded against the request that started the deploy,
    /// its address included, though it is written when the deploy ends.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_outcome_carries_the_address_the_deploy_was_started_from(pool: PgPool) {
        let agent = db::insert_agent(&pool, "audited-address", None, "hash", None, None)
            .await
            .expect("insert agent");
        let user = insert_auth_user(&pool, "address-auditor").await;
        let ip = ClientIp(Some("10.0.0.7".parse().expect("an address")));
        let audit = DeployAudit::new(&pool, &DeployRequester::new(&user, ip), &agent);

        audit
            .started(StartedDeploy {
                ssh_host: "web-01",
                ssh_user: "root",
                ssh_port: 22,
                server_url: "wss://backup.example",
                install_path: "/usr/local/bin/assimilate-agent",
                custom_unit: false,
                force: false,
            })
            .await;
        audit.ended(None).await;

        let addresses: Vec<_> = crate::test_support::audit_entries(&pool)
            .await
            .into_iter()
            .map(|entry| entry.ip_address)
            .collect();
        assert_eq!(
            addresses,
            [Some("10.0.0.7".to_owned()), Some("10.0.0.7".to_owned())],
            "the outcome and the start carry the same address"
        );
    }
}
