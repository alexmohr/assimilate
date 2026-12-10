// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::notifications::NotificationEvent;

/// The repository, agent and schedule a notification rule is limited to.
///
/// A dimension left unset places no limit, so an unscoped rule matches every
/// event of its type. A set dimension only admits an event that names that
/// same repository, agent or schedule: an event that names none at all (a
/// maintenance run the server starts itself has no agent, a manual backup no
/// schedule) is not *about* the one the rule asks for, so it does not fire it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RuleScope {
    /// The repository the rule is limited to.
    pub(crate) repo: Option<i64>,
    /// The agent the rule is limited to.
    pub(crate) agent: Option<i64>,
    /// The schedule the rule is limited to.
    pub(crate) schedule: Option<i64>,
}

impl RuleScope {
    /// Whether `event` falls inside this scope.
    pub(crate) fn admits(self, event: &NotificationEvent) -> bool {
        [
            (self.repo, event.repo_id),
            (self.agent, event.agent_id),
            (self.schedule, event.schedule_id),
        ]
        .into_iter()
        .all(|(wanted, named)| wanted.is_none_or(|id| named == Some(id)))
    }
}

#[cfg(test)]
mod tests {
    use shared::notifications::EventType;

    use super::{
        super::tests::{dispatch_and_wait, insert_unreachable_webhook, test_event},
        *,
    };

    fn event(
        repo_id: Option<i64>,
        agent_id: Option<i64>,
        schedule_id: Option<i64>,
    ) -> NotificationEvent {
        NotificationEvent {
            repo_id,
            agent_id,
            schedule_id,
            ..test_event(EventType::BackupFailed)
        }
    }

    #[test]
    fn an_unscoped_rule_admits_every_event() {
        let scope = RuleScope::default();
        assert!(scope.admits(&event(Some(5), Some(7), Some(9))));
        assert!(scope.admits(&event(None, None, None)));
    }

    #[test]
    fn a_repo_scoped_rule_admits_only_events_about_that_repo() {
        let scope = RuleScope {
            repo: Some(5),
            ..RuleScope::default()
        };
        assert!(scope.admits(&event(Some(5), Some(7), None)));
        assert!(!scope.admits(&event(Some(6), Some(7), None)));
        assert!(
            !scope.admits(&event(None, Some(7), None)),
            "an event naming no repository is not about repository 5"
        );
    }

    #[test]
    fn an_agent_scoped_rule_admits_only_events_about_that_agent() {
        let scope = RuleScope {
            agent: Some(7),
            ..RuleScope::default()
        };
        assert!(scope.admits(&event(Some(5), Some(7), None)));
        assert!(!scope.admits(&event(Some(5), Some(8), None)));
        assert!(
            !scope.admits(&event(Some(5), None, None)),
            "a server-run check naming no agent is not about agent 7"
        );
    }

    #[test]
    fn a_schedule_scoped_rule_admits_only_events_about_that_schedule() {
        let scope = RuleScope {
            schedule: Some(9),
            ..RuleScope::default()
        };
        assert!(scope.admits(&event(Some(5), Some(7), Some(9))));
        assert!(!scope.admits(&event(Some(5), Some(7), Some(10))));
        assert!(!scope.admits(&event(Some(5), Some(7), None)));
    }

    #[test]
    fn a_rule_scoped_on_several_dimensions_needs_all_of_them_to_match() {
        let scope = RuleScope {
            repo: Some(5),
            agent: Some(7),
            schedule: None,
        };
        assert!(scope.admits(&event(Some(5), Some(7), Some(1))));
        assert!(!scope.admits(&event(Some(5), Some(8), Some(1))));
        assert!(!scope.admits(&event(Some(6), Some(7), Some(1))));
    }

    /// A webhook channel to an unreachable address with one `backup_failed` rule
    /// per entry of `scopes`; returns the channel's id.
    async fn channel_with_rules(pool: &sqlx::PgPool, name: &str, scopes: &[RuleScope]) -> i64 {
        let channel_id = insert_unreachable_webhook(pool, name).await;
        for scope in scopes {
            sqlx::query!(
                "INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, \
                 schedule_id, enabled) VALUES ($1, 'backup_failed', $2, $3, $4, true)",
                channel_id,
                scope.repo,
                scope.agent,
                scope.schedule,
            )
            .execute(pool)
            .await
            .unwrap();
        }
        channel_id
    }

    /// Dispatches `event` and returns the channels it was delivered to, one
    /// entry per delivery, clearing the delivery history for the next call.
    async fn delivered_channels(
        service: &super::super::NotificationService,
        event: NotificationEvent,
    ) -> Vec<i64> {
        dispatch_and_wait(service, event).await;
        let mut channels =
            sqlx::query_scalar!("DELETE FROM notification_deliveries RETURNING channel_id")
                .fetch_all(service.pool())
                .await
                .unwrap();
        channels.sort_unstable();
        channels
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_fires_a_scoped_rule_only_for_events_about_its_repo_or_agent(
        pool: sqlx::PgPool,
    ) {
        let state = crate::test_support::build_test_state(pool.clone(), b"rule-scope-test");
        let repo_a = crate::test_support::insert_test_repo(&state, "rule-scope-a").await;
        let repo_b = crate::test_support::insert_test_repo(&state, "rule-scope-b").await;
        let repo_c = crate::test_support::insert_test_repo(&state, "rule-scope-c").await;
        let agent_x = crate::db::insert_agent(&pool, "rule-scope-x", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let agent_y = crate::db::insert_agent(&pool, "rule-scope-y", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let schedule =
            crate::test_support::insert_agent_schedule(&pool, repo_a, agent_x, "rule-scope").await;

        let unscoped = channel_with_rules(&pool, "unscoped", &[RuleScope::default()]).await;
        let on_repo_a = channel_with_rules(
            &pool,
            "repo-a",
            &[RuleScope {
                repo: Some(repo_a),
                ..RuleScope::default()
            }],
        )
        .await;
        let on_agent_y = channel_with_rules(
            &pool,
            "agent-y",
            &[RuleScope {
                agent: Some(agent_y),
                ..RuleScope::default()
            }],
        )
        .await;
        let on_repo_a_or_b = channel_with_rules(
            &pool,
            "repo-a-or-b",
            &[
                RuleScope {
                    repo: Some(repo_a),
                    ..RuleScope::default()
                },
                RuleScope {
                    repo: Some(repo_b),
                    ..RuleScope::default()
                },
            ],
        )
        .await;
        let on_schedule = channel_with_rules(
            &pool,
            "schedule",
            &[RuleScope {
                schedule: Some(schedule),
                ..RuleScope::default()
            }],
        )
        .await;

        let service = crate::test_support::test_notification_service(pool);
        let sorted = |mut ids: Vec<i64>| {
            ids.sort_unstable();
            ids
        };

        assert_eq!(
            delivered_channels(&service, event(Some(repo_a), Some(agent_x), Some(schedule))).await,
            sorted(vec![unscoped, on_repo_a, on_repo_a_or_b, on_schedule]),
            "a channel whose two rules both admit the event is delivered to once"
        );
        assert_eq!(
            delivered_channels(&service, event(Some(repo_b), Some(agent_y), None)).await,
            sorted(vec![unscoped, on_agent_y, on_repo_a_or_b]),
        );
        assert_eq!(
            delivered_channels(&service, event(Some(repo_c), Some(agent_x), None)).await,
            vec![unscoped],
            "a rule scoped to another repository or agent stays quiet"
        );
        assert_eq!(
            delivered_channels(&service, event(Some(repo_a), None, None)).await,
            sorted(vec![unscoped, on_repo_a, on_repo_a_or_b]),
            "an event naming no agent does not fire an agent-scoped rule"
        );
    }
}
