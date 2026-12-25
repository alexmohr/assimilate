// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::{Value, json};
use shared::{
    notifications::{ChannelType, CreateRuleRequest, EventType},
    time::Timestamp,
};
use sqlx::PgPool;

use super::*;
use crate::{
    api::{
        auth::AuthUser,
        notifications::{create_channel, create_rule, update_channel},
    },
    notifications::NotificationError,
    test_support::{audit_events, build_test_state, insert_auth_user},
};

const KEY: &[u8] = b"summary-report-api-test-key";

struct Api {
    state: AppState,
    admin: AuthUser,
}

impl Api {
    async fn new(pool: &PgPool) -> Self {
        Self {
            state: build_test_state(pool.clone(), KEY),
            admin: insert_auth_user(pool, "report-admin").await,
        }
    }

    async fn channel(&self, body: Value) -> i64 {
        let (_, Json(channel)) = create_channel(
            State(self.state.clone()),
            RequireAdmin(self.admin.clone()),
            ClientIp::default(),
            ApiJson(serde_json::from_value(body).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(channel.report, SummaryReportSettings::default());
        channel.id
    }

    async fn webhook(&self) -> i64 {
        self.channel(json!({
            "name": "Hook",
            "channel_type": "webhook",
            "config": { "url": "http://127.0.0.1:1/" },
        }))
        .await
    }

    async fn set(&self, id: i64, settings: Value) -> Result<SummaryReportSettings, ApiError> {
        update_report(
            State(self.state.clone()),
            RequireAdmin(self.admin.clone()),
            ClientIp::default(),
            Path(id),
            ApiJson(serde_json::from_value(settings).unwrap()),
        )
        .await
        .map(|Json(channel)| channel.report)
    }

    async fn enable(&self, id: i64, enabled: bool) {
        let Json(channel) = update_channel(
            State(self.state.clone()),
            RequireAdmin(self.admin.clone()),
            ClientIp::default(),
            Path(id),
            ApiJson(serde_json::from_value(json!({ "enabled": enabled })).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(channel.enabled, enabled);
    }

    /// Whether `id`'s schedule counts from just now, after which it is put
    /// back to count from long ago.
    async fn restarted(&self, id: i64) -> bool {
        let from = sqlx::query_scalar!(
            "UPDATE notification_channels c SET report_covered_until = $2 FROM (SELECT \
             report_covered_until FROM notification_channels WHERE id = $1) old WHERE id = $1 \
             RETURNING old.report_covered_until AS \"from!\"",
            id,
            Timestamp::UNIX_EPOCH,
        )
        .fetch_one(&self.state.pool)
        .await
        .unwrap();
        from != Timestamp::UNIX_EPOCH
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_changed_schedule_counts_from_the_change(pool: PgPool) {
    let api = Api::new(&pool).await;
    let id = api.webhook().await;
    assert!(api.restarted(id).await);

    let weekly = json!({ "frequency": "weekly", "weekday": "friday", "time": "06:30" });
    let saved = api.set(id, weekly.clone()).await.unwrap();
    assert_eq!(serde_json::to_value(saved).unwrap(), weekly);
    assert!(api.restarted(id).await);
    api.set(id, weekly).await.unwrap();
    assert!(
        !api.restarted(id).await,
        "saving the same again is no change"
    );

    api.enable(id, true).await;
    assert!(!api.restarted(id).await, "it was on already");
    api.enable(id, false).await;
    assert!(!api.restarted(id).await);
    api.enable(id, true).await;
    assert!(api.restarted(id).await, "its time off is not owed");

    let events = audit_events(&pool).await;
    assert!(events.contains(&AuditEvent::UpdateNotificationChannel {
        name: "Hook".to_owned(),
        channel_type: ChannelType::Webhook,
    }));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_channel_for_short_messages_takes_no_report(pool: PgPool) {
    let api = Api::new(&pool).await;
    let id = api
        .channel(json!({
            "name": "Phone",
            "channel_type": "pushover",
            "config": { "user_key": "u".repeat(30) },
            "secret": "a".repeat(30),
        }))
        .await;
    let error = api.set(id, json!({ "frequency": "daily" })).await;
    assert!(
        matches!(&error, Err(ApiError::BadRequest(text)) if text.contains("Pushover")),
        "{error:?}"
    );
    let off = api.set(id, json!({ "frequency": "off" })).await.unwrap();
    assert_eq!(off.frequency, ReportFrequency::Off);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_can_be_previewed_and_sent_before_it_is_switched_on(pool: PgPool) {
    let api = Api::new(&pool).await;
    let id = api.webhook().await;
    let admin = || RequireAdmin(api.admin.clone());
    let Json(preview) = preview_report(State(api.state.clone()), admin(), Path(id))
        .await
        .unwrap();
    assert_eq!(preview.subject, "Daily backup report: no problems");

    // The private address is refused, which shows that it got that far.
    let sent = send_report(State(api.state.clone()), admin(), Path(id)).await;
    assert!(
        matches!(sent, Err(ApiError::AdminActionFailed(_))),
        "{sent:?}"
    );

    let (port, mailbox) = crate::test_support::fake_mailbox().await;
    let email = api
        .channel(json!({
            "name": "Mail",
            "channel_type": "email",
            "config": {
                "smtp_host": "127.0.0.1",
                "smtp_port": port,
                "smtp_user": "backup",
                "from_address": "backup@example.com",
                "to_addresses": ["admin@example.com"],
                "security": "none",
            },
        }))
        .await;
    let sent = send_report(State(api.state.clone()), admin(), Path(email)).await;
    assert_eq!(sent.unwrap(), StatusCode::NO_CONTENT);
    assert!(mailbox.await.unwrap().1.contains("no problems"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_channel_that_does_not_exist_is_not_found(pool: PgPool) {
    let api = Api::new(&pool).await;
    let admin = || RequireAdmin(api.admin.clone());
    let state = || State(api.state.clone());
    let errors = [
        api.set(7, json!({ "frequency": "daily" })).await.err(),
        preview_report(state(), admin(), Path(7)).await.err(),
        send_report(state(), admin(), Path(7)).await.err(),
    ];
    for error in errors {
        assert!(matches!(error, Some(ApiError::NotFound(_))), "{error:?}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn no_rule_can_ask_for_summary_reports(pool: PgPool) {
    let api = Api::new(&pool).await;
    let channel_id = api.webhook().await;
    let rule = create_rule(
        State(api.state.clone()),
        RequireAdmin(api.admin.clone()),
        ClientIp::default(),
        ApiJson(CreateRuleRequest {
            channel_id,
            event_type: EventType::SummaryReport,
            repo_id: None,
            agent_id: None,
            enabled: None,
        }),
    )
    .await;
    assert!(matches!(rule, Err(ApiError::BadRequest(_))));
}

#[test]
fn each_failure_keeps_what_it_is() {
    let misconfigured = NotificationError::Config("bad".to_owned());
    assert!(matches!(
        report_failed(ReportError::Build(not_found(7))),
        ApiError::NotFound(_)
    ));
    assert!(matches!(
        report_failed(ReportError::Delivery(misconfigured)),
        ApiError::AdminActionFailed(_)
    ));
    assert!(matches!(
        report_failed(ReportError::Schedule("never".to_owned())),
        ApiError::Internal(_)
    ));
}
